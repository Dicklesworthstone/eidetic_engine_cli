#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

FM=fm-state_files-workspace-identity-mismatch
target="$(ee_storage_root "$(doctor_fixture_target)")"
doctor_fixture_prepare_target "$target"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
origin="$base/origin"
mkdir -p "$origin/.fixture_baseline" "$target/.ee"
doctor_fixture_seed_image "$FM" "$origin"
source_db="$origin/.fixture_baseline/seed.db"
test "$(sqlite3 -readonly "$source_db" 'SELECT path FROM workspaces')" = "$origin"
(set -C; cat "$source_db" > "$target/.ee/ee.db")
doctor_fixture_corrupt "$FM" P0 state_files
