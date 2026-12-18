#!/usr/bin/env bash
# scripts/verify-metamorphic.sh — Phase 5 detector-repeatability test.
#
# Asserts that the doctor's pure-detector path returns the IDENTICAL
# finding set across two read-only invocations against the same
# unchanged workspace. The metamorphic relation:
#
#   detect(state) == detect(state)
#
# Run `ee doctor --workspace <fixture> --json` twice with no mutations
# between. Compare canonical reports and verify the store after each read.
#
# Fixtures are bucketed by manifest label like verify-undo.sh (bd-2oh15
# rulings): COVERAGE and GAP fixtures run; UNTESTED (UNCLASSIFIED,
# UNRESOLVED) marker-only fixtures are not run and never count as passes,
# held to the shared pin (doctor_fixture_untested_ratchet).
#
# A fixture whose damage is not in the store's bytes (an environment, a live
# lock holder) ships a condition.sh, and both runs go through
# doctor_fixture_under_condition (bd-2oh15 ruling t2250 R2). A run whose
# condition could not be applied is counted as condition_not_applied: never a
# pass, and it fails this script.

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
# bd-z6g1s: prefer the binary this checkout BUILT over whatever `ee` is on
# PATH, but only when it can actually execute here. run-safety-harness.sh
# exports EE_DOCTOR_FIXTURE_BINARY, so this default applies only to a
# standalone invocation -- the case that used to grade an installed binary
# while printing nothing about which one it used.
# shellcheck source=scripts/lib/ee_binary_resolution.sh
# shellcheck disable=SC1091
source "$REPO_ROOT/scripts/lib/ee_binary_resolution.sh"
EE_BIN="$(ee_resolve_fixture_binary verify-metamorphic)"
FIXTURES_SRC="${EE_DOCTOR_FIXTURES_SRC:-$REPO_ROOT/tests/doctor_fixtures}"
MANIFEST="$FIXTURES_SRC/manifest.json"

if ! command -v "$EE_BIN" >/dev/null 2>&1; then
    # A harness that ran nothing is not a pass (bd-2oh15 ruling, option a).
    echo "verify-metamorphic: SKIPPED: ee binary '$EE_BIN' not found; set EE_DOCTOR_FIXTURE_BINARY" >&2
    exit 3
fi
if ! command -v jq >/dev/null 2>&1; then
    echo "verify-metamorphic: jq required" >&2
    exit 64
fi
if [ ! -f "$MANIFEST" ]; then
    echo "verify-metamorphic: fixture manifest $MANIFEST missing" >&2
    exit 64
fi
# shellcheck source=tests/doctor_fixtures/lib.sh
. "$REPO_ROOT/tests/doctor_fixtures/lib.sh"
doctor_fixture_start_suite "$FIXTURES_SRC"
PASS=0
FAIL=0
SKIP=0
UNTESTED=0
NOT_APPLIED=0
CONDITIONED=0
FAILED_FMS=""
SKIPPED_FMS=""
NOT_APPLIED_FMS=""

