#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

FM=fm-state_files-missing-database-with-wal
target="$(ee_storage_root "$(doctor_fixture_target)")"
doctor_fixture_prepare_target "$target"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
ee_bin="${EE_DOCTOR_FIXTURE_BINARY:-ee}"

# In the same workspace, verify the advice before any sign of a prior store.
"$ee_bin" doctor --workspace "$target" --json > "$base/fresh.json"
jq -es 'length == 1 and .[0].success == true and
    any(.[0].data.actionable[]; .name == "database" and .errorCode == "EE-E200"
        and .repair == "ee init --workspace .")' "$base/fresh.json" >/dev/null
doctor_fixture_seed_image "$FM" "$target" wal
test ! -e "$target/.ee/ee.db"
(set -C; cat "$base/seed.db-wal" > "$target/.ee/ee.db-wal")
doctor_fixture_corrupt "$FM" P0 state_files
