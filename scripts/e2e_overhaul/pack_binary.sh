#!/usr/bin/env bash
# N1 - binary context pack smoke harness.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/e2e_overhaul/lib/shared.sh
source "$SCRIPT_DIR/lib/shared.sh"

require_jq
START_SECONDS="$(python3 -c 'import time; print(time.monotonic())')"
epic_setup "pack_binary"
# epic_setup relaxes errexit for assertions. Failed writers and readers
# must still fail the run even when they left usable bytes on disk.
set -e

MEMORY="Binary pack smoke item alpha should be retrievable by the binary pack harness."
ee_workspace remember \
    --level procedural \
    --kind rule \
    "$MEMORY" --json >/dev/null

PACK_STANDARD="$EPIC_WORKSPACE/pack_binary_standard.eepk"
PACK_ONE="$EPIC_WORKSPACE/pack_binary_one.eepk"
PACK_TWO="$EPIC_WORKSPACE/pack_binary_two.eepk"

# Pin the decision instant after the write, including subsecond precision.
# A read must not add another ledger selection to the next read's inputs.
AS_OF="$(python3 -c 'from datetime import datetime, timezone; print(datetime.now(timezone.utc).isoformat())')"
write_pack() {
    local destination="$1"
    shift
    "$EE_BINARY" --format binary context "binary pack smoke item alpha" \
        --workspace "$EPIC_WORKSPACE" --max-tokens 600 --as-of "$AS_OF" \
        --read-only "$@" --output "$destination" >/dev/null
}

# The standard JSON footer includes live slo.actuals.elapsedMs. Compact packs
# omit actuals but still report the measured time in an over-budget warning.
# Keep default coverage and use the existing 2 s warning profile for the
# byte comparison. Debug builds can take >500 ms even for this one item.
# Retain every byte, including the content digest and any warning.
write_pack "$PACK_STANDARD"
write_pack "$PACK_ONE" --compact --resource-profile swarm_heavy
write_pack "$PACK_TWO" --compact --resource-profile swarm_heavy

if cmp -s "$PACK_ONE" "$PACK_TWO"; then
    e2e_log_assert_eq "identical" "identical" "pack_binary_deterministic_bytes"
else
    e2e_log_assert_eq "different" "identical" "pack_binary_deterministic_bytes" || true
fi

READER_JSON="$(python3 "$REPO_ROOT/examples/pack_binary_reader.py" "$PACK_STANDARD" --item 0)"
assert_jq "$READER_JSON" ".schema" "ee.pack.bin.v1" "pack_binary_reader_schema" || true
assert_jq "$READER_JSON" ".version" "1" "pack_binary_reader_version" || true
assert_jq "$READER_JSON" ".items > 0" "true" "pack_binary_reader_nonempty_items" || true
assert_jq "$READER_JSON" ".slices[0].content" "$MEMORY" "pack_binary_reader_zero_copy_slice" || true
COMPACT_JSON="$(python3 "$REPO_ROOT/examples/pack_binary_reader.py" "$PACK_ONE" --item 0)"
assert_jq "$COMPACT_JSON" ".slices[0].content" "$MEMORY" "pack_binary_compact_slice" || true

ELAPSED_MS="$(python3 -c "import time; print(int((time.monotonic() - float('$START_SECONDS')) * 1000))")"
e2e_log_note "pack_binary_summary passed=${EE_TEST_LOG_ASSERTS_PASS} failed=${EE_TEST_LOG_ASSERTS_FAIL} elapsed_ms=${ELAPSED_MS}"

if [ "${EE_TEST_LOG_ASSERTS_FAIL:-0}" -gt 0 ]; then
    exit 1
fi
