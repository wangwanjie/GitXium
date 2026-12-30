#!/usr/bin/env bash
#
# Builds GitXium.app per architecture, signs it from the inside out, packs it into a DMG and
# notarizes and staples the DMG.
#
# Usage:
#   scripts/build_dmg.sh [--arch arm64|x86_64]... [--keychain-profile PROFILE]
#                        [--no-notarize | --sign-only] [--build-only | --skip-build]
#
#   --arch ARCH               build only this architecture, repeatable; default is both
#   --keychain-profile NAME   notarytool keychain profile, default vanjay_mac_stapler
#   --no-notarize             ad-hoc signature, no notarization (test builds)
#   --sign-only               Developer ID signature and strict verification, no notarization
#   --build-only              compile and stop, so that CI can keep the signing secrets out of the build
#   --skip-build              package the binaries already in target/
#
# With GITXIUM_NOTARY_KEY (path of an App Store Connect .p8 key), GITXIUM_NOTARY_KEY_ID and
# GITXIUM_NOTARY_ISSUER_ID set, notarytool uses that key instead of the keychain profile.
#
# Output: build/dmg/GitXium_<version>_macos_<arch>[-unsigned|-unnotarized].dmg plus .sha256.
# Only the notarized file has no suffix, so a test build can never be mistaken for a release.

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

APP_NAME="GitXium"
BUNDLE_ID="cn.vanjay.GitXium"
KEYCHAIN_PROFILE="vanjay_mac_stapler"
BUILD_DIR="${ROOT_DIR}/build"
DMG_DIR="${BUILD_DIR}/dmg"
PACKAGING_DIR="${ROOT_DIR}/packaging/macos"
ENTITLEMENTS="${PACKAGING_DIR}/entitlements.plist"
export MACOSX_DEPLOYMENT_TARGET="12.0"

SIGN_MODE="notarize"
DO_BUILD=true
DO_PACKAGE=true
ARCHS=()

usage() {
    sed -n '3,22p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --arch)
            ARCHS+=("${2:?--arch needs a value}")
            shift 2
            ;;
        --keychain-profile)
            KEYCHAIN_PROFILE="${2:?--keychain-profile needs a value}"
            shift 2
            ;;
        --no-notarize)
            SIGN_MODE="adhoc"
            shift
            ;;
        --sign-only)
            SIGN_MODE="sign-only"
            shift
            ;;
        --build-only)
            DO_PACKAGE=false
            shift
            ;;
        --skip-build)
            DO_BUILD=false
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            fail "unknown argument: $1"
            ;;
    esac
done

if [[ "${DO_BUILD}" == false && "${DO_PACKAGE}" == false ]]; then
    fail "--build-only and --skip-build exclude each other"
fi
if [[ ${#ARCHS[@]} -eq 0 ]]; then
    ARCHS=(arm64 x86_64)
fi

target_of() {
    case "$1" in
        arm64)
            echo "aarch64-apple-darwin"
            ;;
        x86_64)
            echo "x86_64-apple-darwin"
            ;;
        *)
            fail "unsupported architecture $1 (arm64 or x86_64)"
            ;;
    esac
}

# The keychain also holds Developer ID certificates of other companies, so match the team ID
# exactly and never fall back to "the first one"
find_identity() {
    security find-identity -v -p codesigning \
        | grep "\"Developer ID Application: .*(${TEAM_ID})\"" \
        | awk 'NR == 1 { print $2 }'
}

# codesign --timestamp talks to Apple's timestamp server, which fails now and then
codesign_with_retry() {
    local attempt output
    for attempt in 1 2 3 4 5; do
        if output="$(codesign "$@" 2>&1)"; then
            return 0
        fi
        echo "${output}" >&2
        if ! grep -q "timestamp service is not available" <<<"${output}"; then
            return 1
        fi
        sleep "$((attempt * 3))"
    done
    return 1
}

sign() {
    if [[ "${SIGN_MODE}" == "adhoc" ]]; then
        codesign --force --sign - --options runtime "$@"
    else
        codesign_with_retry --force --sign "${IDENTITY}" --timestamp --options runtime "$@"
    fi
}

verify_developer_id() {
    local path="$1" info
    # Capture first: piping into grep -q can kill codesign with SIGPIPE and fail under pipefail
    info="$(codesign -dv --verbose=4 "${path}" 2>&1)"
    if ! grep -q "^Authority=Developer ID Application: .*(${TEAM_ID})$" <<<"${info}"; then
        fail "${path} is not signed with the Developer ID of team ${TEAM_ID}"
    fi
    if ! grep -q "^TeamIdentifier=${TEAM_ID}$" <<<"${info}"; then
        fail "${path} has the wrong TeamIdentifier"
    fi
    if ! grep -q "^Timestamp=" <<<"${info}"; then
        fail "${path} has no secure timestamp"
    fi
    if ! grep -q "flags=.*(runtime)" <<<"${info}"; then
        fail "${path} does not use the Hardened Runtime"
    fi
}

