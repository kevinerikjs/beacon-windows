#!/usr/bin/env python3
"""Makes the Microsoft Store logo images in packaging/Assets from Beam's 1024 px app icon.

    python3 packaging/make-assets.py [path/to/full-icon.png]

The default source is Beacon for Mac's icon (beam.icon/Assets/full-icon.png in the
beam-macos checkout next to this repo), the same one apps/beacon/assets/beacon.ico came from.
Needs Pillow. The images are committed, so a package build doesn't need this.
"""
import sys
from pathlib import Path
from PIL import Image

HERE = Path(__file__).resolve().parent
DEFAULT = HERE.parent.parent / "beam-macos" / "beam.icon" / "Assets" / "full-icon.png"
OUT = HERE / "Assets"

# The icon is its own rounded tile with transparent corners, so every image is "unplated":
# the icon on a transparent background, with the padding Windows' design guidance asks for.
# (name, width, height, icon share of the shorter side)
LOGOS = [
    ("StoreLogo", 50, 50, 1.0),
    ("Square44x44Logo", 44, 44, 1.0),
    ("Square71x71Logo", 71, 71, 0.72),
    ("Square150x150Logo", 150, 150, 0.6),
    ("Wide310x150Logo", 310, 150, 0.6),
    ("Square310x310Logo", 310, 310, 0.55),
    ("SplashScreen", 620, 300, 0.5),
]
SCALES = [100, 125, 150, 200, 400]
# Taskbar, Start list and File Explorer sizes for Square44x44Logo.
TARGET_SIZES = [16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256]


def place(icon: Image.Image, w: int, h: int, share: float) -> Image.Image:
    side = max(1, round(min(w, h) * share))
    canvas = Image.new("RGBA", (w, h), (0, 0, 0, 0))
    canvas.alpha_composite(icon.resize((side, side), Image.LANCZOS), ((w - side) // 2, (h - side) // 2))
    return canvas


def main() -> None:
    src = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT
    icon = Image.open(src).convert("RGBA")
    OUT.mkdir(exist_ok=True)
    for old in OUT.glob("*.png"):
        old.unlink()
    for name, w, h, share in LOGOS:
        for scale in SCALES:
            sw, sh = round(w * scale / 100), round(h * scale / 100)
            place(icon, sw, sh, share).save(OUT / f"{name}.scale-{scale}.png", optimize=True)
    for size in TARGET_SIZES:
        img = place(icon, size, size, 1.0)
        img.save(OUT / f"Square44x44Logo.targetsize-{size}.png", optimize=True)
        img.save(OUT / f"Square44x44Logo.targetsize-{size}_altform-unplated.png", optimize=True)
        img.save(OUT / f"Square44x44Logo.targetsize-{size}_altform-lightunplated.png", optimize=True)
    print(f"{len(list(OUT.glob('*.png')))} images in {OUT}")


if __name__ == "__main__":
    main()
