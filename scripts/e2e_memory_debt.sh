#!/usr/bin/env bash
# bd-3ap2m.4 — memory-debt E2E (slice 1): aging-corpus planting for the
# age-independent debt classes, curate doctor detection with Actionable
# suggested commands, the resolve-shrinks-queue loop through the real CLI,
# and learn-gaps query-miss clustering. Real binary, no mocks.
#
# Age-gated classes are exercised through the doctor's frozen --now clock
# (contradicted_unresolved past the 14-day window, never_retrieved past the
# 60-day window). stale_anchor and decay_imminent still need planted anchors
# / decay projections and live in the unit suites — an honest scope note,
# not silent coverage.
#
# Environment:
#   EE_BIN / EE_BINARY  Path to the ee binary (default: `ee` on PATH)
#   EE_E2E_TMPDIR       Temp base (default /private/tmp)

set -uo pipefail

TEST_ID="memory_debt_e2e"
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

# The default used to be bare `ee`, i.e. whatever is on PATH. Under verify.sh
# every stage is handed EE_BIN/EE_BINARY explicitly (scripts/verify.sh:1809 and
# siblings), so that fallback was DORMANT -- until a standalone run.
#
# Measured 2026-10-13 on an RCH worker: one `rch exec --job` built ee at
# .rch-target/debug/ee and this suite then graded /home/ubuntu/.local/bin/ee
# instead, while printing `binary_version=0.17.0 source_version=0.17.0` -- a
# provenance line that reads like an attestation but names a binary the job did
# not build. The guard below cannot catch that: equality of semver is not
# identity of commit, and a version can span hundreds of commits.
#
# Resolve from Cargo's effective target directory, the way the e2e_lib.sh
# callers already do. An explicit EE_BIN/EE_BINARY still wins, so verify.sh and
# any pinned-binary caller behave exactly as before.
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

# Staleness guard (bd-smxdr). Existing/executable is not the same as current:
# a resolved path can still name a binary months behind the source. This e2e
# depends on `curate doctor --now` (the frozen-clock flag added for the
# age-gated debt classes), so an older binary would fail confusingly or, worse,
# exercise a different clock contract. Under verify.sh this stage inherits the
# exported EE_BINARY and runs after the build at verify.sh:1195; this protects
# the STANDALONE path.
if ! ee_require_current_binary "${REAL_EE}" "e2e_memory_debt"; then
    exit 3
fi

# bd-mfqa2: the macOS temp path is a PLATFORM preference, not a default for
# every host. Resolved centrally so this script does not re-implement it.
# shellcheck source=scripts/lib/e2e_tmproot.sh
# shellcheck disable=SC1091
source "$(dirname "${BASH_SOURCE[0]}")/lib/e2e_tmproot.sh"
ROOT_BASE="$(e2e_temp_root)" || exit 3
ROOT="$(mktemp -d "${ROOT_BASE%/}/ee-memory-debt-e2e.XXXXXX")" || exit 3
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

# --- corpus: healthy control pair (linked) + a planted orphan -------------
run_ee remember "Healthy control: the parser owns tokenization." \
    --workspace "${WS}" --level semantic --kind fact --tags "control" --json
CTRL_A="$(remember_id)"
run_ee remember "Healthy control: the lexer feeds the parser." \
    --workspace "${WS}" --level semantic --kind fact --tags "control" --json
CTRL_B="$(remember_id)"
run_ee memory link "${CTRL_A}" "${CTRL_B}" --relation related --workspace "${WS}" --json
CTRL_LINK=$LAST_EXIT
run_ee remember "Planted orphan: an isolated note nothing references." \
    --workspace "${WS}" --level semantic --kind fact --tags "planted-orphan" --json
ORPHAN="$(remember_id)"
if [[ -n "${CTRL_A}" && -n "${CTRL_B}" && -n "${ORPHAN}" && "${CTRL_LINK}" -eq 0 ]]; then
    event corpus_seeded pass
else
    event corpus_seeded fail "a=${CTRL_A} b=${CTRL_B} orphan=${ORPHAN} link=${CTRL_LINK}"
fi

# --- curate doctor: planted orphan found, control pair clean --------------
run_ee curate doctor --workspace "${WS}" --json
D1="${LAST_STDOUT}"
ORPHANS_BEFORE="$(jq -r '.data.summary.classCounts.orphan // 0' "${D1}")"
if [[ "${LAST_EXIT}" -eq 0 ]] \
    && jq -e '.data.schema == "ee.curate.doctor.v1"' "${D1}" >/dev/null 2>&1 \
    && jq -e --arg id "${ORPHAN}" \
        '[.data.queue[]? | select(.memoryId == $id and .class == "orphan")] | length == 1' \
        "${D1}" >/dev/null 2>&1; then
    event doctor_finds_planted_orphan pass
