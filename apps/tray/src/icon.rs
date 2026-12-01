//! The tray icon: a filled disc whose colour is the engine's state, drawn here so the app
//! ships no image files besides the window icon.

use crate::core::Mode;

pub const SIZE: u32 = 32;

pub fn rgb(mode: Mode) -> [u8; 3] {
    match mode {
        Mode::Stopped => [0x80, 0x80, 0x80],
        Mode::Idle => [0x2b, 0x7c, 0xe0],
        Mode::Streaming => [0x2e, 0xb8, 0x4b],
        Mode::UpdateNeeded => [0xe0, 0x9a, 0x1a],
    }
}

/// `SIZE` x `SIZE` RGBA, a one-pixel soft edge.
pub fn rgba(mode: Mode) -> Vec<u8> {
    let [r, g, b] = rgb(mode);
    let c = (SIZE as f32 - 1.0) / 2.0;
    let mut px = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let d = ((x as f32 - c).powi(2) + (y as f32 - c).powi(2)).sqrt();
            let a = (14.5 - d).clamp(0.0, 1.0);
            px.extend_from_slice(&[r, g, b, (a * 255.0) as u8]);
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disc_in_the_state_colour_with_transparent_corners() {
        let px = rgba(Mode::Streaming);
        assert_eq!(px.len(), (SIZE * SIZE * 4) as usize);
        let at = |x: u32, y: u32| &px[((y * SIZE + x) * 4) as usize..][..4];
        assert_eq!(at(16, 16), [0x2e, 0xb8, 0x4b, 255]);
        assert_eq!(at(0, 0)[3], 0);
        assert_ne!(rgb(Mode::Idle), rgb(Mode::Stopped));
    }
}
