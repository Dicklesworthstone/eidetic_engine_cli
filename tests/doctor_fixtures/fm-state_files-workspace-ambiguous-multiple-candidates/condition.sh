#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"

# condition.sh <command> [args...] (contract in lib.sh, doctor_fixture_under_condition).
# The damage is the environment: EE_WORKSPACE names a second workspace while
# --workspace names the target. Apply it, check it with the same witness
# assert.sh uses, then run the command from inside the target.
FM="fm-state_files-workspace-ambiguous-multiple-candidates"
target="$(doctor_fixture_target)"
doctor_fixture_isolate "$target"
base="$target/.fixture_baseline"
not_applied() {
    printf 'condition: %s not applied: %s\n' "$FM" "$1" >&2
    exit "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED"
}
EE_WORKSPACE="$(doctor_fixture_other_workspace "$target")" ||
    not_applied "invalid second workspace or environment receipt"
export EE_WORKSPACE
doctor_fixture_pin_binary || not_applied "missing fixture binary"
cd "$target" || not_applied "cannot enter workspace"
"$EE_DOCTOR_FIXTURE_BINARY" --workspace "$target" --json workspace resolve > "$base/condition-resolve.json" 2>/dev/null ||
    not_applied "workspace resolve failed"
doctor_fixture_check_resolution "$base/condition-resolve.json" "$target" "$EE_WORKSPACE" ||
    not_applied "resolve does not report workspace_explicit_environment_conflict"
exec "$@"
