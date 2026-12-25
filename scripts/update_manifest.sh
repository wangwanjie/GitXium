#!/usr/bin/env bash
#
# Writes and signs update.json, the list of packages in which running copies of GitXium look for a
# newer version (crates/gitxium-core/src/update). It also carries what CHANGELOG.md says about every
# version up to this one, which is shown before updating.
#
# Usage: scripts/update_manifest.sh [--allow-missing] [--version X.Y.Z] [--changelog FILE] DIR
#
#   DIR               folder with the packages of one version; the list is written there
#   --allow-missing   leave out packages that are not there; those installations are only told
#   --version         default is the version in Cargo.toml
#   --changelog       default is CHANGELOG.md; must have a section for the version
#
# The secret key is ~/.minisign/gitxium-update.key, or the file in GITXIUM_UPDATE_SECRET_KEY. Whoever
# has it can make every GitXium install anything, and without it no installed copy can be updated any
# more: keep it off CI and keep a backup.

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

ALLOW_MISSING=false
VERSION=""
CHANGELOG="${ROOT_DIR}/CHANGELOG.md"
DIR=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --allow-missing)
            ALLOW_MISSING=true
            shift
            ;;
        --version)
            VERSION="${2:?--version needs a value}"
            shift 2
            ;;
        --changelog)
            CHANGELOG="${2:?--changelog needs a value}"
            shift 2
            ;;
        -*)
            fail "unknown argument: $1"
            ;;
        *)
            DIR="$1"
            shift
            ;;
    esac
done
if [[ ! -d "${DIR}" ]]; then
    fail "give the folder with the packages"
fi
require_command minisign
require_command jq
if [[ -z "${VERSION}" ]]; then
    VERSION="$(workspace_version)"
fi
SECRET_KEY="${GITXIUM_UPDATE_SECRET_KEY:-${HOME}/.minisign/gitxium-update.key}"
PUBLIC_KEY="${GITXIUM_UPDATE_PUBLIC_KEY:-${ROOT_DIR}/packaging/update-key.pub}"
if [[ ! -f "${SECRET_KEY}" ]]; then
    fail "the update key ${SECRET_KEY} is missing"
fi

# Targets as in crates/gitxium-core/src/update/install.rs. Unsigned macOS packages have another name
# and are never listed.
entries=()
while read -r target suffix; do
    name="GitXium_${VERSION}_${suffix}"
    if [[ ! -f "${DIR}/${name}" ]]; then
        if [[ "${ALLOW_MISSING}" == true ]]; then
            echo "warning: no ${name}, ${target} is left out" >&2
            continue
        fi
        fail "${DIR}/${name} is missing"
    fi
    size="$(wc -c <"${DIR}/${name}" | tr -d ' ')"
    entries+=("$(printf '    {"target": "%s", "name": "%s", "size": %s, "sha256": "%s"}' \
        "${target}" "${name}" "${size}" "$(sha256_of "${DIR}/${name}")")")
done <<'EOF'
macos-arm64 macos_arm64.dmg
macos-x64 macos_x86_64.dmg
windows-x64-setup windows_x64_setup.exe
windows-x64-portable windows_x64_portable.zip
linux-x64-appimage linux_x64.AppImage
linux-x64-deb linux_x64.deb
EOF
if [[ ${#entries[@]} -eq 0 ]]; then
    fail "no package of version ${VERSION} in ${DIR}"
fi

# Sections start with "## [X.Y.Z] - DATE". Newer ones than this version are left out by the reader.
notes="$(jq -Rs '
    [("\n" + .) | split("\n## ")[1:][]
        | capture("^\\[(?<version>[0-9][^\\]]*)\\](?: - (?<date>[0-9-]+))?[^\n]*(?<text>(?:.|\n)*)$")
        | .text |= gsub("^\\s+|\\s+$"; "")]
' "${CHANGELOG}")"
if ! jq -e --arg version "${VERSION}" 'any(.[]; .version == $version and .text != "")' <<<"${notes}" >/dev/null; then
    fail "${CHANGELOG} says nothing about ${VERSION}"
fi

manifest="${DIR}/update.json"
{
    printf '{\n  "version": "%s",\n  "packages": [\n' "${VERSION}"
    for index in "${!entries[@]}"; do
        separator=","
        if [[ "${index}" -eq $((${#entries[@]} - 1)) ]]; then
            separator=""
        fi
        printf '%s%s\n' "${entries[${index}]}" "${separator}"
    done
    printf '  ],\n  "notes": %s\n}\n' "${notes}"
} >"${manifest}"
rm -f "${manifest}.minisig"
minisign -S -s "${SECRET_KEY}" -m "${manifest}" -t "GitXium ${VERSION}" >/dev/null
# Catches a key that does not belong to the one compiled into the application
minisign -V -q -p "${PUBLIC_KEY}" -m "${manifest}"
echo "signed ${manifest} with ${#entries[@]} package(s)"
