"""Makes Wyvern's icons from its logo. The vectors (wyvern-logo.svg, wyvern-mark.svg) are
the source; run this after changing either, and commit what it writes:

  mark-1024.png        the mark's line art in white, for icons 64 px and larger
  silhouette-1024.png  the mark filled in, in white, for icons smaller than that, where
                       its lines run together
  tray-mac.rgba        44x44 black silhouette: macOS recolours it for the menu bar
  tray-win.rgba        32x32 small app icon: shown as it is in the Windows tray
  wyvern-logo.png      the whole logo, 1024 px, for the README
  static/favicon.png   the browser tab's icon (64 px, the filled mark)
  static/mark.png      the filled mark, 96 px wide, beside the name in the page's sidebar

Needs rsvg-convert, Pillow, numpy and scipy. The builds need only Pillow: they read the
PNGs this writes (see packaging/macos/icon.py)."""
import subprocess
import sys
from pathlib import Path

import numpy as np
from PIL import Image
from scipy import ndimage

HERE = Path(__file__).resolve().parent
TRAY = HERE.parents[1] / "crates" / "wyvern" / "src" / "tray"
STATIC = HERE.parents[1] / "crates" / "wyvern" / "static"
NAVY = (16, 33, 50, 255)


def render(svg, width):
    png = subprocess.run(["rsvg-convert", "-w", str(width), str(svg)], check=True, capture_output=True).stdout
    from io import BytesIO
    return Image.open(BytesIO(png)).convert("RGBA")


def white(alpha):
    im = Image.new("RGBA", alpha.size, (255, 255, 255, 0))
    im.putalpha(alpha)
    return im


def square(im, n, fill=0.92):
    """im centred on a clear n x n square, its longer side `fill` of the square"""
    s = fill * n / max(im.size)
    im = im.resize((round(im.width * s), round(im.height * s)), Image.LANCZOS)
    out = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    out.alpha_composite(im, ((n - im.width) // 2, (n - im.height) // 2))
    return out


def main():
    mark = render(HERE / "wyvern-mark.svg", 2048)
    ink = mark.getchannel("A")
    white(ink).resize((1024, round(1024 * ink.height / ink.width)), Image.LANCZOS).save(HERE / "mark-1024.png")
    # filled: every enclosed space closed up, so the shape survives at a few pixels
    solid = ndimage.binary_fill_holes(np.array(ink) > 127)
    sil = white(Image.fromarray((solid * 255).astype("uint8")))
    sil.resize((1024, round(1024 * sil.height / sil.width)), Image.LANCZOS).save(HERE / "silhouette-1024.png")

    sys.path.insert(0, str(HERE.parent / "macos"))
    from icon import app_icon  # the one drawing of the app icon, shared with the builds

    TRAY.mkdir(parents=True, exist_ok=True)
    mac = square(sil, 44)
    black = Image.new("RGBA", mac.size, (0, 0, 0, 0))
    black.putalpha(mac.getchannel("A"))
    (TRAY / "tray-mac.rgba").write_bytes(black.tobytes())
    (TRAY / "tray-win.rgba").write_bytes(app_icon(32).tobytes())

    app_icon(64, small=True).save(STATIC / "favicon.png")
    sil.resize((96, round(96 * sil.height / sil.width)), Image.LANCZOS).save(STATIC / "mark.png")

    logo = render(HERE / "wyvern-logo.svg", 1024)
    bg = Image.new("RGBA", logo.size, (255, 255, 255, 255))
    bg.alpha_composite(logo)
    bg.convert("RGB").save(HERE / "wyvern-logo.png")


if __name__ == "__main__":
    main()
