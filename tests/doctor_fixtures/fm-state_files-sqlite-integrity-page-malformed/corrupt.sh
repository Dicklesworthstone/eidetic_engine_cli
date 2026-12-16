#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

# Preserve the entire healthy image. No live WAL frames may mask the damage.
FM="fm-state_files-sqlite-integrity-page-malformed"
target="$(doctor_fixture_target)"
ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"
command -v "$ee_bin" >/dev/null
command -v python3 >/dev/null
doctor_fixture_prepare_target "$target"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
export EE_DATABASE_PATH="$base/ee.db.original"
doctor_fixture_healthy_store "$FM" "$target" "$ee_bin"
"$ee_bin" maintenance wal-checkpoint --workspace "$target" --database "$EE_DATABASE_PATH" \
    --mode truncate --json > "$base/checkpoint.json"
jq -e '.success == true' "$base/checkpoint.json" >/dev/null

db="$target/.ee/ee.db"
if [ -s "$EE_DATABASE_PATH-wal" ] && [ "$(wc -c < "$EE_DATABASE_PATH-wal")" -gt 32 ]; then
    printf 'page fixture requires a checkpointed store\n' >&2
    exit 1
fi
doctor_fixture_damaged_copy "$EE_DATABASE_PATH" "$db" > "$base/page.txt"
doctor_fixture_verify_damaged_page "$db" "$(cat "$base/page.txt")" > "$base/integrity-corrupt.txt"

doctor_fixture_corrupt "$FM" "P0" "state_files"
