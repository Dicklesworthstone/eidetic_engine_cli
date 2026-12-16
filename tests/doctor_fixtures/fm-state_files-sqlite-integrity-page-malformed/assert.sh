#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"
FM="fm-state_files-sqlite-integrity-page-malformed"
if [ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" != "1" ]; then
    printf '%s assertion requires EE_DOCTOR_FIXTURE_RUN_EE=1; marker-only checks are insufficient\n' "$FM" >&2
    exit 2
fi
target="$(doctor_fixture_target)"
ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
base="$target/.fixture_baseline"
test -f "$(doctor_fixture_marker_dir "$target")/$FM.json"

ee_isolate_data_dirs "$base"
page="$(cat "$base/page.txt")"
doctor_fixture_verify_damaged_page "$target/.ee/ee.db" "$page" > "$base/integrity-assert.txt"
doctor_fixture_content_digest "$target" > "$base/guidance-before-fix.sha256"

# Check the actual page diagnosis. An arbitrary failure to open the store,
# or an unrelated missing-index warning, cannot satisfy this contract.
"$ee_bin" doctor --workspace "$target" --json > "$base/guidance-before.json"
jq -c '.data | {posture, healthy, checks: [.actionable[]? | [.name, .errorCode]]}' "$base/guidance-before.json" >&2
jq -es '
    length == 1 and (.[0] |
        .schema == "ee.response.v2" and .success == true and .data.posture == "blocked" and
        .data.healthy == false and
        any(.data.actionable[]; .name == "database" and .errorCode == "EE-E202" and
            (.message | contains("quick_check"))) and
        any(.data.actionable[]; .name == "search_index" and .errorCode == "EE-E202" and .repair == null))
' "$base/guidance-before.json" >/dev/null
# A real repair would request an index rebuild; guidance must not.
test ! -e "$target/.ee/index-rebuild-request.json"
# The same database has no binding for a second workspace. A missing row
# must not cause Doctor to recommend initializing over a damaged database.
mkdir -p "$base/unbound"
EE_DATABASE_PATH="$target/.ee/ee.db" "$ee_bin" doctor --workspace "$base/unbound" \
    --fix-plan --json > "$base/unbound-plan.json"
jq -es '
    length == 1 and (.[0] |
        .schema == "ee.response.v2" and .success == true and
        any(.data.steps[]; .subsystem == "database" and .errorCode == "EE-E202" and
            .fixMode == "auto_guidance" and .fixFinding == "database_corrupted" and
            .plannedOperation == "manual" and (.issue | contains("quick_check"))) and
        all(.data.steps[]; (.command | contains("ee init") or contains("index rebuild")) | not))
' "$base/unbound-plan.json" >/dev/null
# An intact header, workspace registry and row counts cannot authorize
# copying a store whose secondary index has failed the structural check.
for mode in preview apply; do
    args=(migrate shard-fanout --workspace "$target" --shards-dir "$base/copies/shards" --json)
    if [ "$mode" = preview ]; then
        args+=(--dry-run)
    fi
    rc=0
    "$ee_bin" "${args[@]}" > "$base/migrate-$mode.json" || rc=$?
    test "$rc" -eq 3
    jq -es '
        length == 1 and (.[0] |
            .schema == "ee.error.v2" and .error.code == "storage" and
            (.error.message | contains("EE-E202") and contains("quick_check")) and
            (.error.message | contains("idx_memories_kind") | not))
    ' "$base/migrate-$mode.json" >/dev/null
    test ! -e "$base/copies"
    test ! -e "$target/.ee/.pre-shard-fanout.db"
done
doctor_fixture_assert_guidance_only "$FM" "database_corrupted" "database" "EE-E202" \
    ".ee/index-rebuild-request.json"
jq -es '
    length == 1 and (.[0] |
        .data.status == "completed_partial" and .data.fixerDispatchPending == true and
        .data.guidanceOnlyFixerCount == 1 and (.data.fixerResults | length) == 1 and
        all(.data.fixerResults[]; .operation == "manual" and .outcome == "guidance_recorded"))
' "$base/doctor-fix.json" >/dev/null
jq -es '
    length == 1 and (.[0] |
        .data.posture == "blocked" and
        any(.data.actionable[]; .name == "search_index" and .errorCode == "EE-E202" and .repair == null))
' "$base/doctor-after.json" >/dev/null
# The whole point of guidance-only: a corrupt store is REPORTED, never rewritten.
doctor_fixture_content_digest "$target" > "$base/guidance-after-fix.sha256"
if ! cmp -s "$base/guidance-before-fix.sha256" "$base/guidance-after-fix.sha256"; then
    printf 'fixture assert: %s guidance-only --fix changed workspace bytes\n' "$FM" >&2
    exit 1
fi
doctor_fixture_verify_damaged_page "$target/.ee/ee.db" "$page" > "$base/integrity-after.txt"
cmp "$base/integrity-assert.txt" "$base/integrity-after.txt"
