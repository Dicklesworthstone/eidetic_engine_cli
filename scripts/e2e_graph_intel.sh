#!/usr/bin/env bash
# bd-3a1op.6 — graph-intelligence E2E (ADR 0066): suggest-links prediction,
# --propose candidate emission with dedup, and the curate validate/apply
# lifecycle creating the real typed link. Real binary, no mocks.
#
# Environment:
#   EE_BIN / EE_BINARY  Path to the ee binary (default: `ee` on PATH)
#   EE_E2E_TMPDIR       Temp base (default /private/tmp)

set -uo pipefail

TEST_ID="graph_intel_e2e"
FAILURES=0
STEP=0

if ! command -v jq >/dev/null 2>&1; then
    echo "jq missing" >&2
    exit 3
fi

E2E_SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="${REPO_ROOT:-$(cd "${E2E_SCRIPT_DIR}/.." && pwd)}"
# shellcheck source=scripts/lib/ee_binary_resolution.sh
# shellcheck disable=SC1091
source "${REPO_ROOT}/scripts/lib/ee_binary_resolution.sh"

# The default used to be bare `ee`, i.e. PATH. verify.sh hands every stage
# EE_BIN/EE_BINARY explicitly, so that was dormant there and live for any
# standalone run -- including rch exec --job, where one dispatch built ee and
# a sibling suite silently graded the installed binary instead (bd-z6g1s).
# Resolve from Cargo's effective target directory; EE_BIN/EE_BINARY still win.
EE_BIN="${EE_BIN:-${EE_BINARY:-$(ee_resolve_binary debug)}}"
if [[ "${EE_BIN}" == */* ]]; then
    REAL_EE="${EE_BIN}"
else
    REAL_EE="$(command -v "${EE_BIN}" 2>/dev/null || true)"
fi
if [[ -z "${REAL_EE}" || ! -x "${REAL_EE}" ]]; then
    echo "ee binary missing (set EE_BIN)" >&2
    exit 3
fi

# Staleness guard (bd-smxdr). Existing/executable is not the same as current,
# and this bead's own charter note records the hazard -- "e2e runs on fresh
# binaries only -- the installed 0.13.0 predates the verb". Under verify.sh
# this stage inherits the exported EE_BINARY and runs after the build at
# verify.sh:1195, so it is already correct there; this protects the STANDALONE
# path, where a newer-but-still-stale binary could green silently instead of
# erroring on an unknown verb.
if ! ee_require_current_binary "${REAL_EE}" "e2e_graph_intel"; then
    exit 3
fi

# bd-mfqa2: the macOS temp path is a PLATFORM preference, not a default for
# every host. Resolved centrally so this script does not re-implement it.
# shellcheck source=scripts/lib/e2e_tmproot.sh
# shellcheck disable=SC1091
source "$(dirname "${BASH_SOURCE[0]}")/lib/e2e_tmproot.sh"
ROOT_BASE="$(e2e_temp_root)" || exit 3
ROOT="$(mktemp -d "${ROOT_BASE%/}/ee-graph-intel-e2e.XXXXXX")" || exit 3
WS="${ROOT}/ws"
LOG_DIR="${ROOT}/logs"
EVENT_LOG="${LOG_DIR}/events.jsonl"
mkdir -p "${WS}" "${LOG_DIR}"
ee_isolate_data_dirs "${ROOT}"
: >"${EVENT_LOG}"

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

remember_id() {
    jq -r '.data.memoryId // .data.memory_id // .data.id // empty' "${LAST_STDOUT}"
}

run_ee init --workspace "${WS}" --json
[[ "${LAST_EXIT}" -eq 0 ]] && event init_ok pass || event init_ok fail "init exit ${LAST_EXIT}"

# --- empty graph reports the honest insufficient-graph code --------------
run_ee graph suggest-links --workspace "${WS}" --json
if [[ "${LAST_EXIT}" -eq 0 ]] \
    && jq -e '[.degraded[]? | select(.code == "suggest_links_insufficient_graph")] | length >= 1' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
    event empty_graph_reports_insufficient pass
else
    event empty_graph_reports_insufficient fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
fi

# --- graph diff with no snapshots reports the honest missing code --------
run_ee graph diff --workspace "${WS}" --json
if [[ "${LAST_EXIT}" -eq 0 ]] \
    && jq -e '[.degraded[]? | select(.code == "graph_diff_snapshot_missing")] | length >= 1' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
    event diff_without_snapshots_reports_missing pass
else
    event diff_without_snapshots_reports_missing fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
fi

# --- corpus: a hub pattern (a-c, b-c linked; a,b share tags) -------------
# Pass --no-auto-link so remember-time co-tag auto-linking (bd-pp1fk) does not
# pre-create the (a,b) edge that `ee graph suggest-links` is about to predict.
run_ee remember "Always run the schema drift gate before altering public JSON contracts." \
    --workspace "${WS}" --level procedural --kind rule --tags "contracts,gates" --no-auto-link --json
MEM_A="$(remember_id)"
run_ee remember "Never run the schema drift gate before altering public JSON contracts." \
    --workspace "${WS}" --level procedural --kind rule --tags "contracts,gates" --no-auto-link --json
MEM_B="$(remember_id)"
run_ee remember "The schema drift gate lives in the contracts test harness." \
    --workspace "${WS}" --level semantic --kind fact --tags "contracts" --no-auto-link --json
MEM_C="$(remember_id)"
if [[ -n "${MEM_A}" && -n "${MEM_B}" && -n "${MEM_C}" ]]; then
    event corpus_seeded pass
else
    event corpus_seeded fail "ids: a=${MEM_A} b=${MEM_B} c=${MEM_C}"
fi

run_ee memory link "${MEM_A}" "${MEM_C}" --relation related --workspace "${WS}" --json
LINK_AC=$LAST_EXIT
run_ee memory link "${MEM_B}" "${MEM_C}" --relation related --workspace "${WS}" --json
LINK_BC=$LAST_EXIT
[[ "${LINK_AC}" -eq 0 && "${LINK_BC}" -eq 0 ]] && event hub_links_created pass \
    || event hub_links_created fail "link exits ${LINK_AC}/${LINK_BC}"

# --- suggestion: (a,b) share neighbor c and tags; opposed polarity -------
run_ee graph suggest-links --workspace "${WS}" --json
PAIR_FILTER='.data.report.suggestions[]? | select((.memoryA == $a and .memoryB == $b) or (.memoryA == $b and .memoryB == $a))'
if jq -e --arg a "${MEM_A}" --arg b "${MEM_B}" "[${PAIR_FILTER}] | length >= 1" \
    "${LAST_STDOUT}" >/dev/null 2>&1; then
    event pair_suggested pass
    SUGGESTED_RELATION="$(jq -r --arg a "${MEM_A}" --arg b "${MEM_B}" "[${PAIR_FILTER}][0].suggestedRelation" "${LAST_STDOUT}")"
    if [[ "${SUGGESTED_RELATION}" == "contradicts" ]]; then
        event opposed_polarity_types_contradicts pass
    else
        event opposed_polarity_types_contradicts fail "always/never pair typed ${SUGGESTED_RELATION}"
    fi
    if jq -e --arg a "${MEM_A}" --arg b "${MEM_B}" "[${PAIR_FILTER}][0].signals | has(\"adamicAdar\") and has(\"ppr\")" \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
        event signals_carried_per_row pass
    else
        event signals_carried_per_row fail "missing per-signal values"
    fi
else
    event pair_suggested fail "exit ${LAST_EXIT}; $(head -c 300 "${LAST_STDOUT}")"
    event opposed_polarity_types_contradicts fail "no pair suggestion"
    event signals_carried_per_row fail "no pair suggestion"
fi

# --- propose writes candidates; re-propose dedups ------------------------
run_ee graph suggest-links --workspace "${WS}" --propose --json
FIRST_CANDIDATE="$(jq -r --arg a "${MEM_A}" --arg b "${MEM_B}" "[${PAIR_FILTER}][0].proposedCandidateId // empty" "${LAST_STDOUT}")"
if [[ "${LAST_EXIT}" -eq 0 && -n "${FIRST_CANDIDATE}" ]]; then
    event propose_writes_candidate pass
else
    event propose_writes_candidate fail "exit ${LAST_EXIT}; candidate=${FIRST_CANDIDATE}"
fi
run_ee graph suggest-links --workspace "${WS}" --propose --json
SECOND_CANDIDATE="$(jq -r --arg a "${MEM_A}" --arg b "${MEM_B}" "[${PAIR_FILTER}][0].proposedCandidateId // empty" "${LAST_STDOUT}")"
if [[ -n "${FIRST_CANDIDATE}" && "${FIRST_CANDIDATE}" == "${SECOND_CANDIDATE}" ]]; then
    event repropose_dedups_to_existing pass
else
    event repropose_dedups_to_existing fail "first=${FIRST_CANDIDATE} second=${SECOND_CANDIDATE}"
fi

# --- curate lifecycle: validate then apply creates the typed link --------
if [[ -n "${FIRST_CANDIDATE}" ]]; then
    run_ee curate validate "${FIRST_CANDIDATE}" --workspace "${WS}" --json
    VALIDATE_EXIT=$LAST_EXIT
    run_ee curate apply "${FIRST_CANDIDATE}" --workspace "${WS}" --json
    if [[ "${VALIDATE_EXIT}" -eq 0 && "${LAST_EXIT}" -eq 0 ]]; then
        event candidate_lifecycle_applies pass
    else
        event candidate_lifecycle_applies fail "validate=${VALIDATE_EXIT} apply=${LAST_EXIT}: $(head -c 250 "${LAST_STDOUT}")"
    fi
    run_ee graph explain-link "${MEM_A}" "${MEM_B}" --workspace "${WS}" --json
    if [[ "${LAST_EXIT}" -eq 0 ]] && grep -q 'contradicts' "${LAST_STDOUT}"; then
        event applied_link_visible_in_graph pass
    else
        event applied_link_visible_in_graph fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
    fi
else
    event candidate_lifecycle_applies fail "no candidate id from propose"
    event applied_link_visible_in_graph fail "no candidate id from propose"
fi

# --- conflict resolve (bd-3a1op.4): dry-run plan, apply, stale refusal ---
# The applied contradiction-review candidate created a contradicts link
# between a and b, so the pair is now on the conflict surface.
run_ee conflict list --workspace "${WS}" --json
RESOLVE_PAIR_PRESENT="$(jq -r --arg a "${MEM_A}" --arg b "${MEM_B}" \
    '[.data.pairs[]? | select((.memoryA.id == $a and .memoryB.id == $b) or (.memoryA.id == $b and .memoryB.id == $a))] | length' \
    "${LAST_STDOUT}" 2>/dev/null)"
if [[ "${RESOLVE_PAIR_PRESENT:-0}" -ge 1 ]]; then
    event conflict_surface_lists_pair pass
else
    event conflict_surface_lists_pair fail "pair absent: $(head -c 250 "${LAST_STDOUT}")"
fi

run_ee conflict resolve "${MEM_A}" "${MEM_B}" --verb supersede --keep "${MEM_A}" \
    --reason "always-rule wins; never-rule superseded in e2e" --workspace "${WS}" --json
if [[ "${LAST_EXIT}" -eq 0 ]] \
    && jq -e '.data.dryRun == true and .data.status == "planned" and (.data.plan.actions | length) >= 1' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
    event resolve_dry_run_plans_without_mutation pass
else
    event resolve_dry_run_plans_without_mutation fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
fi

run_ee conflict resolve "${MEM_A}" "${MEM_B}" --verb supersede --keep "${MEM_A}" \
    --reason "always-rule wins; never-rule superseded in e2e" --apply --workspace "${WS}" --json
DECISION_MEMORY="$(jq -r '[.data.results[]? | select(.createdMemoryId != null)][0].createdMemoryId // empty' "${LAST_STDOUT}" 2>/dev/null)"
if [[ "${LAST_EXIT}" -eq 0 && -n "${DECISION_MEMORY}" ]] \
    && jq -e '.data.status == "applied" and ([.data.results[]?.auditIds[]?] | length) >= 2' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
    event resolve_apply_supersede_audited pass
else
    event resolve_apply_supersede_audited fail "exit ${LAST_EXIT}; decision=${DECISION_MEMORY}; $(head -c 250 "${LAST_STDOUT}")"
fi

# The loser is expired, so the same pair is no longer resolvable: stale refusal.
run_ee conflict resolve "${MEM_A}" "${MEM_B}" --verb supersede --keep "${MEM_A}" \
    --reason "re-run" --workspace "${WS}" --json
if [[ "${LAST_EXIT}" -ne 0 ]] && grep -q 'conflict_resolve_stale_surface' "${LAST_STDOUT}" "${LOG_DIR}/step${STEP}.stderr"; then
    event resolved_pair_rerun_refused_stale pass
else
    event resolved_pair_rerun_refused_stale fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
fi

# --- graph diff in an isolated workspace (bd-graph-diff-summary-o03f8) ---
# Earlier curation work must not supply hidden snapshot history to this test.
DIFF_WS="${ROOT}/diff-ws"
mkdir -p "${DIFF_WS}"
run_ee init --workspace "${DIFF_WS}" --json
run_ee remember "First endpoint for an isolated temporal graph." \
    --workspace "${DIFF_WS}" --level semantic --kind fact --no-auto-link --json
DIFF_A="$(remember_id)"
run_ee remember "Second endpoint for an isolated temporal graph." \
    --workspace "${DIFF_WS}" --level semantic --kind fact --no-auto-link --json
DIFF_B="$(remember_id)"
run_ee memory link "${DIFF_A}" "${DIFF_B}" --relation related --workspace "${DIFF_WS}" --json
run_ee graph snapshot refresh --graph memory_links --workspace "${DIFF_WS}" --json
SNAP1_EXIT=$LAST_EXIT
SNAP1_ID="$(jq -r '.data.reports[0].snapshot.id // empty' "${LAST_STDOUT}")"
if [[ "${SNAP1_EXIT}" -eq 0 && -n "${SNAP1_ID}" ]] \
    && jq -e '.data.reports[0].snapshot.snapshotVersion == 1' "${LAST_STDOUT}" >/dev/null 2>&1; then
    event diff_single_snapshot_prepared pass
else
    event diff_single_snapshot_prepared fail "snap1=${SNAP1_EXIT} id=${SNAP1_ID}"
fi

# Every selector must refuse to manufacture a comparison from one snapshot.
for selector in default from to same since; do
    DIFF_SELECTOR_ARGS=()
    case "${selector}" in
        from) DIFF_SELECTOR_ARGS=(--from "${SNAP1_ID}") ;;
        to) DIFF_SELECTOR_ARGS=(--to "${SNAP1_ID}") ;;
        same) DIFF_SELECTOR_ARGS=(--from "${SNAP1_ID}" --to "${SNAP1_ID}") ;;
        since) DIFF_SELECTOR_ARGS=(--since "9999-12-31T23:59:59Z") ;;
    esac
    run_ee graph diff --graph memory_links --workspace "${DIFF_WS}" --json "${DIFF_SELECTOR_ARGS[@]}"
    if [[ "${LAST_EXIT}" -eq 0 ]] \
        && jq -e '.data.schema == "ee.graph.diff.v2"
            and .data.status == "snapshot_missing"
            and .data.availableSnapshots == 1
            and (.data | has("report") | not)
            and ([.degraded[]? | select(.code == "graph_diff_snapshot_missing" and .severity == "low")] | length == 1)' \
            "${LAST_STDOUT}" >/dev/null 2>&1; then
        event "diff_single_snapshot_${selector}_reports_missing" pass
    else
        event "diff_single_snapshot_${selector}_reports_missing" fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
    fi
done

run_ee remember "Diff-era memory: the snapshot family gained a node." \
    --workspace "${DIFF_WS}" --level semantic --kind fact --tags "diff" --no-auto-link --json
MEM_D="$(remember_id)"
run_ee memory link "${DIFF_B}" "${MEM_D}" --relation related --workspace "${DIFF_WS}" --json
LINK_CD=$LAST_EXIT
run_ee graph snapshot refresh --graph memory_links --workspace "${DIFF_WS}" --json
SNAP2_EXIT=$LAST_EXIT
SNAP2_ID="$(jq -r '.data.reports[0].snapshot.id // empty' "${LAST_STDOUT}")"
if [[ "${SNAP1_EXIT}" -eq 0 && "${LINK_CD}" -eq 0 && "${SNAP2_EXIT}" -eq 0 && -n "${MEM_D}" && -n "${SNAP2_ID}" ]]; then
    event diff_snapshots_prepared pass
else
    event diff_snapshots_prepared fail "snap1=${SNAP1_EXIT} link=${LINK_CD} snap2=${SNAP2_EXIT} d=${MEM_D}"
fi

run_ee graph diff --graph memory_links --workspace "${DIFF_WS}" --json
if [[ "${LAST_EXIT}" -eq 0 ]] \
    && jq -e --arg d "${MEM_D}" --arg from "${SNAP1_ID}" --arg to "${SNAP2_ID}" \
        '.data.report.schema == "ee.graph.diff.v2"
         and .data.report.from.snapshotId == $from
         and .data.report.to.snapshotId == $to
         and .data.report.summary.edgesAdded == 1
         and .data.report.summary.nodesAdded == 1
         and ([.data.report.nodesAdded[]? | select(. == $d)] | length == 1)
         and .data.report.detailCap == 64
         and .data.report.moversCap == 10
         and (.data.report.truncated | length == 9)
         and ([.data.report.truncated[] | type == "boolean"] | all)' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
    event diff_reports_planted_growth pass
else
    event diff_reports_planted_growth fail "exit ${LAST_EXIT}; $(head -c 300 "${LAST_STDOUT}")"
fi

run_ee graph diff --graph memory_links --workspace "${DIFF_WS}" \
    --from "${SNAP2_ID}" --to "${SNAP1_ID}" --json
if [[ "${LAST_EXIT}" -eq 0 ]] \
    && jq -e --arg d "${MEM_D}" \
        '.data.report.schema == "ee.graph.diff.v2"
         and .data.report.summary.edgesRemoved == 1
         and .data.report.summary.nodesRemoved == 1
         and ([.data.report.nodesRemoved[]? | select(. == $d)] | length == 1)' \
        "${LAST_STDOUT}" >/dev/null 2>&1; then
    event diff_reverse_reports_planted_removal pass
else
    event diff_reverse_reports_planted_removal fail "exit ${LAST_EXIT}; $(head -c 300 "${LAST_STDOUT}")"
fi

# Even with history available, an explicit or --since self-comparison is missing a side.
for selector in same since; do
    if [[ "${selector}" == "same" ]]; then
        DIFF_SELECTOR_ARGS=(--from "${SNAP2_ID}" --to "${SNAP2_ID}")
    else
        DIFF_SELECTOR_ARGS=(--since "9999-12-31T23:59:59Z")
    fi
    run_ee graph diff --graph memory_links --workspace "${DIFF_WS}" --json "${DIFF_SELECTOR_ARGS[@]}"
    if [[ "${LAST_EXIT}" -eq 0 ]] \
        && jq -e '.data.status == "snapshot_missing" and .data.availableSnapshots == 2
            and ([.degraded[]? | select(.code == "graph_diff_snapshot_missing")] | length == 1)' \
            "${LAST_STDOUT}" >/dev/null 2>&1; then
        event "diff_two_snapshots_${selector}_reports_missing" pass
    else
        event "diff_two_snapshots_${selector}_reports_missing" fail "exit ${LAST_EXIT}; $(head -c 250 "${LAST_STDOUT}")"
    fi
done

echo
echo "graph intel e2e: ${STEP} steps, ${FAILURES} failures; root ${ROOT}"
if [[ "${FAILURES}" -gt 0 ]]; then
    exit 2
fi
exit 0
