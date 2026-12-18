#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"

# Use the same pressure response as the fixture's --full witness.
target="$(doctor_fixture_target)"
doctor_fixture_isolate "$target"
fakebin="$target/.fixture_baseline/fakebin"
export PATH="$fakebin:$PATH"
if [ ! -x "$fakebin/rch" ] || [ "$(command -v rch)" != "$fakebin/rch" ]; then
    echo "condition: the fixture rch is unavailable" >&2
    exit "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED"
fi
exec "$@"
