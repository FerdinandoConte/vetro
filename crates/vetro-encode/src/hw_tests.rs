//! Tests against the pinned FFmpeg build and this machine's GPU.
//!
//! They need the FFmpeg DLLs (`tools/fetch-ffmpeg.ps1`, `FFMPEG_DIR`). Without `FFMPEG_DIR`
//! (CI has no FFmpeg) they print why and pass; with it set, a load failure is a failure. The
//! encode test also needs an Intel GPU (QSV); NVENC, AMF and MF are covered by the option test
//! only, since this machine has none of those encoders' hardware.

use crate::backend::{Backend, PREFERENCE};
use crate::d3d11::{BAR, Bars, Device, bar_luma};
use crate::ffi::{self, AVPacket, Lib};
use crate::ffmpeg::FfmpegEncoder;
use crate::{Encoder, Settings};
use std::ffi::CString;
use std::time::{Duration, Instant};
use vetro_protocol::messages::Profile;

fn lib() -> Option<&'static Lib> {
    match ffi::lib() {
        Ok(l) => Some(l),
        Err(e) if std::env::var_os("FFMPEG_DIR").is_none() => {
            eprintln!("skipped: no FFmpeg ({e})");
            None
        }
        Err(e) => panic!("FFMPEG_DIR is set but FFmpeg does not load: {e}"),
    }
}

/// Every option of every backend and profile is one the pinned FFmpeg knows. This runs the
/// same `av_opt_set` calls as `FfmpegEncoder::open`, minus the hardware open, so it covers
/// NVENC, AMF and MF on a machine without their GPUs.
#[test]
fn every_backend_option_is_known_to_the_pinned_ffmpeg() {
    let Some(lib) = lib() else { return };
    for b in [Backend::Qsv, Backend::Nvenc, Backend::Amf, Backend::Mf] {
        for p in PREFERENCE {
            let name = b.encoder_name(p);
            let codec = lib.encoder(&CString::new(name).unwrap()).unwrap();
            // SAFETY: a valid codec; the context is freed at the end of the iteration and only
            // AVOptions are set on it.
            unsafe {
                let mut ctx = (lib.avcodec_alloc_context3)(codec);
                assert!(!ctx.is_null());
                let obj = ctx.cast();
                lib.set(obj, "video_size", "2960x1848").unwrap();
                lib.set_int(obj, "pixel_format", i64::from(lib.pix_d3d11))
                    .unwrap();
                for (k, v) in b.options(p) {
                    lib.set(obj, k, &v)
                        .unwrap_or_else(|e| panic!("{name} ({p:?}): {e}"));
                }
                for (k, v) in b.rate_options(50_000, 120_000, 2960 * 1848) {
                    lib.set_int(obj, k, v).unwrap();
                }
                (lib.avcodec_free_context)(&mut ctx);
            }
        }
    }
}

/// A software HEVC decoder from the same FFmpeg, to check what the hardware encoded.
struct Decoder {
    lib: &'static Lib,
    ctx: *mut ffi::AVCodecContext,
    frame: *mut ffi::AVFrame,
    packet: *mut AVPacket,
}

impl Decoder {
    fn hevc(lib: &'static Lib) -> Self {
        // SAFETY: each object is checked and freed in Drop.
        unsafe {
            let codec = (lib.avcodec_find_decoder_by_name)(c"hevc".as_ptr());
            assert!(!codec.is_null());
            let ctx = (lib.avcodec_alloc_context3)(codec);
            // Frame threading would delay output by frames.
            lib.set(ctx.cast(), "threads", "1").unwrap();
            assert_eq!((lib.avcodec_open2)(ctx, codec, std::ptr::null_mut()), 0);
            let (frame, packet) = ((lib.av_frame_alloc)(), (lib.av_packet_alloc)());
            assert!(!ctx.is_null() && !frame.is_null() && !packet.is_null());
            Self {
                lib,
                ctx,
                frame,
                packet,
            }
        }
    }

