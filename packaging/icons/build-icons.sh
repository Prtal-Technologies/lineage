#!/usr/bin/env bash
# Regenerates the Lineage icon assets from lineage.svg:
#   lineage-256.png  embedded in the binary as the window/dock icon
#   lineage-512.png  Linux desktop icon (hicolor 512x512)
#   lineage.icns     macOS bundle icon (needs macOS `iconutil`)
#
# Needs an SVG rasterizer: `resvg` (cargo install resvg) or `rsvg-convert`.
# Set RENDER="<cmd> {in} {size} {out}" to use another one.
set -euo pipefail
cd "$(dirname "$0")"

render() { # in size out
  if [ -n "${RENDER:-}" ]; then
    cmd="${RENDER//\{in\}/$1}"; cmd="${cmd//\{size\}/$2}"; cmd="${cmd//\{out\}/$3}"
    eval "$cmd"
  elif command -v resvg >/dev/null 2>&1; then
    resvg -w "$2" -h "$2" "$1" "$3"
  elif command -v rsvg-convert >/dev/null 2>&1; then
    rsvg-convert -w "$2" -h "$2" -o "$3" "$1"
  else
    echo "error: install resvg or rsvg-convert, or set RENDER" >&2
    exit 1
  fi
}

render lineage.svg 256 lineage-256.png
render lineage.svg 512 lineage-512.png

if command -v iconutil >/dev/null 2>&1; then
  set_dir="$(mktemp -d)/lineage.iconset"
  mkdir -p "$set_dir"
  for s in 16 32 128 256 512; do
    render lineage.svg "$s" "$set_dir/icon_${s}x${s}.png"
    render lineage.svg "$((s * 2))" "$set_dir/icon_${s}x${s}@2x.png"
  done
  iconutil -c icns -o lineage.icns "$set_dir"
  rm -rf "$(dirname "$set_dir")"
else
  echo "note: iconutil not found (macOS only); lineage.icns left unchanged" >&2
fi
