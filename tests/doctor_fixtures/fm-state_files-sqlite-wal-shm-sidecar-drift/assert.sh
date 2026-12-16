#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

FM="fm-state_files-sqlite-wal-shm-sidecar-drift"
trap 'printf "%s assertion failed at line %s\n" "$FM" "$LINENO" >&2' ERR
target="$(doctor_fixture_target)"
base="$target/.fixture_baseline"
ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
if [ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" != 1 ]; then
    printf '%s requires EE_DOCTOR_FIXTURE_RUN_EE=1\n' "$FM" >&2
    exit 2
fi
test -f "$(doctor_fixture_marker_dir "$target")/$FM.json"
ee_isolate_data_dirs "$base"
export EE_EMBED_DOWNLOAD=off

assert_conflict() {
    jq -c '.data | {posture, healthy, checks: [.actionable[]? | [.name, .errorCode]]}' "$1" >&2
    jq -es '
        length == 1 and (.[0] |
            .schema == "ee.response.v2" and .success == true and
            .data.posture == "blocked" and .data.healthy == false and
            any(.data.actionable[]; .name == "database" and .errorCode == "EE-E207") and
            any(.data.actionable[]; .name == "search_index" and .errorCode == "EE-E207"))
    ' "$1" >/dev/null
}

# A different error or a stale-index rebuild suggestion is a failure. Compare
# the original pair and the complete retained index before and after --fix.
"$ee_bin" doctor --workspace "$target" --json > "$base/guidance-before.json"
assert_conflict "$base/guidance-before.json"
doctor_fixture_content_digest "$target" > "$base/before-fix.sha256"
cmp "$base/before.sha256" "$base/before-fix.sha256"
doctor_fixture_assert_guidance_only "$FM" database_unavailable database EE-E207 \
    ".ee/index-rebuild-request.json"
assert_conflict "$base/doctor-after.json"
jq -c '.data | {status, guidanceOnlyFixerCount, results: [.fixerResults[]? | [.findingCode, .operation, .outcome]]}' \
    "$base/doctor-fix.json" >&2
jq -es '
    length == 1 and (.[0].data |
        .guidanceOnlyFixerCount == 1 and (.fixerResults | length == 1) and
        .fixerResults[0].operation == "manual")
' "$base/doctor-fix.json" >/dev/null
doctor_fixture_content_digest "$target" > "$base/after-fix.sha256"
cmp "$base/before.sha256" "$base/after-fix.sha256"
cmp "$base/seed.db" "$target/.ee/ee.db"
cmp "$base/first.wal" "$target/.ee/ee.db-wal"

# The explicit command must not apply the old WAL or offer a successful
# preview of an operation Doctor just told the operator to withhold.
assert_checkpoint_blocked() {
    local dry="$1" report="$base/checkpoint-$1.json" rc=0
    shift
    "$ee_bin" maintenance wal-checkpoint --workspace "$target" --mode truncate \
        --json "$@" > "$report" || rc=$?
    test "$rc" -eq 6
    jq -es --argjson dry "$dry" '
        length == 1 and (.[0] |
            .success == false and .data.dryRun == $dry and
            .data.code == "wal_checkpoint_source_unverified" and
            .data.errorCode == "EE-E207" and .data.durableMutation == false and
            (.data | has("checkpoint") and .checkpoint == null) and
            (.data.message | contains("newer than database generation")))
    ' "$report" >/dev/null
    cmp "$base/seed.db" "$target/.ee/ee.db"
    cmp "$base/first.wal" "$target/.ee/ee.db-wal"
    doctor_fixture_content_digest "$target" > "$base/checkpoint-$dry.sha256"
    cmp "$base/before.sha256" "$base/checkpoint-$dry.sha256"
}
assert_checkpoint_blocked true --dry-run
assert_checkpoint_blocked false
