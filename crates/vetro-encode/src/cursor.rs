//! Pointer shapes as Desktop Duplication reports them, turned into the protocol's straight-alpha
//! RGBA cursor (ARCHITECTURE sections 5.2 and 7.1). Platform-neutral, so it is tested everywhere.
//!
//! The input comes from the OS, not the network, but it is still parsed with every length
//! checked: a shape that does not add up is dropped, never read past its buffer.

use vetro_protocol::messages::{CursorShape, MAX_CURSOR_SIDE};

/// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME`: 1 bit per pixel, an AND mask above an XOR mask.
pub const MONOCHROME: u32 = 1;
/// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR`: 32-bit BGRA, straight alpha.
pub const COLOR: u32 = 2;
/// `DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR`: 32-bit BGR plus a mask byte: 0 draws the
/// colour, 0xFF XORs it with the screen.
pub const MASKED_COLOR: u32 = 4;

/// `DXGI_OUTDUPL_POINTER_SHAPE_INFO`, as plain numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapeInfo {
    pub kind: u32,
    pub width: u32,
    /// For [`MONOCHROME`] twice the picture's height (both masks).
    pub height: u32,
    /// Bytes per row in the buffer.
    pub pitch: u32,
    pub hotspot_x: u32,
    pub hotspot_y: u32,
}

/// Opaque black: what screen-inverting pixels become.
/// shortcut: an inverting pointer (the text I-beam) is drawn black, so it is hard to see on a black
/// background; drawing those pixels with an XOR blend on the client would fix it.
const INVERT: [u8; 4] = [0, 0, 0, 255];

