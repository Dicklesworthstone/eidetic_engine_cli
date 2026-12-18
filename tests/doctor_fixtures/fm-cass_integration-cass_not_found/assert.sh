#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
FM="fm-cass_integration-cass_not_found"
if [ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" != "1" ]; then
    printf '%s assertion requires EE_DOCTOR_FIXTURE_RUN_EE=1; marker-only checks are insufficient\n' "$FM" >&2
    exit 2
fi
target="$(doctor_fixture_target)"
doctor_fixture_isolate "$target"
base="$target/.fixture_baseline"
test -f "$(doctor_fixture_marker_dir "$target")/$FM.json"
doctor_fixture_pin_binary
if ! path_without_cass="$(doctor_fixture_path_without_cass "$base/path-without-cass")"; then
    printf 'fixture assert: could not reproduce the PATH without cass\n' >&2
    exit "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED"
fi
export PATH="$path_without_cass"
doctor_fixture_assert_report_only "$FM" "cass" "EE-E506" full "-"
