#!/usr/bin/env bash
# Helpers shared by the packaging scripts. Source this file; do not run it.

SCRIPTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPTS_DIR}/.." && pwd)"
export SCRIPTS_DIR ROOT_DIR

# Apple developer team that signs the macOS packages
TEAM_ID="${GITXIUM_TEAM_ID:-X6B6C6U6QV}"
export TEAM_ID

fail() {
    echo "error: $*" >&2
    exit 1
}

require_command() {
    if ! command -v "$1" >/dev/null 2>&1; then
        fail "$1 not found"
    fi
}

# The version lives in [workspace.package]; every crate inherits it
workspace_version() {
    local version
    version="$(awk '
        /^\[/ { inside = ($0 == "[workspace.package]") }
        inside && $1 == "version" { gsub(/"/, "", $3); print $3; exit }
    ' "${ROOT_DIR}/Cargo.toml")"
    if [[ -z "${version}" ]]; then
        fail "cannot read the version from Cargo.toml"
    fi
    echo "${version}"
}

# Refuses to package a build in which the `driver` feature (scripted window control) is enabled.
# Takes the same target triple as the build so that platform specific edges are resolved.
assert_no_driver_feature() {
    local target="$1" tree
    tree="$(cd "${ROOT_DIR}" && cargo tree --locked --target "${target}" \
        -p gitxium-app -p gitxium-cli -e normal,build,features)" || fail "cargo tree failed"
    if grep -qE '(gitxium-app|gpui-kit) feature "driver(-in-release)?"' <<<"${tree}"; then
        fail "the release build would enable the driver feature"
    fi
}

# Refuses to package a build that looks for updates anywhere but at the project's own releases
assert_official_updates() {
    if [[ -n "${GITXIUM_UPDATE_BASE:-}" || -n "${GITXIUM_UPDATE_KEY:-}" ]]; then
        if [[ "${GITXIUM_UPDATE_TRIAL:-}" != "yes" ]]; then
            fail "GITXIUM_UPDATE_BASE or GITXIUM_UPDATE_KEY is set; a release must use the official ones"
        fi
        echo "warning: trial build with another source of updates, never publish it" >&2
    fi
}

release_build() {
    local target="$1"
    assert_official_updates
    assert_no_driver_feature "${target}"
    (cd "${ROOT_DIR}" && cargo build --release --locked --target "${target}" -p gitxium-app -p gitxium-cli)
}

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{ print $1 }'
    else
        shasum -a 256 "$1" | awk '{ print $1 }'
    fi
}

# Writes <file>.sha256 next to the file, in the format `sha256sum -c` accepts
write_checksum() {
    local path="$1" checksum
    checksum="$(sha256_of "${path}")"
    printf '%s  %s\n' "${checksum}" "$(basename "${path}")" >"${path}.sha256"
}

# Creates a keychain that holds only the given certificate, usable by codesign without a prompt.
# The keychain search list is left alone; the caller decides whether to add the keychain to it.
import_signing_certificate() {
    local keychain="$1" keychain_password="$2" certificate="$3" certificate_password="$4"
    security create-keychain -p "${keychain_password}" "${keychain}"
    # Lock only after six hours: the default of five minutes is shorter than a notarization
    security set-keychain-settings -lut 21600 "${keychain}"
    security unlock-keychain -p "${keychain_password}" "${keychain}"
    security import "${certificate}" -f pkcs12 -k "${keychain}" -P "${certificate_password}" \
        -T /usr/bin/codesign >/dev/null
    security set-key-partition-list -S apple-tool:,apple: -s -k "${keychain_password}" \
        "${keychain}" >/dev/null
}