/// Writes the shape in `buf` into `out` (its buffer is reused). A shape larger than
/// [`MAX_CURSOR_SIDE`] is cut to its top-left corner, and the hotspot kept inside it. `false`,
/// with `out` unchanged, when the kind is unknown or `info` and `buf` do not agree.
pub fn to_rgba(info: &ShapeInfo, buf: &[u8], out: &mut CursorShape) -> bool {
    let rows = match info.kind {
        MONOCHROME => info.height / 2,
        COLOR | MASKED_COLOR => info.height,
        _ => return false,
    };
    let bits = if info.kind == MONOCHROME { 1 } else { 32 };
    let row_bytes = (u64::from(info.width) * bits).div_ceil(8);
    let buffer_rows = if info.kind == MONOCHROME {
        rows * 2
    } else {
        rows
    };
    let needed = u64::from(info.pitch) * u64::from(buffer_rows);
    if info.width == 0 || rows == 0 || u64::from(info.pitch) < row_bytes {
        return false;
    }
    if (buf.len() as u64) < needed {
        return false;
    }
    let side = u32::from(MAX_CURSOR_SIDE);
    let (w, h) = (info.width.min(side), rows.min(side));
    let pitch = info.pitch as usize;
    out.rgba.clear();
    out.rgba.reserve(w as usize * h as usize * 4);
    for y in 0..h as usize {
        for x in 0..w as usize {
            let px = match info.kind {
                MONOCHROME => {
                    let bit = |row: usize| buf[row * pitch + x / 8] & (0x80 >> (x % 8)) != 0;
                    match (bit(y), bit(y + rows as usize)) {
                        (true, false) => [0, 0, 0, 0],
                        (false, false) => [0, 0, 0, 255],
                        (false, true) => [255, 255, 255, 255],
                        (true, true) => INVERT,
                    }
                }
                _ => {
                    let i = y * pitch + x * 4;
                    let [b, g, r, a] = [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]];
                    match (info.kind, a) {
                        (COLOR, _) => [r, g, b, a],
                        (_, 0) => [r, g, b, 255],
                        // XOR with 0 leaves the screen as it is.
                        _ if (r, g, b) == (0, 0, 0) => [0, 0, 0, 0],
                        _ => INVERT,
                    }
                }
            };
            out.rgba.extend_from_slice(&px);
        }
    }
    // Both fit in u16: at most MAX_CURSOR_SIDE.
    out.width = w as u16;
    out.height = h as u16;
    out.hotspot_x = info.hotspot_x.min(w - 1) as u16;
    out.hotspot_y = info.hotspot_y.min(h - 1) as u16;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use vetro_protocol::messages::{ControlMessage, encode_framed};

    fn empty() -> CursorShape {
        CursorShape {
            width: 0,
            height: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            rgba: Vec::new(),
        }
    }

    fn px(s: &CursorShape, x: usize, y: usize) -> [u8; 4] {
        let i = (y * usize::from(s.width) + x) * 4;
        s.rgba[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn monochrome_masks_give_transparent_black_white_and_inverted() {
        // 4×1 picture: AND row then XOR row, pitch 1 byte; pixels (AND, XOR) = 10, 00, 01, 11.
        let info = ShapeInfo {
            kind: MONOCHROME,
            width: 4,
            height: 2,
            pitch: 1,
            hotspot_x: 9,
            hotspot_y: 0,
        };
        let mut s = empty();
        assert!(to_rgba(&info, &[0b1001_0000, 0b0011_0000], &mut s));
        assert_eq!(
            (s.width, s.height, s.hotspot_x),
            (4, 1, 3),
            "hotspot kept inside"
        );
        assert_eq!(px(&s, 0, 0), [0, 0, 0, 0]);
        assert_eq!(px(&s, 1, 0), [0, 0, 0, 255]);
        assert_eq!(px(&s, 2, 0), [255, 255, 255, 255]);
        assert_eq!(px(&s, 3, 0), INVERT);
    }

    #[test]
    fn colour_swaps_to_rgba_and_masked_colour_follows_its_mask() {
        let bgra = [1, 2, 3, 128, 9, 9, 9, 0];
        let info = ShapeInfo {
            kind: COLOR,
            width: 2,
            height: 1,
            pitch: 8,
            hotspot_x: 1,
            hotspot_y: 0,
        };
        let mut s = empty();
        assert!(to_rgba(&info, &bgra, &mut s));
        assert_eq!(px(&s, 0, 0), [3, 2, 1, 128]);
        assert_eq!(px(&s, 1, 0), [9, 9, 9, 0]);

        // Mask 0: the colour, opaque. Mask 0xFF: black XOR keeps the screen, anything else
        // inverts.
        let masked = [1, 2, 3, 0, 0, 0, 0, 255, 5, 5, 5, 255];
        let info = ShapeInfo {
            kind: MASKED_COLOR,
            width: 3,
            pitch: 12,
            ..info
        };
        assert!(to_rgba(&info, &masked, &mut s));
        assert_eq!(px(&s, 0, 0), [3, 2, 1, 255]);
        assert_eq!(px(&s, 1, 0), [0, 0, 0, 0]);
        assert_eq!(px(&s, 2, 0), INVERT);
    }

    #[test]
    fn inconsistent_shapes_are_refused_and_big_ones_cut() {
        let ok = ShapeInfo {
            kind: COLOR,
            width: 300,
            height: 2,
            pitch: 1200,
            hotspot_x: 299,
            hotspot_y: 1,
        };
        let mut s = empty();
        assert!(to_rgba(&ok, &[7; 2400], &mut s));
        assert_eq!(
            (s.width, s.height, s.hotspot_x, s.hotspot_y),
            (256, 2, 255, 1)
        );
        let before = s.clone();
        for bad in [
            ShapeInfo { kind: 3, ..ok },
            ShapeInfo { width: 0, ..ok },
            ShapeInfo { pitch: 1199, ..ok },
            ShapeInfo { height: 3, ..ok }, // the buffer holds 2 rows
            ShapeInfo {
                kind: MONOCHROME,
                height: 1, // no room for both masks
                ..ok
            },
        ] {
            assert!(!to_rgba(&bad, &[7; 2400], &mut s), "{bad:?}");
            assert_eq!(s, before, "a refused shape changes nothing");
        }
    }

    proptest! {
        /// Any numbers and bytes: no panic, and an accepted shape is one the protocol sends.
        #[test]
        fn any_input_is_safe_and_accepted_shapes_are_valid(
            kind in prop_oneof![Just(MONOCHROME), Just(COLOR), Just(MASKED_COLOR), 0u32..8],
            width in 0u32..300,
            height in 0u32..300,
            pitch in 0u32..1300,
            hotspot_x in any::<u32>(),
            hotspot_y in any::<u32>(),
            buf in proptest::collection::vec(any::<u8>(), 0..20_000),
        ) {
            let info = ShapeInfo { kind, width, height, pitch, hotspot_x, hotspot_y };
            let mut s = empty();
            if to_rgba(&info, &buf, &mut s) {
                let mut out = Vec::new();
                prop_assert!(encode_framed(&ControlMessage::CursorShape(s), &mut out).is_ok());
            }
        }

        /// A buffer of exactly the size the numbers say is always accepted.
        #[test]
        fn consistent_shapes_are_accepted(
            kind in prop_oneof![Just(MONOCHROME), Just(COLOR), Just(MASKED_COLOR)],
            width in 1u32..64,
            rows in 1u32..64,
            slack in 0u32..8,
        ) {
            let mono = kind == MONOCHROME;
            let pitch = if mono { width.div_ceil(8) } else { width * 4 } + slack;
            let height = if mono { rows * 2 } else { rows };
            let buf = vec![0x5a; (pitch * height) as usize];
            let info = ShapeInfo { kind, width, height, pitch, hotspot_x: 0, hotspot_y: 0 };
            let mut s = empty();
            prop_assert!(to_rgba(&info, &buf, &mut s));
            prop_assert_eq!((u32::from(s.width), u32::from(s.height)), (width, rows));
        }
    }
}
