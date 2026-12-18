#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
FM="fm-state_files-jsonl-tombstone-drift"
if [ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" != "1" ]; then
    printf '%s assertion requires EE_DOCTOR_FIXTURE_RUN_EE=1; marker-only checks are insufficient\n' "$FM" >&2
    exit 2
fi
target="$(doctor_fixture_target)"
doctor_fixture_isolate "$target"
base="$target/.fixture_baseline"
test -f "$(doctor_fixture_marker_dir "$target")/$FM.json"
gone="$(cat "$base/tombstoned-id")"

# Independent witness, read-only: the tracker database holds the tombstone
# while the export still carries the same issue as live.
db_status="$(sqlite3 -readonly "$target/.beads/beads.db" "SELECT status FROM issues WHERE id = '$gone';")"
if [ "$db_status" != tombstone ] || ! jq -es --arg id "$gone" \
    'map(select(.id == $id)) | length == 1 and .[0].status != "tombstone"' \
    "$target/.beads/issues.jsonl" >/dev/null; then
    printf 'fixture assert: %s witness lost: db status %s for %s, or the export carries the tombstone again\n' \
        "$FM" "$db_status" "$gone" >&2
    exit 1
fi

# Both sides have two rows. Only the tombstone is newer. A different UTC
# spelling on the untouched issue must not suggest two-way divergence.
ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
db_before="$(doctor_fixture_sha256 "$target/.beads/beads.db")"
for phase in before after; do
    report="$base/tracker-$phase.json"
    "$ee_bin" doctor --workspace "$target" --full --json > "$report"
    jq -es '
        length == 1 and (.[0] | .schema == "ee.response.v2" and .success == true and
            (has("error") | not) and .data.command == "doctor" and .data.healthy == true and
            any(.data.checks[]; .name == "beads_tracker" and .tier == "advisory" and
                .severity == "warning" and .errorCode == "EE-E210" and
                .repair == "br sync --flush-only"))
    ' "$report" >/dev/null
    cmp "$target/.beads/issues.jsonl" "$base/issues.before-delete.jsonl"
    test "$db_before" = "$(doctor_fixture_sha256 "$target/.beads/beads.db")"
    if [ "$phase" = before ]; then
        "$ee_bin" doctor --workspace "$target" --fix --json > "$base/tracker-fix.json"
        doctor_fixture_assert_advisory_receipt "$base/tracker-fix.json" beads_jsonl_drift rewrite_jsonl
        jq -e '.data.fixerResults[0].evidence |
            .kind == "beads_jsonl_drift" and .authority == "database_authoritative" and
            .expectedRowCount == 2 and .jsonlRowCount == 2
        ' "$base/tracker-fix.json" >/dev/null
        cmp "$target/.beads/issues.jsonl" "$base/issues.before-delete.jsonl"
        test "$db_before" = "$(doctor_fixture_sha256 "$target/.beads/beads.db")"
    fi
done
