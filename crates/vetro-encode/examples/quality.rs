//! What the engine's encoder makes of a synthetic desktop at one bitrate: writes the HEVC stream
//! of a window moving over a still picture, and which picture each frame was. The scripts in
//! `tools/quality` make the pictures and compare the result with them; commands and results are in
//! `docs/performance/picture-quality.md`.
//!
//! `quality <dir> <kbps> <repeats>`: `<dir>` holds `bg.nv12` (2960 x 1848) and `win_<x><y>.nv12`
//! (1482 x 926, the window's picture for an even or odd position). `<repeats>`: frames after the
//! motion stops (the engine sends one, 100 ms later).

#[cfg(not(windows))]
fn main() {
    eprintln!("quality needs Windows");
}

#[cfg(windows)]
fn main() {
    use std::io::Write;
    use vetro_encode::d3d11::Device;
    use vetro_encode::ffmpeg::FfmpegEncoder;
    use vetro_encode::{Encoder, Profile, Settings};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_IMMUTABLE,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

    const W: usize = 2960;
    const H: usize = 1848;
    const BW: usize = W / 2 + 2;
    const BH: usize = H / 2 + 2;
    const HZ: u32 = 120;
    const CYCLES: u32 = 3;
    const MOVING: u32 = 2 * HZ;

    let a: Vec<String> = std::env::args().skip(1).collect();
    let dir = std::path::Path::new(&a[0]);
    let (kbps, repeats): (u32, u32) = (a[1].parse().unwrap(), a[2].parse().unwrap());
    let read = |n: &str, len: usize| {
        let v = std::fs::read(dir.join(n)).expect(n);
        assert_eq!(v.len(), len, "{n}");
        v
    };
    let bg = read("bg.nv12", W * H * 3 / 2);
    let win: Vec<Vec<u8>> = ["00", "10", "01", "11"]
        .iter()
        .map(|p| read(&format!("win_{p}.nv12"), BW * BH * 3 / 2))
        .collect();

    let dev = Device::open(None).expect("device");
    let settings = Settings {
        profile: Profile::HevcMain,
        width: W as u32,
        height: H as u32,
        refresh_mhz: HZ * 1000,
        bitrate_kbps: kbps,
    };
    let mut enc = FfmpegEncoder::open(&dev, &settings).expect("encoder");
    let name = format!("q_{kbps}_{repeats}");
    let mut hevc = std::io::BufWriter::new(
        std::fs::File::create(dir.join(format!("{name}.hevc"))).expect("create"),
    );
    let mut csv = std::fs::File::create(dir.join(format!("{name}.csv"))).expect("create");
    writeln!(csv, "frame,cycle,moved,repeat,x,y,bytes,key").unwrap();

    // DeskMover.cs `MotionPath.At`: 600 and 400 px/s, bouncing.
    let bounce = |way: f64, room: usize| {
        let (way, room) = (way % (2 * room) as f64, room as f64);
        (if way < room { way } else { 2.0 * room - way }) as usize
    };
    let mut pic = bg.clone();
    let mut au = Vec::new();
    let mut frame = 0u32;
    let mut send = |step: u32, cycle: u32, moved: u32, repeat: u32| {
        let t = f64::from(step) / f64::from(HZ);
        let (x, y) = (bounce(600.0 * t, W / 2), bounce(400.0 * t, H / 2));
        let (bx, by) = ((x & !1).min(W - BW), (y & !1).min(H - BH));
        let w = &win[(x & 1) + 2 * (y & 1)];
        pic.copy_from_slice(&bg);
        for r in 0..BH {
            pic[(by + r) * W + bx..][..BW].copy_from_slice(&w[r * BW..][..BW]);
        }
        for r in 0..BH / 2 {
            pic[(H + by / 2 + r) * W + bx..][..BW].copy_from_slice(&w[(BH + r) * BW..][..BW]);
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: W as u32,
            Height: H as u32,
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
            pSysMem: pic.as_ptr().cast(),
            SysMemPitch: W as u32,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        // SAFETY: `init` points at W x H x 1.5 bytes that outlive the call.
        unsafe {
            dev.device
                .CreateTexture2D(&desc, Some(&init), Some(&mut tex))
        }
        .expect("texture");
        let tex = tex.expect("texture");
        let key = enc
            .encode(
                // SAFETY: both textures are on `dev`, NV12 and of the same size.
                &mut |s| unsafe {
                    dev.context
                        .CopySubresourceRegion(&s.texture, s.index, 0, 0, 0, &tex, 0, None)
                },
                frame == 0,
                &mut au,
            )
            .expect("encode");
        hevc.write_all(&au).unwrap();
        writeln!(
            csv,
            "{frame},{cycle},{moved},{repeat},{x},{y},{},{}",
            au.len(),
            u8::from(key)
        )
        .unwrap();
        frame += 1;
    };
    // The first picture and its repeat, then motion and repeats, as the engine sends a desktop.
    send(0, 0, 0, 0);
    send(0, 0, 0, 1);
    for cycle in 0..CYCLES {
        for i in 1..=MOVING {
            send(cycle * MOVING + i, cycle, i, 0);
        }
        for r in 1..=repeats {
            send((cycle + 1) * MOVING, cycle, MOVING, r);
        }
    }
    println!("{name}: {frame} frames on {}", dev.adapter);
}
