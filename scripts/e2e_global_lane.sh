#!/usr/bin/env bash
# bd-1bfwa.4 — global knowledge lane E2E (three real workspaces, one
# hermetic user-global store; NO MOCKS).
#
# Covers the deterministic acceptance paths implementable against the
# shipped surface (bd-1bfwa.2/.3):
#   - evidence gate: promoting an under-trusted workspace memory refuses
#     with exit 7 and structured reasons (or, when the memory's trust
#     class is already promotable, the dry-run plan + apply path work and
#     write audit rows) — the branch taken is asserted from the actual
#     trust class, never assumed;
#   - direct global authorship: `ee remember --global` rows surface in a
#     DIFFERENT workspace labeled storeLane=global;
#   - isolation: a workspace with memory.participate=false sees no global
#     rows and reports global_lane_disabled honestly;
#   - demote-global tombstones the row and it stops surfacing.
#
# Environment:
#   EE_BIN / EE_BINARY  Path to the ee binary. When neither is set, the binary
#                       built from this source tree is preferred over PATH; see
#                       ee_resolve_fixture_binary (bd-z6g1s, bd-pf1qo).
#   EE_E2E_TMPDIR       Temp base (default /private/tmp)

set -uo pipefail

TEST_ID="global_lane_e2e"
FAILURES=0
STEP=0

if ! command -v jq >/dev/null 2>&1; then
    echo "jq missing" >&2
    exit 3
fi

# Defaulting to a bare `ee` graded whatever build happened to be installed,
# while printing a version pair that reads like an attestation -- semver
# equality is not commit identity, so the broken and correct states were
# indistinguishable without inspecting the resolved PATH (bd-z6g1s). This
# script was excluded from that sweep as "references git"; every one of those
# matches is memory TEXT passed to `ee remember`, not a git invocation, so it
# was dispatch-runnable all along (bd-pf1qo).
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="${REPO_ROOT:-$(cd "$SCRIPT_DIR/.." && pwd)}"
# shellcheck source=scripts/lib/ee_binary_resolution.sh
# shellcheck disable=SC1091
source "$REPO_ROOT/scripts/lib/ee_binary_resolution.sh"

# bd-mfqa2: the macOS temp path is a PLATFORM preference, not a default for
# every host. Resolved centrally so this script does not re-implement it.
# shellcheck source=scripts/lib/e2e_tmproot.sh
# shellcheck disable=SC1091
source "$(dirname "${BASH_SOURCE[0]}")/lib/e2e_tmproot.sh"
ROOT_BASE="$(e2e_temp_root)"
# bd-5lh8i: Reuse a deterministic slot directory by default instead of leaking
# a new ee-global-lane-e2e.XXXXXX directory on every invocation, consistent
# with the repository no-delete policy. Set EE_GLOBAL_LANE_UNIQUE=1 when an
# isolated per-invocation directory is explicitly desired.
if [[ "${EE_GLOBAL_LANE_UNIQUE:-0}" == "1" ]]; then
    ROOT="$(mktemp -d "${ROOT_BASE%/}/ee-global-lane-e2e.XXXXXX")" || exit 3
else
    ROOT="${EE_GLOBAL_LANE_ROOT:-${ROOT_BASE%/}/ee-global-lane-e2e}"
    mkdir -p "${ROOT}" || exit 3
fi
RUN_TAG="gl-${BASHPID:-$$}-$(date +%s)"
WS_A="${ROOT}/ws_a"
WS_B="${ROOT}/ws_b"
WS_C="${ROOT}/ws_c"
LOG_DIR="${ROOT}/logs"
EVENT_LOG="${LOG_DIR}/events.jsonl"
RETENTION_MANIFEST="${ROOT}/e2e_retention_manifest.json"

