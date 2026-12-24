#!/usr/bin/env bash
#
# Prints the numbers behind the targets in docs/PLAN.md as a Markdown table.
#
#   scripts/bench.sh [--commits N] [--repo DIR]
#
# Without --repo a sample with N commits (default 100000) is generated under target/bench/ and
# reused by later runs. The git timings are the baseline GitXium has to stay close to;
# criterion style benchmarks of the crates run too once they exist.

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

COMMITS=100000
REPO=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --commits)
            COMMITS="${2:?--commits needs a number}"
            shift 2
            ;;
        --repo)
            REPO="${2:?--repo needs a directory}"
            shift 2
            ;;
        *)
            fail "unknown argument: $1"
            ;;
    esac
done

require_command git
require_command cargo
require_command perl
cd "${ROOT_DIR}"

if [[ -z "${REPO}" ]]; then
    REPO="${ROOT_DIR}/target/bench/repo-${COMMITS}"
    if [[ ! -d "${REPO}/.git" ]]; then
        "${SCRIPTS_DIR}/make_demo_repo.sh" "${REPO}" --commits "${COMMITS}" >&2
    fi
fi

# Median wall time of five runs, in milliseconds
measure() {
    local label="$1"
    shift
    local runs=() start end index
    for index in 1 2 3 4 5; do
        start="$(perl -MTime::HiRes=time -e 'printf "%.6f", time')"
        "$@" >/dev/null || fail "${label}: run ${index} failed"
        end="$(perl -MTime::HiRes=time -e 'printf "%.6f", time')"
        runs+=("$(awk -v a="${start}" -v b="${end}" 'BEGIN { printf "%.1f", (b - a) * 1000 }')")
    done
    printf '| %s | %s ms |\n' "${label}" "$(printf '%s\n' "${runs[@]}" | sort -n | sed -n '3p')"
}

echo "Repository: ${REPO} ($(git -C "${REPO}" rev-list --count --all) commits), $(uname -sm)"
echo
echo "| Measurement | Median of 5 |"
echo "| --- | --- |"
measure "git log, first 200 commits" git -C "${REPO}" log -200 --topo-order --format=%H%x00%P%x00%an%x00%at%x00%s
measure "git log, whole history" git -C "${REPO}" log --all --format=%H%x00%P%x00%an%x00%at%x00%s
measure "git status" git -C "${REPO}" status --porcelain=v2 --untracked-files=all

# Sizes of already built release binaries, against the package size target
for binary in target/release/gitxium-app target/release/gitxium; do
    if [[ -f "${binary}" ]]; then
        echo "| size of ${binary##*/} | $(du -h "${binary}" | awk '{ print $1 }') |"
    fi
done

if compgen -G "crates/*/benches/*.rs" >/dev/null; then
    echo
    GITXIUM_BENCH_REPO="${REPO}" cargo bench --locked --workspace --benches
fi
