#!/usr/bin/env bash
#
# Stores what the release workflow needs to sign and notarize the macOS packages as secrets of the
# GitHub environment `release`, which only main and v* tags may use. Checks everything first.
#
# Usage: scripts/setup_ci_signing.sh --p12 FILE --notary-key FILE --key-id ID --issuer-id ID
#                                    [--repo OWNER/REPO] [--check-only]
#
#   --p12          the "Developer ID Application" certificate with its private key, and nothing else,
#                  exported from Keychain Access; its password is asked for
#   --notary-key   App Store Connect team API key (.p8) with the Developer role
#   --key-id, --issuer-id   shown next to that key in App Store Connect
#   --check-only   check the files and change nothing on GitHub

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

REPO="wangwanjie/GitXium"
P12=""
NOTARY_KEY=""
KEY_ID=""
ISSUER_ID=""
CHECK_ONLY=false

while [[ $# -gt 0 ]]; do
    case "$1" in
        --p12)
            P12="${2:?--p12 needs a value}"
            shift 2
            ;;
        --notary-key)
            NOTARY_KEY="${2:?--notary-key needs a value}"
            shift 2
            ;;
        --key-id)
            KEY_ID="${2:?--key-id needs a value}"
            shift 2
            ;;
        --issuer-id)
            ISSUER_ID="${2:?--issuer-id needs a value}"
            shift 2
            ;;
        --repo)
            REPO="${2:?--repo needs a value}"
            shift 2
            ;;
        --check-only)
            CHECK_ONLY=true
            shift
            ;;
        *)
            fail "unknown argument: $1"
            ;;
    esac
done
if [[ ! -f "${P12}" || ! -f "${NOTARY_KEY}" || -z "${KEY_ID}" || -z "${ISSUER_ID}" ]]; then
    fail "--p12, --notary-key, --key-id and --issuer-id are all required, and both files must exist"
fi
require_command security
require_command xcrun

read -r -s -p "Password of ${P12}: " p12_password
echo
if [[ -z "${p12_password}" ]]; then
    fail "export the certificate with a password"
fi

work_dir="$(mktemp -d)"
keychain="${work_dir}/check.keychain-db"
cleanup() {
    security delete-keychain "${keychain}" >/dev/null 2>&1 || true
    rm -rf "${work_dir}"
}
trap cleanup EXIT

import_signing_certificate "${keychain}" "$(openssl rand -hex 24)" "${P12}" "${p12_password}" \
    || fail "cannot import ${P12}; wrong password?"
# Without -v and -p: expired certificates and those for other purposes must be counted as well
identities="$(security find-identity "${keychain}" \
    | awk '/Valid identities only/ { exit } /^ *[0-9]+\) / { print }')"
if [[ "$(grep -c . <<<"${identities}")" -ne 1 ]]; then
    echo "${identities}" >&2
    fail "${P12} must hold exactly one signing identity, so that no other one reaches GitHub"
fi
if ! grep -q "\"Developer ID Application: .*(${TEAM_ID})\"" <<<"${identities}"; then
    fail "${P12} is not the Developer ID Application certificate of team ${TEAM_ID}"
fi
if ! security find-identity -v -p codesigning "${keychain}" | grep -q "(${TEAM_ID})\""; then
    fail "the certificate in ${P12} is not valid any more"
fi
xcrun notarytool history --key "${NOTARY_KEY}" --key-id "${KEY_ID}" --issuer "${ISSUER_ID}" >/dev/null \
    || fail "Apple does not accept the notary key"
echo "the certificate and the notary key are usable"
if [[ "${CHECK_ONLY}" == true ]]; then
    exit 0
fi

require_command gh
environment="repos/${REPO}/environments/release"
gh api --method PUT "${environment}" --silent --input - <<'JSON'
{"deployment_branch_policy": {"protected_branches": false, "custom_branch_policies": true}}
JSON
policies="$(gh api "${environment}/deployment-branch-policies" --jq '.branch_policies[] | "\(.type) \(.name)"')"
while read -r type name; do
    if ! grep -qxF "${type} ${name}" <<<"${policies}"; then
        gh api --method POST "${environment}/deployment-branch-policies" --silent \
            -f "type=${type}" -f "name=${name}"
    fi
done <<'LIST'
branch main
tag v*
LIST

# Values go through stdin, where other processes cannot read them from the argument list
set_secret() {
    gh secret set "$1" --repo "${REPO}" --env release
}
base64 <"${P12}" | set_secret MACOS_CERTIFICATE_P12
printf '%s' "${p12_password}" | set_secret MACOS_CERTIFICATE_PASSWORD
set_secret MACOS_NOTARY_KEY <"${NOTARY_KEY}"
printf '%s' "${KEY_ID}" | set_secret MACOS_NOTARY_KEY_ID
printf '%s' "${ISSUER_ID}" | set_secret MACOS_NOTARY_ISSUER_ID
echo "done; delete ${P12} now, or keep it somewhere safe"
