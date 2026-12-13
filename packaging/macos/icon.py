"""Wyvern's app icon: the logo's mark in white on its navy, on a rounded square. Writes
the PNG sizes an .iconset needs into the folder given. The mark comes from
packaging/branding (made from the logo's vectors by make.py there): its line art for
large sizes, filled in for small ones, where the lines would run together."""
import sys
from pathlib import Path
from PIL import Image, ImageDraw

BRANDING = Path(__file__).resolve().parents[1] / "branding"
NAVY = (16, 33, 50, 255)


def app_icon(n, small=None):
    big = 1024
    im = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    m = big * 0.1
    d.rounded_rectangle([m, m, big - m, big - m], radius=big * 0.18, fill=NAVY)
    small = n < 64 if small is None else small
    mark = Image.open(BRANDING / ("silhouette-1024.png" if small else "mark-1024.png")).convert("RGBA")
    w = int(big * (0.7 if small else 0.64))
    h = round(mark.height * w / mark.width)
    im.alpha_composite(mark.resize((w, h), Image.LANCZOS), ((big - w) // 2, (big - h) // 2))
    return im.resize((n, n), Image.LANCZOS)


if __name__ == "__main__":
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    for s in (16, 32, 128, 256, 512):
        app_icon(s).save(out / f"icon_{s}x{s}.png")
        app_icon(s * 2).save(out / f"icon_{s}x{s}@2x.png")
