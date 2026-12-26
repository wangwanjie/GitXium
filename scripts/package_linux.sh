#!/usr/bin/env bash
#
# Builds the Linux x64 AppImage and .deb into build/linux/.
# Usage: scripts/package_linux.sh [--skip-build]
# Needs dpkg-deb, objdump, curl and the libraries listed in packaging/linux/build-deps.txt.

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

TARGET="x86_64-unknown-linux-gnu"
APP_ID="cn.vanjay.GitXium"
OUTPUT_DIR="${ROOT_DIR}/build/linux"
PACKAGING_DIR="${ROOT_DIR}/packaging/linux"
# Both downloads are pinned by checksum: they end up inside the published AppImage
APPIMAGETOOL_URL="https://github.com/AppImage/appimagetool/releases/download/1.9.1/appimagetool-x86_64.AppImage"
APPIMAGETOOL_SHA256="ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0"
RUNTIME_URL="https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64"
RUNTIME_SHA256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"

DO_BUILD=true
if [[ "${1:-}" == "--skip-build" ]]; then
    DO_BUILD=false
elif [[ $# -gt 0 ]]; then
    fail "unknown argument: $1"
fi

require_command curl
require_command dpkg-deb
require_command objdump
VERSION="$(workspace_version)"
if [[ "${DO_BUILD}" == true ]]; then
    release_build "${TARGET}"
else
    assert_no_driver_feature "${TARGET}"
fi
BINARIES="${ROOT_DIR}/target/${TARGET}/release"

rm -rf "${OUTPUT_DIR}"
mkdir -p "${OUTPUT_DIR}"
work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT

# Lays out the files that both package formats share under <prefix>/usr
install_tree() {
    local prefix="$1" size
    install -Dm755 "${BINARIES}/gitxium-app" "${prefix}/usr/bin/gitxium-app"
    install -Dm755 "${BINARIES}/gitxium" "${prefix}/usr/bin/gitxium"
    install -Dm644 "${PACKAGING_DIR}/${APP_ID}.desktop" "${prefix}/usr/share/applications/${APP_ID}.desktop"
    for size in 16 24 32 48 64 128 256 512; do
        install -Dm644 "${ROOT_DIR}/assets/icon/png/${size}.png" \
            "${prefix}/usr/share/icons/hicolor/${size}x${size}/apps/${APP_ID}.png"
    done
    install -Dm644 "${ROOT_DIR}/LICENSE" "${prefix}/usr/share/doc/gitxium/copyright"
}

build_deb() {
    local stage="${work_dir}/deb" output="${OUTPUT_DIR}/GitXium_${VERSION}_linux_x64.deb" installed_size
    install_tree "${stage}"
    installed_size="$(du -sk "${stage}/usr" | awk '{ print $1 }')"
    mkdir -p "${stage}/DEBIAN"
    sed -e "s/@VERSION@/${VERSION}/g" -e "s/@INSTALLED_SIZE@/${installed_size}/g" \
        "${PACKAGING_DIR}/deb-control" >"${stage}/DEBIAN/control"
    dpkg-deb --build --root-owner-group "${stage}" "${output}"
    write_checksum "${output}"
}

download() {
    local url="$1" expected="$2" destination="$3" actual
    curl --fail --location --silent --show-error --retry 3 --output "${destination}" "${url}"
    actual="$(sha256_of "${destination}")"
    if [[ "${actual}" != "${expected}" ]]; then
        fail "checksum mismatch for ${url}: ${actual}"
    fi
}

# Fails when the programs or the bundled libraries need one that is neither bundled nor on every
# desktop: the build machine has it installed, so nothing else would notice before users do.
assert_self_contained() {
    local app_dir="$1" file needed
    for file in "${app_dir}"/usr/bin/* "${app_dir}"/usr/lib/*; do
        while read -r needed; do
            case "${needed}" in
                ld-linux-x86-64.so.2 | libc.so.6 | libm.so.6 | libgcc_s.so.1 | libxcb.so.1) ;;
                *)
                    if [[ ! -e "${app_dir}/usr/lib/${needed}" ]]; then
                        fail "$(basename "${file}") needs ${needed}, which the AppImage does not bundle"
                    fi
                    ;;
            esac
        done < <(objdump -p "${file}" | awk '$1 == "NEEDED" { print $2 }')
    done
}

build_appimage() {
    local app_dir="${work_dir}/GitXium.AppDir" output="${OUTPUT_DIR}/GitXium_${VERSION}_x86_64.AppImage"
    local library
    install_tree "${app_dir}"
    cp "${PACKAGING_DIR}/${APP_ID}.desktop" "${app_dir}/"
    cp "${ROOT_DIR}/assets/icon/png/256.png" "${app_dir}/${APP_ID}.png"

    # Bundle only xkbcommon, which desktops often lack in its x11 flavour, and the libxcb-xkb that
    # this flavour needs. Graphics, font and display server libraries must come from the host or
    # they would not match its drivers.
    mkdir -p "${app_dir}/usr/lib"
    while read -r library; do
        cp -L "${library}" "${app_dir}/usr/lib/"
    done < <(ldd "${BINARIES}/gitxium-app" | awk '/libxkbcommon|libxcb-xkb/ { print $3 }')
    assert_self_contained "${app_dir}"
    # AppRun has to be a script, to point the loader at the bundled copies
    install -m755 "${PACKAGING_DIR}/AppRun" "${app_dir}/AppRun"

    download "${APPIMAGETOOL_URL}" "${APPIMAGETOOL_SHA256}" "${work_dir}/appimagetool"
    download "${RUNTIME_URL}" "${RUNTIME_SHA256}" "${work_dir}/runtime"
    chmod +x "${work_dir}/appimagetool"
    # CI runners have no FUSE, so the tool unpacks itself instead of mounting
    ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "${work_dir}/appimagetool" --no-appstream \
        --runtime-file "${work_dir}/runtime" "${app_dir}" "${output}"
    write_checksum "${output}"
}

build_deb
build_appimage
ls -l "${OUTPUT_DIR}"
