"""usage: python source.py DIR

Writes the synthetic desktop of docs/performance/picture-quality.md as NV12 for the `quality` example,
and prints what the NV12 format alone costs. Needs numpy, scipy, Pillow and the fonts of Windows.
"""

import sys

import numpy as np
from PIL import Image, ImageDraw, ImageFont
from scipy.ndimage import gaussian_filter

W, H = 2960, 1848
HW, HH = W // 2, H // 2  # a quarter of the picture, and the moving window
BW, BH = HW + 2, HH + 2  # the window with room for an odd position: chroma is every other pixel
FONTS = "C:/Windows/Fonts/"
WORDS = (
    "the quick report shows every frame time of a small screen and how long text stays soft after a "
    "window moves over it because each new line must be sent again with few bits"
).split()


def text(draw, box, colours, font, seed):
    rng = np.random.default_rng(seed)
    font = ImageFont.truetype(FONTS + font, 20)
    x0, y, x1, y1 = box
    while y + 30 <= y1:
        x = x0 + int(rng.integers(0, 4)) * 20
        colour = colours[int(rng.integers(0, len(colours)))]
        while True:
            word = WORDS[int(rng.integers(0, len(WORDS)))] + " "
            width = draw.textlength(word, font=font)
            if x + width > x1:
                break
            draw.text((x, y), word, fill=colour, font=font)
            if len(colours) > 1:
                colour = colours[int(rng.integers(0, len(colours)))]
            x += width
        y += 30


def background():
    image = Image.new("RGB", (W, H), "white")
    d = ImageDraw.Draw(image)
    # Top left: dark text on white. Top right: coloured text on dark.
    text(d, (30, 20, HW - 20, HH - 10), ["black"], "segoeui.ttf", 1)
    d.rectangle((HW, 0, W, HH), fill=(30, 30, 30))
    colours = [(212, 212, 212), (86, 156, 214), (206, 145, 120), (106, 153, 85)]
    text(d, (HW + 30, 20, W - 20, HH - 10), colours, "consola.ttf", 2)
    # Bottom left: lines one pixel wide.
    d.rectangle((0, HH, HW, H), fill=(245, 245, 245))
    colours = [(0, 0, 0), (160, 160, 160), (200, 0, 0), (0, 0, 200)]
    for i, x in enumerate(range(20, HW // 2, 12)):
        d.line((x, HH + 20, x, H - 20), fill=colours[i % 4])
    for i, y in enumerate(range(HH + 20, H - 20, 12)):
        d.line((20, y, HW // 2, y), fill=colours[i % 2])
    for i in range(0, 900, 25):
        d.line((HW // 2 + 30, HH + 20 + i, HW - 20, HH + 20 + (i * 7) % 900), fill=(40, 40, 40))
    # Bottom right: like a photo, smooth colour with detail at several sizes and a little grain.
    out = np.asarray(image).astype(np.float64).copy()
    rng = np.random.default_rng(3)
    h, w = H - HH, W - HW
    yy, xx = np.mgrid[0:h, 0:w]
    photo = np.stack([90 + 110 * xx / w, 110 + 70 * yy / h, 190 - 120 * yy / h], -1)
    for size, gain in ((60, 1500), (18, 420), (5, 90), (1.2, 12)):
        detail = gaussian_filter(rng.normal(size=(h, w)), size)
        photo += gain * detail[..., None] * np.array([1, 0.8, 0.6])
    out[HH:, HW:] = photo + rng.normal(size=(h, w, 1)) * 1.5
    return np.clip(np.rint(out), 0, 255).astype(np.uint8)


def window(px, py):
    """The window of tools/hil/DeskMover.cs, at an even or odd place in its block."""
    image = Image.new("RGB", (HW, HH), "white")
    d = ImageDraw.Draw(image)
    font = ImageFont.truetype(FONTS + "segoeui.ttf", 20)
    line = "Vetro: automatic motion test, this window closes by itself. " * 6
    for y in range(0, HH, 30):
        d.text((10 - y % 210, y), line, fill="black", font=font)
    block = np.full((BH, BW, 3), 128, np.uint8)
    block[py : py + HH, px : px + HW] = np.asarray(image)
    return block


def yuv444(rgb):
    """BT.709 at limited range, what the engine's capture writes."""
    r, g, b = (rgb[..., i].astype(np.float64) for i in range(3))
    y = 0.2126 * r + 0.7152 * g + 0.0722 * b
    return 16 + y * 219 / 255, 128 + (b - y) / 1.8556 * 224 / 255, 128 + (r - y) / 1.5748 * 224 / 255


def nv12(rgb):
    """Luma and half-size chroma, sited left: 1-2-1 across, the mean of two rows."""

    def half(c):
        p = np.pad(c, ((0, 0), (1, 1)), "edge")
        c = (p[:, :-2] + 2 * p[:, 1:-1] + p[:, 2:])[:, ::2] / 4
        return (c[::2] + c[1::2]) / 2

    y, u, v = yuv444(rgb)
    return [np.clip(np.rint(c), 0, 255).astype(np.uint8) for c in (y, half(u), half(v))]


def rgb_of(y, u, v):
    """Back to RGB, with linear interpolation of the chroma."""

    def full(c):
        c = c.astype(np.float64)
        right = np.pad(c, ((0, 0), (0, 1)), "edge")[:, 1:]
        wide = np.stack([c, (c + right) / 2], -1).reshape(c.shape[0], -1)
        p = np.pad(wide, ((1, 1), (0, 0)), "edge")
        return np.stack([0.75 * wide + 0.25 * p[:-2], 0.75 * wide + 0.25 * p[2:]], 1).reshape(-1, wide.shape[1])

    y = (y.astype(np.float64) - 16) * 255 / 219
    u, v = ((full(c) - 128) * 255 / 224 for c in (u, v))
    r, b = y + 1.5748 * v, y + 1.8556 * u
    g = (y - 0.2126 * r - 0.0722 * b) / 0.7152
    return np.clip(np.rint(np.stack([r, g, b], -1)), 0, 255).astype(np.uint8)


def psnr(mse):
    """In dB, at most 78.1: an error below 0.001 counts as 0.001."""
    return 10 * np.log10(255**2 / max(mse, 1e-3))


def main(out):
    def save(name, y, u, v):
        with open(f"{out}/{name}.nv12", "wb") as f:
            f.write(y.tobytes() + np.stack([u, v], -1).tobytes())

    rgb = background()
    planes = nv12(rgb)
    save("bg", *planes)
    for py in (0, 1):
        for px in (0, 1):
            save(f"win_{px}{py}", *nv12(window(px, py)))
    back = rgb_of(*planes)
    chroma = list(zip(yuv444(rgb)[1:], yuv444(back)[1:]))
    print("NV12 against RGB, PSNR dB | RGB | full-size chroma")
    for name, area in {
        "dark text": np.s_[:HH, :HW],
        "coloured text": np.s_[:HH, HW:],
        "lines": np.s_[HH:, :HW],
        "photo": np.s_[HH:, HW:],
        "whole": np.s_[:, :],
    }.items():
        rgb_error = ((rgb[area].astype(float) - back[area]) ** 2).mean()
        chroma_error = np.mean([((a[area] - b[area]) ** 2).mean() for a, b in chroma])
        print(f"{name} | {psnr(rgb_error):.1f} | {psnr(chroma_error):.1f}")


if __name__ == "__main__":
    main(sys.argv[1])
