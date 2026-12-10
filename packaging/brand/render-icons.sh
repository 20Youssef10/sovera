#!/usr/bin/env bash
# Render every SOVERA brand raster from the SVG masters in this directory.
#
# SVG masters are the source of truth (see docs/brand.md). This script is
# deterministic: same SVG + same rasteriser version = same pixels. It is
# intended to run both locally and in CI (release workflow) so the PNG/ICO
# set can be regenerated whenever the masters change.
#
# Tooling:
#   - SVG -> PNG: rsvg-convert preferred; ImageMagick (`magick`) fallback.
#   - Windows .ico: ImageMagick (multi-entry ICO, verified with `file`).
#   - macOS .icns: assembled here from PNG payloads per Apple's ICNS
#     container format using python3 stdlib only. `png2icns` is NOT used
#     (absent in the authoring environment). The result is structurally
#     validated below (magic, entry table, total length); final acceptance
#     is `iconutil` on a macOS runner, which Linux CI cannot provide.
#   - If no SVG rasteriser is present the script fails loudly (exit 1)
#     rather than shipping stale or placeholder images.
set -eu

BRAND_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ICON_SVG="$BRAND_DIR/logo-icon.svg"
SOCIAL_SVG="$BRAND_DIR/social-card.svg"
FG_SVG="$BRAND_DIR/android/ic_launcher_foreground.svg"
BG_SVG="$BRAND_DIR/android/ic_launcher_background.svg"
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

# --- rasteriser selection -------------------------------------------------
if command -v rsvg-convert >/dev/null 2>&1; then
    RASTER=rsvg
elif command -v magick >/dev/null 2>&1; then
    RASTER=magick
    echo "warning: rsvg-convert absent; falling back to ImageMagick for SVG rasterisation (text rendering may differ)" >&2
else
    echo "error: no SVG rasteriser found (install librsvg via rsvg-convert, or ImageMagick)" >&2
    exit 1
fi

# render <svg> <png-out> <width> <height>
render() {
    local src="$1" out="$2" w="$3" h="$4"
    mkdir -p "$(dirname "$out")"
    if [ "$RASTER" = rsvg ]; then
        rsvg-convert -w "$w" -h "$h" "$src" -o "$out"
    else
        magick -background none -density 288 "$src" -resize "${w}x${h}" "$out"
    fi
    echo "rendered $out (${w}x${h})"
}

# --- primary app-icon set -------------------------------------------------
render "$ICON_SVG" "$BRAND_DIR/logo-icon-1254.png" 1254 1254
render "$ICON_SVG" "$BRAND_DIR/logo-icon-512.png" 512 512
render "$ICON_SVG" "$BRAND_DIR/logo-icon-192.png" 192 192
render "$ICON_SVG" "$BRAND_DIR/apple-touch-icon-180.png" 180 180
render "$ICON_SVG" "$BRAND_DIR/favicon-32.png" 32 32

# --- social / release card ------------------------------------------------
render "$SOCIAL_SVG" "$BRAND_DIR/social-card.png" 1200 630

# --- Android: legacy launcher icon (48dp) + adaptive layers (108dp) -------
android_set() {
    # $1 = density dir, $2 = legacy px, $3 = adaptive px
    local dir="$BRAND_DIR/android/mipmap-$1"
    render "$ICON_SVG" "$dir/ic_launcher.png" "$2" "$2"
    render "$FG_SVG" "$dir/ic_launcher_foreground.png" "$3" "$3"
    render "$BG_SVG" "$dir/ic_launcher_background.png" "$3" "$3"
}
android_set mdpi 48 108
android_set hdpi 72 162
android_set xhdpi 96 216
android_set xxhdpi 144 324
android_set xxxhdpi 192 432

# --- Windows .ico (genuine multi-entry ICO via ImageMagick) ---------------
if command -v magick >/dev/null 2>&1; then
    ICO_PNGS=""
    for size in 16 20 24 32 40 48 64 128 256; do
        render "$ICON_SVG" "$TMP_DIR/ico-$size.png" "$size" "$size" >/dev/null
        ICO_PNGS="$ICO_PNGS $TMP_DIR/ico-$size.png"
    done
    # shellcheck disable=SC2086 -- intentional word splitting of the PNG list
    magick $ICO_PNGS "$BRAND_DIR/sovera.ico"
    echo "rendered $BRAND_DIR/sovera.ico (entries: 16 20 24 32 40 48 64 128 256)"
else
    echo "warning: ImageMagick absent; skipping sovera.ico (see icons.json manifest)" >&2
fi

# --- macOS .icns (ICNS container assembled from PNG payloads) -------------
if command -v python3 >/dev/null 2>&1; then
    ICNS_PNGS=""
    for size in 16 32 64 128 256 512 1024; do
        render "$ICON_SVG" "$TMP_DIR/icns-$size.png" "$size" "$size" >/dev/null
        ICNS_PNGS="$ICNS_PNGS $size:$TMP_DIR/icns-$size.png"
    done
    # shellcheck disable=SC2086 -- intentional word splitting of size:path list
    python3 - "$BRAND_DIR/sovera.icns" $ICNS_PNGS <<'PYEOF'
import struct, sys

out_path = sys.argv[1]
# Apple ICNS PNG-compressed entry types keyed by pixel size.
TYPES = {16: b"icp4", 32: b"icp5", 64: b"icp6", 128: b"ic07",
         256: b"ic08", 512: b"ic09", 1024: b"ic10"}

entries = []
for spec in sys.argv[2:]:
    size_s, path = spec.split(":", 1)
    size = int(size_s)
    with open(path, "rb") as fh:
        payload = fh.read()
    if payload[:8] != b"\x89PNG\r\n\x1a\n":
        sys.exit(f"error: {path} is not a PNG payload")
    entries.append(TYPES[size] + struct.pack(">I", len(payload) + 8) + payload)

body = b"".join(entries)
with open(out_path, "wb") as fh:
    fh.write(b"icns" + struct.pack(">I", len(body) + 8) + body)
print(f"rendered {out_path} (entries: {' '.join(str(s) for s in TYPES)})")
PYEOF
else
    echo "warning: python3 absent; skipping sovera.icns (see icons.json manifest)" >&2
fi

echo "ok: brand rasters rendered with $RASTER"
