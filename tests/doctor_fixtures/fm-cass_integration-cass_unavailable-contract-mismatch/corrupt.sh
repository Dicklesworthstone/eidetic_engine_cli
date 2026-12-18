#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"
umask 077
FM=fm-cass_integration-cass_unavailable-contract-mismatch
target="$(ee_storage_root "$(doctor_fixture_target)")"
doctor_fixture_prepare_target "$target"
base="$target/.fixture_baseline"
ee_isolate_data_dirs "$base"
ee_bin="$(command -v "${EE_DOCTOR_FIXTURE_BINARY:-ee}")"
doctor_fixture_healthy_store "$FM" "$target" "$ee_bin"

# First separate absence (EE-E506) from the wrong executable name (EE-E507).
PATH="$base" "$ee_bin" doctor --workspace "$target" --full --json > "$base/absent.json"
jq -es 'length == 1 and .[0].success == true and any(.[0].data.checks[];
    .name == "cass" and .errorCode == "EE-E506")' "$base/absent.json" >/dev/null
printf '%s\n' '#!/bin/sh' 'echo invoked >> "$0.invoked"' 'exit 1' > "$base/not-cass"
chmod 700 "$base/not-cass"
doctor_fixture_corrupt "$FM" P1 cass_integration
doctor_fixture_under_condition "$SCRIPT_DIR" "$target" "$ee_bin" doctor \
    --workspace "$target" --full --json > "$base/limited.json"
jq -es 'length == 1 and .[0].success == true and any(.[0].data.checks[];
    .name == "cass" and .errorCode == "EE-E507")' "$base/limited.json" >/dev/null
test ! -e "$base/not-cass.invoked"
