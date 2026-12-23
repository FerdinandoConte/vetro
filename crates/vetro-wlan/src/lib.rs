//! Asks Windows for fewer Wi-Fi scans on one adapter (ARCHITECTURE section 9, #154).
//!
//! While connected, a Wi-Fi driver scans other channels from time to time, and no packet passes
//! meanwhile. A [`Mode`] asks for less of that.
//!
//! A mode is a request, not a setting: it is on while at least one client asks for it, it can only
//! be set while connected, and it ends when the adapter disconnects
//! (<https://learn.microsoft.com/en-us/windows/win32/api/wlanapi/ne-wlanapi-wlan_intf_opcode>).
//! [`Request`] takes its request back when dropped. What a client's death does to its request is
//! not documented; `examples/wlan_probe.rs revert` checks it. On the reference PC media streaming
//! mode ended (2026-12-22), and so did the background-scan block (2026-12-23).
//!
//! No profile, driver, service or registry setting is touched, and automatic configuration stays
//! as it is. Nothing here returns or logs a network's name or address.
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]
#![cfg(windows)]

use std::ffi::c_void;
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, ERROR_INVALID_DATA, ERROR_INVALID_PARAMETER, HANDLE, WIN32_ERROR,
};
use windows::Win32::NetworkManagement::WiFi::{
    WLAN_INTF_OPCODE, WlanCloseHandle, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface,
    WlanSetInterface, wlan_intf_opcode_background_scan_enabled,
    wlan_intf_opcode_media_streaming_mode,
};
use windows::core::{Error, GUID, Result};

/// WLAN API version of Windows Vista and later.
const CLIENT_VERSION: u32 = 2;

fn check(code: u32) -> Result<()> {
    WIN32_ERROR(code).ok()
}

/// What to ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Media streaming mode: the driver must not start scans by itself
    /// (<https://learn.microsoft.com/en-us/previous-versions/windows/hardware/wireless/native-802-11-media-streaming>).
    MediaStreaming,
    /// Background scan off. By its description it does not cover a scan that a program asks for.
    NoBackgroundScan,
}

impl Mode {
    /// The option, and its value while the mode is on.
    fn option(self) -> (WLAN_INTF_OPCODE, bool) {
        match self {
            Self::MediaStreaming => (wlan_intf_opcode_media_streaming_mode, true),
            Self::NoBackgroundScan => (wlan_intf_opcode_background_scan_enabled, false),
        }
    }
}

/// A connection to the WLAN service, for one adapter.
pub struct Wlan {
    handle: HANDLE,
    adapter: GUID,
}

// SAFETY: the handle names a connection to the WLAN service that belongs to the process, not to
// the thread that opened it.
unsafe impl Send for Wlan {}

impl Wlan {
    /// `adapter` is the adapter's GUID, with or without braces.
    pub fn open(adapter: &str) -> Result<Self> {
        let adapter = GUID::try_from(adapter.trim_matches(['{', '}']))
            .map_err(|_| Error::from(ERROR_INVALID_PARAMETER))?;
        let (mut version, mut handle) = (0, HANDLE::default());
        // SAFETY: both results point to live variables.
        check(unsafe { WlanOpenHandle(CLIENT_VERSION, None, &mut version, &mut handle) })?;
        Ok(Self { handle, adapter })
    }

    /// Makes or takes back this connection's request for `mode`.
    pub fn request(&self, mode: Mode, on: bool) -> Result<()> {
        let (opcode, while_on) = mode.option();
        let value = windows::core::BOOL::from(on == while_on);
        // SAFETY: an open handle, a live GUID, and a BOOL of the size given.
        check(unsafe {
            WlanSetInterface(
                self.handle,
                &self.adapter,
                opcode,
                size_of_val(&value) as u32,
                (&raw const value).cast(),
                None,
            )
        })
    }

    /// Whether `mode` is on, on any client's request.
    pub fn is_on(&self, mode: Mode) -> Result<bool> {
        let (opcode, while_on) = mode.option();
        let (mut size, mut data) = (0, std::ptr::null_mut::<c_void>());
        // SAFETY: an open handle, a live GUID, and results that point to live variables.
        check(unsafe {
            WlanQueryInterface(
                self.handle,
                &self.adapter,
                opcode,
                None,
                &mut size,
                &mut data,
                None,
            )
        })?;
        let value = (size as usize >= size_of::<i32>()).then(|| {
            // SAFETY: on success `data` holds `size` bytes until it is freed, and a BOOL fits.
            unsafe { data.cast::<i32>().read_unaligned() }
        });
        // SAFETY: allocated by the call above, freed once and not used again.
        unsafe { WlanFreeMemory(data) };
        let value = value.ok_or(Error::from(ERROR_INVALID_DATA))?;
        Ok((value != 0) == while_on)
    }
}

impl Drop for Wlan {
    fn drop(&mut self) {
        // SAFETY: open since `open`, closed once.
        unsafe { WlanCloseHandle(self.handle, None) };
    }
}

/// A [`Mode`], requested until this is dropped.
pub struct Request {
    wlan: Wlan,
    mode: Mode,
}

impl Request {
    /// Fails when the adapter is not connected or Windows refuses, and when background scan is
    /// already off: that is somebody else's choice, and it stays theirs.
    pub fn start(mode: Mode, adapter: &str) -> Result<Self> {
        let wlan = Wlan::open(adapter)?;
        if mode == Mode::NoBackgroundScan && wlan.is_on(mode)? {
            return Err(Error::new(
                ERROR_ALREADY_EXISTS.to_hresult(),
                "background scan is already off, left alone",
            ));
        }
        // Before the change, so an error in it is undone too.
        let request = Self { wlan, mode };
        request.wlan.request(mode, true)?;
        Ok(request)
    }

    /// [`Wlan::is_on`]: false once the adapter has disconnected.
    pub fn is_on(&self) -> Result<bool> {
        self.wlan.is_on(self.mode)
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        // Already off (for example after a reconnect): nothing of ours is left to take back.
        if !matches!(self.is_on(), Ok(false)) {
            // On an error there is nothing left to do: the handle closes next.
            let _ = self.wlan.request(self.mode, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs no Wi-Fi: neither input names an adapter.
    #[test]
    fn a_wrong_adapter_is_an_error() {
        for mode in [Mode::MediaStreaming, Mode::NoBackgroundScan] {
            assert!(Request::start(mode, "not a guid").is_err());
            assert!(Request::start(mode, "{00000000-0000-0000-0000-000000000000}").is_err());
        }
    }

    #[test]
    #[ignore = "turns the PC's background Wi-Fi scan off for a moment; needs VETRO_TEST_WIFI_ADAPTER (its GUID)"]
    fn background_scan_is_put_back_and_another_clients_block_stays() {
        let adapter = std::env::var("VETRO_TEST_WIFI_ADAPTER").unwrap();
        let mode = Mode::NoBackgroundScan;
        let other = Wlan::open(&adapter).unwrap();
        let read = |what: &str| {
            let on = other.is_on(mode).unwrap();
            println!("{what}: background scan {}", if on { "off" } else { "on" });
            on
        };
        assert!(!read("before"), "already off: another program's block");

        let ours = Request::start(mode, &adapter).unwrap();
        let blocked = read("requested");
        drop(ours);
        let put_back = !read("taken back");

        let ours = Request::start(mode, &adapter).unwrap();
        other.request(mode, true).unwrap();
        drop(ours);
        let kept = read("taken back while another client blocks");
        other.request(mode, false).unwrap();
        let clean = !read("that client's block taken back");
        assert_eq!([blocked, put_back, kept, clean], [true; 4]);
    }
}
