#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

FM=fm-state_files-workspace-identity-mismatch
[ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" = 1 ] || exit 2
target="$(doctor_fixture_target)"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
db="$target/.ee/ee.db"
cmp "$base/origin/.fixture_baseline/seed.db" "$db"
test ! -e "$target/.ee/index"
doctor_fixture_assert_report_only "$FM" database EE-E103 concise .ee/ee.db
doctor_fixture_assert_store_blocked EE-E103 "ee workspace resolve --workspace . --json" \
    "$base/report-before.json" "$base/report-after.json"
test ! -e "$target/.ee/index"
test "$(sqlite3 -readonly "$db" 'SELECT path FROM workspaces')" = "$base/origin"
