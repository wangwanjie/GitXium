#!/usr/bin/env bash
#
# Builds the Windows x64 installer and portable zip into build/windows/. Run it in Git Bash.
# Usage: scripts/package_windows.sh [--skip-build]
# Needs Inno Setup 6 (ISCC.exe) and 7-Zip.

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

TARGET="x86_64-pc-windows-msvc"
OUTPUT_DIR="${ROOT_DIR}/build/windows"
STAGE_DIR="${OUTPUT_DIR}/stage/GitXium"

DO_BUILD=true
if [[ "${1:-}" == "--skip-build" ]]; then
    DO_BUILD=false
elif [[ $# -gt 0 ]]; then
    fail "unknown argument: $1"
fi

find_iscc() {
    local candidate
    for candidate in "$(command -v iscc || true)" \
        "/c/Program Files (x86)/Inno Setup 6/ISCC.exe" \
        "/c/Program Files/Inno Setup 6/ISCC.exe"; do
        if [[ -n "${candidate}" && -x "${candidate}" ]]; then
            echo "${candidate}"
            return 0
        fi
    done
    return 1
}

require_command 7z
require_command cygpath
ISCC="$(find_iscc)" || fail "Inno Setup 6 (ISCC.exe) not found"
VERSION="$(workspace_version)"
if [[ "${DO_BUILD}" == true ]]; then
    release_build "${TARGET}"
else
    assert_no_driver_feature "${TARGET}"
fi
BINARIES="${ROOT_DIR}/target/${TARGET}/release"

rm -rf "${OUTPUT_DIR}"
mkdir -p "${STAGE_DIR}/cli"
cp "${BINARIES}/gitxium-app.exe" "${STAGE_DIR}/GitXium.exe"
# Windows file names are case insensitive, so the CLI needs its own folder (the one added to PATH)
cp "${BINARIES}/gitxium.exe" "${STAGE_DIR}/cli/gitxium.exe"
cp "${ROOT_DIR}/LICENSE" "${STAGE_DIR}/LICENSE.txt"

portable="${OUTPUT_DIR}/GitXium_${VERSION}_windows_x64_portable.zip"
(cd "${OUTPUT_DIR}/stage" && 7z a -tzip -bso0 -bsp0 "$(cygpath -w "${portable}")" GitXium)
write_checksum "${portable}"

# MSYS would rewrite the /D switches into paths without this
MSYS2_ARG_CONV_EXCL='*' "${ISCC}" /Qp \
    "/DAppVersion=${VERSION}" \
    "/DStageDir=$(cygpath -w "${STAGE_DIR}")" \
    "/DOutputDir=$(cygpath -w "${OUTPUT_DIR}")" \
    "/DIconFile=$(cygpath -w "${ROOT_DIR}/assets/icon/gitxium.ico")" \
    "$(cygpath -w "${ROOT_DIR}/packaging/windows/gitxium.iss")"
write_checksum "${OUTPUT_DIR}/GitXium_${VERSION}_windows_x64_setup.exe"
rm -rf "${OUTPUT_DIR}/stage"
ls -l "${OUTPUT_DIR}"
