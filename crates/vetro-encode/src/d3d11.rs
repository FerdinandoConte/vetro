//! The D3D11 device the encoder runs on, and a GPU test pattern (Windows).
//!
//! The encoder must run on the adapter that renders the virtual monitor (ARCHITECTURE section
//! 5.1), so the device is opened by adapter LUID; capture (M1-9) uses the same device, which is
//! what makes the hand-over zero-copy.

use crate::Error;
use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_IMMUTABLE, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory1,
};
use windows::core::Interface;

/// A D3D11 device on one adapter.
#[derive(Clone)]
pub struct Device {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    /// PCI vendor id of the adapter (selects the encoder backend).
    pub vendor_id: u32,
    pub luid: LUID,
    pub adapter: String,
}

// SAFETY: ID3D11Device is free-threaded. The immediate context is not, but `open` turns on its
// multithread protection, so calls from different threads are serialised by D3D11 itself.
unsafe impl Send for Device {}
// SAFETY: as for Send.
unsafe impl Sync for Device {}

fn win(what: &'static str) -> impl FnOnce(windows::core::Error) -> Error {
    move |e| Error(format!("{what}: {e}"))
}

impl Device {
    /// Opens a device on the adapter with `luid` (`HighPart << 32 | LowPart`), or on the first
    /// hardware adapter when `None`.
    pub fn open(luid: Option<u64>) -> Result<Self, Error> {
        // SAFETY: plain factory creation.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(win("DXGI"))?;
        for i in 0.. {
            // SAFETY: enumeration ends with DXGI_ERROR_NOT_FOUND, which ends the loop.
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
                break;
            };
            // SAFETY: a live adapter.
            let desc = unsafe { adapter.GetDesc1() }.map_err(win("adapter description"))?;
            let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            let wanted = match luid {
                Some(l) => {
                    let a = desc.AdapterLuid;
                    l == u64::from(a.HighPart as u32) << 32 | u64::from(a.LowPart)
                }
                None => !software,
            };
            if wanted {
                let name = String::from_utf16_lossy(&desc.Description);
                let name = name.trim_end_matches('\0').to_owned();
                return Self::on(&adapter, desc.VendorId, desc.AdapterLuid, name);
            }
        }
        Err(Error("no matching hardware adapter".into()))
    }

    fn on(
        adapter: &IDXGIAdapter1,
        vendor_id: u32,
        luid: LUID,
        adapter_name: String,
    ) -> Result<Self, Error> {
        let (mut device, mut context) = (None, None);
        // SAFETY: out-pointers to locals; an explicit adapter needs DRIVER_TYPE_UNKNOWN.
        unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(win("D3D11CreateDevice"))?;
        let device: ID3D11Device = device.ok_or(Error("no device".into()))?;
        let context: ID3D11DeviceContext = context.ok_or(Error("no context".into()))?;
        // FFmpeg's QSV/MF paths use the immediate context from their own threads; FFmpeg's own
        // D3D11 devices turn this on for the same reason.
        let mt: ID3D11Multithread = context.cast().map_err(win("ID3D11Multithread"))?;
        // SAFETY: a live interface; the return value is the previous state.
        let _ = unsafe { mt.SetMultithreadProtected(true) };
        Ok(Self {
            device,
            context,
            vendor_id,
            luid,
            adapter: adapter_name,
        })
    }
}

/// A moving pattern, entirely on the GPU: eight NV12 textures (one per phase) uploaded once,
/// then each frame is one GPU copy into the encoder's surface. Nothing is read back.
/// [`Bars::new`] draws moving vertical bars, [`Bars::noise`] a picture that fills the bitrate.
pub struct Bars {
    phases: Vec<ID3D11Texture2D>,
}

/// Bar width in pixels; the pattern shifts by one bar per frame.
pub const BAR: u32 = 32;

/// Luma of the bar covering column `x` in frame `seq` (also what a decoder must see).
pub fn bar_luma(seq: u32, x: u32) -> u8 {
    let bar = (x / BAR + seq % 8) % 8;
    // Truncation intended: 8 levels from 16 to 226.
    (16 + bar * 30) as u8
}

