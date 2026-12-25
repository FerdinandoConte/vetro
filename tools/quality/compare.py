"""usage: python compare.py DIR SCENE REPEATS KBPS...   or   python compare.py --self-test

Encodes a scene of source.py with the `quality` example at each bitrate, decodes it and prints how close it is
to its source, for the tables of docs/performance/picture-quality.md. A stream already in DIR is not encoded
again. Needs numpy, scipy, Pillow, and an `ffmpeg` on PATH that reads HEVC files.
"""

import csv
import os
import subprocess
import sys

import numpy as np
from scipy.ndimage import gaussian_filter

from source import SCENES, H, W, psnr

ENCODER = os.path.abspath("target/release/examples/quality.exe")
MOTION = 240  # pictures in one cycle's motion, 2 s


def sequence(repeats):
    """(cycle, moved, repeat) of every frame: the first picture and its repeat, then motion and repeats."""
    frames = [(0, 0, 0), (0, 0, 1)]
    for c in range(3):
        frames += [(c, m, 0) for m in range(1, MOTION + 1)] + [(c, MOTION, r) for r in range(1, repeats + 1)]
    return frames


def encode(name, kbps, frames, picture):
    p = subprocess.Popen([ENCODER, name, str(kbps)], stdin=subprocess.PIPE)
    with p.stdin:
        for c, m, repeat in frames:
            if not repeat:
                y, u, v = picture(c * MOTION + m)
                data = y.tobytes() + np.stack([u, v], -1).tobytes()
            p.stdin.write(data)
    assert p.wait() == 0, "the encoder failed"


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


def measure(out, scene, repeats, kbps):
    name = f"{out}/{scene}_{kbps}_{repeats}"
    frames = sequence(repeats)
    picture, areas = SCENES[scene]()
    if not os.path.exists(name + ".hevc"):
        encode(f"{out}/part", kbps, frames, picture)
        for ext in (".csv", ".hevc"):
            os.replace(f"{out}/part{ext}", name + ext)
    with open(name + ".csv", encoding="utf-8") as f:
        rows = [(int(r["bytes"]), int(r["key"])) for r in csv.DictReader(f)]
    sizes = [r[0] for r in rows]
    assert len(rows) == len(frames) and sum(r[1] for r in rows) == 1, name

    # Four pictures of each cycle's motion, then repeats.
    number = {f: n for n, f in enumerate(frames)}
    moving = [(c, m, 0) for c in range(3) for m in (60, 120, 180, 240)]
    after = [(c, MOTION, r) for c in (1, 2) for r in (1, 12, 60, 120) if r <= repeats]
    wanted = {number[f]: f for f in moving + after}
    at = {}
    for n, decoded_picture in decoded(name + ".hevc", sorted(wanted)):
        c, m, _ = wanted[n]
        step = c * MOTION + m
        at[wanted[n]] = score(picture(step), decoded_picture, areas(step).values())

    # Settled motion only: not the first cycle, nor the first 0.2 s (24 frames) of each motion.
    counted = [s for s, (c, m, r) in zip(sizes, frames) if c > 0 and r == 0 and m > 24]
    sent = np.mean(counted) * 8 * 120 / 1e6
    print(f"{scene}, {kbps / 1000:g} Mbit/s, {repeats} repeats, {sent:.1f} sent while moving")
    for i, area in enumerate(areas(0)):
        y, ys, c, cs = np.mean([at[f][i] for f in moving if f[0] > 0], axis=0)
        print(f"  {area}, settled motion, luma, chroma | {y:.1f} / {ys:.3f} | {c:.1f} / {cs:.3f}")
        cells = []
        for r in (0, 1, 12, 60, 120):
            if r <= repeats:
                y, ys = np.mean([at[c, MOTION, r][i][:2] for c in (1, 2)], axis=0)
                cells.append(f"{r}: {y:.1f} / {ys:.3f}")
        print(f"  {area}, motion stopped, luma by repeat |", " | ".join(cells))
        cells = [f"{m / 120:g} s: {at[0, m, 0][i][0]:.1f} / {at[0, m, 0][i][1]:.3f}" for m in (60, 120, 180, 240)]
        print(f"  {area}, after the first keyframe, luma |", " | ".join(cells), flush=True)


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
        for rate in map(int, sys.argv[4:]):
            measure(sys.argv[1], sys.argv[2], int(sys.argv[3]), rate)