normalize_doctor_json() {
    local input="$1"
    local output="$2"
    # A blocked workspace is valid evidence. A failed command or an empty
    # check population cannot establish detector repeatability.
    jq -esS '
        select(length == 1) | .[0] |
        select(.schema == "ee.response.v2" and .success == true and (has("error") | not) and
               .data.command == "doctor" and (.data.healthy | type == "boolean") and
               (.data.posture | IN("ok", "degraded_recoverable", "blocked")) and
               (.data.actionable | type == "array") and
               (.data.coreChecks | type == "array" and length > 0 and
                   all(.[]; .tier == "core" and (.name | type == "string" and length > 0) and
                       (.severity | IN("ok", "warning", "error"))))) |
        walk(if type == "object" then
            del(.committed_at, .started_at, .finished_at, .ts, .now, .generatedAt, .durationMs, .elapsedMs)
        else . end)
    ' "$input" >"$output"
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
            echo "verify-metamorphic[$fm_id]: no usable manifest label ('${bucket#unknown:}')" >&2
            continue
            ;;
    esac
    target="$FIXTURE_ROOT/$fm_id"
    work="$RUNTIME_ROOT/$fm_id"
    ee_isolate_data_dirs "$work" || exit 3
    mkdir "$target" || exit 3
    # Round-6 self-review: don't silently swallow corrupt.sh failures —
    # count as SKIP and exit non-zero if any fixture was skipped, so
    # missing-fixture regressions can't masquerade as PASS.
    if ! EE_DOCTOR_FIXTURE_TARGET="$target" EE_DOCTOR_FIXTURE_BINARY="$EE_BIN" \
        "$fm_dir/corrupt.sh" >"$work/setup.log" 2>&1; then
        SKIP=$((SKIP + 1))
        SKIPPED_FMS="$SKIPPED_FMS $fm_id"
        echo "verify-metamorphic[$fm_id]: corrupt.sh failed; counted as SKIP, see $work/setup.log" >&2
        continue
    fi

    # Keep all diagnostic captures outside the workspace under observation.
    doctor_fixture_content_digest "$target" > "$work/before.sha256"
    rc1=0
    doctor_fixture_under_condition "$fm_dir" "$target" \
        "$EE_BIN" doctor --workspace "$target" --json > "$work/diag1.json" 2> "$work/diag1.err" || rc1=$?
    doctor_fixture_content_digest "$target" > "$work/after1.sha256"
    rc2=0
    doctor_fixture_under_condition "$fm_dir" "$target" \
        "$EE_BIN" doctor --workspace "$target" --json > "$work/diag2.json" 2> "$work/diag2.err" || rc2=$?
    doctor_fixture_content_digest "$target" > "$work/after2.sha256"
    if [ "$rc1" -eq "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED" ] || [ "$rc2" -eq "$DOCTOR_FIXTURE_CONDITION_NOT_APPLIED" ]; then
        NOT_APPLIED=$((NOT_APPLIED + 1))
        NOT_APPLIED_FMS="$NOT_APPLIED_FMS $fm_id"
        echo "verify-metamorphic[$fm_id]: condition not applied; not a pass: $(grep -h -m1 'condition:' "$work/diag1.err" "$work/diag2.err" || true)" >&2
        continue
    fi

    if [ "$rc1" -ne 0 ] || [ "$rc2" -ne 0 ] ||
       ! normalize_doctor_json "$work/diag1.json" "$work/diag1.normalized.json" ||
       ! normalize_doctor_json "$work/diag2.json" "$work/diag2.normalized.json"; then
        FAIL=$((FAIL + 1))
        FAILED_FMS="$FAILED_FMS $fm_id"
        echo "verify-metamorphic[$fm_id]: expected two doctor reports with exit 0, got exits $rc1 and $rc2, see $work" >&2
        continue
    fi
    if ! cmp -s "$work/before.sha256" "$work/after1.sha256" ||
       ! cmp -s "$work/before.sha256" "$work/after2.sha256"; then
        FAIL=$((FAIL + 1))
        FAILED_FMS="$FAILED_FMS $fm_id"
        echo "verify-metamorphic[$fm_id]: diagnosis changed workspace bytes, see $work" >&2
        continue
    fi

    if cmp -s "$work/diag1.normalized.json" "$work/diag2.normalized.json"; then
        PASS=$((PASS + 1))
        if [ -f "$fm_dir/condition.sh" ]; then
            CONDITIONED=$((CONDITIONED + 1))
        fi
    else
        FAIL=$((FAIL + 1))
        FAILED_FMS="$FAILED_FMS $fm_id"
        echo "verify-metamorphic[$fm_id]: diagnose output non-deterministic" >&2
        diff "$work/diag1.normalized.json" "$work/diag2.normalized.json" 2>&1 | head -30 >&2 || true
    fi
done
shopt -u nullglob

echo "verify-metamorphic: passed=$PASS failed=$FAIL skipped=$SKIP condition_not_applied=$NOT_APPLIED; $UNTESTED UNTESTED (not run); $CONDITIONED of the passes ran under their fixture's condition" >&2
# Every verdict below is reported; none hides another behind an early exit.
status=0
if [ $((PASS + FAIL + SKIP + NOT_APPLIED)) -eq 0 ]; then
    echo "verify-metamorphic: no COVERAGE or GAP fixture ran; a run that tests nothing is not a pass" >&2
    status=1
fi
doctor_fixture_untested_ratchet verify-metamorphic "$FIXTURES_SRC" || status=1
if [ "$FAIL" -gt 0 ]; then
    echo "verify-metamorphic: failed:$FAILED_FMS" >&2
    status=1
fi
if [ "$SKIP" -gt 0 ]; then
    echo "verify-metamorphic: skipped:$SKIPPED_FMS (corrupt.sh broken — refusing to declare success)" >&2
    status=1
fi
if [ "$NOT_APPLIED" -gt 0 ]; then
    echo "verify-metamorphic: condition_not_applied:$NOT_APPLIED_FMS (the damage was not in place — refusing to declare success)" >&2
    status=1
fi
exit "$status"
