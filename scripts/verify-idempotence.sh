#!/usr/bin/env bash
# scripts/verify-idempotence.sh — Phase 5 idempotence test for ee doctor.
#
# For each tested fixture: run `ee doctor --fix` twice. Both runs must emit
# an ee.response.v2 envelope with ee.doctor.fix_summary.v1 data, and the
# SECOND run must be idempotent, which means all of (bd-2oh15 strand 4,
# ruling c9954):
#   (a) the workspace bytes are identical across the second run;
#   (b) the second run takes zero NON-guidance actions
#       (actionCount - guidanceOnlyFixerCount == 0);
#   (c) the second run records the same guidance set as the first (the
#       finding codes of its guidance_recorded fixers).
# Re-issuing the same guidance is correct: the problem is still there. A
# changed or extra guidance on a repeat run is a real idempotence failure.
#
# Fixtures are bucketed by manifest label like verify-undo.sh: COVERAGE and
# GAP fixtures run; UNTESTED (UNCLASSIFIED, UNRESOLVED) marker-only fixtures
# are not run, never count as passes and never fail this script.
#
# `--fix` and `--only <FM>` conflict at the CLI level, so both invocations run
# the full doctor without the per-FM filter.
#
# A fixture whose damage is not in the store's bytes (an environment, a live
# lock holder) ships a condition.sh, and both runs go through
# doctor_fixture_under_condition (bd-2oh15 ruling t2250 R2). A run whose
# condition could not be applied is counted as condition_not_applied: never a
# pass, and it fails this script.
#
# Driven by scripts/run-safety-harness.sh.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
FIXTURE_ROOT="${EE_DOCTOR_FIXTURE_ROOT:-${TMPDIR:-/tmp}/ee-doctor-fixtures-idem}"
FIXTURES_SRC="${EE_DOCTOR_FIXTURES_SRC:-$REPO_ROOT/tests/doctor_fixtures}"
MANIFEST="$FIXTURES_SRC/manifest.json"
# bd-z6g1s: prefer the binary this checkout BUILT over whatever `ee` is on
# PATH, but only when it can actually execute here. run-safety-harness.sh
# exports EE_DOCTOR_FIXTURE_BINARY, so this default applies only to a
# standalone invocation -- the case that used to grade an installed binary
# while printing nothing about which one it used.
# shellcheck source=scripts/lib/ee_binary_resolution.sh
# shellcheck disable=SC1091
source "$REPO_ROOT/scripts/lib/ee_binary_resolution.sh"
EE_BIN="$(ee_resolve_fixture_binary verify-idempotence)"

if ! command -v "$EE_BIN" >/dev/null 2>&1; then
    # A harness that ran nothing is not a pass (bd-2oh15 ruling, option a).
    echo "verify-idempotence: SKIPPED: ee binary '$EE_BIN' not found; set EE_DOCTOR_FIXTURE_BINARY" >&2
    exit 3
fi
if ! command -v jq >/dev/null 2>&1; then
    echo "verify-idempotence: jq required" >&2
    exit 64
fi
if [ ! -f "$MANIFEST" ]; then
    echo "verify-idempotence: fixture manifest $MANIFEST missing" >&2
    exit 64
fi
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$FIXTURES_SRC/lib.sh"

runtime_root="$(mktemp -d "${TMPDIR:-/tmp}/ee-idempotence-home.XXXXXX")"
mkdir -p "$FIXTURE_ROOT"
PASS=0
FAIL=0
SKIP=0
UNTESTED=0
NOT_APPLIED=0
CONDITIONED=0
FAILED_FMS=""
SKIPPED_FMS=""
NOT_APPLIED_FMS=""

guidance_set() {
    jq -r '[.data.fixerResults[]? | select(.outcome == "guidance_recorded") | .findingCode] | unique | join(",")' "$1"
}

