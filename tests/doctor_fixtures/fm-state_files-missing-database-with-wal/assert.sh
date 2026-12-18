#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

FM=fm-state_files-missing-database-with-wal
[ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" = 1 ] || exit 2
target="$(doctor_fixture_target)"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
db="$target/.ee/ee.db"
check_orphan() {
    test ! -e "$db" && test ! -L "$db" || return 1
    test ! -e "$db-shm"
    cmp "$base/seed.db-wal" "$db-wal"
    doctor_fixture_content_digest "$target" | cmp "$base/before.sha256" -
}
check_orphan
"${EE_DOCTOR_FIXTURE_BINARY:-ee}" doctor --workspace "$target" --json > "$base/before.json"
check_orphan
doctor_fixture_assert_guidance_only "$FM" database_missing database EE-E200 .ee/ee.db
check_orphan
doctor_fixture_assert_store_blocked EE-E200 "ee backup list --workspace ." \
    "$base/before.json" "$base/doctor-after.json"
jq -e '.data.actionCount == 1 and .data.guidanceOnlyFixerCount == 1 and
    .data.fixerResultCount == 1' "$base/doctor-fix.json" >/dev/null
