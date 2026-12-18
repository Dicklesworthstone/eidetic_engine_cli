#!/usr/bin/env bash
set -euo pipefail
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$(dirname "${BASH_SOURCE[0]}")/../lib.sh"

# corrupt.sh records the tool path used to witness EE-E506. Keep the selected
# ee executable even when it originally shared a directory with cass.
target="$(doctor_fixture_target)"
doctor_fixture_isolate "$target"
if ! IFS= read -r path_without_cass < "$target/.fixture_baseline/path-without-cass" ||
   [ -z "$path_without_cass" ] || PATH="$path_without_cass" command -v cass >/dev/null; then
    echo "condition: could not exclude cass from PATH" >&2
    exit "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED"
fi
unset EE_CASS_BINARY
export PATH="$path_without_cass"
exec "$@"
