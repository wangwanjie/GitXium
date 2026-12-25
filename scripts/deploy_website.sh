#!/usr/bin/env bash
# Publish website/ to the web server. Settings: GITXIUM_SITE_HOST, GITXIUM_SITE_PORT, GITXIUM_SITE_DIR.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
host="${GITXIUM_SITE_HOST:-root@vanjay.cn}"
port="${GITXIUM_SITE_PORT:-6021}"
dir="${GITXIUM_SITE_DIR:-/data/gitxium-website}"

node --test "${root}/website/tests/site.test.mjs"

stage="$(mktemp -d)"
trap 'rm -rf "${stage}"' EXIT
rsync -a --exclude tests --exclude tools --exclude README.md --exclude .DS_Store "${root}/website/" "${stage}/"

# One hash for all files: a changed page never runs with an old script or style sheet
version="$(cd "${stage}" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 shasum -a 256 | shasum -a 256 | cut -c1-12)"
for file in index.html en/index.html styles.css app.js; do
    sed "s/?v=dev/?v=${version}/g" "${root}/website/${file}" > "${stage}/${file}"
done
chmod -R u=rwX,go=rX "${stage}"

# Pages last, so that nobody gets a page whose files are not there yet
rsync -rltpz -e "ssh -p ${port}" --exclude index.html "${stage}/" "${host}:${dir}/"
rsync -rltpz -e "ssh -p ${port}" --delete-after "${stage}/" "${host}:${dir}/"
echo "Published ${version} to ${host}:${dir}"
