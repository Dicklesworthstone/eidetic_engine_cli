#!/usr/bin/env bash
set -euo pipefail
umask 077
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"

FM=fm-state_files-invalid-database-header
[ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" = 1 ] || exit 2
target="$(doctor_fixture_target)"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
db="$target/.ee/ee.db"
test "$(head -c 1 "$db")" = X
cmp "$base/seed.db" "$db" 1 1
"${EE_DOCTOR_FIXTURE_BINARY:-ee}" doctor --workspace "$target" --json > "$base/before.json"
doctor_fixture_content_digest "$target" | cmp "$base/before.sha256" -
doctor_fixture_assert_guidance_only "$FM" database_corrupted database EE-E202 .ee/index-rebuild-request.json
doctor_fixture_assert_store_blocked EE-E202 "ee backup list --workspace ." \
    "$base/before.json" "$base/doctor-after.json"
jq -e '.data.posture == "blocked" and any(.data.actionable[];
    .name == "database" and (.message | contains("SQLite file header")))' "$base/before.json" >/dev/null
jq -e '.data.actionCount == 1 and .data.guidanceOnlyFixerCount == 1 and
    .data.fixerResultCount == 1' "$base/doctor-fix.json" >/dev/null
test ! -e "$db-shm"
doctor_fixture_content_digest "$target" | cmp "$base/before.sha256" -
