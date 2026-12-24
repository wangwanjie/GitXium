#!/usr/bin/env bash
#
# Runs every local check in parallel and exits non-zero if any of them fails.
# Usage: scripts/check.sh
# Logs are kept in target/check-logs/.

set -uo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
cd "${ROOT_DIR}" || exit 1

LOG_DIR="${ROOT_DIR}/target/check-logs"
rm -rf "${LOG_DIR}"
mkdir -p "${LOG_DIR}"

names=()
pids=()

start() {
    local name="$1"
    shift
    (
        SECONDS=0
        "$@" >"${LOG_DIR}/${name}.log" 2>&1
        status=$?
        echo "${SECONDS}" >"${LOG_DIR}/${name}.seconds"
        exit "${status}"
    ) &
    names+=("${name}")
    pids+=("$!")
}

# Missing tools count as failures: a check that silently does not run looks like a pass
missing=()
need() {
    if command -v "$1" >/dev/null 2>&1; then
        return 0
    fi
    missing+=("$1")
    return 1
}

start fmt cargo fmt --all --check
# Clippy gets its own target directory, otherwise it would wait for the test build lock
start clippy env CARGO_TARGET_DIR="${ROOT_DIR}/target/check-clippy" \
    cargo clippy --locked --workspace --all-targets -- -D warnings
start test cargo test --locked --workspace
start version scripts/bump_version.sh --check
host_target="$(rustc -vV | sed -n 's/^host: //p')"
start features assert_no_driver_feature "${host_target}"
if need cargo-deny; then
    start deny cargo deny --locked check licenses bans sources
fi
if need shellcheck; then
    start shellcheck shellcheck -x scripts/*.sh assets/icon/generate.sh packaging/linux/AppRun
fi
if need actionlint; then
    start actionlint actionlint
fi

failed=0
for index in "${!names[@]}"; do
    name="${names[${index}]}"
    if wait "${pids[${index}]}"; then
        result="ok"
    else
        result="FAILED"
        failed=1
    fi
    printf '%-11s %-6s %ss\n' "${name}" "${result}" "$(cat "${LOG_DIR}/${name}.seconds" 2>/dev/null)"
    if [[ "${result}" == "FAILED" ]]; then
        tail -n 40 "${LOG_DIR}/${name}.log"
    fi
done

if [[ ${#missing[@]} -gt 0 ]]; then
    echo "missing tools, their checks did not run: ${missing[*]} (cargo install cargo-deny; brew install shellcheck actionlint)" >&2
    failed=1
fi
exit "${failed}"
