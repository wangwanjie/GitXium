#!/usr/bin/env bash
#
# Sets the release version in every place that carries it.
#
#   scripts/bump_version.sh 0.2.0            update Cargo.toml, Cargo.lock and CHANGELOG.md
#   scripts/bump_version.sh --check [TAG]    verify they agree, and that TAG (vX.Y.Z) matches
#
# Packages (Info.plist, installers, deb) read the version from Cargo.toml while building.

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

CHANGELOG="${ROOT_DIR}/CHANGELOG.md"

check() {
    local tag="${1:-}" version manifest name locked
    version="$(workspace_version)"
    for manifest in "${ROOT_DIR}"/crates/*/Cargo.toml; do
        if ! grep -q '^version\.workspace = true' "${manifest}"; then
            fail "${manifest} does not inherit the workspace version"
        fi
        name="$(basename "$(dirname "${manifest}")")"
        locked="$(awk -v name="\"${name}\"" '$1 == "name" { found = ($3 == name) } found && $1 == "version" { gsub(/"/, "", $3); print $3; exit }' "${ROOT_DIR}/Cargo.lock")"
        if [[ "${locked}" != "${version}" ]]; then
            fail "Cargo.lock has ${name} ${locked:-missing}, expected ${version}"
        fi
    done
    if [[ -n "${tag}" ]]; then
        if [[ "${tag}" != "v${version}" ]]; then
            fail "tag ${tag} does not match version ${version}"
        fi
        if ! grep -qF "## [${version}]" "${CHANGELOG}"; then
            fail "CHANGELOG.md has no section for ${version}"
        fi
    fi
    echo "version ${version} is consistent"
}

set_version() {
    local new="$1" temp
    if [[ ! "${new}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
        fail "version must look like 1.2.3"
    fi
    require_command cargo
    temp="$(mktemp)"
    awk -v new="${new}" '
        /^\[/ { inside = ($0 == "[workspace.package]") }
        inside && $1 == "version" { $0 = "version = \"" new "\"" }
        { print }
    ' "${ROOT_DIR}/Cargo.toml" >"${temp}"
    cat "${temp}" >"${ROOT_DIR}/Cargo.toml"
    # Rewrites only the workspace members in Cargo.lock
    (cd "${ROOT_DIR}" && cargo update --workspace --offline)
    if ! grep -qF "## [${new}]" "${CHANGELOG}"; then
        awk -v heading="## [${new}] - $(date +%Y-%m-%d)" '
            { print }
            $0 == "## [Unreleased]" { print ""; print heading }
        ' "${CHANGELOG}" >"${temp}"
        cat "${temp}" >"${CHANGELOG}"
    fi
    rm -f "${temp}"
    check "v${new}"
}

case "${1:-}" in
    --check)
        check "${2:-}"
        ;;
    "" | -h | --help)
        sed -n '3,9p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
        ;;
    *)
        set_version "$1"
        ;;
esac