# bd-5lh8i: Preserve the host's shared model cache before redirecting
# XDG_DATA_HOME to the hermetic global memory store, and default
# EE_EMBED_DOWNLOAD=off so this harness never downloads a 512 MB copy of
# potion-multilingual-128M/model.safetensors into TMPDIR.
HOST_XDG_DATA_HOME="${XDG_DATA_HOME:-${HOME:-}/.local/share}"
if [[ -z "${EE_EMBED_MODEL_DIR:-}" && -d "${HOST_XDG_DATA_HOME}/ee/models" ]]; then
    export EE_EMBED_MODEL_DIR="${HOST_XDG_DATA_HOME}/ee/models"
fi
export EE_EMBED_DOWNLOAD="${EE_EMBED_DOWNLOAD:-off}"

# Hermetic user-global store: the global tier resolves under XDG_DATA_HOME.
ee_clear_storage_overrides
export HOME="${ROOT}/home"
export XDG_DATA_HOME="${ROOT}/xdg"
export XDG_CONFIG_HOME="${ROOT}/xdg-config"
export XDG_CACHE_HOME="${ROOT}/xdg-cache"
export XDG_STATE_HOME="${ROOT}/xdg-state"
mkdir -p "${HOME}" "${XDG_DATA_HOME}" "${XDG_CONFIG_HOME}" "${XDG_CACHE_HOME}" "${XDG_STATE_HOME}" || exit 3

