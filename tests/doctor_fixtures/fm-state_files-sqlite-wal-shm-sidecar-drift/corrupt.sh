#!/usr/bin/env bash
set -euo pipefail
# Match the engine's private store permissions on both new copies. A caller
# with umask 022 would otherwise plant an unrelated EE-E208 repair.
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

FM="fm-state_files-sqlite-wal-shm-sidecar-drift"
trap 'printf "%s setup failed at line %s\n" "$FM" "$LINENO" >&2' ERR
target="$(doctor_fixture_target)"
ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
doctor_fixture_prepare_target "$target"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
export EE_EMBED_DOWNLOAD=off

# Build both generations under the same workspace identity. Keep the healthy
# database outside the default path so the disputed pair needs two NEW files.
export EE_DATABASE_PATH="$base/seed.db"
run_ee() {
    "$ee_bin" "$@" --workspace "$target" --json
}
run_ee init --skip-boilerplate > "$base/init.json"
run_ee remember "Check every ledger receipt before publication." > "$base/first.json"
wal_bytes="$(wc -c < "$EE_DATABASE_PATH-wal")"
printf '%s first WAL bytes=%s\n' "$FM" "$wal_bytes" >&2
test "$wal_bytes" -gt 32
cp "$EE_DATABASE_PATH-wal" "$base/first.wal"
run_ee maintenance wal-checkpoint --database "$EE_DATABASE_PATH" --mode truncate > "$base/checkpoint.json"
run_ee remember "Keep transaction journals adjacent to their source database." > "$base/second.json"
run_ee maintenance wal-checkpoint --database "$EE_DATABASE_PATH" --mode truncate > "$base/later.json"
run_ee doctor > "$base/healthy.json"
doctor_fixture_assert_health_report "$FM" "$base/healthy.json"
run_ee index status > "$base/ready.json"
run_ee memory list > "$base/both.json"

# No live sidecar is edited or moved. Refuse to touch existing destinations.
(
    set -C
    cat "$EE_DATABASE_PATH" > "$target/.ee/ee.db"
    cat "$base/first.wal" > "$target/.ee/ee.db-wal"
)
unset EE_DATABASE_PATH
run_ee index status > "$base/drift.json"
run_ee memory list > "$base/visible.json"
jq -c '.data | {health,dbGeneration,indexGeneration}' "$base/ready.json" "$base/drift.json" >&2
jq -c '.data | {total_count, visible: (.memories | length)}' "$base/both.json" "$base/visible.json" >&2
jq -es '
    length == 2 and all(.[]; .success == true) and
    (.[0].data | .health == "ready" and (.indexGeneration | type == "number") and
        .indexGeneration == .dbGeneration) and
    (.[1].data | .health == "stale" and (.dbGeneration | type == "number") and
        .dbGeneration < .indexGeneration) and
    .[1].data.indexGeneration == .[0].data.indexGeneration
' "$base/ready.json" "$base/drift.json" >/dev/null
jq -es '
    .[0].data.memoryId as $first | .[1].data.memoryId as $second |
    length == 4 and all(.[]; .success == true) and
    ($first | type == "string") and ($second | type == "string") and $first != $second and
    ([.[2].data.memories[].id] | sort) == ([$first, $second] | sort) and
    [.[3].data.memories[].id] == [$first]
' "$base/first.json" "$base/second.json" "$base/both.json" "$base/visible.json" >/dev/null
cmp "$base/seed.db" "$target/.ee/ee.db"
cmp "$base/first.wal" "$target/.ee/ee.db-wal"
doctor_fixture_corrupt "$FM" "P0" "state_files"