shopt -s nullglob
for fm_dir in "$FIXTURES_SRC"/fm-*; do
    fm_id="$(basename "$fm_dir")"
    bucket="$(doctor_fixture_bucket "$fm_id" "$MANIFEST")"
    case "$bucket" in
        untested)
            UNTESTED=$((UNTESTED + 1))
            continue
            ;;
        out_of_scope) continue ;; # never run; listed by the ratchet line

        coverage | gap) ;;
        *)
            FAIL=$((FAIL + 1))
            FAILED_FMS="$FAILED_FMS $fm_id(label:${bucket#unknown:})"
            echo "verify-idempotence[$fm_id]: no usable manifest label ('${bucket#unknown:}')" >&2
            continue
            ;;
    esac
    target="$FIXTURE_ROOT/$fm_id"
    ee_isolate_data_dirs "$runtime_root/$fm_id" || exit 3
    mkdir -p "$target"

    # Don't silently swallow corrupt.sh failures: count as SKIP and exit
    # non-zero if any fixture was skipped.
    if ! EE_DOCTOR_FIXTURE_TARGET="$target" EE_DOCTOR_FIXTURE_BINARY="$EE_BIN" \
        "$fm_dir/corrupt.sh" >/dev/null 2>&1; then
        SKIP=$((SKIP + 1))
        SKIPPED_FMS="$SKIPPED_FMS $fm_id"
        echo "verify-idempotence[$fm_id]: corrupt.sh failed; counted as SKIP" >&2
        continue
    fi

    # Every harness artifact lives under .fixture_baseline/, which the content
    # digest excludes: a digest file written INTO the digested tree changes the
    # next digest and makes every fixture look non-idempotent.
    work="$target/.fixture_baseline"
    mkdir -p "$work"
    rc1=0
    doctor_fixture_under_condition "$fm_dir" "$target" \
        "$EE_BIN" doctor --workspace "$target" --fix --json > "$work/idem-fix1.json" 2> "$work/idem-fix1.err" || rc1=$?
    doctor_fixture_content_digest "$target" > "$work/idem-before-run2.sha256"
    rc2=0
    doctor_fixture_under_condition "$fm_dir" "$target" \
        "$EE_BIN" doctor --workspace "$target" --fix --json > "$work/idem-fix2.json" 2> "$work/idem-fix2.err" || rc2=$?
    doctor_fixture_content_digest "$target" > "$work/idem-after-run2.sha256"
    if [ "$rc1" -eq "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED" ] || [ "$rc2" -eq "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED" ]; then
        NOT_APPLIED=$((NOT_APPLIED + 1))
        NOT_APPLIED_FMS="$NOT_APPLIED_FMS $fm_id"
        echo "verify-idempotence[$fm_id]: condition not applied; not a pass: $(cat "$work/idem-fix1.err" "$work/idem-fix2.err" | grep -m1 'condition:' || true)" >&2
        continue
    fi

    # Both runs MUST emit a successful ee.response.v2 envelope with typed
    # ee.doctor.fix_summary.v1 data. If the CLI rejected the invocation, it
    # would emit ee.error.v2.
    fix1_contract=$(jq -r '[.schema // "", (.success // false | tostring), .data.schema // ""] | join("|")' "$work/idem-fix1.json" 2>/dev/null)
    fix2_contract=$(jq -r '[.schema // "", (.success // false | tostring), .data.schema // ""] | join("|")' "$work/idem-fix2.json" 2>/dev/null)
    expected_contract="ee.response.v2|true|ee.doctor.fix_summary.v1"
    if [ "$fix1_contract" != "$expected_contract" ] || [ "$fix2_contract" != "$expected_contract" ]; then
        FAIL=$((FAIL + 1))
        FAILED_FMS="$FAILED_FMS $fm_id(contract_drift:$fix1_contract,$fix2_contract)"
        echo "verify-idempotence[$fm_id]: expected $expected_contract, got run1=$fix1_contract run2=$fix2_contract" >&2
        continue
    fi

    # (a) bytes identical across the second run.
    if ! cmp -s "$work/idem-before-run2.sha256" "$work/idem-after-run2.sha256"; then
        FAIL=$((FAIL + 1))
        FAILED_FMS="$FAILED_FMS $fm_id(bytes_changed)"
        echo "verify-idempotence[$fm_id]: the second --fix changed workspace bytes" >&2
        continue
    fi
    # (b) zero non-guidance actions on the second run.
    non_guidance=$(jq -r '((.data.actionCount // 0) - (.data.guidanceOnlyFixerCount // 0)) | tostring' "$work/idem-fix2.json" 2>/dev/null || echo "")
    if [ "$non_guidance" != "0" ]; then
        FAIL=$((FAIL + 1))
        FAILED_FMS="$FAILED_FMS $fm_id(non_guidance=$non_guidance)"
        echo "verify-idempotence[$fm_id]: expected 0 non-guidance actions on the second run, got '$non_guidance'" >&2
        continue
    fi
    # (c) the same guidance set as the first run.
    guidance1="$(guidance_set "$work/idem-fix1.json")"
    guidance2="$(guidance_set "$work/idem-fix2.json")"
    if [ "$guidance1" != "$guidance2" ]; then
        FAIL=$((FAIL + 1))
        FAILED_FMS="$FAILED_FMS $fm_id(guidance:[$guidance1]->[$guidance2])"
        echo "verify-idempotence[$fm_id]: guidance changed on the repeat run: [$guidance1] -> [$guidance2]" >&2
        continue
    fi
    PASS=$((PASS + 1))
    if [ -f "$fm_dir/condition.sh" ]; then
        CONDITIONED=$((CONDITIONED + 1))
    fi
done
shopt -u nullglob

echo "verify-idempotence: passed=$PASS failed=$FAIL skipped=$SKIP condition_not_applied=$NOT_APPLIED; $UNTESTED UNTESTED (not run); $CONDITIONED of the passes ran under their fixture's condition" >&2
# Every verdict below is reported; none hides another behind an early exit.
status=0
if [ $((PASS + FAIL + SKIP + NOT_APPLIED)) -eq 0 ]; then
    echo "verify-idempotence: no COVERAGE or GAP fixture ran; a run that tests nothing is not a pass" >&2
    status=1
fi
doctor_fixture_untested_ratchet verify-idempotence "$FIXTURES_SRC" || status=1
if [ "$FAIL" -gt 0 ]; then
    echo "verify-idempotence: failed:$FAILED_FMS" >&2
    status=1
fi
if [ "$SKIP" -gt 0 ]; then
    echo "verify-idempotence: skipped:$SKIPPED_FMS (corrupt.sh broken — refusing to declare success)" >&2
    status=1
fi
if [ "$NOT_APPLIED" -gt 0 ]; then
    echo "verify-idempotence: condition_not_applied:$NOT_APPLIED_FMS (the damage was not in place — refusing to declare success)" >&2
    status=1
fi
exit "$status"
