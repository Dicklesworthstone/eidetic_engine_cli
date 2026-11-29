#!/usr/bin/env bash
# E2E harness for bd-1zb7k.19.3 (AFR3 prompt-budget waste report).
#
# Runs `ee perf prompt-budget --trace <golden> --json` against the
# committed fixture trace and asserts the response shape:
#
#   - ee.response.v2 success envelope carrying an ee.prompt_budget_report.v1
#   - report keys cover the trace, byte and token estimates, and waste categories
#   - report contains no raw query / memory content (only hashes, ids,
#     counts, sizes per the bead privacy contract)
#
# Per AGENTS.md: no Cargo invocation; ee binary path is supplied via
# $EE_BIN (defaults to "ee" on PATH); harness aborts if the binary is
# not invokable. Emits ee.test_event.v1 lines to
# $EE_TEST_EVENT_DIR/prompt_budget.jsonl for forensic audit.
#
# Exit 0 on success.

set -euo pipefail

# Honour the pinned binary. EE_BIN wins if the caller set it, then
# EE_BINARY (which scripts/verify.sh and e2e_overhaul.sh export), and
# only then PATH. Defaulting straight to `ee` here is what let this
# epic run a different binary than its parent hashed.
EE_BIN="${EE_BIN:-${EE_BINARY:-ee}}"

# bd-overhaul-false-binary-attestation-2rmdw: report the binary this epic
# actually invoked, so the parent can refuse to publish a provenance hash it
# cannot back. Written only when the parent asked for it, so standalone runs
# are unaffected.
if [ -n "${EE_BINARY_WITNESS:-}" ]; then
  printf '%s' "$EE_BIN" > "$EE_BINARY_WITNESS"
fi
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TRACE_FIXTURE="${EE_PROMPT_BUDGET_TRACE:-$REPO_ROOT/tests/fixtures/golden/perf_forensics/prompt_budget_trace.jsonl}"
EVENT_DIR="${EE_TEST_EVENT_DIR:-$(mktemp -d "${EE_E2E_TMPDIR:-${TMPDIR:-/tmp}}/ee-prompt-budget-events.XXXXXX")}"
EVENT_LOG="$EVENT_DIR/prompt_budget.jsonl"
BEAD_ID="bd-1zb7k.19.3"
SURFACE="prompt_budget"

mkdir -p "$EVENT_DIR"
# shellcheck source=scripts/lib/ee_binary_resolution.sh
source "$REPO_ROOT/scripts/lib/ee_binary_resolution.sh"
ee_isolate_data_dirs "$EVENT_DIR"
: > "$EVENT_LOG"

if ! command -v jq >/dev/null 2>&1; then
  printf 'error: jq is required for prompt_budget e2e\n' >&2
  exit 1
fi

emit_event() {
  local phase="$1"
  local status="$2"
  local detail="$3"
  jq -nc \
    --arg schema "ee.test_event.v1" \
    --arg bead "$BEAD_ID" \
    --arg surface "$SURFACE" \
    --arg phase "$phase" \
    --arg status "$status" \
    --arg detail "$detail" \
    --arg trace "$TRACE_FIXTURE" \
    --arg ts "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
    '{schema:$schema, beadId:$bead, surface:$surface, phase:$phase, status:$status, detail:$detail, trace:$trace, ts:$ts}' \
    >> "$EVENT_LOG"
}

if [ ! -f "$TRACE_FIXTURE" ]; then
  emit_event "probe" "fail" "trace fixture missing at $TRACE_FIXTURE"
  printf 'error: trace fixture missing at %s\n' "$TRACE_FIXTURE" >&2
  exit 2
fi
emit_event "probe" "ok" "trace fixture present"

if ! "$EE_BIN" --version >/dev/null 2>&1; then
  emit_event "probe" "ee_unavailable" "$EE_BIN cannot be invoked"
  printf 'error: $EE_BIN (%s) is not invokable; set EE_BIN or place ee on PATH\n' "$EE_BIN" >&2
  exit 2
fi

emit_event "run" "begin" "ee perf prompt-budget --trace=$TRACE_FIXTURE --json"
# bd-v918u: `ee` writes its error envelope to STDOUT, so a bare capture takes
# the diagnostic into `report_json` and `set -e` then discards it at the
# assignment -- nonzero exit, zero bytes. Guarded, the envelope is still IN the
# capture (the assignment completes; only the status is non-zero), so printing
# it costs one line and is the whole difference between a triagable failure and
# a silent one.
response_json="$("$EE_BIN" perf prompt-budget --trace "$TRACE_FIXTURE" --json)" || {
    printf 'prompt_budget: `ee perf prompt-budget` failed. ee writes ee.error.v2 to STDOUT, so the envelope is what the capture holds:\n%s\n' \
        "$response_json" >&2
    exit 1
}

if ! report_json="$(jq -ce '
    select(.schema == "ee.response.v2" and .success == true
        and .data.schema == "ee.prompt_budget_report.v1")
    | .data.report
    | select(.schema == "ee.prompt_budget_report.v1")
  ' <<< "$response_json")"; then
  emit_event "run" "fail" "missing prompt-budget success envelope or report schema"
  printf 'error: expected ee.prompt_budget_report.v1 inside an ee.response.v2 success envelope\n' >&2
  exit 3
fi

for key in traceHash totalEvents totalResponseBytes totalTokenEstimate \
    avoidableBytes avoidableTokenEstimate topWasteCategories \
    affectedCommandSequences suggestedActions degraded; do
  if [ "$(printf '%s' "$report_json" | jq -r --arg k "$key" 'has($k)')" != "true" ]; then
    emit_event "shape" "fail" "missing $key"
    printf 'error: report missing key %s\n' "$key" >&2
    exit 3
  fi
done
emit_event "shape" "ok" "schema + top-level keys present"

# Privacy contract: refuse if any obviously-sensitive substring leaked.
# (The fixture is synthetic; we just verify the report's serialization
# does not carry raw query text under category labels.)
if grep -qE '"raw_query"|"raw_memory_content"' <<< "$response_json"; then
  emit_event "privacy" "fail" "raw_query / raw_memory_content key present"
  printf 'error: report includes raw_query / raw_memory_content fields\n' >&2
  exit 4
fi
emit_event "privacy" "ok" "no raw query / memory content keys in report"

emit_event "complete" "ok" "prompt_budget report shape verified"
printf 'prompt_budget e2e: ok trace=%s events=%s\n' "$TRACE_FIXTURE" "$EVENT_LOG" >&2
