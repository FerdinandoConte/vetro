//! What the engine's encoder makes of a sequence of pictures at one bitrate: reads NV12 pictures
//! (2960 x 1848) from standard input until it ends, and writes `<out>.hevc` and `<out>.csv` (the
//! bytes of each frame, and whether it is a keyframe). `tools/quality/compare.py` makes the
//! pictures, runs this and compares the result with them; commands and results are in
//! `docs/performance/picture-quality.md`.
//!
//! `quality <out> <kbps>`

#[cfg(not(windows))]
fn main() {
    eprintln!("quality needs Windows");
}

#[cfg(windows)]
fn main() {
    use std::io::{Read, Write};
    use vetro_encode::d3d11::Device;
    use vetro_encode::ffmpeg::FfmpegEncoder;
    use vetro_encode::{Encoder, Profile, Settings};
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_IMMUTABLE,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};

    const W: u32 = 2960;
    const H: u32 = 1848;

    let a: Vec<String> = std::env::args().skip(1).collect();
    let create = |ext: &str| {
        let f = std::fs::File::create(format!("{}.{ext}", a[0])).expect("create");
        std::io::BufWriter::new(f)
    };
    let (mut hevc, mut csv) = (create("hevc"), create("csv"));
    writeln!(csv, "bytes,key").unwrap();

    let dev = Device::open(None).expect("device");
    let settings = Settings {
        profile: Profile::HevcMain,
        width: W,
        height: H,
        refresh_mhz: 120_000,
        bitrate_kbps: a[1].parse().expect("kbps"),
    };
    let mut enc = FfmpegEncoder::open(&dev, &settings).expect("encoder");
    let desc = D3D11_TEXTURE2D_DESC {
        Width: W,
        Height: H,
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
    let mut pictures = std::io::stdin().lock();
    let mut pic = vec![0u8; (W * H * 3 / 2) as usize];
    let mut au = Vec::new();
    let mut first = true;
    // The caller counts the lines of the CSV, so a cut last picture does not go unnoticed.
    while pictures.read_exact(&mut pic).is_ok() {
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pic.as_ptr().cast(),
            SysMemPitch: W,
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
                first,
                &mut au,
            )
            .expect("encode");
        first = false;
        hevc.write_all(&au).unwrap();
        writeln!(csv, "{},{}", au.len(), u8::from(key)).unwrap();
    }
    hevc.flush().unwrap();
    csv.flush().unwrap();
}
