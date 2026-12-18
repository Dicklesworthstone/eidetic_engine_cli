#!/usr/bin/env bash
# scripts/verify-crash-recovery.sh — Phase 5 crash-mid-fix test.
#
# Simulates SIGKILL mid-fix: spawn `ee doctor --fix`, kill it after a
# short delay, then re-run `ee doctor --fix`. Asserts the second run
# either:
#   * completes with a successful fix summary (exit 0)
#   * reports a conflicting doctor lock at startup (exit 2)
#   * refuses an unsafe doctor lifecycle path (exit 7)
#   * exits 6 in the ONE admissible guidance-only state (bd-2oh15 ruling
#     c10026): an ee.response.v2 success envelope with no error, every
#     data.unresolvedCoreChecks entry guidance-class (fixMode auto_guidance or
#     manual), every fixer receipt guidance_recorded, and the store bytes
#     unchanged by the retry. Any other exit 6 fails.
#
# Never leaves the workspace in an undefined state (no `--fix` partial
# half-writes visible to readers). The workspace and the run outputs are kept
# for inspection; nothing is removed.

set -euo pipefail
# bd-z6g1s: this script had no SCRIPT_DIR/REPO_ROOT of its own, unlike its four
# siblings, so they are introduced here to reach the shared resolver.
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
# Prefer the binary this checkout BUILT over whatever `ee` is on PATH, but only
# when it can actually execute here. run-safety-harness.sh exports
# EE_DOCTOR_FIXTURE_BINARY, so this default applies only to a standalone
# invocation -- the case that used to grade an installed binary while printing
# nothing about which one it used.
# shellcheck source=scripts/lib/ee_binary_resolution.sh
# shellcheck disable=SC1091
source "$REPO_ROOT/scripts/lib/ee_binary_resolution.sh"
EE_BIN="$(ee_resolve_fixture_binary verify-crash-recovery)"

if ! command -v "$EE_BIN" >/dev/null 2>&1; then
    # A harness that ran nothing is not a pass (bd-2oh15 ruling, option a).
    echo "verify-crash-recovery: SKIPPED: ee binary '$EE_BIN' not found; set EE_DOCTOR_FIXTURE_BINARY" >&2
    exit 3
fi
if ! command -v jq >/dev/null 2>&1; then
    echo "verify-crash-recovery: jq required" >&2
    exit 64
fi

# The workspace under test, and a separate directory for the run outputs so
# they are never part of the store digest.
# A caller umask of 022 would create .ee with mode 0755. Doctor would
# legitimately tighten it, adding a second repair to a guidance-only case.
umask 077
target="$(mktemp -d "${TMPDIR:-/tmp}/ee-doctor-crash.XXXXXX")"
work="$(mktemp -d "${TMPDIR:-/tmp}/ee-doctor-crash-work.XXXXXX")"
ee_isolate_data_dirs "$work" || exit 3
mkdir -p "$target/.ee"
echo "verify-crash-recovery: workspace=$target outputs=$work" >&2

# Store bytes: every regular file except doctor's own run directory and
# coordination files (.doctor/, .doctor.lock, ee.write.lock) and the transient
# ee.db-shm.
store_digest() {
    find "$1" -type f \
        -not -path '*/.doctor/*' \
        -not -name '.doctor.lock' \
        -not -name 'ee.write.lock' \
        -not -name 'ee.db-shm' \
        -exec shasum -a 256 -- {} + | LC_ALL=C sort | shasum -a 256
}

# Spawn a doctor --fix, SIGKILL it shortly after start.
"$EE_BIN" doctor --workspace "$target" --fix --json > "$work/run1.json" 2> "$work/run1.stderr" &
victim=$!
# Race window: 100ms is short enough that the doctor may or may not have
# reached the chokepoint; both outcomes are valid.
sleep 0.1
kill -9 "$victim" 2>/dev/null || true
wait "$victim" 2>/dev/null || true

# Now retry, digesting the store around it.
store_digest "$target" > "$work/store-before-retry.sha256"
rc=0
"$EE_BIN" doctor --workspace "$target" --fix --json > "$work/run2.json" 2> "$work/run2.stderr" || rc=$?
store_digest "$target" > "$work/store-after-retry.sha256"

# Configuration failures share exit 2 with a lost lock. Only count a
# refusal that identifies the expected failure at the doctor boundary.
if ! jq -es --argjson rc "$rc" '
    def summary:
        .schema == "ee.response.v2" and .success == true and (has("error") | not) and
        .data.schema == "ee.doctor.fix_summary.v1" and
        (.data.runId | type == "string" and length > 0) and
        (.data.unresolvedCoreChecks | type == "array") and
        .data.unresolvedCoreCheckCount == (.data.unresolvedCoreChecks | length) and
        (.data.fixerResults | type == "array") and
        .data.fixerResultCount == (.data.fixerResults | length) and
        .data.attemptedFixerCount == .data.fixerResultCount and
        .data.failedFixerCount == 0 and .data.skippedFixerCount == 0 and
        .data.guidanceOnlyFixerCount ==
            ([.data.fixerResults[] | select(.outcome == "guidance_recorded")] | length) and
        all(.data.fixerResults[];
            .outcome == "applied" or .outcome == "idempotent_noop" or .outcome == "guidance_recorded");
    def refusal:
        .schema == "ee.error.v2" and .success != true and (has("data") | not);
    length == 1 and (.[0] |
        if $rc == 0 then
            summary and .data.status == "completed_ok" and .data.unresolvedCoreCheckCount == 0
        elif $rc == 6 then
            .data.fixerResults as $receipts |
            summary and .data.status == "completed_partial" and
            .data.unresolvedCoreCheckCount > 0 and
            all(.data.unresolvedCoreChecks[]; .fixMode == "auto_guidance" or .fixMode == "manual") and
            .data.guidanceOnlyFixerCount == .data.fixerResultCount and
            all($receipts[]; .outcome == "guidance_recorded") and
            all(.data.unresolvedCoreChecks[] | select(.fixMode == "auto_guidance") | .fixFinding;
                type == "string" and length > 0 and
                (. as $finding | any($receipts[]; .findingCode == $finding)))
        elif $rc == 2 then
            refusal and .error.code == "doctor_concurrency_lost" and
            .error.details.phase == "start"
        elif $rc == 7 then
            refusal and
            (.error.code == "doctor_run_root_symlink_refused" or
             .error.code == "doctor_run_root_changed" or .error.code == "doctor_latest_entry_unsafe")
        else false end)
' "$work/run2.json" >/dev/null; then
    echo "verify-crash-recovery: FAIL — unexpected retry result (exit=$rc, see $work/run2.json)" >&2
    exit 1
fi
if [ "$rc" -ne 0 ] && ! cmp -s "$work/store-before-retry.sha256" "$work/store-after-retry.sha256"; then
    echo "verify-crash-recovery: FAIL — retry exit=$rc changed store bytes" >&2
    exit 1
fi
echo "verify-crash-recovery: PASS (retry exit=$rc)" >&2
