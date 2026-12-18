#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# Use the same per-fixture isolation, labels, binary and assertions as the
# safety harness. Marker-only fixtures cannot count toward a round trip.
if [ "${EE_DOCTOR_FIXTURE_RUN_EE:-0}" != 1 ]; then
    echo 'run_all: set EE_DOCTOR_FIXTURE_RUN_EE=1 to run real doctor fixtures' >&2
    exit 2
fi
exec "$SCRIPT_DIR/../../scripts/verify-undo.sh"
