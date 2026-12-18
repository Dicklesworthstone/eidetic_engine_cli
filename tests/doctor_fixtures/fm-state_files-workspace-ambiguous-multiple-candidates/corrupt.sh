#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$SCRIPT_DIR/../lib.sh"

# NOT-DETECTED, PINNED GAP (bd-2oh15 ruling c9986): two initialized
# workspaces are both candidates for one command. --workspace names the
# target while EE_WORKSPACE names a second healthy workspace, and --workspace
# silently wins. ee workspace resolve reports
# workspace_explicit_environment_conflict; doctor reports nothing. The second
# workspace lives under .fixture_baseline (outside the content digest), and
# .fixture_baseline/env.sh records the environment for assert.sh.
FM="fm-state_files-workspace-ambiguous-multiple-candidates"
target="$(doctor_fixture_target)"
doctor_fixture_pin_binary
ee_bin="$EE_DOCTOR_FIXTURE_BINARY"
export EE_EMBED_DOWNLOAD="${EE_EMBED_DOWNLOAD:-off}"
unset EE_WORKSPACE
doctor_fixture_prepare_target "$target"
doctor_fixture_healthy_store "$FM" "$target" "$ee_bin"
base="$target/.fixture_baseline"

other="$base/other-workspace"
mkdir -p "$other"
"$ee_bin" --workspace "$other" init --skip-boilerplate --json > "$base/other-init.json"
jq -e '.schema == "ee.response.v2" and .success == true' "$base/other-init.json" >/dev/null

# Resolution is run from inside the target, so the workspace discovered from
# the current directory is the target itself and cannot add a second finding.
# Negative control: without EE_WORKSPACE there is exactly one candidate.
(cd "$target" && "$ee_bin" --workspace "$target" --json workspace resolve) > "$base/resolve-control.json"
doctor_fixture_check_resolution "$base/resolve-control.json" "$target"

export EE_WORKSPACE="$other"
LC_ALL=C printf 'export EE_WORKSPACE=%q\n' "$other" > "$base/env.sh"
(cd "$target" && "$ee_bin" --workspace "$target" --json workspace resolve) > "$base/resolve-ambiguous.json"
if ! doctor_fixture_check_resolution "$base/resolve-ambiguous.json" "$target" "$other"; then
    printf 'workspace-ambiguous fixture: resolve did not report exactly workspace_explicit_environment_conflict; see %s\n' \
        "$base/resolve-ambiguous.json" >&2
    exit 1
fi
doctor_fixture_corrupt "$FM" "P1" "state_files"
printf 'real ambiguity confirmed: --workspace %s vs EE_WORKSPACE %s (workspace_explicit_environment_conflict)\n' \
    "$target" "$other" >&2
