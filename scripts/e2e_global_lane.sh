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
ROOT_BASE="$(e2e_temp_root)" || exit 3
# bd-5lh8i: Reuse a deterministic slot directory by default instead of leaking
# a new ee-global-lane-e2e.XXXXXX directory on every invocation, consistent
# with the repository no-delete policy. Set EE_GLOBAL_LANE_UNIQUE=1 when an
# isolated per-invocation directory is explicitly desired.
if [[ "${EE_GLOBAL_LANE_UNIQUE:-0}" == "1" ]]; then
    ROOT="$(mktemp -d "${ROOT_BASE%/}/ee-global-lane-e2e.XXXXXX")" || exit 3
else
    ROOT="$(ee_storage_root "${EE_GLOBAL_LANE_ROOT:-$ROOT_BASE/ee-global-lane-e2e}")" || exit 3
fi
RUN_TAG="gl-${BASHPID:-$$}-$(date +%s)"
WS_A="$(ee_storage_root "$ROOT/ws_a")" || exit 3
WS_B="$(ee_storage_root "$ROOT/ws_b")" || exit 3
WS_C="$(ee_storage_root "$ROOT/ws_c")" || exit 3
LOG_DIR="$(ee_storage_root "$ROOT/logs")" || exit 3
EVENT_LOG="$(ee_storage_root "$LOG_DIR/events.jsonl")" || exit 3
RETENTION_MANIFEST="$(ee_storage_root "$ROOT/e2e_retention_manifest.json")" || exit 3

# bd-5lh8i: Preserve the host's shared model cache before redirecting
# XDG_DATA_HOME to the hermetic global memory store, and default
# EE_EMBED_DOWNLOAD=off so this harness never downloads a 512 MB copy of
# potion-multilingual-128M/model.safetensors into TMPDIR.
HOST_XDG_DATA_HOME="${XDG_DATA_HOME:-${HOME:-}/.local/share}"
if [[ -z "${EE_EMBED_MODEL_DIR:-}" && -z "${EE_EMBED_MODEL_FIXTURE_DIR:-}" && -d "${HOST_XDG_DATA_HOME}/ee/models" ]]; then
    export EE_EMBED_MODEL_DIR="${HOST_XDG_DATA_HOME}/ee/models"
fi

# Hermetic user-global store: the global tier resolves under XDG_DATA_HOME.
ee_isolate_data_dirs "${ROOT}"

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
: >"${EVENT_LOG}" || exit 3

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
    # A deterministic slot may already contain links from another run.
    if [[ -L "$out" || -L "$err" ]]; then
        printf 'Refusing linked step logs under %s\n' "$LOG_DIR" >&2
        exit 3
    fi
    "${REAL_EE}" "$@" >"${out}" 2>"${err}"
    LAST_EXIT=$?
    LAST_STDOUT="${out}"
    return 0
}

# An empty stream, an error envelope or two adjacent responses cannot
# establish absence. Check the process and the single response together.
succeeded() {
    [[ "${LAST_EXIT}" -eq 0 ]] && jq -se --arg command "$1" '
        length == 1 and .[0].success == true and .[0].data.command == $command
    ' "${LAST_STDOUT}" >/dev/null 2>&1
}

remembered_id() {
    succeeded remember && jq -er '
        .data.memory_id | select(type == "string" and length > 0)
    ' "${LAST_STDOUT}"
}

search_succeeded() {
    # The optional global lane can be skipped in an otherwise successful
    # response. Only the opted-out workspace should report a disabled lane.
    succeeded search && jq -e --arg lane "${1:-enabled}" '
        all(.degraded[]?, .data.degraded[]?;
            .code != "global_lane_migration_required" and .code != "scope_metadata_unavailable"
            and ($lane == "disabled" or .code != "global_lane_disabled"))
        and (.data | .errors == [] and (.results | type == "array")
            and .resultCount == (.results | length)
            and .status == (if .resultCount == 0 then "no_results" else "success" end)
            and all(.results[]; .docId | type == "string" and length > 0))
    ' "${LAST_STDOUT}" >/dev/null 2>&1
}