    /// Decodes one access unit; returns the luma row `y` of the picture if one came out.
    fn decode(&mut self, au: &mut [u8], y: usize) -> Option<Vec<u8>> {
        let lib = self.lib;
        // SAFETY: the packet borrows `au` (not refcounted, so FFmpeg copies it) only during
        // `avcodec_send_packet`; a decoded yuv420p frame has `height` rows of `linesize[0]`
        // bytes in data[0], of which the first `width` are pixels.
        unsafe {
            (*self.packet).data = au.as_mut_ptr();
            (*self.packet).size = i32::try_from(au.len()).unwrap();
            assert_eq!((lib.avcodec_send_packet)(self.ctx, self.packet), 0);
            (*self.packet).data = std::ptr::null_mut();
            (*self.packet).size = 0;
            let r = (lib.avcodec_receive_frame)(self.ctx, self.frame);
            if r == ffi::AVERROR_EAGAIN {
                return None;
            }
            assert_eq!(r, 0, "{}", lib.err("decode", r));
            let f = &*self.frame;
            assert!(y < usize::try_from(f.height).unwrap());
            let stride = usize::try_from(f.linesize[0]).unwrap();
            let row = std::slice::from_raw_parts(
                f.data[0].add(y * stride),
                usize::try_from(f.width).unwrap(),
            );
            let row = row.to_vec();
            (lib.av_frame_unref)(self.frame);
            Some(row)
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: owned objects, freed once.
        unsafe {
            (self.lib.av_packet_free)(&mut self.packet);
            (self.lib.av_frame_free)(&mut self.frame);
            (self.lib.avcodec_free_context)(&mut self.ctx);
        }
    }
}

/// HEVC NAL unit types in an Annex-B access unit.
fn nal_types(au: &[u8]) -> Vec<u8> {
    let mut types = Vec::new();
    let mut i = 0;
    while i + 4 < au.len() {
        if au[i..i + 3] == [0, 0, 1] {
            types.push((au[i + 3] >> 1) & 0x3f);
            i += 3;
        } else {
            i += 1;
        }
    }
    types
}

/// The zero-copy path on the real GPU: a synthetic NV12 texture on the GPU, copied on the GPU
/// into the encoder's own D3D11 surface, mapped to QSV and encoded. No staging texture, no
/// `Map`, no readback exists in this path (`ffmpeg.rs`, `d3d11.rs`). The software decoder then
/// sees the right bars in every frame, so the GPU copy really reached the encoder. A bitrate
/// change swaps in a replacement encoder without a gap: every frame still decodes.
#[test]
fn qsv_encodes_a_gpu_texture_without_readback() {
    let Some(lib) = lib() else { return };
    let dev = match Device::open(None) {
        Ok(d) => d,
        // CI runners have FFmpeg but no GPU.
        Err(e) => {
            eprintln!("skipped: no hardware adapter ({e})");
            return;
        }
    };
    if Backend::for_vendor(dev.vendor_id) != Backend::Qsv {
        eprintln!("skipped: {} is not an Intel GPU", dev.adapter);
        return;
    }
    let (w, h) = (1280, 720);
    let settings = Settings {
        profile: Profile::HevcMain,
        width: w,
        height: h,
        refresh_mhz: 60_000,
        bitrate_kbps: 8_000,
    };
    let bars = Bars::new(&dev, w, h).unwrap();
    let mut enc = FfmpegEncoder::open(&dev, &settings).unwrap();
    assert_eq!(enc.backend(), Backend::Qsv);
    let mut dec = Decoder::hevc(lib);
    let mut au = Vec::new();
    let mut swapped_at = None;
    let deadline = Instant::now() + Duration::from_secs(5);
    for seq in 0u32.. {
        if seq == 25 {
            enc.set_bitrate(2_000).unwrap();
        }
        // What a failed frame does (#130): a fresh encoder, which restarts with an IDR.
        if seq == 10 {
            enc.reset().unwrap();
        }
        let force = seq == 20;
        let key = enc
            .encode(
                &mut |s| bars.draw(&dev, &s.texture, s.index, seq),
                force,
                &mut au,
            )
            .unwrap();
        assert!(!au.is_empty(), "one access unit per frame (frame {seq})");
        // Keyframes at the start, on demand, and once where the replacement takes over.
        let swap = seq > 25 && swapped_at.is_none() && enc.bitrate_kbps() == 2_000;
        if swap {
            swapped_at = Some(seq);
        }
        assert_eq!(key, seq == 0 || seq == 10 || force || swap, "frame {seq}");
        let types = nal_types(&au);
        if key {
            // VPS, SPS, PPS and an IDR slice: a decoder can start here.
            for t in [32, 33, 34] {
                assert!(types.contains(&t), "frame {seq}: NAL {t} in {types:?}");
            }
            assert!(
                types.iter().any(|t| (19..=20).contains(t)),
                "IDR in {types:?}"
            );
        }
        let row = dec
            .decode(&mut au, h as usize / 2)
            .unwrap_or_else(|| panic!("no decoder delay: frame {seq} decodes at once"));
        // Sample the middle of each bar: lossy coding stays within a few levels.
        for x in (BAR / 2..w).step_by(BAR as usize) {
            let want = i32::from(bar_luma(seq, x));
            let got = i32::from(row[x as usize]);
            assert!(
                (got - want).abs() <= 12,
                "frame {seq} x {x}: luma {got}, want {want}"
            );
        }
        if swapped_at.is_some_and(|s| seq >= s + 10) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "replacement encoder never arrived"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// This PC's first monitor on `dev`'s adapter: its DXGI name and mode in physical pixels.
fn first_monitor(dev: &Device) -> Option<(String, u32, u32)> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::Win32::Graphics::Gdi::{DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW};
    use windows::core::PCWSTR;

    // SAFETY: plain DXGI enumeration of the device's adapter.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().unwrap();
        let adapter = (0..)
            .map_while(|i| factory.EnumAdapters1(i).ok())
            .find(|a| a.GetDesc1().unwrap().AdapterLuid == dev.luid)
            .unwrap();
        let Ok(out) = adapter.EnumOutputs(0) else {
            eprintln!("skipped: no monitor on {}", dev.adapter);
            return None;
        };
        let d = out.GetDesc().unwrap();
        // The mode in physical pixels: desktop coordinates are scaled for this DPI-unaware test.
        let mut mode = DEVMODEW {
            dmSize: size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        assert!(
            EnumDisplaySettingsW(
                PCWSTR(d.DeviceName.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut mode
            )
            .as_bool()
        );
        let name = String::from_utf16_lossy(&d.DeviceName);
        let name = name.trim_end_matches('\0').to_owned();
        Some((name, mode.dmPelsWidth, mode.dmPelsHeight))
    }
}

/// DXGI gives one duplication per output and process: the DDA tests take turns.
static DDA: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Waits up to 5 s for a picture. A new duplication starts with the whole desktop as one.
fn wait_frame(cap: &mut crate::dda::Dda, name: &str) -> bool {
    use crate::{Capture, Pointer, Tick};
    let mut pointer = Pointer::default();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match cap.next(Duration::from_millis(20), &mut pointer).unwrap() {
            Tick::Frame => return true,
            // A secure desktop, or a display Windows turned off when idle, composes nothing;
            // `vetro-engine/tests/capture.rs` moves the mouse and is the strict check.
            _ if Instant::now() >= deadline => {
                eprintln!("skipped: no picture from {name} in 5 s (display off or secure desktop)");
                return false;
            }
            _ => {}
        }
    }
}

/// Desktop Duplication of this PC's first monitor, converted on the GPU into the encoder's
/// surface and encoded: a keyframe that decodes, then a keyframe of the same picture again
/// without a new capture (what a still screen does). The picture stays in this process.
#[test]
fn dda_feeds_the_encoder_on_the_gpu() {
    let _turn = DDA
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    use crate::Capture;
    use crate::dda::Dda;

    let Some(lib) = lib() else { return };
    let Ok(dev) = Device::open(None) else {
        eprintln!("skipped: no hardware adapter");
        return;
    };
    if Backend::for_vendor(dev.vendor_id) != Backend::Qsv {
        eprintln!("skipped: {} is not an Intel GPU", dev.adapter);
        return;
    }
    let Some((name, w, h)) = first_monitor(&dev) else {
        return;
    };
    eprintln!("capturing {name} at {w}x{h}");
    let mut cap = Dda::open(&dev, &name, w, h).unwrap();
    let settings = Settings {
        profile: Profile::HevcMain,
        width: w,
        height: h,
        refresh_mhz: 60_000,
        bitrate_kbps: 20_000,
    };
    let mut enc = FfmpegEncoder::open(&dev, &settings).unwrap();
    if !wait_frame(&mut cap, &name) {
        return;
    }
    let mut dec = Decoder::hevc(lib);
    let mut au = Vec::new();
    for _ in 0..2 {
        let key = enc
            .encode(&mut |s| cap.fill(s).unwrap(), true, &mut au)
            .unwrap();
        assert!(key && !au.is_empty());
        let row = dec.decode(&mut au, h as usize / 2);
        assert_eq!(row.map(|r| r.len()), Some(w as usize));
    }
}

/// #130: a frame DXGI still counts as held (a `ReleaseFrame` lost as access went) makes
/// `AcquireNextFrame` fail with INVALID_CALL. Capture takes a new duplication and goes on
/// instead of ending the session.
#[test]
fn a_frame_dxgi_still_holds_gets_a_new_duplication() {
    let _turn = DDA
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    use crate::dda::Dda;
    use crate::{Capture, Pointer};

    let Ok(dev) = Device::open(None) else {
        eprintln!("skipped: no hardware adapter");
        return;
    };
    let Some((name, w, h)) = first_monitor(&dev) else {
        return;
    };
    let mut cap = Dda::open(&dev, &name, w, h).unwrap();
    if !wait_frame(&mut cap, &name) {
        return;
    }
    cap.forget_frame();
    let tick = cap.next(Duration::from_millis(20), &mut Pointer::default());
    assert!(tick.is_ok(), "{tick:?}");
    assert!(
        wait_frame(&mut cap, &name),
        "the new duplication gives pictures"
    );
}

/// #130: incompressible pictures at the tablet's mode and a low bitrate, keyframes and P-frames,
/// all encode. With a VBV of one frame (6.5 KB here) every one came back empty ("Invalid
/// FrameType:0"), and the next encode hung inside FFmpeg.
#[test]
fn qsv_encodes_noise_at_the_tablet_mode() {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_IMMUTABLE,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

    if lib().is_none() {
        return;
    }
    let Ok(dev) = Device::open(None) else {
        eprintln!("skipped: no hardware adapter");
        return;
    };
    if Backend::for_vendor(dev.vendor_id) != Backend::Qsv {
        eprintln!("skipped: {} is not an Intel GPU", dev.adapter);
        return;
    }
    let (w, h, kbps) = (2960u32, 1848u32, 5_000);
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let noise: Vec<_> = (0..4)
        .map(|_| {
            // xorshift64: random bytes, which nothing compresses.
            let data: Vec<u8> = (0..w as usize * h as usize * 3 / 2)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: data.as_ptr().cast(),
                SysMemPitch: w,
                SysMemSlicePitch: 0,
            };
            let mut tex = None;
            // SAFETY: `init` points at w×h×1.5 bytes that outlive the call.
            unsafe {
                dev.device
                    .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
            }
            .unwrap();
            tex.unwrap()
        })
        .collect();
    let settings = Settings {
        profile: Profile::HevcMain,
        width: w,
        height: h,
        refresh_mhz: 120_000,
        bitrate_kbps: kbps,
    };
    let mut enc = FfmpegEncoder::open(&dev, &settings).unwrap();
    let mut au = Vec::new();
    let mut failed = Vec::new();
    for seq in 0..16u32 {
        let src = &noise[seq as usize % 4];
        let r = enc.encode(
            &mut |s| {
                // SAFETY: both NV12, the same size, on `dev`.
                unsafe {
                    dev.context
                        .CopySubresourceRegion(&s.texture, s.index, 0, 0, 0, src, 0, None)
                }
            },
            seq % 8 == 0,
            &mut au,
        );
        match r {
            Ok(key) => eprintln!("frame {seq}: {} bytes, keyframe {key}", au.len()),
            Err(e) => {
                eprintln!("frame {seq}: {e}");
                failed.push(seq);
                // What the source does; without it the next encode hangs.
                enc.reset().unwrap();
            }
        }
    }
    assert!(failed.is_empty(), "failed frames {failed:?}");
}

/// #130 measurement (run by hand: `--ignored --nocapture`): desktop-like content at the tablet's
/// mode with QSV's VBV floor. A still desktop with text-like windows, then one window moving
/// 8 px per frame, a keyframe in the middle, then still again; at a cut and a normal bitrate.
/// Prints each frame's size and encode time against the one-frame budget.
#[test]
#[ignore = "measurement on this PC's GPU; prints frame sizes and encode times"]
fn measure_desktop_like_frames_with_the_vbv_floor() {
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_IMMUTABLE,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

    if lib().is_none() {
        return;
    }
    let Ok(dev) = Device::open(None) else { return };
    if Backend::for_vendor(dev.vendor_id) != Backend::Qsv {
        return;
    }
    let (w, h) = (2960usize, 1848usize);
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    // A white window with lines of "text": dark glyph-sized blocks, as text is to a codec.
    let window = |luma: &mut [u8],
                  x0: usize,
                  y0: usize,
                  ww: usize,
                  wh: usize,
                  rnd: &mut dyn FnMut() -> u64| {
        for y in y0..(y0 + wh).min(h) {
            let row = &mut luma[y * w..(y + 1) * w];
            let title = y - y0 < 40;
            row[x0..(x0 + ww).min(w)].fill(if title { 90 } else { 235 });
            let line = (y - y0) % 28;
            if !title && (6..20).contains(&line) {
                let mut x = x0 + 20;
                while x + 12 < (x0 + ww).min(w) {
                    let r = rnd();
                    if !r.is_multiple_of(7) {
                        for px in &mut row[x..x + 9] {
                            *px = if (r >> 8).is_multiple_of(3) { 40 } else { 70 };
                        }
                    }
                    x += 12;
                }
            }
        }
    };
    let mut base = vec![0u8; w * h * 3 / 2];
    let (luma, chroma) = base.split_at_mut(w * h);
    for (y, row) in luma.chunks_exact_mut(w).enumerate() {
        row.fill(60 + (y * 60 / h) as u8);
    }
    chroma.fill(128);
    window(luma, 100, 120, 1300, 1500, &mut rnd);
    window(luma, 1500, 300, 1350, 1300, &mut rnd);
    // The moving window's pixels, drawn once and pasted at each position.
    let mut moving = vec![0u8; w * h];
    window(&mut moving, 0, 0, 1100, 900, &mut rnd);
    let texture = |data: &[u8]| {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w as u32,
            Height: h as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: data.as_ptr().cast(),
            SysMemPitch: w as u32,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        // SAFETY: `init` points at w×h×1.5 bytes that outlive the call.
        unsafe {
            dev.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
        }
        .unwrap();
        tex.unwrap()
    };
    const MOVES: usize = 24;
    let pictures: Vec<_> = (0..MOVES)
        .map(|i| {
            let mut f = base.clone();
            let (x0, y0) = (600 + 8 * i, 500 + 4 * i);
            for y in 0..900 {
                f[(y0 + y) * w + x0..(y0 + y) * w + x0 + 1100]
                    .copy_from_slice(&moving[y * w..y * w + 1100]);
            }
            texture(&f)
        })
        .collect();
    for kbps in [5_000u32, 20_000] {
        let budget = kbps as usize * 1000 * 5 / 4 / 8 / 120;
        let settings = Settings {
            profile: Profile::HevcMain,
            width: w as u32,
            height: h as u32,
            refresh_mhz: 120_000,
            bitrate_kbps: kbps,
        };
        let mut enc = FfmpegEncoder::open(&dev, &settings).unwrap();
        let mut au = Vec::new();
        let (mut key_max, mut p_max, mut t_max) = (0, 0, Duration::ZERO);
        eprintln!("--- {kbps} kbit/s, one frame at the peak rate = {budget} B");
        // Still (first picture), moving, still again.
        let script: Vec<usize> = std::iter::repeat_n(0, 4)
            .chain(0..MOVES)
            .chain(std::iter::repeat_n(MOVES - 1, 8))
            .collect();
        for (seq, &pic) in script.iter().enumerate() {
            let force = seq == 16;
            let t = Instant::now();
            let key = enc
                .encode(
                    &mut |s| {
                        // SAFETY: both NV12, the same size, on `dev`.
                        unsafe {
                            dev.context.CopySubresourceRegion(
                                &s.texture,
                                s.index,
                                0,
                                0,
                                0,
                                &pictures[pic],
                                0,
                                None,
                            )
                        }
                    },
                    force,
                    &mut au,
                )
                .unwrap_or_else(|e| panic!("frame {seq}: {e}"));
            let dt = t.elapsed();
            t_max = t_max.max(dt);
            if key {
                key_max = key_max.max(au.len());
            } else {
                p_max = p_max.max(au.len());
            }
            eprintln!(
                "frame {seq:2} picture {pic:2} key {key:5} {:7} B ({:5.1} × budget) {:5.2} ms",
                au.len(),
                au.len() as f64 / budget as f64,
                dt.as_secs_f64() * 1000.0
            );
        }
        eprintln!("max keyframe {key_max} B, max P-frame {p_max} B, max encode {t_max:?}");
    }
}
