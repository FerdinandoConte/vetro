//! Windows' media streaming mode for one Wi-Fi adapter (ARCHITECTURE section 9, #154).
//!
//! While connected, a Wi-Fi driver scans other channels from time to time, and no packet passes
//! meanwhile. In media streaming mode it must not start such scans by itself
//! (<https://learn.microsoft.com/en-us/previous-versions/windows/hardware/wireless/native-802-11-media-streaming>).
//!
//! The mode is a request, not a setting: the driver is in it "if at least one client enables it",
//! it can only be set while connected, and it ends when the adapter disconnects
//! (<https://learn.microsoft.com/en-us/windows/win32/api/wlanapi/ne-wlanapi-wlan_intf_opcode>).
//! [`Streaming`] takes its request back when dropped. What a client's death does to its request is
//! not documented; `examples/wlan_probe.rs revert` checks it, and on the reference PC the mode
//! ended (2026-12-22).
//!
//! No profile, driver, service or registry setting is touched, and automatic configuration and
//! background scan stay as they are. Nothing here returns or logs a network's name or address.
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]
#![cfg(windows)]

use std::ffi::c_void;
use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, HANDLE, WIN32_ERROR};
use windows::Win32::NetworkManagement::WiFi::{
    WlanCloseHandle, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface, WlanSetInterface,
    wlan_intf_opcode_media_streaming_mode,
};
use windows::core::{Error, GUID, Result};

/// WLAN API version of Windows Vista and later.
const CLIENT_VERSION: u32 = 2;

fn check(code: u32) -> Result<()> {
    WIN32_ERROR(code).ok()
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

    /// Makes or takes back this connection's request for media streaming mode.
    pub fn request_streaming(&self, on: bool) -> Result<()> {
        let value = windows::core::BOOL::from(on);
        // SAFETY: an open handle, a live GUID, and a BOOL of the size given.
        check(unsafe {
            WlanSetInterface(
                self.handle,
                &self.adapter,
                wlan_intf_opcode_media_streaming_mode,
                size_of_val(&value) as u32,
                (&raw const value).cast(),
                None,
            )
        })
    }

    /// Whether the driver is in media streaming mode, on any client's request.
    pub fn streaming(&self) -> Result<bool> {
        let (mut size, mut data) = (0, std::ptr::null_mut::<c_void>());
        // SAFETY: an open handle, a live GUID, and results that point to live variables.
        check(unsafe {
            WlanQueryInterface(
                self.handle,
                &self.adapter,
                wlan_intf_opcode_media_streaming_mode,
                None,
                &mut size,
                &mut data,
                None,
            )
        })?;
        // SAFETY: on success `data` holds `size` bytes until it is freed; read only if a BOOL fits.
        let on = size as usize >= size_of::<i32>()
            && unsafe { data.cast::<i32>().read_unaligned() } != 0;
        // SAFETY: allocated by the call above, freed once and not used again.
        unsafe { WlanFreeMemory(data) };
        Ok(on)
    }
}

impl Drop for Wlan {
    fn drop(&mut self) {
        // SAFETY: open since `open`, closed once.
        unsafe { WlanCloseHandle(self.handle, None) };
    }
}

/// Media streaming mode, requested until this is dropped.
pub struct Streaming(Wlan);

impl Streaming {
    /// Fails when the adapter is not connected or Windows refuses.
    pub fn start(adapter: &str) -> Result<Self> {
        let wlan = Wlan::open(adapter)?;
        wlan.request_streaming(true)?;
        Ok(Self(wlan))
    }

    /// [`Wlan::streaming`]: false once the adapter has disconnected.
    pub fn is_on(&self) -> Result<bool> {
        self.0.streaming()
    }
}

impl Drop for Streaming {
    fn drop(&mut self) {
        // On an error there is nothing left to do: the handle closes next.
        let _ = self.0.request_streaming(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs no Wi-Fi: neither input names an adapter.
    #[test]
    fn a_wrong_adapter_is_an_error() {
        assert!(Streaming::start("not a guid").is_err());
        assert!(Streaming::start("{00000000-0000-0000-0000-000000000000}").is_err());
    }
}
