#!/usr/bin/env bash
#
# Regenerates GitXium.icns, gitxium.ico and png/ from icon.svg. The outputs are committed so that
# builds on every platform need no rendering tools. Requires macOS (swift, iconutil) and ImageMagick.

set -euo pipefail

ICON_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Windows and Linux icons are drawn edge to edge, unlike the macOS grid with its 100 unit margin
FLAT_CROP=84

for tool in swift iconutil magick; do
    if ! command -v "${tool}" >/dev/null 2>&1; then
        echo "error: ${tool} not found" >&2
        exit 1
    fi
done

work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT
renderer="${work_dir}/render"
swiftc -O "${ICON_DIR}/render.swift" -o "${renderer}"

iconset="${work_dir}/GitXium.iconset"
mkdir -p "${iconset}" "${ICON_DIR}/png"
for size in 16 32 128 256 512; do
    "${renderer}" "${ICON_DIR}/icon.svg" "${iconset}/icon_${size}x${size}.png" "${size}"
    "${renderer}" "${ICON_DIR}/icon.svg" "${iconset}/icon_${size}x${size}@2x.png" "$((size * 2))"
done
iconutil --convert icns "${iconset}" --output "${ICON_DIR}/GitXium.icns"

for size in 16 24 32 48 64 128 256 512; do
    "${renderer}" "${ICON_DIR}/icon.svg" "${ICON_DIR}/png/${size}.png" "${size}" "${FLAT_CROP}"
done
ico_inputs=()
for size in 16 24 32 48 64 128 256; do
    ico_inputs+=("${ICON_DIR}/png/${size}.png")
done
magick "${ico_inputs[@]}" "${ICON_DIR}/gitxium.ico"

echo "icons written to ${ICON_DIR}"
