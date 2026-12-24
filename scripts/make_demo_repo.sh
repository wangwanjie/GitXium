#!/usr/bin/env bash
#
# Creates a sample repository with `git fast-import`.
#
#   scripts/make_demo_repo.sh DIR                 showcase: branches, merges, tags, a pending
#                                                 conflict and uncommitted changes
#   scripts/make_demo_repo.sh DIR --conflict      same, with the conflicting merge left open
#   scripts/make_demo_repo.sh DIR --commits N     N commits for performance tests, with a side
#                                                 branch merged every 50 commits
#
# DIR must be missing or empty. All authors are fictional.

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

# The user's global config (hooks, signing, templates) must not leak into the sample
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_NOSYSTEM=1

DIRECTORY=""
COMMITS=0
LEAVE_CONFLICT=false

while [[ $# -gt 0 ]]; do
    case "$1" in
        --commits)
            COMMITS="${2:?--commits needs a number}"
            if [[ ! "${COMMITS}" =~ ^[1-9][0-9]*$ ]]; then
                fail "--commits needs a positive number"
            fi
            shift 2
            ;;
        --conflict)
            LEAVE_CONFLICT=true
            shift
            ;;
        -h | --help)
            sed -n '3,11p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        -*)
            fail "unknown argument: $1"
            ;;
        *)
            if [[ -n "${DIRECTORY}" ]]; then
                fail "only one directory is accepted"
            fi
            DIRECTORY="$1"
            shift
            ;;
    esac
done

if [[ -z "${DIRECTORY}" ]]; then
    fail "usage: make_demo_repo.sh DIR [--commits N | --conflict]"
fi
if [[ -e "${DIRECTORY}" && -n "$(ls -A "${DIRECTORY}" 2>/dev/null)" ]]; then
    fail "${DIRECTORY} is not empty"
fi
require_command git

# The stream is pure ASCII, so awk's length() is the byte count fast-import expects
large_stream() {
    LC_ALL=C awk -v total="${COMMITS}" '
    function data(text) {
        printf "data %d\n%s\n", length(text), text
    }
    function commit(ref, message, parent, merged, path, content,    who) {
        who = authors[next_mark % author_count + 1]
        next_mark++
        printf "commit %s\nmark :%d\n", ref, next_mark
        printf "committer %s %d +0800\n", who, 1700000000 + next_mark * 60
        data(message)
        if (parent) {
            printf "from :%d\n", parent
        }
        if (merged) {
            printf "merge :%d\n", merged
        }
        printf "M 100644 inline %s\n", path
        data(content)
        return next_mark
    }
    BEGIN {
        author_count = split("Lin Qiao <lin@example.com>|Mara Voss <mara@example.com>|Tomo Arai <tomo@example.com>|Ines Duarte <ines@example.com>|Pavel Orlik <pavel@example.com>", authors, "|")
        split("Add|Fix|Refine|Simplify|Document|Test|Speed up|Rename", verbs, "|")
        split("parser|cache|sync queue|settings page|search index|renderer|exporter|shortcuts", things, "|")
        main = 0
        made = 0
        while (made < total) {
            made++
            path = sprintf("src/module_%02d/file_%03d.txt", made % 40, made % 500)
            message = sprintf("%s %s (#%d)", verbs[made % 8 + 1], things[int(made / 3) % 8 + 1], made)
            # A side branch of up to 5 commits plus its merge every 50 commits
            if (made % 50 == 0 && made + 6 <= total) {
                side = main
                ref = sprintf("refs/heads/topic/%d", int(made / 50) % 20)
                printf "reset %s\nfrom :%d\n\n", ref, main
                for (i = 0; i < 5; i++) {
                    side = commit(ref, sprintf("%s, step %d", message, i + 1), side, 0, sprintf("topic/%d/%d.txt", int(made / 50) % 20, i), made "." i "\n")
                    made++
                }
                main = commit("refs/heads/main", sprintf("Merge topic %d", int(made / 50) % 20), main, side, path, made "\n")
            } else {
                main = commit("refs/heads/main", message, main, 0, path, message "\nrevision " made "\n")
            }
            if (made % 1000 < 7 && main % 1000 < 7) {
                printf "reset refs/tags/v0.%d.0\nfrom :%d\n\n", ++tag, main
            }
        }
    }'
}