/// Luma of pixel (`x`, `y`) in frame `seq` of [`Bars::noise`]: one of 16 levels around mid-grey,
/// from a hash (SplitMix64's) of the pixel and of `seq` modulo 8.
///
/// Why 16 levels: noise over the full range is 686 KB a frame at QSV's highest QP (#130), 13 times
/// what 50 Mbit/s at 120 Hz allows, while with 8 levels QSV still followed a 5 Mbit/s target.
pub fn noise_luma(seq: u32, x: u32, y: u32) -> u8 {
    let mut h = u64::from(seq % 8) << 56 | u64::from(y) << 28 | u64::from(x);
    h = h.wrapping_add(0x9E37_79B9_7F4A_7C15);
    h = (h ^ h >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h = (h ^ h >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
    120 + (h >> 60) as u8
}

impl Bars {
    pub fn new(dev: &Device, width: u32, height: u32) -> Result<Self, Error> {
        Self::upload(dev, width, height, |phase, x, _| bar_luma(phase, x))
    }

    /// Noise that no earlier picture predicts (`--test-pattern gpu-noise`, #184). It repeats after
    /// eight frames: at the tablet's mode HEVC keeps at most seven reference pictures.
    pub fn noise(dev: &Device, width: u32, height: u32) -> Result<Self, Error> {
        Self::upload(dev, width, height, noise_luma)
    }

    fn upload(
        dev: &Device,
        width: u32,
        height: u32,
        luma_at: impl Fn(u32, u32, u32) -> u8,
    ) -> Result<Self, Error> {
        let (w, h) = (width as usize, height as usize);
        let mut phases = Vec::with_capacity(8);
        let mut data = vec![0u8; w * h * 3 / 2];
        for phase in 0..8 {
            let (luma, chroma) = data.split_at_mut(w * h);
            for (y, row) in luma.chunks_exact_mut(w).enumerate() {
                for (x, px) in row.iter_mut().enumerate() {
                    *px = luma_at(phase, x as u32, y as u32);
                }
            }
            chroma.fill(128);
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_IMMUTABLE,
                // NV12 needs a bind flag on most drivers.
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            // NV12 initial data: the chroma rows follow the luma rows at the same pitch.
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: data.as_ptr().cast(),
                SysMemPitch: width,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            // SAFETY: `init` points at w×h×1.5 bytes that outlive the call.
            unsafe {
                dev.device
                    .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
            }
            .map_err(win("pattern texture"))?;
            phases.push(tex.ok_or(Error("no texture".into()))?);
        }
        Ok(Self { phases })
    }

    /// Copies frame `seq` into slice `index` of `dst` (same size, NV12), on the GPU.
    pub fn draw(&self, dev: &Device, dst: &ID3D11Texture2D, index: u32, seq: u32) {
        let src = &self.phases[(seq % 8) as usize];
        // SAFETY: both textures live on `dev`, are NV12 and the same size; `index` is a valid
        // array slice of `dst` (the encoder's pool) with one mip level.
        unsafe {
            dev.context
                .CopySubresourceRegion(dst, index, 0, 0, 0, src, 0, None)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The latency runs need a picture that changes in every frame, in luma a limited-range
    /// decoder keeps (16 to 235).
    #[test]
    fn the_bars_are_eight_levels_and_move_one_bar_per_frame() {
        let mut levels: Vec<u8> = (0..8).map(|bar| bar_luma(0, bar * BAR)).collect();
        for seq in [0, 5, 7, u32::MAX - 1] {
            for x in 0..16 * BAR {
                assert_eq!(bar_luma(seq, x), bar_luma(seq, x / BAR * BAR), "flat bars");
                assert_eq!(bar_luma(seq + 1, x), bar_luma(seq, x + BAR));
            }
        }
        levels.sort_unstable();
        levels.dedup();
        assert_eq!(levels.len(), 8, "neighbours differ, so every frame does");
        assert!(levels.iter().all(|l| (16..=235).contains(l)));
    }

    /// Runs of different builds must show the encoder the same pictures.
    #[test]
    fn the_noise_depends_only_on_the_frame_number_and_the_pixel() {
        let at = [(0, 0, 0), (1, 0, 0), (0, 1, 0), (0, 0, 1), (7, 2959, 1847)];
        assert_eq!(
            at.map(|(s, x, y)| noise_luma(s, x, y)),
            [134, 132, 129, 126, 130]
        );
        for (seq, x, y) in at {
            assert_eq!(noise_luma(seq + 8, x, y), noise_luma(seq, x, y));
        }
        let mut seen = [0u32; 256];
        for i in 0..64 * 64 {
            seen[usize::from(noise_luma(0, i % 64, i / 64))] += 1;
        }
        assert!(seen[120..136].iter().all(|n| *n > 0), "16 levels");
        assert_eq!(seen[120..136].iter().sum::<u32>(), 64 * 64, "no others");
    }

    /// Every 16×16 block of the tablet's picture is new in every frame, the wrap included.
    #[test]
    fn the_noise_changes_everywhere_from_frame_to_frame() {
        for seq in 0..8 {
            for (by, bx) in (0..1848 / 16).flat_map(|by| (0..2960 / 16).map(move |bx| (by, bx))) {
                // Every fourth row of the block: 64 pixels, of which 60 change on average.
                let changed = (0..64)
                    .map(|i| (bx * 16 + i % 16, by * 16 + i / 16 * 4))
                    .filter(|&(x, y)| noise_luma(seq, x, y) != noise_luma(seq + 1, x, y))
                    .count();
                assert!(
                    changed >= 40,
                    "frame {seq}, block {bx},{by}: {changed} of 64"
                );
            }
        }
    }

    /// The bars are cheap because each frame is the one before it, moved. The noise is not: no
    /// offset near a pixel predicts it better than chance (1 in 16).
    #[test]
    fn no_motion_predicts_the_noise() {
        for (dy, dx) in (0..=32).flat_map(|dy| (0..=32).map(move |dx| (dy, dx))) {
            let same = (0..64 * 64)
                .map(|i| (100 + i % 64, 100 + i / 64))
                .filter(|&(x, y)| noise_luma(1, x, y) == noise_luma(0, x + dx - 16, y + dy - 16))
                .count();
            assert!(same < 64 * 64 / 10, "offset {dx},{dy} minus 16: {same}");
        }
    }
}
