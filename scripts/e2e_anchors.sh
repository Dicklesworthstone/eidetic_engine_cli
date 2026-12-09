#!/usr/bin/env bash
# bd-1n0np.3 — Code-anchoring substrate end-to-end (real binary).
#
# Scenario (ADR 0056): temp workspace -> remember a memory whose backtick code
# spans yield precision anchors (path, command, schema, env_var) -> assert
# `ee impact <surface>` returns the memory as an exact-anchor hit for each
# surface kind, that the response carries the stable ee.response.v2 envelope and
# documented phase structure, that the graph-neighbors tier degrades honestly
# (deferred to bd-1n0np.3.4) instead of fabricating neighbors, and that impact
# output is deterministic. Then exercise the read-only `ee memory drift`
# freshness surface.
#
# Surfaces are asserted end-to-end against the real binary: exact-anchor impact
# lookups, code-quoted search anchor-match boost (`qualityScoring.components.anchorMatch`
# and `qualityScoring.observedSignals.anchorMatch`), bounded `freshness_sweep`
# transitions + `revalidate` candidate emission, and per-item `PackFreshnessFacet`
# preservation in `ee pack` (bd-49mts).
#
# NOTE: no `set -e` — the harness assert_* helpers accumulate pass/fail and
# `harness_summary` decides the exit code, so a single failing assert must not
# abort the run before the summary is written.
set -uo pipefail

E2E_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/e2e_harness.sh
source "$E2E_DIR/lib/e2e_harness.sh"

harness_init "anchors"

# ee_supports <subcommand words...> — true when `<words> --help` is accepted.
ee_supports() { "$EE_BIN" "$@" --help >/dev/null 2>&1; }

# ee_json <args...> — run ee, tolerate nonzero exit (assertions inspect output).
ee_json() { "$EE_BIN" "$@" 2>/dev/null || true; }

with_temp_workspace WS

step "init workspace"
init_out="$(ee_json init --workspace "$WS" --json)"
assert_jq "$init_out" '.success == true' "ee init succeeds"