else
    event doctor_finds_planted_orphan fail "exit ${LAST_EXIT}; $(head -c 300 "${D1}")"
fi
if jq -e --arg a "${CTRL_A}" \
    '[.data.queue[]? | select(.memoryId == $a and .class == "orphan")] | length == 0' \
    "${D1}" >/dev/null 2>&1; then
    event linked_control_not_orphan pass
else
    event linked_control_not_orphan fail "control pair flagged orphan"
fi
if jq -e --arg id "${ORPHAN}" \
    '[.data.queue[]? | select(.memoryId == $id)][0].suggestedAction
     | (.classifier == "Actionable" and (.command | contains($id)))' \
    "${D1}" >/dev/null 2>&1; then
    event suggested_command_actionable pass
else
    event suggested_command_actionable fail "$(jq -c --arg id "${ORPHAN}" '[.data.queue[]? | select(.memoryId == $id)][0].suggestedAction' "${D1}" 2>/dev/null)"
fi

# --- resolving the debt strictly shrinks the class count ------------------
run_ee memory link "${ORPHAN}" "${CTRL_A}" --relation related --workspace "${WS}" --json
RESOLVE_EXIT=$LAST_EXIT
run_ee curate doctor --workspace "${WS}" --json
D2="${LAST_STDOUT}"
ORPHANS_AFTER="$(jq -r '.data.summary.classCounts.orphan // 0' "${D2}")"
if [[ "${RESOLVE_EXIT}" -eq 0 && "${ORPHANS_AFTER}" -lt "${ORPHANS_BEFORE}" ]]; then
    event resolving_orphan_shrinks_queue pass
else
    event resolving_orphan_shrinks_queue fail "link=${RESOLVE_EXIT} before=${ORPHANS_BEFORE} after=${ORPHANS_AFTER}"
fi

# --- age-gated classes via the frozen doctor clock ------------------------
# A contradicts pair ages past the 14-day window under --now, and the whole
# corpus ages past the 60-day never-retrieved window under a later --now.
run_ee remember "Contradiction side A: always vendor the lockfile." \
    --workspace "${WS}" --level semantic --kind fact --tags "planted-conflict" --json
CONF_A="$(remember_id)"
run_ee remember "Contradiction side B: never vendor the lockfile." \
    --workspace "${WS}" --level semantic --kind fact --tags "planted-conflict" --json
CONF_B="$(remember_id)"
run_ee memory link "${CONF_A}" "${CONF_B}" --relation contradicts --workspace "${WS}" --json
CONF_LINK=$LAST_EXIT

FUTURE_30D="$(date -u -v+30d +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u -d "+30 days" +%Y-%m-%dT%H:%M:%SZ)"
run_ee curate doctor --workspace "${WS}" --now "${FUTURE_30D}" --json
D3="${LAST_STDOUT}"
if [[ "${CONF_LINK}" -eq 0 && "${LAST_EXIT}" -eq 0 ]] \
    && jq -e --arg a "${CONF_A}" --arg b "${CONF_B}" \
        '[.data.queue[]? | select(.class == "contradicted_unresolved" and (.memoryId == $a or .memoryId == $b))] | length >= 1' \
        "${D3}" >/dev/null 2>&1; then
    event aged_contradiction_detected_under_frozen_clock pass
else
    event aged_contradiction_detected_under_frozen_clock fail "link=${CONF_LINK} exit=${LAST_EXIT}; $(jq -c '.data.summary.classCounts' "${D3}" 2>/dev/null)"
fi

FUTURE_90D="$(date -u -v+90d +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u -d "+90 days" +%Y-%m-%dT%H:%M:%SZ)"
run_ee curate doctor --workspace "${WS}" --now "${FUTURE_90D}" --json
D4="${LAST_STDOUT}"
if [[ "${LAST_EXIT}" -eq 0 ]] \
    && jq -e '(.data.summary.classCounts.never_retrieved // 0) >= 1' "${D4}" >/dev/null 2>&1; then
    event aged_corpus_reports_never_retrieved pass
else
    event aged_corpus_reports_never_retrieved fail "exit=${LAST_EXIT}; $(jq -c '.data.summary.classCounts' "${D4}" 2>/dev/null)"
