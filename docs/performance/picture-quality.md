# Picture quality per bitrate (#184)

How close the encoded picture is to the desktop at each bitrate, measured offline on 2026-12-24 with the real hardware encoder. It informs the bitrate cap of [PR #207](https://github.com/FerdinandoConte/vetro/pull/207); it decides nothing by itself.

## Short answer

- **Below 10 Mbit/s the picture loses most:** while a window moves, text is at 25.3 dB at 2.5 Mbit/s and 37.0 dB at 5, against 44.5 dB at 10.
- **Above 25 Mbit/s little is gained on this content:** +1.5 dB on text from 25 to 50. Set to 50, the encoder sent only 30.8 while the window moved.
- **The quality that motion ends with stays on the screen.** The engine repeats the last picture once, 0.1 s after the motion, and that adds at most 0.3 dB.
- **The first second after a keyframe is the weak point:** at 15 Mbit/s text is at 37.0 dB after 0.5 s and 48.5 dB once settled.

## Setup

- `hevc_qsv` on a Galaxy Book2 Pro 360 (i7-1260P, Iris Xe), opened through `FfmpegEncoder` with the engine's settings (ARCHITECTURE §5.3): 2960 × 1848, 120 fps, one keyframe at the start and none after it. Other programs were running. Speed was not measured, only the pictures.
- A synthetic desktop, never a real screen. Four areas: small dark text on white, small coloured text on dark, lines one pixel wide, and one like a photo. Over them moves a window full of text, half as wide and half as high, with the path and speed of `run-hil.ps1 -MoveWindow` (600 and 400 pixels per second).
- Three cycles of 2 s of motion, each followed by one repeat of the last picture (what the engine sends) or by 120 (a what-if).
- The reference is the NV12 picture handed to the encoder. What NV12 itself costs has its own table. *Text* is the top half of the picture plus the window.
- PSNR in dB and SSIM (Gaussian window, sigma 1.5, 11 pixels). Chroma is the mean of U and V.

## Results

**While the window moves, settled** (mean of 8 frames, from the second and third cycle), PSNR / SSIM. *Sent while moving* is the mean bitrate of the same two cycles, without the first 0.2 s of each motion:

| Set, Mbit/s | Sent while moving | Whole, luma | Whole, chroma | Text, luma | Text, chroma |
|---|---|---|---|---|---|
| 2.5 | 2.0 | 26.7 / 0.932 | 40.3 / 0.960 | 25.3 / 0.926 | 39.7 / 0.952 |
| 5 | 5.5 | 38.5 / 0.985 | 44.9 / 0.984 | 37.0 / 0.993 | 44.2 / 0.980 |
| 10 | 10.0 | 45.1 / 0.992 | 50.5 / 0.995 | 44.5 / 0.998 | 49.8 / 0.994 |
| 15 | 14.9 | 48.4 / 0.995 | 54.0 / 0.998 | 48.5 / 0.999 | 53.6 / 0.998 |
| 25 | 24.8 | 52.1 / 0.998 | 57.1 / 0.999 | 52.7 / 1.000 | 57.6 / 0.999 |
| 50 | 30.8 | 53.7 / 0.998 | 58.2 / 0.999 | 54.2 / 1.000 | 59.1 / 0.999 |

**After the motion stops**, text, luma PSNR (mean of two stops). The engine sends nothing after its one repeat, so the picture at 0.5 and 1 s is the one from 0.1 s. In the what-if it goes on sending at 120 fps; that is a second encode, so read it against its own 0.1 s column.

| Set, Mbit/s | Last moving frame | 0.1 s, and after | What-if, 0.1 s | What-if, 0.5 s | What-if, 1 s |
|---|---|---|---|---|---|
| 2.5 | 25.5 | 25.6 | 27.4 | 27.4 | 27.4 |
| 5 | 37.0 | 37.3 | 38.4 | 38.5 | 38.5 |
| 10 | 44.6 | 44.8 | 46.2 | 46.8 | 46.9 |
| 15 | 48.8 | 48.8 | 49.4 | 49.5 | 49.6 |
| 25 | 52.8 | 52.8 | 53.1 | 53.1 | 53.1 |
| 50 | 54.3 | 54.3 | 54.3 | 54.3 | 54.3 |

**After the first keyframe of a new encoder**, while the window moves, text, luma PSNR. **Each cell is one sample.** On Intel every bitrate change opens a new encoder, so this is also what follows a change.

| Set, Mbit/s | 0.5 s | 1 s | 1.5 s | 2 s |
|---|---|---|---|---|
| 2.5 | 22.1 | 22.6 | 23.0 | 23.8 |
| 5 | 26.0 | 27.6 | 29.2 | 31.2 |
| 10 | 33.2 | 39.9 | 41.4 | 42.5 |
| 15 | 37.0 | 41.7 | 43.9 | 45.9 |
| 25 | 44.7 | 48.3 | 50.0 | 51.0 |
| 50 | 50.8 | 53.3 | 53.7 | 53.8 |

**What the NV12 format costs before any encoding**, against the RGB original, PSNR (one picture). It is the same at every bitrate, so no bitrate gets it back:

| Area | RGB | Full-size chroma |
|---|---|---|
| Dark text on white | 63.7 | 78.1 (the ceiling of the script: no measurable error) |
| Coloured text on dark | 33.1 | 37.3 |
| Lines | 30.5 | 34.7 |
| Photo | 50.3 | 55.4 |
| Whole picture | 34.6 | 38.8 |

## Harder content

Written on 2026-12-24 at 23:05, **before any of these scenes was encoded**. The question is whether a cap of 15 Mbit/s, chosen on the easy scene above, holds when the picture is harder.

**The scenes** (same encoder, sizes, cycles and measures as above; 5, 10, 15, 25 and 50 Mbit/s):

- **Scroll:** a full-screen document, dark text on white beside coloured text on dark, that moves up by 10 pixels in every picture (1200 pixels a second). Everything is text.
- **Scroll, fractional:** the same at 8⅓ pixels a picture (1000 a second), drawn by blending two rows, so the shape of the letters changes from picture to picture.
- **Video:** a 1920 × 1080 area on the still desktop: a photo-like scene that pans slowly by fractions of a pixel, six round things that move by 8 to 14 pixels a picture each way, and new grain (sigma 2) in every picture. The text beside it is measured apart.

**What counts as "15 is clearly poor":** any one of these, in any scene.

1. **Text** (scrolling, or beside the video) at 15 Mbit/s is below 31.2 dB or below SSIM 0.960 in luma: in settled motion, in the picture that stays after the motion stops, or 1 s after the first keyframe. These are the midpoints between the 2.5 and the 5 Mbit/s rows of the first table. Below them the text is closer to 2.5 Mbit/s than to 5.
2. **The video area** at 15 Mbit/s is below 30 dB in luma, in settled motion. Losing all the grain and nothing else would leave about 42 dB. The 30 is my choice, with no source.

This rule says nothing about what a person notices. Passing it means "not clearly poor", not "good".

## What the numbers cannot show

- **What a person notices.** PSNR and SSIM do not say it, and this page makes no claim about it. Someone has to look at the tablet.
- **Harder content.** A flat window that moves by whole pixels is easy to encode. Video, scrolling, animation and ClearType text were not measured and will need more bits.
- **A live stream right after a keyframe in mid-stream.** The keyframe table comes from the first frame of a new encoder. The tablet also asks a running encoder for keyframes, and the quality after those was not measured.
- **Other machines and the real screen.** One encoder on one PC, decoded by FFmpeg: not the tablet's decoder or panel. The script converts to NV12 with its own filter, not with the GPU's, so the last table can differ a little from a live stream.

## Repeat it

Needs Windows with an Intel GPU, Vetro's FFmpeg in `FFMPEG_DIR` (`tools/fetch-ffmpeg.ps1`), a separate full `ffmpeg` on `PATH` to decode (Vetro's has no program), and Python with `numpy`, `scipy` and `Pillow` (used: Python 3.11, numpy 2.3.5, scipy 1.17.1, Pillow 12.0.0, FFmpeg 9.1). The text is drawn with the fonts of Windows. Follow `tools/idle-guard.ps1`: the comparison is heavy, about half a minute per stream.

```powershell
$env:FFMPEG_DIR = "$PWD\third_party\ffmpeg"
$dir = "bench\hil\raw\quality"   # ignored by git; streams and pictures take about 170 MB
mkdir $dir
python tools\quality\compare.py --self-test
python tools\quality\source.py $dir   # prints the NV12 table
foreach ($repeats in 1, 120) {
    foreach ($kbps in 2500, 5000, 10000, 15000, 25000, 50000) {
        cargo run --release -p vetro-encode --example quality -- $dir $kbps $repeats
        python tools\quality\compare.py $dir $repeats $kbps
    }
}
```

`compare.py` prints one line per table; `0:` in the second is the last moving frame, `12:`, `60:` and `120:` are 0.1, 0.5 and 1 s of the what-if. The first cycle is left out of the first two tables, because the encoder is still settling.
