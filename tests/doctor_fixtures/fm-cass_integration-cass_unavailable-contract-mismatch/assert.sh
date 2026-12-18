#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"
[ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" = 1 ] || exit 2
FM=fm-cass_integration-cass_unavailable-contract-mismatch
target="$(doctor_fixture_target)"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
test -f "$(doctor_fixture_marker_dir "$target")/$FM.json"
export EE_CASS_BINARY="$base/not-cass"
test -x "$EE_CASS_BINARY"
test ! -L "$EE_CASS_BINARY"
doctor_fixture_assert_report_only "$FM" cass EE-E507 full "-"
for report in "$base/report-before.json" "$base/report-after.json"; do
    jq -e '.data.healthy == true and any(.data.checks[];
        .name == "cass" and .tier == "advisory" and .severity == "ok" and
        .errorCode == "EE-E507" and (.message | contains("cass_limited")) and
        .repair == "cass health")' "$report" >/dev/null
done
test ! -e "$EE_CASS_BINARY.invoked"
doctor_fixture_content_digest "$target" | cmp "$base/before.sha256" -