fi

# --- low_trust_high_rank: a persisted pack ranks a low-confidence memory --
run_ee remember "Thermobaric widget calibration requires the phase-locked spindle." \
    --workspace "${WS}" --level semantic --kind fact --tags "widget" --confidence 0.4 --json
LOWTRUST="$(remember_id)"
run_ee pack "thermobaric widget calibration" --workspace "${WS}" --json
PACK_EXIT=$LAST_EXIT
run_ee curate doctor --workspace "${WS}" --json
D5="${LAST_STDOUT}"
if [[ "${PACK_EXIT}" -eq 0 && "${LAST_EXIT}" -eq 0 && -n "${LOWTRUST}" ]] \
    && jq -e --arg id "${LOWTRUST}" \
        '[.data.queue[]? | select(.memoryId == $id and .class == "low_trust_high_rank")] | length >= 1' \
        "${D5}" >/dev/null 2>&1; then
    event low_trust_pack_rank_detected pass
else
    event low_trust_pack_rank_detected fail "pack=${PACK_EXIT} exit=${LAST_EXIT} id=${LOWTRUST}; $(jq -c '.data.summary.classCounts' "${D5}" 2>/dev/null)"
fi

# --- learn gaps: repeated missed searches cluster -------------------------
for _ in 1 2 3; do
    run_ee search "zebra hovercraft docking protocol" --workspace "${WS}" --json
done
run_ee learn gaps --workspace "${WS}" --json
G="${LAST_STDOUT}"
if [[ "${LAST_EXIT}" -eq 0 ]] \
    && jq -e '(.clusterCount // .data.clusterCount // 0) >= 1' "${G}" >/dev/null 2>&1; then
    event repeated_misses_form_gap_cluster pass
else
    event repeated_misses_form_gap_cluster fail "exit ${LAST_EXIT}; $(head -c 300 "${G}")"
fi

# --- remembering the demand flips the cluster to likely_covered -----------
# Production miss rows are hash-only by design. Bind the answer to the stable
# gap id exactly as the suggested remember command does; no raw query text or
# vector is persisted merely to make coverage possible.
GAP_ID="$(jq -r '(.gaps // .data.gaps)[0].clusterId // empty' "${G}" 2>/dev/null)"
run_ee remember "Zebra hovercraft docking protocol: engage the magnetic clamps before docking." \
    --workspace "${WS}" --level procedural --kind rule \
    --tags "docking,knowledge-gap:${GAP_ID}" --json
COVER_EXIT=$LAST_EXIT
# The id of the memory that is SUPPOSED to close the gap. Printed in the
# failure diagnosis because it is the only way to tell the two causes apart
# without a code-reading session (bd-betm5): if this id appears in
# nearestExistingEvidence the matcher SAW the memory and rejected it on
# similarity or recency, and if it does not appear the memory was never
# visible to the matcher at all. Those need opposite fixes.
COVER_ID="$(jq -r '.data.memoryId // .data.memory_id // empty' "${LAST_STDOUT}" 2>/dev/null)"
# The remembered memory's OWN createdAt, which is the third value needed to
# partition the failure (bd-betm5). The coverage predicate in learn_gap_cluster
# has three conjuncts -- not tombstoned, `created_at > cluster.last_seen_at`,
# and carrying the exact `knowledge-gap:<clusterId>` tag -- and the two-way
# COVER_ID-in-nearestExistingEvidence diagnostic above cannot separate them,
# because explicit coverage is a TAG match evaluated BEFORE the similarity
# branch and nearestExistingEvidence is populated by a different code path. So
# a tagged memory can be absent from that list and still have been visible to
# the tag matcher. With lastSeenAt (already printed) and this value:
#   createdAt > lastSeenAt and coveredBy null -> the TAG lookup failed
#   createdAt < lastSeenAt                    -> the RECENCY conjunct, i.e.
#                                                `ee learn gaps` re-observed the
#                                                misses and advanced
#                                                last_seen_at past the answer,
#                                                which no later memory can beat
#   coveredBy set                             -> covered; the loop closes
COVER_CREATED="$(jq -r '.data.createdAt // .data.created_at // empty' "${LAST_STDOUT}" 2>/dev/null)"
COVER_TAGS="$(jq -c '.data.tags // empty' "${LAST_STDOUT}" 2>/dev/null)"
run_ee learn gaps --workspace "${WS}" --json
G2="${LAST_STDOUT}"
if [[ "${COVER_EXIT}" -eq 0 && "${LAST_EXIT}" -eq 0 && -n "${COVER_CREATED}" && "${COVER_CREATED}" != "null" ]] \
    && jq -e '[(.gaps // .data.gaps)[]? | select(.status == "likely_covered" and .coveredBy != null)] | length >= 1' \
        "${G2}" >/dev/null 2>&1; then
    # Publish the WITNESS on the pass path, not only a diagnosis on the fail
    # path. bd-betm5's acceptance asks to be closed "cited with the coveredBy
    # value that proves the link, not just the step's status", and a green run
    # printed nothing -- so the one value the bead asked for was the one value
    # no passing run emitted.
    #
    # Deliberately NOT routed through event()'s third argument: that argument
    # lands in `first_failure_diagnosis`, a field other suites and
    # tests/advanced_subsystem_logged_e2e.rs read as "why it failed". A success
    # witness there would be a non-empty failure diagnosis on a passing step.
    echo "[witness] remembered_demand_marks_cluster_covered: $(jq -c '[(.gaps // .data.gaps)[]? | select(.coveredBy != null) | {clusterId, status, coveredBy, coveredByCreatedAt}]' "${G2}" 2>/dev/null) remembered=${COVER_ID:-<none>} coverCreatedAt=${COVER_CREATED:-<none>} coverTags=${COVER_TAGS:-<none>}"
    event remembered_demand_marks_cluster_covered pass
