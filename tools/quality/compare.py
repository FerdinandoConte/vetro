"""usage: python compare.py DIR REPEATS KBPS...   or   python compare.py --self-test

Decodes DIR/q_KBPS_REPEATS.hevc of the `quality` example and prints how close it is to its source, for the
tables of docs/performance/picture-quality.md. Needs numpy, scipy, and an `ffmpeg` on PATH that reads HEVC files.
"""

import csv
import subprocess
import sys

import numpy as np
from scipy.ndimage import gaussian_filter

from source import BH, BW, H, HH, W, psnr


def planes(data, w, h):
    a = np.frombuffer(data, np.uint8)
    chroma = a[w * h :].reshape(h // 2, w // 2, 2)
    return a[: w * h].reshape(h, w), chroma[..., 0], chroma[..., 1]


def ssim(a, b):
    """The SSIM of each pixel: Gaussian window, sigma 1.5, 11 pixels wide."""

    def mean(z):
        return gaussian_filter(z, 1.5, truncate=3.4)

    a, b = a.astype(np.float32), b.astype(np.float32)
    ma, mb = mean(a), mean(b)
    va, vb, cov = mean(a * a) - ma * ma, mean(b * b) - mb * mb, mean(a * b) - ma * mb
    c1, c2 = (0.01 * 255) ** 2, (0.03 * 255) ** 2
    return (2 * ma * mb + c1) * (2 * cov + c2) / ((ma * ma + mb * mb + c1) * (va + vb + c2))


def score(source, decoded, masks):
    """Per mask: luma PSNR and SSIM, chroma PSNR and SSIM (the mean of U and V)."""
    errors = [(s.astype(np.int32) - d) ** 2 for s, d in zip(source, decoded)]
    ssims = [ssim(s, d) for s, d in zip(source, decoded)]
    out = []
    for m in masks:
        c = m[::2, ::2]
        out.append((
            psnr(errors[0][m].mean()),
            ssims[0][m].mean(),
            psnr((errors[1][c].mean() + errors[2][c].mean()) / 2),
            (ssims[1][c].mean() + ssims[2][c].mean()) / 2,
        ))
    return np.array(out)


def decoded(path, wanted):
    select = "+".join(f"eq(n\\,{n})" for n in wanted)
    command = ["ffmpeg", "-v", "error", "-threads", "4", "-r", "120", "-i", path, "-vf", f"select='{select}'"]
    command += ["-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "nv12", "-"]
    p = subprocess.Popen(command, stdout=subprocess.PIPE)
    size = W * H * 3 // 2
    for n in wanted:
        data = p.stdout.read(size)
        assert len(data) == size, f"{path}: no frame {n}"
        yield n, planes(data, W, H)
    assert not p.stdout.read(1) and p.wait() == 0, path


def measure(out, kbps, repeats):
    name = f"{out}/q_{kbps}_{repeats}"
    with open(name + ".csv", encoding="utf-8") as f:
        rows = [{k: int(v) for k, v in r.items()} for r in csv.DictReader(f)]
    with open(f"{out}/bg.nv12", "rb") as f:
        background = planes(f.read(), W, H)
    windows = {}
    for px, py in ((0, 0), (1, 0), (0, 1), (1, 1)):
        with open(f"{out}/win_{px}{py}.nv12", "rb") as f:
            windows[px, py] = planes(f.read(), BW, BH)

    def compare(n, picture):
        x, y = rows[n]["x"], rows[n]["y"]
        bx, by = min(x & ~1, W - BW), min(y & ~1, H - BH)  # as in quality.rs
        source = [p.copy() for p in background]
        for p, w, s in zip(source, windows[x & 1, y & 1], (1, 2, 2)):
            p[by // s : (by + BH) // s, bx // s : (bx + BW) // s] = w
        text = np.zeros((H, W), bool)
        text[:HH] = True
        text[by : by + BH, bx : bx + BW] = True
        return score(source, picture, [np.ones((H, W), bool), text])

    # (cycle, frames moved, repeat): four pictures of each cycle's motion, then repeats.
    frames = {(r["cycle"], r["moved"], r["repeat"]): r["frame"] for r in rows}
    moving = [(c, m, 0) for c in range(3) for m in (60, 120, 180, 240)]
    after = [(c, 240, r) for c in (1, 2) for r in (1, 12, 60, 120) if r <= repeats]
    wanted = sorted(frames[k] for k in moving + after)
    result = {n: compare(n, picture) for n, picture in decoded(name + ".hevc", wanted)}
    at = {k: result[frames[k]] for k in moving + after}

    # Settled motion only: not the first cycle, nor the first 0.2 s (24 frames) of each motion.
    counted = [r["bytes"] for r in rows if r["cycle"] > 0 and r["repeat"] == 0 and r["moved"] > 24]
    sent = np.mean(counted) * 8 * 120 / 1e6
    whole, text = np.mean([at[k] for k in moving if k[0] > 0], axis=0)
    cells = [f"{p:.1f} / {s:.3f}" for p, s in (whole[:2], whole[2:], text[:2], text[2:])]
    print(f"{kbps / 1000:g} Mbit/s, {repeats} repeats, {sent:.1f} sent while moving")
    print("  settled motion, whole luma, whole chroma, text luma, text chroma |", " | ".join(cells))
    stops = [r for r in (0, 1, 12, 60, 120) if r <= repeats]
    cells = [f"{r}: {np.mean([at[c, 240, r][1][0] for c in (1, 2)]):.1f}" for r in stops]
    print("  text luma dB, motion stopped, by repeat |", " | ".join(cells))
    cells = [f"{m / 120:g} s: {at[0, m, 0][1][0]:.1f}" for m in (60, 120, 180, 240)]
    print("  text luma dB, after the first keyframe |", " | ".join(cells), flush=True)


def self_test():
    a = np.random.default_rng(1).integers(20, 230, (64, 64), np.uint8)
    flat = np.full((64, 64), 100, np.uint8)
    left = np.zeros((64, 64), bool)
    left[:, :32] = True
    everything = np.ones((64, 64), bool)

    def check(source, picture, mask, want_psnr, want_ssim):
        half = np.s_[::2, ::2]
        pair = [[p, p[half], p[half]] for p in (source, picture)]
        y, s, c, t = score(*pair, [mask])[0]
        assert np.allclose([y, c], want_psnr, atol=0.01) and np.allclose([s, t], want_ssim, atol=1e-4), (y, s, c, t)

    check(a, a, everything, 78.13, 1)
    # A uniform error of 5: 20 log10(255 / 5). Flat pictures have no variance, so SSIM is its first term.
    check(flat, flat + 5, everything, 34.15, (2 * 100 * 105 + 6.5025) / (100**2 + 105**2 + 6.5025))
    # An error outside the mask, further away than the window reaches, does not count.
    wrong = a.copy()
    wrong[:, 48:] //= 2
    check(a, wrong, left, 78.13, 1)
    print("self-test passed")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        self_test()
    else:
        for rate in map(int, sys.argv[3:]):
            measure(sys.argv[1], rate, int(sys.argv[2]))
