#!/bin/sh
set -eu
CDPATH= cd "$(dirname "$0")"

# Create correct 32x32 raw RGBA for tray-icon.rgba from the current logo.
# Source is banner-logo.svg — the newest keycap+loop mark, whose thicker strokes
# stay legible at 32px (recast-icon.svg's thin, tilted arrows collapse into a
# featureless blue square at tray size). rsvg-convert renders the SVG far more
# faithfully than ImageMagick's built-in SVG rasterizer, so go via a PNG.
stage=$(mktemp -d .recast-icon.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
trap 'exit 1' HUP INT TERM
rsvg-convert -w 32 -h 32 banner-logo.svg -o "$stage/tray-icon.png"
convert "$stage/tray-icon.png" -depth 8 "RGBA:$stage/tray-icon.rgba"
if [ "$(convert icons/template-32.png -format '%wx%h' info:)" != 32x32 ]; then
  echo "Expected a 32x32 image in icons/template-32.png." >&2
  exit 1
fi
convert icons/template-32.png -depth 8 "RGBA:$stage/tray-template.rgba"
for asset in tray-icon.rgba tray-template.rgba; do
  if [ "$(wc -c < "$stage/$asset" | tr -d '[:space:]')" != 4096 ]; then
    echo "Expected 4096 bytes of RGBA data in $asset." >&2
    exit 1
  fi
done
for asset in tray-icon.png tray-icon.rgba tray-template.rgba; do
  mv -f "$stage/$asset" "$asset"
done
echo "Created 32x32 tray icon and template."