assemble_app() {
    local app="$1" target="$2" binaries="${ROOT_DIR}/target/$2/release"
    if [[ ! -x "${binaries}/gitxium-app" || ! -x "${binaries}/gitxium" ]]; then
        fail "no release binaries for ${target}; run without --skip-build"
    fi
    rm -rf "${app}"
    mkdir -p "${app}/Contents/MacOS" "${app}/Contents/Helpers" "${app}/Contents/Resources"
    cp "${binaries}/gitxium-app" "${app}/Contents/MacOS/${APP_NAME}"
    # The CLI cannot sit in MacOS/: "gitxium" and "GitXium" collide on a case insensitive volume
    cp "${binaries}/gitxium" "${app}/Contents/Helpers/gitxium"
    cp "${ROOT_DIR}/assets/icon/GitXium.icns" "${app}/Contents/Resources/GitXium.icns"
    cp "${ROOT_DIR}/LICENSE" "${app}/Contents/Resources/LICENSE"
    sed -e "s/@VERSION@/${VERSION}/g" -e "s/@BUNDLE_ID@/${BUNDLE_ID}/g" \
        -e "s/@MINIMUM_SYSTEM@/${MACOSX_DEPLOYMENT_TARGET}/g" \
        "${PACKAGING_DIR}/Info.plist" >"${app}/Contents/Info.plist"
    plutil -lint -s "${app}/Contents/Info.plist"
    printf 'APPL????' >"${app}/Contents/PkgInfo"
}

sign_app() {
    local app="$1"
    # Inside out: sealing the bundle records the signature of the nested code
    sign --identifier "${BUNDLE_ID}.cli" "${app}/Contents/Helpers/gitxium"
    sign --entitlements "${ENTITLEMENTS}" "${app}"
    if [[ "${SIGN_MODE}" != "adhoc" ]]; then
        verify_developer_id "${app}/Contents/Helpers/gitxium"
        verify_developer_id "${app}"
    fi
    codesign --verify --deep --strict --verbose=2 "${app}"
}

make_dmg() {
    local app="$1" dmg="$2" attempt
    # Finder may not answer in time on a freshly started CI machine
    for attempt in 1 2 3; do
        if "${SCRIPTS_DIR}/create_pretty_dmg.sh" --app-path "${app}" \
            --dmg-name "$(basename "${dmg}" .dmg)" --output-dir "$(dirname "${dmg}")" \
            && [[ -f "${dmg}" ]]; then
            return 0
        fi
        echo "creating the DMG failed, attempt ${attempt} of 3" >&2
        sleep 5
    done
    fail "${dmg} was not created"
}

notarize() {
    local dmg="$1" output id
    output="$(xcrun notarytool submit "${dmg}" "${NOTARY_AUTH[@]}" --wait 2>&1)" || true
    echo "${output}"
    if ! grep -q "status: Accepted" <<<"${output}"; then
        id="$(awk '$1 == "id:" { print $2; exit }' <<<"${output}")"
        if [[ -n "${id}" ]]; then
            xcrun notarytool log "${id}" "${NOTARY_AUTH[@]}" >&2 || true
        fi
        fail "notarization failed"
    fi
    xcrun stapler staple "${dmg}"
    xcrun stapler validate "${dmg}"
    spctl -a -t open --context context:primary-signature -vv "${dmg}"
}

build_arch() {
    local arch="$1" target app suffix="" dmg
    target="$(target_of "${arch}")"
    app="${BUILD_DIR}/macos-${arch}/${APP_NAME}.app"
    echo "========== ${arch} =========="
    if [[ "${DO_BUILD}" == true ]]; then
        release_build "${target}"
    else
        assert_no_driver_feature "${target}"
    fi
    assemble_app "${app}" "${target}"
    sign_app "${app}"

    case "${SIGN_MODE}" in
        adhoc)
            suffix="-unsigned"
            ;;
        sign-only)
            suffix="-unnotarized"
            ;;
    esac
    dmg="${DMG_DIR}/${APP_NAME}_${VERSION}_macos_${arch}${suffix}.dmg"
    mkdir -p "${DMG_DIR}"
    rm -f "${dmg}" "${dmg}.sha256"
    make_dmg "${app}" "${dmg}"
    if [[ "${SIGN_MODE}" != "adhoc" ]]; then
        codesign_with_retry --force --sign "${IDENTITY}" --timestamp "${dmg}"
        codesign --verify --strict "${dmg}"
    fi
    if [[ "${SIGN_MODE}" == "notarize" ]]; then
        notarize "${dmg}"
    fi
    write_checksum "${dmg}"
    echo "created ${dmg} ($(du -h "${dmg}" | awk '{ print $1 }'))"
}

for command in cargo codesign hdiutil plutil; do
    require_command "${command}"
done
for arch in "${ARCHS[@]}"; do
    target_of "${arch}" >/dev/null
done

VERSION="$(workspace_version)"
if [[ "${DO_PACKAGE}" == false ]]; then
    for arch in "${ARCHS[@]}"; do
        release_build "$(target_of "${arch}")"
    done
    exit 0
fi

IDENTITY=""
if [[ "${SIGN_MODE}" != "adhoc" ]]; then
    IDENTITY="$(find_identity || true)"
    if [[ -z "${IDENTITY}" ]]; then
        fail "no Developer ID Application identity for team ${TEAM_ID} in the keychain"
    fi
fi
if [[ "${SIGN_MODE}" == "notarize" ]]; then
    if [[ -n "${GITXIUM_NOTARY_KEY:-}" ]]; then
        NOTARY_AUTH=(--key "${GITXIUM_NOTARY_KEY}"
            --key-id "${GITXIUM_NOTARY_KEY_ID:?GITXIUM_NOTARY_KEY_ID is not set}"
            --issuer "${GITXIUM_NOTARY_ISSUER_ID:?GITXIUM_NOTARY_ISSUER_ID is not set}")
    else
        NOTARY_AUTH=(--keychain-profile "${KEYCHAIN_PROFILE}")
    fi
    if ! xcrun notarytool history "${NOTARY_AUTH[@]}" >/dev/null; then
        fail "the notarytool credentials are not usable"
    fi
fi

echo "version ${VERSION}, architectures ${ARCHS[*]}, mode ${SIGN_MODE}"
for arch in "${ARCHS[@]}"; do
    build_arch "${arch}"
done