no_global_hits() {
    jq -e --arg id "${GLOBAL_ID}" '
        all(.data.results[]; .docId != $id and (.metadata.storeLane // .storeLane) != "global")
    ' "${LAST_STDOUT}" >/dev/null 2>&1
}

# A repair hint can mention trust on *every* policy refusal. Only the
# decision for the requested row identifies the reason for this refusal.
promotion_refused() {
    [[ "${LAST_EXIT}" -eq 7 ]] && jq -se --arg id "$1" --arg code "$2" --arg trust "${3:-}" '
        length == 1 and (.[0].error | .code == "policy_denied"
        and .details.executed == false and (.details.plan |
            .memoryId == $id and .verdict == "refuse" and .detail.code == $code
            and ($trust == "" or (.detail.message | contains($trust)))))
    ' "${LAST_STDOUT}" >/dev/null 2>&1
}

# --- setup: three workspaces --------------------------------------------
for ws in "${WS_A}" "${WS_B}" "${WS_C}"; do
    run_ee init --workspace "${ws}" --json
    succeeded init || event "init_$(basename "${ws}")" fail "init exit ${LAST_EXIT}"
done
[[ "${FAILURES}" -eq 0 ]] || exit 2
event workspaces_initialized pass

# --- evidence gate: promote from workspace A ----------------------------
run_ee remember "Always run the schema drift gate before altering public JSON (${RUN_TAG})." \
    --workspace "${WS_A}" --level procedural --kind rule --json
if ! MEMORY_A="$(remembered_id)"; then
    event remember_workspace_rule fail "no memory id (exit ${LAST_EXIT})"
    exit 2
fi
event remember_workspace_rule pass

# Keep STEP in the parent so the next invocation cannot overwrite show.
run_ee memory show "${MEMORY_A}" --workspace "${WS_A}" --json
if ! succeeded "memory show" || ! TRUST_A="$(jq -er --arg id "${MEMORY_A}" '
    .data | select(.found == true and .memoryId == $id and .memory.id == $id)
    | .memory.trust_class | select(type == "string" and length > 0)
' "${LAST_STDOUT}")"; then
    event remember_workspace_rule_trust fail "missing trust class for saved row (exit ${LAST_EXIT})"
    exit 2
fi
run_ee memory promote-global "${MEMORY_A}" --workspace "${WS_A}" --dry-run --json
if [[ "${TRUST_A}" == "human_explicit" || "${TRUST_A}" == "agent_validated" ]]; then
    if succeeded "memory promote-global" && jq -e --arg id "${MEMORY_A}" '
        .data.report | .executed == false and .plan.memoryId == $id and .plan.verdict == "allow"
    ' "${LAST_STDOUT}" >/dev/null 2>&1; then
        event promote_dry_run_plans pass
    else
        event promote_dry_run_plans fail "no allowed dry-run for saved row (exit ${LAST_EXIT})"
    fi
else
    if promotion_refused "${MEMORY_A}" global_promotion_evidence_gate "${TRUST_A}"; then
        event promote_undervalidated_refuses_exit7 pass
    else
        event promote_undervalidated_refuses_exit7 fail "expected trust refusal for ${TRUST_A} (exit ${LAST_EXIT})"
    fi
fi

# --- promotable-trust arcs: apply, twin-merge, secret refusal -----------
# These need a promotable trust class on plain `ee remember` rows; the
# branch is taken from the ACTUAL class read back above, mirroring the
# dry-run assertion.
if [[ "${TRUST_A}" == "human_explicit" || "${TRUST_A}" == "agent_validated" ]]; then
    run_ee memory promote-global "${MEMORY_A}" --workspace "${WS_A}" --json
    if succeeded "memory promote-global" && PROMOTED_GID="$(jq -er --arg id "${MEMORY_A}" '
        .data.report | select(.executed == true and .plan.memoryId == $id and .plan.verdict == "allow")
        | .globalMemoryId | select(type == "string" and length > 0)
    ' "${LAST_STDOUT}")"; then
        event promote_apply_creates_global_row pass
    else
        event promote_apply_creates_global_row fail "no executed promotion for saved row (exit ${LAST_EXIT})"
        exit 2
    fi

    # Same content promoted from a DIFFERENT workspace must merge into the
    # existing global row, not create a duplicate.
    run_ee remember "Always run the schema drift gate before altering public JSON (${RUN_TAG})." \
        --workspace "${WS_B}" --level procedural --kind rule --json
    if ! MEMORY_B="$(remembered_id)"; then
        event remember_twin_rule fail "no twin memory id (exit ${LAST_EXIT})"
        exit 2
    fi
    run_ee memory promote-global "${MEMORY_B}" --workspace "${WS_B}" --dry-run --json
    if succeeded "memory promote-global" && jq -e --arg twin "${MEMORY_B}" --arg gid "${PROMOTED_GID}" '
        .data.report | .executed == false and .plan.memoryId == $twin
        and .plan.verdict == "allow" and .plan.detail.action == "merge_into"
        and .plan.detail.globalMemoryId == $gid' \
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
    if succeeded "memory outcome-global" \
        && jq -e --arg id "${MEMORY_A}" --arg gid "${PROMOTED_GID}" '
            .data.report | .executed == true
              and .globalMemoryId == $gid and .originMemoryId == $id
              and (.appliedDelta | type == "number")
              and (.appliedDelta < 0)
              and (.originConfidenceAfter | type == "number")
              and (.originConfidenceBefore | type == "number")
              and (.originConfidenceAfter < .originConfidenceBefore)' \
            "${LAST_STDOUT}" >/dev/null 2>&1; then
        event harmful_outcome_backflows_to_origin pass
    else
        event harmful_outcome_backflows_to_origin fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
    fi

    # A planted secret-like string must refuse promotion outright.
    run_ee remember "Deploy rule: export AWS_SECRET_ACCESS_KEY=AKIAIOSFODNN7EXAMPLEKEY99 before pushing." \
        --workspace "${WS_A}" --level procedural --kind rule --allow-secret-mention --json
    if SECRET_MEMORY="$(remembered_id)"; then
        run_ee memory promote-global "${SECRET_MEMORY}" --workspace "${WS_A}" --dry-run --json
        if promotion_refused "${SECRET_MEMORY}" global_promotion_redaction_refused; then
            event secret_promotion_refused pass
        else
            event secret_promotion_refused fail "expected redaction refusal for saved row (exit ${LAST_EXIT})"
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
if GLOBAL_ID="$(remembered_id)"; then
    if jq -e '.data.indexStatus == "indexed" and (.data.indexJobId | type == "string" and length > 0)' \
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
    event remember_global_rule_indexed fail "missing global memory id (exit ${LAST_EXIT})"
    exit 2
fi

run_ee search "never git reset hard shared trees" --workspace "${WS_B}" --json
if search_succeeded && jq -e --arg id "${GLOBAL_ID}" \
    'any(.data.results[]; .docId == $id and (.metadata.storeLane // .storeLane) == "global")' \
    "${LAST_STDOUT}" >/dev/null 2>&1; then
    event global_row_surfaces_in_other_workspace pass
else
    event global_row_surfaces_in_other_workspace fail "expected saved global ID in ws_b search (exit ${LAST_EXIT})"
fi

# The retired implementation matched arbitrary substrings in the complete
# memory body (`sha` matched `shared`) and called the ratio a lexical score.
# Frankensearch's tokenized lexical tier must not admit that distractor.
run_ee search "sha" --workspace "${WS_B}" --relevance-floor 0 --json
if search_succeeded && jq -e --arg id "${GLOBAL_ID}" \
    'all(.data.results[]; .docId != $id)' \
    "${LAST_STDOUT}" >/dev/null 2>&1; then
    event global_lane_rejects_substring_only_distractor pass
else
    event global_lane_rejects_substring_only_distractor fail "invalid search or substring-only hit (exit ${LAST_EXIT})"
fi

# --- isolation: participate=false sees nothing, honestly ----------------
run_ee config set memory.participate false --workspace "${WS_C}" --json
succeeded "config set" && event participate_false_set pass \
    || event participate_false_set fail "config set exit ${LAST_EXIT}: $(head -c 200 "${LAST_STDOUT}")"

run_ee search "never git reset hard shared trees" --workspace "${WS_C}" --json
if ! search_succeeded disabled; then
    event participate_false_isolated_and_honest fail "invalid search response (exit ${LAST_EXIT})"
elif ! no_global_hits; then
    event participate_false_isolated_and_honest fail "global row in opted-out workspace"
elif jq -e 'any(.degraded[]?, .data.degraded[]?; .code == "global_lane_disabled")' \
    "${LAST_STDOUT}" >/dev/null 2>&1; then
    event participate_false_isolated_and_honest pass
else
    event participate_false_isolated_and_honest fail "isolated but no global_lane_disabled degraded entry; codes=$(jq -c '[(.degraded // [])[]? , (.data.degraded // [])[]? | .code]' "${LAST_STDOUT}" 2>/dev/null)"
fi

# --- demote-global tombstones and stops surfacing -----------------------
run_ee memory demote-global "${GLOBAL_ID}" --workspace "${WS_A}" --json
if succeeded "memory demote-global" \
    && jq -e --arg id "${GLOBAL_ID}" '.data.report |
        .globalMemoryId == $id and .executed == true and .tombstoned == true
        and .indexStatus == "indexed" and (.indexJobId | type == "string" and length > 0)' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
    event demote_global_succeeds_and_reindexes pass
else
    event demote_global_succeeds_and_reindexes fail "exit ${LAST_EXIT}: $(head -c 250 "${LAST_STDOUT}")"
fi

run_ee search "never git reset hard shared trees" --workspace "${WS_B}" --json
if search_succeeded && no_global_hits; then
    event demoted_row_stops_surfacing pass
else
    event demoted_row_stops_surfacing fail "invalid search or remaining global hit (exit ${LAST_EXIT})"
fi

echo
echo "global lane e2e: ${STEP} steps, ${FAILURES} failures; root ${ROOT}"
if [[ "${FAILURES}" -gt 0 ]]; then
    exit 2
fi
exit 0
