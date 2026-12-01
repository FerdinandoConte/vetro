//! Settings the window can change.

use vetro_ipc::{BITRATE_KBPS_MAX, BITRATE_KBPS_MIN};

/// The rate-control cap in kbit/s, checked here so a typo never reaches the engine.
pub fn validate_bitrate(kbps: i64) -> Result<u32, String> {
    u32::try_from(kbps)
        .ok()
        .filter(|k| (BITRATE_KBPS_MIN..=BITRATE_KBPS_MAX).contains(k))
        .ok_or_else(|| {
            format!("Bitrate must be between {BITRATE_KBPS_MIN} and {BITRATE_KBPS_MAX} kbit/s.")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_exactly_the_contract_range() {
        assert_eq!(validate_bitrate(1_000), Ok(1_000));
        assert_eq!(validate_bitrate(500_000), Ok(500_000));
        for bad in [-1, 0, 999, 500_001, i64::MAX, i64::MIN] {
            assert!(validate_bitrate(bad).is_err(), "{bad}");
        }
    }
}
