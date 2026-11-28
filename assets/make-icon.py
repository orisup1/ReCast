#!/usr/bin/env python3
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

try:
    import cairosvg
except ImportError:
    print("cairosvg required", file=sys.stderr)
    sys.exit(2)

from PIL import Image

# banner-logo.svg is the current mark; recast-icon.svg's thin tilted arrows
# collapse into a blue square at 32px. Keep this in sync with make-icon.sh.
assets = Path(__file__).resolve().parent
with TemporaryDirectory(dir=assets, prefix=".recast-icon.") as directory:
    stage = Path(directory)
    cairosvg.svg2png(
        url=str(assets / "banner-logo.svg"),
        write_to=str(stage / "tray-icon.png"),
        output_width=32,
        output_height=32,
    )
    for source, raw in [(stage / "tray-icon.png", "tray-icon.rgba"),
                        (assets / "icons/template-32.png", "tray-template.rgba")]:
        with Image.open(source) as image:
            if image.size != (32, 32):
                raise SystemExit(f"Expected a 32x32 image in {source}.")
            (stage / raw).write_bytes(image.convert("RGBA").tobytes())
    for name in ("tray-icon.png", "tray-icon.rgba", "tray-template.rgba"):
        (stage / name).replace(assets / name)
print("Created 32x32 tray icon and template.")
