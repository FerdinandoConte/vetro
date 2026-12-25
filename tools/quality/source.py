"""usage: python source.py

The synthetic pictures of docs/performance/picture-quality.md, for compare.py. Run alone, it prints what the
NV12 format alone costs. Needs numpy, scipy, Pillow and the fonts of Windows.
"""

import numpy as np
from PIL import Image, ImageDraw, ImageFont
from scipy.ndimage import gaussian_filter

W, H = 2960, 1848
HW, HH = W // 2, H // 2  # a quarter of the picture, and the moving window
BW, BH = HW + 2, HH + 2  # the window with room for an odd position: chroma is every other pixel
FONTS = "C:/Windows/Fonts/"
CODE = [(212, 212, 212), (86, 156, 214), (206, 145, 120), (106, 153, 85)]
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
    text(d, (HW + 30, 20, W - 20, HH - 10), CODE, "consola.ttf", 2)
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


def half_width(c):
    p = np.pad(c, ((0, 0), (1, 1)), "edge")
    return (p[:, :-2] + 2 * p[:, 1:-1] + p[:, 2:])[:, ::2] / 4


def half_height(c):
    return (c[::2] + c[1::2]) / 2


def bytes_of(planes):
    return [np.clip(np.rint(c), 0, 255).astype(np.uint8) for c in planes]


def nv12(rgb):
    """Luma and half-size chroma, sited left: 1-2-1 across, the mean of two rows."""
    y, u, v = yuv444(rgb)
    return bytes_of((y, half_height(half_width(u)), half_height(half_width(v))))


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


def bounce(way, room):
    way %= 2 * room
    return way if way < room else 2 * room - way


