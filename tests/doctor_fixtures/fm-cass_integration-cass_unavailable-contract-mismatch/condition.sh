#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"
target="$(doctor_fixture_target)"
doctor_fixture_isolate "$target"
EE_CASS_BINARY="$target/.fixture_baseline/not-cass"
if [ ! -f "$EE_CASS_BINARY" ] || [ ! -x "$EE_CASS_BINARY" ] || [ -L "$EE_CASS_BINARY" ]; then
    echo "condition: missing executable with mismatched CASS name" >&2
    exit "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED"
fi
export EE_CASS_BINARY
exec "$@"
