#!/usr/bin/env bash
#
# Checks the packages of a draft release and adds the signed list of packages that running copies of
# GitXium look for updates in. The release stays a draft; publish it on GitHub.
#
# Usage: scripts/publish_release.sh [--tag vX.Y.Z] [--repo OWNER/REPO] [--local-macos]
#                                   [--allow-single-arch]
#
#   --local-macos         first upload the notarized DMGs from build/dmg, for when CI got no macOS machine
#   --allow-single-arch   go on when the DMG of one architecture is missing
#
# Runs on macOS after the release workflow. Needs `gh auth login` and minisign with the update key,
# which is deliberately not on CI (see scripts/update_manifest.sh).

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

REPO="wangwanjie/GitXium"
TAG=""
ARCHS=(arm64 x86_64)
ALLOW_SINGLE_ARCH=false
LOCAL_MACOS=false

while [[ $# -gt 0 ]]; do
    case "$1" in
        --tag)
            TAG="${2:?--tag needs a value}"
            shift 2
            ;;
        --repo)
            REPO="${2:?--repo needs a value}"
            shift 2
            ;;
        --local-macos)
            LOCAL_MACOS=true
            shift
            ;;
        --allow-single-arch)
            ALLOW_SINGLE_ARCH=true
            shift
            ;;
        *)
            fail "unknown argument: $1"
            ;;
    esac
done

require_command gh
require_command xcrun
require_command minisign
VERSION="$(workspace_version)"
if [[ -z "${TAG}" ]]; then
    TAG="v${VERSION}"
fi
if [[ "${TAG}" != "v${VERSION}" ]]; then
    fail "tag ${TAG} does not match version ${VERSION}"
fi

# Whatever this script lists gets installed by every running copy, so do not take CI's word for it
verify_dmg() {
    local dmg="$1" info
    codesign --verify --strict "${dmg}" || fail "${dmg} has no valid signature"
    info="$(codesign -dv --verbose=4 "${dmg}" 2>&1)"
    if ! grep -q "^Authority=Developer ID Application: .*(${TEAM_ID})$" <<<"${info}"; then
        fail "${dmg} is not signed with the Developer ID of team ${TEAM_ID}"
    fi
    xcrun stapler validate "${dmg}" >/dev/null || fail "${dmg} is not notarized and stapled"
}

if [[ "$(gh release view "${TAG}" --repo "${REPO}" --json isDraft --jq .isDraft)" != "true" ]]; then
    fail "${TAG} is not a draft release"
fi

work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT
gh release download "${TAG}" --repo "${REPO}" --pattern SHA256SUMS.txt --dir "${work_dir}"
sums="${work_dir}/SHA256SUMS.txt"

if [[ "${LOCAL_MACOS}" == true ]]; then
    dmgs=()
    for arch in "${ARCHS[@]}"; do
        dmg="${ROOT_DIR}/build/dmg/GitXium_${VERSION}_macos_${arch}.dmg"
        if [[ ! -f "${dmg}" ]]; then
            if [[ "${ALLOW_SINGLE_ARCH}" == true ]]; then
                continue
            fi
            fail "${dmg} is missing; run scripts/build_dmg.sh first"
        fi
        verify_dmg "${dmg}"
        dmgs+=("${dmg}")
    done
    if [[ ${#dmgs[@]} -eq 0 ]]; then
        fail "no notarized DMG found"
    fi
    gh release upload "${TAG}" "${dmgs[@]}" --repo "${REPO}" --clobber
    for dmg in "${dmgs[@]}"; do
        name="$(basename "${dmg}")"
        awk -v name="${name}" '$2 != name' "${sums}" >"${sums}.new"
        printf '%s  %s\n' "$(sha256_of "${dmg}")" "${name}" >>"${sums}.new"
        mv "${sums}.new" "${sums}"
    done
    gh release upload "${TAG}" "${sums}" --repo "${REPO}" --clobber
fi

# What gets signed is what users will download, so fetch it instead of trusting local files
packages="${work_dir}/packages"
gh release download "${TAG}" --repo "${REPO}" --dir "${packages}" --pattern 'GitXium_*'
(cd "${packages}" && shasum -a 256 -c "${sums}")
found=0
for arch in "${ARCHS[@]}"; do
    dmg="${packages}/GitXium_${VERSION}_macos_${arch}.dmg"
    if [[ -f "${dmg}" ]]; then
        verify_dmg "${dmg}"
        found=$((found + 1))
    elif [[ "${ALLOW_SINGLE_ARCH}" != true ]]; then
        fail "the draft has no $(basename "${dmg}"); re-run the failed jobs of the release workflow, or run scripts/build_dmg.sh and pass --local-macos"
    fi
done
if [[ "${found}" -eq 0 ]]; then
    fail "the draft has no macOS package"
fi
manifest_options=()
if [[ "${ALLOW_SINGLE_ARCH}" == true ]]; then
    manifest_options+=(--allow-missing)
fi
"${SCRIPTS_DIR}/update_manifest.sh" ${manifest_options[@]+"${manifest_options[@]}"} "${packages}"
gh release upload "${TAG}" "${packages}/update.json" "${packages}/update.json.minisig" --repo "${REPO}" --clobber

echo "the draft ${TAG} is complete, with ${found} notarized DMG(s) and a signed update.json; publish it on GitHub"
