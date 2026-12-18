#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"
# shellcheck source=scripts/lib/e2e_tmproot.sh
. "$SCRIPT_DIR/../../../scripts/lib/e2e_tmproot.sh"
[ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" = 1 ] || exit 2
doctor_fixture_assert_graph_guidance fm-graph_subsystem-snapshot-missing not_found