else
    event remembered_demand_marks_cluster_covered fail "cover=${COVER_EXIT} exit=${LAST_EXIT} remembered=${COVER_ID:-<none>} gapId=${GAP_ID:-<none>} coverCreatedAt=${COVER_CREATED:-<none>} coverTags=${COVER_TAGS:-<none>}; $(jq -c '[(.gaps // .data.gaps)[]? | {clusterId, status, coveredBy, coveredByCreatedAt, lastSeenAt, nearestStatus: .nearestExistingEvidenceStatus, nearest: [(.nearestExistingEvidence // [])[] | {memoryId, reason}]}]' "${G2}" 2>/dev/null)"
fi

# --- trend: two steward snapshots around a fix show the direction ---------
# Ordered by GENERATION, not by list position, deliberately.
#
# The previous form asserted snapshots[0].totalScore < snapshots[1].totalScore,
# which means "debt fell" only while the list happens to arrive newest-first.
# It does today -- src/db/mod.rs lists debt snapshots with
# `ORDER BY created_at DESC, generation DESC, snapshot_day DESC` -- so that
# assertion was correct, not broken.
#
# But the property it depends on lives in a DIFFERENT FILE and nothing here
# pinned it. Flip that ORDER BY to ASC, which is a reasonable-looking change,
# and this assertion silently starts asserting the opposite of its own event
# name while continuing to report a verdict. Sorting by generation makes the
# check true under either ordering, so the test cannot invert underneath us.
run_ee remember "Second planted orphan for the trend arc." \
    --workspace "${WS}" --level semantic --kind fact --tags "planted-orphan-2" --json
ORPHAN2="$(remember_id)"
run_ee job run memory_debt_snapshot --workspace "${WS}" --json
SNAP1=$LAST_EXIT
run_ee memory link "${ORPHAN2}" "${CTRL_A}" --relation related --workspace "${WS}" --json
FIX2=$LAST_EXIT
run_ee job run memory_debt_snapshot --workspace "${WS}" --json
SNAP2=$LAST_EXIT
run_ee curate doctor --workspace "${WS}" --trend --json
T="${LAST_STDOUT}"
if [[ "${SNAP1}" -eq 0 && "${FIX2}" -eq 0 && "${SNAP2}" -eq 0 && "${LAST_EXIT}" -eq 0 ]] \
    && jq -e '(.data.trend.snapshots | length) >= 2
              and ((.data.trend.snapshots | sort_by(.generation)) as $asc
                   | $asc[-1].totalScore < $asc[0].totalScore)' \
        "${T}" >/dev/null 2>&1; then
    event trend_shows_debt_decreasing_after_fix pass
else
    event trend_shows_debt_decreasing_after_fix fail "snap1=${SNAP1} fix=${FIX2} snap2=${SNAP2} exit=${LAST_EXIT}; $(jq -c '[.data.trend.snapshots[]? | {generation, totalScore}]' "${T}" 2>/dev/null)"
fi

echo
echo "memory debt e2e: ${STEP} steps, ${FAILURES} failures; root ${ROOT}"
if [[ "${FAILURES}" -gt 0 ]]; then
    exit 2
fi
exit 0
