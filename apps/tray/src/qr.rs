//! The pairing URI as an SVG QR code. The URI holds the one-time token: it goes in here and
//! comes out as pixels, nothing else keeps it.

use qrcode::{QrCode, render::svg};

pub fn svg(uri: &str) -> Result<String, String> {
    let code = QrCode::new(uri.as_bytes())
        .map_err(|_| "The pairing code is too long to draw.".to_owned())?;
    Ok(code
        .render::<svg::Color<'_>>()
        .min_dimensions(256, 256)
        .quiet_zone(true)
        .build())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_an_svg_without_the_text_of_the_uri() {
        let uri = "vetro://pair?fp=9f&t=00112233445566778899aabbccddeeff&a=192.168.1.20&p=47800";
        let s = svg(uri).unwrap();
        assert!(s.contains("<svg") && s.contains("<path"));
        assert!(!s.contains("00112233"));
        assert_ne!(s, svg("vetro://pair?t=2").unwrap());
    }

    #[test]
    fn refuses_what_does_not_fit() {
        assert!(svg(&"x".repeat(4000)).is_err());
    }
}
