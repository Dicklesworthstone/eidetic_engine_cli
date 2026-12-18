#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"

# REPORT-ONLY, FULL MODE ONLY (bd-2oh15 c9850): the failure is environmental --
# cass is not resolvable on PATH. This records a PATH with every directory that
# holds a `cass` executable removed; assert.sh runs doctor under it. doctor
# --full reports cass EE-E506; concise doctor shows nothing; EE-E506 has no
# dispatch.
FM="fm-cass_integration-cass_not_found"
target="$(doctor_fixture_target)"
doctor_fixture_pin_binary
ee_bin="$EE_DOCTOR_FIXTURE_BINARY"
export EE_EMBED_DOWNLOAD="${EE_EMBED_DOWNLOAD:-off}"
doctor_fixture_prepare_target "$target"
doctor_fixture_healthy_store "$FM" "$target" "$ee_bin"
base="$target/.fixture_baseline"

if ! path_without_cass="$(doctor_fixture_path_without_cass)"; then
    printf 'cass_not_found fixture requires jq and shasum on an absolute PATH without cass\n' >&2
    exit 2
fi
printf '%s\n' "$path_without_cass" > "$base/path-without-cass"

doctor_fixture_corrupt "$FM" "P1" "cass_integration"
PATH="$path_without_cass" "$ee_bin" doctor --workspace "$target" --full --json > "$base/doctor-corrupt.json"
if ! jq -e 'any(.. | objects | select(has("name") and has("errorCode")); .name == "cass" and .errorCode == "EE-E506")' \
    "$base/doctor-corrupt.json" >/dev/null; then
    printf 'cass_not_found fixture: doctor --full did not report cass EE-E506; see %s\n' "$base/doctor-corrupt.json" >&2
    exit 1
fi
printf 'real environment confirmed: cass absent from PATH (doctor --full: cass EE-E506)\n' >&2