def paste(planes, block, x, y):
    """Puts an NV12 block at an even place."""
    for p, b, s in zip(planes, block, (1, 2, 2)):
        p[y // s : y // s + b.shape[0], x // s : x // s + b.shape[1]] = b


def mask(*boxes):
    m = np.zeros((H, W), bool)
    for x, y, w, h in boxes:
        m[y : y + h, x : x + w] = True
    return m


# A scene is a pair of functions of the step, 1/120 s of motion: its NV12 picture, and the areas to measure.


def moving_window():
    """The window of tools/hil/DeskMover.cs over the desktop, on the path of its MotionPath."""
    desktop = nv12(background())
    windows = {(px, py): nv12(window(px, py)) for px in (0, 1) for py in (0, 1)}

    def place(step):
        x, y = int(bounce(600 * (step / 120), HW)), int(bounce(400 * (step / 120), HH))
        return x, y, min(x & ~1, W - BW), min(y & ~1, H - BH)

    def picture(step):
        x, y, bx, by = place(step)
        planes = [p.copy() for p in desktop]
        paste(planes, windows[x & 1, y & 1], bx, by)
        return planes

    def areas(step):
        _, _, bx, by = place(step)
        return {"whole": mask((0, 0, W, H)), "text": mask((0, 0, W, HH), (bx, by, BW, BH))}

    return picture, areas


def scroll(speed):
    """A full-screen document, dark text on white beside coloured text on dark, `speed` pixels a second."""
    length = 3720  # of the page, which repeats: a whole number of lines
    image = Image.new("RGB", (W, length), "white")
    d = ImageDraw.Draw(image)
    text(d, (30, 0, HW - 20, length), ["black"], "segoeui.ttf", 4)
    d.rectangle((HW, 0, W, length), fill=(30, 30, 30))
    text(d, (HW + 30, 0, W - 20, length), CODE, "consola.ttf", 5)
    page = [[], [], []]
    for strip in np.split(np.asarray(image), 6):  # the whole page at once takes 1 GB
        y, u, v = yuv444(strip)
        for plane, part in zip(page, (y, half_width(u), half_width(v))):
            plane.append(part.astype(np.float32))
    page = [np.concatenate(p) for p in page]

    def picture(step):
        at = speed * step / 120
        top, part = int(at), np.float32(at - int(at))
        planes = []
        for p in page:
            rows = p[np.arange(top, top + H + 1) % length]
            planes.append((1 - part) * rows[:-1] + part * rows[1:] if part else rows[:-1])
        y, u, v = planes
        return bytes_of((y, half_height(u), half_height(v)))

    return picture, lambda step: {"text": mask((0, 0, W, H))}


VIDEO = (520, 384, 1920, 1080)


def video():
    """The desktop with a 1080p video on it: a slow pan, six things that move fast, new grain in every picture."""
    x0, y0, w, h = VIDEO
    room = 600
    rng = np.random.default_rng(6)

    def scenery(w, h, shapes):
        image = Image.new("RGB", (w, h), (110, 120, 110))
        d = ImageDraw.Draw(image)
        for i in range(shapes):
            x, y, a, b = (int(rng.integers(0, m)) for m in (w, h, 260, 260))
            colour = tuple(int(c) for c in rng.integers(30, 226, 3))
            (d.ellipse if i % 2 else d.rectangle)((x, y, x + a, y + b), fill=colour)
        out = gaussian_filter(np.asarray(image).astype(np.float32), (1, 1, 0))
        for size, gain in ((12, 200), (3, 40), (1, 10)):
            out += gain * gaussian_filter(rng.normal(size=(h, w)).astype(np.float32), size)[..., None]
        return [p.astype(np.float32) for p in nv12(np.clip(out, 0, 255))]

    desktop = nv12(background())
    back = scenery(w + room + 2, h + room + 2, 300)
    things = []
    for size in (180, 220, 260, 300, 340, 380):
        yy, xx = np.mgrid[0:size, 0:size]
        inside = (xx - size / 2) ** 2 + (yy - size / 2) ** 2 < size * size / 4
        speed = rng.integers(4, 8, 2) * 2  # 8 to 14 pixels a picture, each way
        things.append((scenery(size, size, 12), inside, rng.integers(0, 700, 2), speed))
    grain = 2 * rng.normal(size=(h + 400, w + 400)).astype(np.float32)

    def shifted(p, x, y, w, h):
        ix, iy = int(x), int(y)
        fx, fy = np.float32(x - ix), np.float32(y - iy)
        a = p[iy : iy + h + 1, ix : ix + w + 1]
        a = (1 - fy) * a[:-1] + fy * a[1:]
        return (1 - fx) * a[:, :-1] + fx * a[:, 1:]

    def picture(step):
        x, y = bounce(3.3 * step, room), bounce(1.7 * step, room)
        planes = [shifted(p, x / s, y / s, w // s, h // s) for p, s in zip(back, (1, 2, 2))]
        for thing, inside, start, speed in things:
            size = len(inside)
            tx, ty = (int(bounce(a + b * step, m - size)) & ~1 for a, b, m in zip(start, speed, (w, h)))
            for p, t, s in zip(planes, thing, (1, 2, 2)):
                area = p[ty // s : (ty + size) // s, tx // s : (tx + size) // s]
                np.copyto(area, t, where=inside[::s, ::s])
        gx, gy = np.random.default_rng(step).integers(0, 400, 2)
        planes[0] += grain[gy : gy + h, gx : gx + w]
        out = [p.copy() for p in desktop]
        paste(out, bytes_of(planes), x0, y0)
        return out

    areas = {"video": mask(VIDEO), "text beside it": mask((0, 0, W, HH)) & ~mask(VIDEO)}
    return picture, lambda step: areas


SCENES = {
    "window": moving_window,
    "scroll": lambda: scroll(1200),  # 10 pixels a picture
    "scroll-fraction": lambda: scroll(1000),  # 8 1/3 pixels a picture
    "video": video,
}


if __name__ == "__main__":
    rgb = background()
    back = rgb_of(*nv12(rgb))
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