step "remember a rule carrying precision code-span anchors"
remembered="$(ee_json remember \
    "Always run \`cargo fmt --check\` before editing \`src/db/mod.rs\`; the envelope is \`ee.response.v2\` and honor \`EE_PACK_TRACE\`." \
    --workspace "$WS" --level procedural --kind rule --json)"
assert_jq "$remembered" '.success == true' "remember succeeds"
mem_id="$(printf '%s' "$remembered" | jq -r '.data.memory_id // empty')"
assert_eq "$([ -n "$mem_id" ] && echo present || echo missing)" "present" \
    "remember returns a memory id"

if ! ee_supports impact; then
    log_drop 1 "ee impact surface absent: binary under test predates impact (bd-1n0np.3.5); impact assertions skipped"
else
    step "ee impact <path> returns the anchored memory as an exact-anchor hit"
    imp_path="$(ee_json impact "src/db/mod.rs" --workspace "$WS" --limit 1 --json)"
    assert_jq "$imp_path" '.schema == "ee.response.v2"' "impact envelope is ee.response.v2"
    assert_jq "$imp_path" '.success == true' "ee impact succeeds"
    assert_jq "$imp_path" '.data.command == "impact"' "impact data.command"
    assert_jq "$imp_path" '.data.surface.kind == "path"' "impact path surface kind"
    assert_jq "$imp_path" '.data.phases.exactAnchor.status == "ok"' \
        "impact exact-anchor phase ok"
    assert_jq "$imp_path" '(.data.phases.exactAnchor.resultCount // 0) >= 1' \
        "impact exact-anchor finds >=1 anchor"
    assert_jq "$imp_path" '(.data.results | length) >= 1' "impact returns results"
    assert_jq "$imp_path" "any(.data.results[]; .memoryId == \"$mem_id\")" \
        "impact results include the remembered memory"
    assert_jq "$imp_path" \
        "any(.data.results[]; .memoryId == \"$mem_id\" and .matchType == \"exact_anchor\")" \
        "remembered memory is an exact_anchor match"
    # Anchor identity stays hashed in the surface block (redaction policy).
    assert_jq "$imp_path" '.data.surface.anchorValueHash | startswith("blake3:")' \
        "impact surface carries a hashed anchor identity"
    # Graph tier (shipped in bd-1n0np.3.4) skips honestly when --limit 1 is
    # already satisfied by exactAnchor, never fabricating extra hits.
    assert_jq "$imp_path" '.data.phases.graphNeighbors.status == "skipped_limit_filled" and .data.phases.graphNeighbors.resultCount == 0' \
        "graph-neighbors tier skips cleanly when exactAnchor fills --limit 1"

    step "ee impact --command / --schema-id resolve their typed surfaces"
    imp_cmd="$(ee_json impact --command "cargo fmt --check" --workspace "$WS" --json)"
    assert_jq "$imp_cmd" '.data.surface.kind == "command"' "impact command surface kind"
    imp_schema="$(ee_json impact --schema-id "ee.response.v2" --workspace "$WS" --json)"
    assert_jq "$imp_schema" '.data.surface.kind == "schema"' "impact schema surface kind"

    step "ee impact is deterministic across identical queries"
    imp_a="$(ee_json impact "src/db/mod.rs" --workspace "$WS" --limit 1 --json \
        | jq -S 'del(.data.elapsedMs)')"
    imp_b="$(ee_json impact "src/db/mod.rs" --workspace "$WS" --limit 1 --json \
        | jq -S 'del(.data.elapsedMs)')"
    assert_eq "$imp_a" "$imp_b" "impact JSON is deterministic (elapsedMs removed)"
fi

if ! ee_supports memory drift; then
    log_drop 1 "ee memory drift surface absent: binary predates it; drift assertion skipped"
else
    step "ee memory drift is a read-only freshness surface"
    drift_out="$(ee_json memory drift --workspace "$WS" --json)"
    assert_jq "$drift_out" '.success == true' "ee memory drift succeeds (read-only)"
fi

printf '[anchors-e2e] step: stale-anchor recall/scoring guardrails\n' >&2
step "stale-anchor recall/scoring guardrails are pinned"
memory_show="$(ee_json memory show "$mem_id" --workspace "$WS" --json)"
assert_jq "$memory_show" '.schema == "ee.response.v2"' "memory show envelope is ee.response.v2"
assert_jq "$memory_show" '.success == true' "memory show succeeds for remembered anchor memory"
assert_eq "$(grep -q 'fn max_stale_anchor_penalty_keeps_drifted_memory_visible' "$REPO_ROOT/src/search/scoring.rs" && echo present || echo missing)" \
    "present" "scoring unit pins max opt-in stale-anchor visibility"
assert_eq "$(grep -q 'fn invalid_stale_anchor_penalty_fails_closed_to_neutral' "$REPO_ROOT/src/search/scoring.rs" && echo present || echo missing)" \
    "present" "scoring unit pins invalid penalty neutrality"
printf '[anchors-e2e] assert: stale-anchor suspect boundary unit is present\n' >&2
assert_eq "$(grep -q 'fn max_penalty_suspect_anchor_stays_between_current_and_stale' "$REPO_ROOT/src/search/scoring.rs" && echo present || echo missing)" \
    "present" "scoring unit pins max-penalty suspect midpoint"
assert_eq "$(grep -q 'fn default_stale_anchor_survives_tight_budget_tie' "$REPO_ROOT/src/core/recall.rs" && echo present || echo missing)" \
    "present" "recall unit pins tight-budget stale-anchor visibility"
assert_eq "$(grep -q 'fn invalid_stale_anchor_penalty_is_neutral_in_recall' "$REPO_ROOT/src/core/recall.rs" && echo present || echo missing)" \
    "present" "recall unit pins invalid penalty neutrality"
e2e_log_note "stale_anchor_guard source=src/search/scoring.rs,src/core/recall.rs coverage=default_neutral,opt_in_visible,invalid_penalty,tight_budget,suspect_boundary"

step "code-quoted anchor query ranks the anchored memory first with anchorMatch boost"
decoy_out="$(ee_json remember \
    "General database formatting and envelope review guidelines for repository maintenance." \
    --workspace "$WS" --level procedural --kind rule --json)"
assert_jq "$decoy_out" '.success == true' "decoy unanchored memory remember succeeds"
search_out="$(ee_json search 'Check `src/db/mod.rs` and run `cargo fmt --check`' --workspace "$WS" --no-global --json)"
assert_jq "$search_out" '.success == true and (.data.results | length) >= 1' \
    "code-quoted anchor search succeeds and returns results"
assert_jq "$search_out" ".data.results[0].docId == \"$mem_id\" and .data.results[0].memoryId == \"$mem_id\"" \
    "code-quoted anchor query ranks anchored memory first"
assert_jq "$search_out" '.data.results[0].metadata.qualityScoring.observedSignals.anchorMatch == true' \
    "top search hit observes anchorMatch signal"
assert_jq "$search_out" '(.data.results[0].metadata.qualityScoring.components.anchorMatch // 0) > 0' \
    "top search hit receives positive anchorMatch boost component"

step "freshness_sweep drift transition surfaces PackFreshnessFacet and revalidate candidate"
mkdir -p "$WS/src"
cat >"$WS/src/anchored_probe.rs" <<'RUST'
pub fn probe_version() -> &'static str {
    "probe-v1"
}
RUST
git -C "$WS" init -q
git -C "$WS" add src/anchored_probe.rs
git -C "$WS" -c user.name="ee test" -c user.email="ee@example.test" \
    -c commit.gpgsign=false commit -qm "baseline anchored probe"
drift_baseline="$(git -C "$WS" rev-parse HEAD)"
drift_remembered="$(ee_json remember \
    "Probe helper lives at \`src/anchored_probe.rs\`; check \`probe_version\` before changing anchor serialization." \
    --workspace "$WS" --source "git-sha://$drift_baseline" --level procedural --kind rule --json)"
assert_jq "$drift_remembered" '.success == true' "anchored drift probe remember succeeds"
drift_mem_id="$(printf '%s' "$drift_remembered" | jq -r '.data.memory_id // empty')"
assert_eq "$([ -n "$drift_mem_id" ] && echo present || echo missing)" "present" \
    "anchored drift probe returns a memory id"
cat >"$WS/src/anchored_probe.rs" <<'RUST'
pub fn probe_version() -> &'static str {
    "probe-v2-drifted"
}
RUST
sweep_out="$(ee_json job run freshness_sweep --item-limit 500 --workspace "$WS" --json)"
assert_jq "$sweep_out" '.success == true and .data.results[0].outcome == "success"' \
    "freshness_sweep succeeds on drifted anchored probe"
assert_jq "$sweep_out" "(.data.results[0].details.appliedTransitionCount // 0) >= 1 and (.data.results[0].details.proposedRevalidateCandidateCount // 0) >= 1 and any(.data.results[0].details.transitions[]; .transition.memoryId == \"$drift_mem_id\" and .transition.newState == \"stale\")" \
    "freshness_sweep transitions drifted probe anchor to stale and proposes revalidate candidate"
pack_out="$(ee_json pack "Review src/anchored_probe.rs probe_version anchor serialization" --workspace "$WS" --no-global --max-tokens 2000 --json)"
assert_jq "$pack_out" '.success == true' "ee pack succeeds after freshness_sweep"
assert_jq "$pack_out" "any(.data.pack.items[]; .memoryId == \"$drift_mem_id\" and ((.freshnessFacets // []) | length) >= 1 and any(.freshnessFacets[]; .staleAnchor == true))" \
    "pack retains drifted probe memory and emits PackFreshnessFacet with staleAnchor=true"

harness_summary
