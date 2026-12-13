"""Wyvern's app icon: the tray's three swept feathers, in the UI's amber, on its dark
ground. Writes the PNG sizes an .iconset needs into the folder given."""
import sys
from pathlib import Path
from PIL import Image, ImageDraw

def draw(n):
    big = n * 4  # drawn large, then scaled down for smooth edges
    im = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    m = big * 0.1
    d.rounded_rectangle([m, m, big - m, big - m], radius=big * 0.18, fill=(20, 22, 26, 255))
    amber = (224, 162, 58, 255)
    inner, size = big * 0.22, big * 0.56

    def at(fx, fy):
        return (inner + fx * size, inner + fy * size)

    # the same shapes as the tray icon (tray.rs), as polygons
    for k in range(3):
        o = k * 0.22
        x0, x1 = 0.1, 0.92 - o * 0.6
        top = lambda fx: 0.12 + o + (fx - 0.1) * 0.55
        d.polygon([at(x0, top(x0)), at(x1, top(x1)), at(x1, top(x1) + 0.14), at(x0, top(x0) + 0.14)], fill=amber)
    d.rectangle([*at(0.08, 0.12), *at(0.2, 0.9)], fill=amber)
    return im.resize((n, n), Image.LANCZOS)

out = Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)
for s in (16, 32, 128, 256, 512):
    draw(s).save(out / f"icon_{s}x{s}.png")
    draw(s * 2).save(out / f"icon_{s}x{s}@2x.png")
