#!/usr/bin/env bash
# Regenerate resources/AppIcon.icns from app-icon.png.
#
# cargo-bundle can build an .icns from PNGs itself, but only from sizes it can
# map to an ICNS type, and `icon` does not accept globs - so we ship the .icns
# and rebuild it here whenever the artwork changes.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="${1:-$ROOT/app-icon.png}"
OUT="$ROOT/resources/AppIcon.icns"

if [[ ! -f "$SRC" ]]; then
    echo "missing source icon: $SRC" >&2
    exit 1
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
SET="$WORK/AppIcon.iconset"
mkdir -p "$SET"

for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$SRC" --out "$SET/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" "$SRC" --out "$SET/icon_${size}x${size}@2x.png" >/dev/null
done

mkdir -p "$(dirname "$OUT")"
iconutil -c icns "$SET" -o "$OUT"
echo "wrote ${OUT#"$ROOT"/}"
