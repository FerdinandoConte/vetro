//! What the app draws over the video (ARCHITECTURE sections 6.1 and 7.1): the PC's pointer, which
//! the host sends apart from the picture, and a banner while the PC shows its secure desktop.
//!
//! The session task writes; the app polls [`Overlay::word`] once per vsync, without a lock, and
//! fetches the shape with [`Overlay::shape`] only when its generation changes.
//!
//! Word layout (`nativeOverlay`, `Overlay.kt` reads the same):
//! - bits 0–15: x, bits 16–31: y, of the pointer's hotspot in stream pixels (`i16`, clamped);
//! - bit 32: the pointer is visible; bit 33: a position has arrived;
//! - bit 34: the PC shows its secure desktop (`CaptureState::SecureDesktop`);
//! - bits 40–63: shape generation, 0 until the first shape, +1 per shape (wraps past 0).

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError};
use vetro_protocol::messages::CursorShape;

#[derive(Debug, Default)]
pub struct Overlay {
    /// Bits 0–33 of the word.
    cursor: AtomicU64,
    secure: AtomicBool,
    shape_gen: AtomicU32,
    /// Behind an `Arc`, so the UI thread's lock only clones a pointer, never up to 256 KiB.
    shape: Mutex<Option<Arc<CursorShape>>>,
}

/// Bits 0–33 of the word.
fn pack_cursor(x: i32, y: i32, visible: bool) -> u64 {
    // Clamped to i16, then its 16 bits: a monitor is at most 16384 pixels, so only far
    // off-screen positions change.
    let c = |v: i32| u64::from(v.clamp(i16::MIN.into(), i16::MAX.into()) as i16 as u16);
    c(x) | c(y) << 16 | u64::from(visible) << 32 | 1 << 33
}

impl Overlay {
    pub(crate) fn set_position(&self, x: i32, y: i32, visible: bool) {
        self.cursor.store(pack_cursor(x, y, visible), Relaxed);
    }

    pub(crate) fn set_shape(&self, shape: CursorShape) {
        let shape = Arc::new(shape);
        *self.shape.lock().unwrap_or_else(PoisonError::into_inner) = Some(shape);
        let next = (self.shape_gen.load(Relaxed) + 1) & 0xff_ffff;
        self.shape_gen.store(next.max(1), Relaxed);
    }

    pub(crate) fn set_secure(&self, on: bool) {
        self.secure.store(on, Relaxed);
    }

    /// Everything but the shape, in one word (module docs).
    pub fn word(&self) -> u64 {
        self.cursor.load(Relaxed)
            | u64::from(self.secure.load(Relaxed)) << 34
            | u64::from(self.shape_gen.load(Relaxed)) << 40
    }

    /// The newest shape, if any.
    pub fn shape(&self) -> Option<Arc<CursorShape>> {
        self.shape
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// What `nativeCursorShape` returns: width, height, hotspot x and y, then the pixels row by row as
/// Android `Color` ints (ARGB, not premultiplied), what `Bitmap.createBitmap(int[], …)` takes.
pub fn shape_ints(s: &CursorShape) -> Vec<i32> {
    let head = [s.width, s.height, s.hotspot_x, s.hotspot_y].map(i32::from);
    let pixels = s
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[r, g, b, a]| i32::from_be_bytes([a, r, g, b]));
    head.into_iter().chain(pixels).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// #127: only a position that says so hides the pointer, never a shape or the secure
        /// desktop, whatever the order.
        #[test]
        fn the_pointer_is_visible_exactly_when_the_last_position_said_so(
            ops in prop::collection::vec((0..3u8, any::<i16>(), any::<i16>(), any::<bool>()), 0..64)
        ) {
            let o = Overlay::default();
            let mut want = 0;
            for (op, x, y, on) in ops {
                match op {
                    0 => {
                        o.set_position(x.into(), y.into(), on);
                        want = u64::from(x as u16)
                            | u64::from(y as u16) << 16
                            | u64::from(on) << 32
                            | 1 << 33;
                    }
                    1 => o.set_shape(CursorShape {
                        width: 1,
                        height: 1,
                        hotspot_x: 0,
                        hotspot_y: 0,
                        rgba: vec![0; 4],
                    }),
                    _ => o.set_secure(on),
                }
                prop_assert_eq!(o.word() & 0x3_ffff_ffff, want);
            }
        }
    }

    #[test]
    fn the_word_carries_position_flags_and_generation() {
        let o = Overlay::default();
        assert_eq!(o.word(), 0, "nothing yet");
        o.set_position(-3, 1848, true);
        let w = o.word();
        assert_eq!((w & 0xffff) as u16 as i16, -3);
        assert_eq!((w >> 16 & 0xffff) as u16 as i16, 1848);
        assert_eq!(w >> 32 & 0b111, 0b011, "visible, known, not secure");
        o.set_position(100_000, i32::MIN, false);
        let w = o.word();
        assert_eq!((w & 0xffff) as u16 as i16, i16::MAX, "clamped");
        assert_eq!((w >> 16 & 0xffff) as u16 as i16, i16::MIN);
        assert_eq!(w >> 32 & 0b11, 0b10);
        o.set_secure(true);
        assert_eq!(o.word() >> 34 & 1, 1);
        let shape = CursorShape {
            width: 1,
            height: 1,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: vec![1, 2, 3, 4],
        };
        o.set_shape(shape.clone());
        assert_eq!(o.word() >> 40, 1);
        assert_eq!(o.shape().as_deref(), Some(&shape));
    }

    #[test]
    fn the_generation_never_reads_zero_once_a_shape_came() {
        let o = Overlay::default();
        o.shape_gen.store(0xff_ffff, Relaxed);
        o.set_shape(CursorShape {
            width: 1,
            height: 1,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: vec![0; 4],
        });
        assert_eq!(o.word() >> 40, 1);
    }

    #[test]
    fn shapes_become_a_header_and_android_argb_colours() {
        let s = CursorShape {
            width: 2,
            height: 1,
            hotspot_x: 1,
            hotspot_y: 0,
            rgba: vec![0x11, 0x22, 0x33, 0x80, 255, 255, 255, 255],
        };
        assert_eq!(shape_ints(&s), [2, 1, 1, 0, 0x8011_2233_u32 as i32, -1]);
    }
}
