"""Draws assets/app.ico (NasLanManager): blue rounded square, white NAS with drive bays,
a cable leaving it. Each size is drawn at 8x and downsampled; small sizes drop details.
Run: python scripts/make-icon.py   (needs Pillow; the .ico is committed, so builds do not)."""
from PIL import Image, ImageDraw
import os, sys

SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
TOP, BOTTOM = (0x3B, 0x9C, 0xF0), (0x0F, 0x5F, 0xB8)
SLOT = (0x16, 0x5E, 0xB0)
LED = (0x3D, 0xD6, 0x8C)


def draw(size):
    s = 8
    n = size * s
    img = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    # Background: vertical gradient clipped to a rounded square.
    grad = Image.new("RGBA", (n, n))
    gd = ImageDraw.Draw(grad)
    for y in range(n):
        t = y / (n - 1)
        c = tuple(round(TOP[i] + (BOTTOM[i] - TOP[i]) * t) for i in range(3))
        gd.line([(0, y), (n, y)], fill=c + (255,))
    mask = Image.new("L", (n, n), 0)
    inset = 0 if size <= 24 else n * 0.04
    ImageDraw.Draw(mask).rounded_rectangle([inset, inset, n - 1 - inset, n - 1 - inset], radius=n * 0.22, fill=255)
    img.paste(grad, (0, 0), mask)

    d = ImageDraw.Draw(img)
    small = size <= 20
    # NAS body.
    x0, x1 = n * (0.25 if small else 0.27), n * (0.75 if small else 0.73)
    y0, y1 = n * (0.17 if small else 0.16), n * (0.66 if small else 0.62)
    d.rounded_rectangle([x0, y0, x1, y1], radius=n * 0.07, fill=(255, 255, 255, 255))
    # Drive bays.
    bays = 2 if size < 48 else 3
    pad = (x1 - x0) * 0.16
    top = y0 + (y1 - y0) * 0.16
    bottom = y1 - (y1 - y0) * (0.30 if not small else 0.22)
    h = (bottom - top) / (bays * 1.6 - 0.6)
    for i in range(bays):
        yy = top + i * h * 1.6
        d.rounded_rectangle([x0 + pad, yy, x1 - pad, yy + h], radius=h * 0.3, fill=SLOT + (255,))
    if not small:
        r = (x1 - x0) * 0.065
        cx, cy = x1 - pad - r, y1 - (y1 - y0) * 0.14
        d.ellipse([cx - r, cy - r, cx + r, cy + r], fill=LED + (255,))
    # Cable from the NAS down to a port.
    w = n * (0.075 if small else 0.06)
    cx = n * 0.5
    d.rectangle([cx - w / 2, y1, cx + w / 2, n * 0.80], fill=(255, 255, 255, 255))
    pw, ph = n * (0.30 if small else 0.26), n * (0.09 if small else 0.08)
    d.rounded_rectangle([cx - pw / 2, n * 0.78, cx + pw / 2, n * 0.78 + ph], radius=ph * 0.3, fill=(255, 255, 255, 255))
    return img.resize((size, size), Image.LANCZOS)


def main():
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    out = os.path.join(root, "assets", "app.ico")
    imgs = [draw(s) for s in SIZES]
    imgs[-1].save(out, format="ICO", sizes=[(s, s) for s in SIZES], append_images=imgs[:-1])
    if "--preview" in sys.argv:
        sheet = Image.new("RGBA", (sum(SIZES) + 10 * len(SIZES), 256), (32, 32, 32, 255))
        x = 0
        for im in imgs:
            sheet.paste(im, (x, 0), im)
            x += im.width + 10
        sheet.save(os.path.join(root, "assets", "icon-preview.png"))
    print(out)


if __name__ == "__main__":
    main()