showcase_stream() {
    local when=1764550000

    emit_data() {
        printf 'data %d\n%s\n' "$((${#1} + 1))" "$1"
    }
    # commit BRANCH AUTHOR MESSAGE [MERGED_BRANCH] -- PATH CONTENT [PATH CONTENT]...
    commit() {
        local branch="$1" author="$2" message="$3" merged=""
        shift 3
        if [[ "$1" != "--" ]]; then
            merged="$1"
            shift
        fi
        shift
        when=$((when + 41000))
        printf 'commit refs/heads/%s\n' "${branch}"
        printf 'committer %s <%s@example.com> %d +0800\n' "${author}" "$(tr '[:upper:] ' '[:lower:].' <<<"${author}")" "${when}"
        emit_data "${message}"
        if [[ -n "${merged}" ]]; then
            printf 'merge refs/heads/%s\n' "${merged}"
        fi
        while [[ $# -ge 2 ]]; do
            printf 'M 100644 inline %s\n' "$1"
            emit_data "$2"
            shift 2
        done
    }
    fork() {
        printf 'reset refs/heads/%s\nfrom refs/heads/%s\n\n' "$1" "$2"
    }
    tag() {
        printf 'reset refs/tags/%s\nfrom refs/heads/main\n\n' "$1"
    }

    commit main "Lin Qiao" "Start the field notes app" -- \
        README.md $'# Field Notes\n\nA tiny note taking app.' \
        src/app.js $'export function start() {\n  return "ready";\n}'
    commit main "Mara Voss" "Add a note model" -- \
        src/note.js $'export function createNote(title) {\n  return { title, body: "" };\n}'
    fork feature/search main
    commit feature/search "Tomo Arai" "Index note titles" -- \
        src/search.js $'export function search(notes, query) {\n  return notes.filter((note) => note.title.includes(query));\n}'
    commit main "Lin Qiao" "Add a settings file" -- \
        config.json $'{\n  "theme": "light",\n  "autosave": false\n}'
    commit feature/search "Tomo Arai" "Match note bodies too" -- \
        src/search.js $'export function search(notes, query) {\n  const needle = query.toLowerCase();\n  return notes.filter((note) => (note.title + note.body).toLowerCase().includes(needle));\n}'
    commit main "Ines Duarte" "Explain how to run the app" -- \
        README.md $'# Field Notes\n\nA tiny note taking app.\n\n## Run\n\n    npm start'
    commit main "Mara Voss" "Merge branch 'feature/search'" feature/search -- \
        src/search.js $'export function search(notes, query) {\n  const needle = query.toLowerCase();\n  return notes.filter((note) => (note.title + note.body).toLowerCase().includes(needle));\n}'
    tag v0.1.0
    fork feature/export main
    commit feature/export "Pavel Orlik" "Export notes as Markdown" -- \
        src/export.js $'export const toMarkdown = (note) => `# ${note.title}\\n\\n${note.body}`;'
    commit main "Lin Qiao" "Turn autosave on by default" -- \
        config.json $'{\n  "theme": "light",\n  "autosave": true\n}'
    fork fix/empty-title main
    commit fix/empty-title "Ines Duarte" "Give untitled notes a name" -- \
        src/note.js $'export function createNote(title) {\n  return { title: title || "Untitled", body: "" };\n}'
    commit feature/export "Pavel Orlik" "Export a whole notebook" -- \
        src/export-all.js $'import { toMarkdown } from "./export.js";\nexport const exportAll = (notes) => notes.map(toMarkdown).join("\\n\\n");'
    commit main "Mara Voss" "Merge branch 'fix/empty-title'" fix/empty-title -- \
        src/note.js $'export function createNote(title) {\n  return { title: title || "Untitled", body: "" };\n}'
    commit main "Tomo Arai" "Merge branch 'feature/export'" feature/export -- \
        src/export.js $'export const toMarkdown = (note) => `# ${note.title}\\n\\n${note.body}`;' \
        src/export-all.js $'import { toMarkdown } from "./export.js";\nexport const exportAll = (notes) => notes.map(toMarkdown).join("\\n\\n");'
    tag v0.2.0
    # Both sides change the same line, so merging this branch conflicts
    fork design/dark-theme main
    commit design/dark-theme "Ines Duarte" "Use the dark theme" -- \
        config.json $'{\n  "theme": "dark",\n  "autosave": true\n}'
    commit main "Lin Qiao" "Try the sepia theme" -- \
        config.json $'{\n  "theme": "sepia",\n  "autosave": true\n}'
    fork feature/sync main
    commit feature/sync "Pavel Orlik" "Sketch the sync protocol" -- \
        docs/sync.md $'# Sync\n\nNotes are merged by their last edit time.'
}

git init --quiet --initial-branch=main "${DIRECTORY}"
git -C "${DIRECTORY}" config user.name "Lin Qiao"
git -C "${DIRECTORY}" config user.email "lin.qiao@example.com"

if [[ "${COMMITS}" -gt 0 ]]; then
    large_stream | git -C "${DIRECTORY}" fast-import --quiet
    git -C "${DIRECTORY}" reset --quiet --hard main
else
    showcase_stream | git -C "${DIRECTORY}" fast-import --quiet
    git -C "${DIRECTORY}" reset --quiet --hard main
    if [[ "${LEAVE_CONFLICT}" == true ]]; then
        if git -C "${DIRECTORY}" merge --quiet design/dark-theme >/dev/null 2>&1; then
            fail "the merge was expected to conflict"
        fi
    else
        printf '\n## Test\n\n    npm test\n' >>"${DIRECTORY}/README.md"
        printf 'export const version = "0.3.0";\n' >"${DIRECTORY}/src/version.js"
        git -C "${DIRECTORY}" add src/version.js
        printf 'Ideas for the next release\n' >"${DIRECTORY}/TODO.txt"
    fi
fi

echo "created ${DIRECTORY}: $(git -C "${DIRECTORY}" rev-list --count --all) commits"
