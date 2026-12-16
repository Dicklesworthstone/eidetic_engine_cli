#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"
FM="fm-schema_migrations-shard-fanout-catalog-hash-mismatch"
trap 'printf "%s assertion failed at line %s\n" "$FM" "$LINENO" >&2' ERR
if [ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" != "1" ]; then
    printf '%s assertion requires EE_DOCTOR_FIXTURE_RUN_EE=1; marker-only checks are insufficient\n' "$FM" >&2
    exit 2
fi
target="$(doctor_fixture_target)"
ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
base="$target/.fixture_baseline"
test -f "$(doctor_fixture_marker_dir "$target")/$FM.json"
ee_isolate_data_dirs "$base"
# shellcheck disable=SC1091
. "$base/env.sh"
shard="$target/$(cat "$base/shard-path")"

# Compare the content separately from the catalog and the routing posture.
test "$(doctor_fixture_sha256 "$shard")" != "$(doctor_fixture_sha256 "$base/shard.migrated.db")"
before="$(doctor_fixture_sha256 "$shard")"
test "$(doctor_fixture_sha256 "$base/shard-root/catalog.db")" = "$(cat "$base/catalog.before")"
doctor_fixture_assert_report_only "$FM" shard_fanout EE-E212 full "$(cat "$base/shard-path")"
"$ee_bin" doctor --workspace "$target" --only EE-E212 --json > "$base/doctor-selected.json"
jq -es '
    length == 4 and all(.[]; .success == true) and
    (.[3].data | .healthy == true and .posture == "ok" and (.checks | length == 1)) and
    (map([.data.checks[] | select(.name == "shard_fanout")]) |
        all(.[]; length == 1 and (.[0] |
            .tier == "advisory" and .severity == "warning" and
            .repair == "ee migrate shard-fanout --workspace . --dry-run --json" and
            (.message | contains("legacy database")))) and
        (.[0][0] | .errorCode == "EE-E102" and
            (.message | contains("matches its catalog receipt"))) and
        all(.[1:][]; .[0].errorCode == "EE-E212" and
            (.[0].message | contains("shard_fanout_target_hash_mismatch"))))
' "$base/doctor-before.json" "$base/report-before.json" "$base/report-after.json" \
    "$base/doctor-selected.json" >/dev/null
"$ee_bin" doctor --workspace "$target" --json > "$base/doctor-concise.json"
jq -e '.success and .data.healthy and .data.posture == "ok" and .data.actionable == []' \
    "$base/doctor-concise.json" >/dev/null
test "$(doctor_fixture_sha256 "$base/shard-root/catalog.db")" = "$(cat "$base/catalog.before")"
# Exercise the suggested preview without executing text from the response.
"$ee_bin" migrate shard-fanout --workspace "$target" --dry-run --json > "$base/plan-after.json"
jq -e --arg shard "$shard" '
    .success and .data.dryRun and
    (.data.plan | .routingModeAfterApply == "legacy" and
        [.blockers[].code] == ["shard_fanout_target_hash_mismatch"] and
        any(.workspaces[]; .shardPath == $shard and
            [.blockers[].code] == ["shard_fanout_target_hash_mismatch"]))
' "$base/plan-after.json" >/dev/null
test "$(doctor_fixture_sha256 "$shard")" = "$before"
test "$(doctor_fixture_sha256 "$base/shard-root/catalog.db")" = "$(cat "$base/catalog.before")"
