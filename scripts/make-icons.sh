#!/bin/sh
# Regenerate the committed application icons from assets/logo/rowglide.svg.
# Requires macOS (iconutil), rsvg-convert (librsvg) and ImageMagick 7 (magick).
# Outputs: assets/icons/RowGlide.icns for the macOS bundle and
# assets/icons/rowglide.ico, embedded in the Windows executable by build.rs.
set -eu
cd "$(dirname "$0")/.."
logo="assets/logo/rowglide.svg"
out="assets/icons"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM
mkdir -p "$out"

# macOS icons keep the tile inside Apple's 824/1024 grid so the Dock sizes it like
# other apps; the logo's own content (everything inside the root <svg>) is reused.
content=$(sed -e 's/^<svg[^>]*>//' -e 's/<\/svg>$//' -e 's/<title>[^<]*<\/title>//' "$logo")
cat > "$work/macos.svg" <<SVG
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024"><svg x="100" y="100" width="824" height="824" viewBox="0 0 120 120">$content</svg></svg>
SVG
iconset="$work/RowGlide.iconset"
mkdir "$iconset"
for size in 16 32 128 256 512; do
    rsvg-convert -w "$size" -h "$size" "$work/macos.svg" -o "$iconset/icon_${size}x${size}.png"
    double=$((size * 2))
    rsvg-convert -w "$double" -h "$double" "$work/macos.svg" -o "$iconset/icon_${size}x${size}@2x.png"
done
iconutil -c icns "$iconset" -o "$out/RowGlide.icns"

# Windows icons fill their square; each size is rendered from the vector source.
pngs=""
for size in 16 20 24 32 40 48 64 256; do
    rsvg-convert -w "$size" -h "$size" "$logo" -o "$work/win-$size.png"
    pngs="$pngs $work/win-$size.png"
done
# shellcheck disable=SC2086 # Word splitting passes each rendered size.
magick $pngs "$out/rowglide.ico"
printf '%s\n' "Wrote $out/RowGlide.icns and $out/rowglide.ico"
