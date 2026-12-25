#!/usr/bin/env bash
#
# Replaces the unsigned macOS packages of a draft release with the notarized ones built on this
# machine, rewrites SHA256SUMS.txt, and adds the signed list of packages that running copies of
# GitXium look for updates in. The release stays a draft; publish it on GitHub.
#
# Usage: scripts/publish_release.sh [--tag vX.Y.Z] [--repo OWNER/REPO] [--allow-single-arch]
# Needs a finished release workflow, `gh auth login`, scripts/build_dmg.sh output, and minisign with
# the update key (see scripts/update_manifest.sh).

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

REPO="wangwanjie/GitXium"
TAG=""
ARCHS=(arm64 x86_64)
ALLOW_SINGLE_ARCH=false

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

dmgs=()
for arch in "${ARCHS[@]}"; do
    dmg="${ROOT_DIR}/build/dmg/GitXium_${VERSION}_macos_${arch}.dmg"
    if [[ ! -f "${dmg}" ]]; then
        if [[ "${ALLOW_SINGLE_ARCH}" == true ]]; then
            continue
        fi
        fail "${dmg} is missing; run scripts/build_dmg.sh first"
    fi
    xcrun stapler validate "${dmg}" >/dev/null || fail "${dmg} is not notarized and stapled"
    dmgs+=("${dmg}")
done
if [[ ${#dmgs[@]} -eq 0 ]]; then
    fail "no notarized DMG found"
fi

if [[ "$(gh release view "${TAG}" --repo "${REPO}" --json isDraft --jq .isDraft)" != "true" ]]; then
    fail "${TAG} is not a draft release"
fi

work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT
gh release download "${TAG}" --repo "${REPO}" --pattern SHA256SUMS.txt --dir "${work_dir}"
sums="${work_dir}/SHA256SUMS.txt"

gh release upload "${TAG}" "${dmgs[@]}" --repo "${REPO}" --clobber
for dmg in "${dmgs[@]}"; do
    name="$(basename "${dmg}")"
    unsigned="${name%.dmg}-unsigned.dmg"
    # Drop the unsigned asset and both old checksum lines, then add the new checksum
    if gh release view "${TAG}" --repo "${REPO}" --json assets --jq '.assets[].name' | grep -qxF "${unsigned}"; then
        gh release delete-asset "${TAG}" "${unsigned}" --repo "${REPO}" --yes
    fi
    awk -v signed="${name}" -v unsigned="${unsigned}" '$2 != signed && $2 != unsigned' "${sums}" >"${sums}.new"
    printf '%s  %s\n' "$(sha256_of "${dmg}")" "${name}" >>"${sums}.new"
    mv "${sums}.new" "${sums}"
done
gh release upload "${TAG}" "${sums}" --repo "${REPO}" --clobber

# What gets signed is what users will download, so fetch it again instead of trusting local files
packages="${work_dir}/packages"
gh release download "${TAG}" --repo "${REPO}" --dir "${packages}" --pattern 'GitXium_*'
(cd "${packages}" && shasum -a 256 -c "${sums}")
manifest_options=()
if [[ "${ALLOW_SINGLE_ARCH}" == true ]]; then
    manifest_options+=(--allow-missing)
fi
"${SCRIPTS_DIR}/update_manifest.sh" ${manifest_options[@]+"${manifest_options[@]}"} "${packages}"
gh release upload "${TAG}" "${packages}/update.json" "${packages}/update.json.minisig" --repo "${REPO}" --clobber

echo "uploaded ${#dmgs[@]} notarized DMG(s) to the draft ${TAG}; update the note about unsigned macOS packages before publishing"