EE_BIN="$(ee_resolve_fixture_binary e2e_global_lane "${EE_BIN:-${EE_BINARY:-}}")"
if [[ "${EE_BIN}" == */* ]]; then
    REAL_EE="${EE_BIN}"
else
    REAL_EE="$(command -v "${EE_BIN}" 2>/dev/null || true)"
fi
if [[ -z "${REAL_EE}" || ! -x "${REAL_EE}" ]]; then
    echo "ee binary missing (set EE_BIN)" >&2
    exit 3
fi
if ! ee_require_current_binary "${REAL_EE}" "e2e_global_lane"; then
    exit 3
fi
mkdir -p "${WS_A}" "${WS_B}" "${WS_C}" "${LOG_DIR}" || exit 3
: >"${EVENT_LOG}"

write_retention_manifest() {
    local exit_code=$?
    local policy="reused_deterministic_slot_no_delete_policy"
    if [[ "${EE_GLOBAL_LANE_UNIQUE:-0}" == "1" ]]; then
        policy="retained_unique_workspace_no_delete_policy"
    fi
    jq -n \
        --arg schema "ee.e2e_retention_manifest.v1" \
        --arg test_id "${TEST_ID}" \
        --arg root "${ROOT}" \
        --arg event_log "${EVENT_LOG}" \
        --arg policy "${policy}" \
        --arg embed_download "${EE_EMBED_DOWNLOAD}" \
        --arg embed_model_dir "${EE_EMBED_MODEL_DIR:-none}" \
        --argjson steps "${STEP}" \
        --argjson failures "${FAILURES}" \
        --argjson exit_code "${exit_code}" \
        '{
            schema: $schema,
            test_id: $test_id,
            root: $root,
            event_log: $event_log,
            retention_policy: $policy,
            embed_download: $embed_download,
            embed_model_dir: $embed_model_dir,
            steps: $steps,
            failures: $failures,
            exit_code: $exit_code
        }' >"${RETENTION_MANIFEST}" 2>/dev/null || true
}
trap write_retention_manifest EXIT

event() {
    local label="$1" status="$2" diagnosis="${3:-}"
    jq -cn --arg test_id "${TEST_ID}" --arg label "${label}" --arg status "${status}" \
        --arg diagnosis "${diagnosis}" \
        '{schema:"ee.test_event.v1",test_id:$test_id,kind:"assert_result",fields:{label:$label,status:$status,first_failure_diagnosis:$diagnosis}}' \
        | tee -a "${EVENT_LOG}"
    if [[ "${status}" == "fail" ]]; then
        FAILURES=$((FAILURES + 1))
    fi
}

run_ee() {
    STEP=$((STEP + 1))
    local out="${LOG_DIR}/step${STEP}.stdout" err="${LOG_DIR}/step${STEP}.stderr"
    "${REAL_EE}" "$@" >"${out}" 2>"${err}"
    LAST_EXIT=$?
    LAST_STDOUT="${out}"
    return 0
}

# --- setup: three workspaces --------------------------------------------
for ws in "${WS_A}" "${WS_B}" "${WS_C}"; do
    run_ee init --workspace "${ws}" --json
    [[ "${LAST_EXIT}" -eq 0 ]] || event "init_$(basename "${ws}")" fail "init exit ${LAST_EXIT}"
done
event workspaces_initialized pass

# --- evidence gate: promote from workspace A ----------------------------
run_ee remember "Always run the schema drift gate before altering public JSON (${RUN_TAG})." \
    --workspace "${WS_A}" --level procedural --kind rule --json
MEMORY_A="$(jq -r '.data.memoryId // .data.memory_id // .data.id // empty' "${LAST_STDOUT}")"
if [[ -z "${MEMORY_A}" ]]; then
    event remember_workspace_rule fail "no memory id (exit ${LAST_EXIT})"
else
    event remember_workspace_rule pass
fi

TRUST_A="$(
    run_ee memory show "${MEMORY_A}" --workspace "${WS_A}" --json >/dev/null 2>&1
    jq -r '.. | .trustClass? // .trust_class? // empty' "${LAST_STDOUT}" 2>/dev/null | head -1
)"
run_ee memory promote-global "${MEMORY_A}" --workspace "${WS_A}" --dry-run --json
if [[ "${TRUST_A}" == "human_explicit" || "${TRUST_A}" == "agent_validated" ]]; then
    if [[ "${LAST_EXIT}" -eq 0 ]]; then
        event promote_dry_run_plans pass
    else
        event promote_dry_run_plans fail "promotable class ${TRUST_A} but dry-run exit ${LAST_EXIT}: $(head -c 200 "${LAST_STDOUT}")"
    fi
else
    if [[ "${LAST_EXIT}" -eq 7 ]] && grep -qi 'trust' "${LAST_STDOUT}"; then
        event promote_undervalidated_refuses_exit7 pass
    else
        event promote_undervalidated_refuses_exit7 fail "trust ${TRUST_A:-unknown}; exit ${LAST_EXIT} (wanted 7 + trust-naming reasons): $(head -c 250 "${LAST_STDOUT}")"
    fi
fi

# --- promotable-trust arcs: apply, twin-merge, secret refusal -----------
# These need a promotable trust class on plain `ee remember` rows; the
# branch is taken from the ACTUAL class read back above, mirroring the
# dry-run assertion.
if [[ "${TRUST_A}" == "human_explicit" || "${TRUST_A}" == "agent_validated" ]]; then
    run_ee memory promote-global "${MEMORY_A}" --workspace "${WS_A}" --json
    PROMOTED_GID="$(jq -r '.data.report.globalMemoryId // empty' "${LAST_STDOUT}")"
    if [[ "${LAST_EXIT}" -eq 0 && -n "${PROMOTED_GID}" ]]; then
        event promote_apply_creates_global_row pass
    else
        event promote_apply_creates_global_row fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
    fi

    # Same content promoted from a DIFFERENT workspace must merge into the
    # existing global row, not create a duplicate.
    run_ee remember "Always run the schema drift gate before altering public JSON (${RUN_TAG})." \
        --workspace "${WS_B}" --level procedural --kind rule --json
    MEMORY_B="$(jq -r '.data.memoryId // .data.memory_id // .data.id // empty' "${LAST_STDOUT}")"
    run_ee memory promote-global "${MEMORY_B}" --workspace "${WS_B}" --dry-run --json
    if jq -e '[.. | objects | select(.action? == "merge_into")] | length >= 1' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
        event twin_promotion_plans_merge_not_duplicate pass
    else
        # Print the actions the plan DID carry rather than the first 250 bytes
        # of the envelope. The truncated form cut off before the action list,
        # so the diagnosis could not distinguish "planned a duplicate",
        # "planned nothing" and "planned a merge under a different key"
        # (bd-c4eoq).
        event twin_promotion_plans_merge_not_duplicate fail "exit ${LAST_EXIT}; no merge_into action; actions=$(jq -c '[.. | objects | select(has("action")) | .action]' "${LAST_STDOUT}" 2>/dev/null); decision=$(jq -c '[.. | objects | select(has("decision")) | .decision]' "${LAST_STDOUT}" 2>/dev/null)"
    fi

    # Outcome backflow: harmful feedback against the promoted global row,
    # invoked origin-side (the engine adjusts the origin row through the
    # supplied workspace database), drops the origin's confidence by the
    # clamped delta and records the feedback event on the global row.
    run_ee memory outcome-global "${PROMOTED_GID}" --signal harmful --workspace "${WS_A}" --json
    if [[ "${LAST_EXIT}" -eq 0 ]] \
        && jq -e '[.. | objects | select(has("appliedDelta"))] | first
            | (.executed == true)
              and (.appliedDelta < 0)
              and (.originConfidenceAfter != null)
              and (.originConfidenceBefore != null)
              and (.originConfidenceAfter < .originConfidenceBefore)' \
            "${LAST_STDOUT}" >/dev/null 2>&1; then
        event harmful_outcome_backflows_to_origin pass
    else
        event harmful_outcome_backflows_to_origin fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
    fi

    # A planted secret-like string must refuse promotion outright.
    run_ee remember "Deploy rule: export AWS_SECRET_ACCESS_KEY=AKIAIOSFODNN7EXAMPLEKEY99 before pushing." \
        --workspace "${WS_A}" --level procedural --kind rule --allow-secret-mention --json
    SECRET_MEMORY="$(jq -r '.data.memoryId // .data.memory_id // .data.id // empty' "${LAST_STDOUT}")"
    if [[ -n "${SECRET_MEMORY}" ]]; then
        run_ee memory promote-global "${SECRET_MEMORY}" --workspace "${WS_A}" --dry-run --json
        if [[ "${LAST_EXIT}" -eq 7 ]] && grep -qiE 'redact|secret' "${LAST_STDOUT}"; then
            event secret_promotion_refused pass
        else
            event secret_promotion_refused fail "exit ${LAST_EXIT} (wanted 7 + redaction reasons): $(head -c 250 "${LAST_STDOUT}")"
        fi
    else
        event secret_promotion_refused fail "secret-bearing remember did not store (exit ${LAST_EXIT})"
    fi
else
    event promotable_trust_arcs_skipped pass "trust class ${TRUST_A:-unknown} is not promotable; apply/merge/secret arcs exercised only via the refusal branch above"
fi

# --- direct global authorship + cross-workspace surfacing ---------------
run_ee remember "Global house rule: never git reset --hard in shared trees." \
    --global --level procedural --kind rule --json
GLOBAL_ID="$(jq -r '.data.memoryId // .data.memory_id // .data.id // empty' "${LAST_STDOUT}")"
if [[ "${LAST_EXIT}" -eq 0 && -n "${GLOBAL_ID}" ]]; then
    if jq -e '.data.indexStatus == "indexed" and (.data.indexJobId | type == "string")' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
        event remember_global_rule_indexed pass
    else
        # Print the two fields the assertion keys on. `head -c 250` truncated
        # the envelope before `indexStatus`, so a run could not tell "the
        # fields are absent" from "the status is queued/not_scheduled" --
        # which need different fixes, since `remember_index_status` maps a
        # completed inline reconcile to "indexed" and a deferred job to
        # something else (bd-c4eoq).
        event remember_global_rule_indexed fail "global write did not report an indexed derived asset: indexStatus=$(jq -c '.data.indexStatus' "${LAST_STDOUT}" 2>/dev/null) indexJobId=$(jq -c '.data.indexJobId' "${LAST_STDOUT}" 2>/dev/null) degraded=$(jq -c '[(.degraded // [])[] | .code]' "${LAST_STDOUT}" 2>/dev/null)"
    fi
else
    event remember_global_rule_indexed fail "exit ${LAST_EXIT}; id=${GLOBAL_ID}"
fi

run_ee search "never git reset hard shared trees" --workspace "${WS_B}" --json
if jq -e '[.data.results[]? | select((.metadata.storeLane // .storeLane // "") == "global")] | length >= 1' \
    "${LAST_STDOUT}" >/dev/null 2>&1; then
    event global_row_surfaces_in_other_workspace pass
else
    event global_row_surfaces_in_other_workspace fail "no storeLane=global hit in ws_b: $(head -c 250 "${LAST_STDOUT}")"
fi

# The retired implementation matched arbitrary substrings in the complete
# memory body (`sha` matched `shared`) and called the ratio a lexical score.
# Frankensearch's tokenized lexical tier must not admit that distractor.
run_ee search "sha" --workspace "${WS_B}" --relevance-floor 0 --json
if jq -e --arg id "${GLOBAL_ID}" \
    '[.data.results[]? | select(.docId == $id)] | length == 0' \
    "${LAST_STDOUT}" >/dev/null 2>&1; then
    event global_lane_rejects_substring_only_distractor pass
else
    event global_lane_rejects_substring_only_distractor fail "global retrieval still admitted substring-only overlap: $(head -c 250 "${LAST_STDOUT}")"
fi

# --- isolation: participate=false sees nothing, honestly ----------------
run_ee config set memory.participate false --workspace "${WS_C}" --json
[[ "${LAST_EXIT}" -eq 0 ]] && event participate_false_set pass \
    || event participate_false_set fail "config set exit ${LAST_EXIT}: $(head -c 200 "${LAST_STDOUT}")"

run_ee search "never git reset hard shared trees" --workspace "${WS_C}" --json
GLOBAL_HITS_C="$(jq -r '[.data.results[]? | select((.metadata.storeLane // .storeLane // "") == "global")] | length' "${LAST_STDOUT}" 2>/dev/null || echo -1)"
HAS_DISABLED_CODE="$(jq -r '[.degraded[]? , .data.degraded[]? | select(.code == "global_lane_disabled")] | length' "${LAST_STDOUT}" 2>/dev/null || echo 0)"
if [[ "${GLOBAL_HITS_C}" == "0" && "${HAS_DISABLED_CODE}" != "0" ]]; then
    event participate_false_isolated_and_honest pass
elif [[ "${GLOBAL_HITS_C}" == "0" ]]; then
    # Name what WAS emitted. The lane is skipped silently on the default
    # memory scope because the abstention is gated on an explicit
    # MemoryScope::Global request, so the useful evidence is the list of codes
    # that did appear (bd-c4eoq).
    event participate_false_isolated_and_honest fail "isolated but no global_lane_disabled degraded entry; codes=$(jq -c '[(.degraded // [])[]? , (.data.degraded // [])[]? | .code]' "${LAST_STDOUT}" 2>/dev/null)"
else
    event participate_false_isolated_and_honest fail "global rows leaked into participate=false workspace (${GLOBAL_HITS_C})"
fi

# --- demote-global tombstones and stops surfacing -----------------------
run_ee memory demote-global "${GLOBAL_ID}" --workspace "${WS_A}" --json
if [[ "${LAST_EXIT}" -eq 0 ]] \
    && jq -e '.data.report.indexStatus == "indexed" and (.data.report.indexJobId | type == "string")' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
    event demote_global_succeeds_and_reindexes pass
else
    event demote_global_succeeds_and_reindexes fail "exit ${LAST_EXIT}: $(head -c 250 "${LAST_STDOUT}")"
fi

run_ee search "never git reset hard shared trees" --workspace "${WS_B}" --json
if jq -e '[.data.results[]? | select((.metadata.storeLane // .storeLane // "") == "global")] | length == 0' \
    "${LAST_STDOUT}" >/dev/null 2>&1; then
    event demoted_row_stops_surfacing pass
else
    event demoted_row_stops_surfacing fail "tombstoned global row still surfaces: $(head -c 250 "${LAST_STDOUT}")"
fi

echo
echo "global lane e2e: ${STEP} steps, ${FAILURES} failures; root ${ROOT}"
if [[ "${FAILURES}" -gt 0 ]]; then
    exit 2
fi
exit 0
