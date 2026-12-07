#!/usr/bin/env bash
# bd-1n0np.3.10 — Code-coupled freshness lifecycle end-to-end (real binary).
#
# Full scenario (ADR 0056, bd-1n0np.3.7, bd-49mts): temp workspace + a tiny
# source tree -> remember memories anchored to tracked files/symbols -> assert
# `ee impact --symbol/<path>` returns them -> change the anchored file's bytes
# -> assert read-only `ee memory drift <id>` detects drift -> run the bounded
# freshness steward (`ee job run freshness_sweep`) -> assert an audited
# `memory.freshness_transition` row, `ee memory show` freshness status, a pack
# still includes the drifted memory with a `PackFreshnessFacet` and provenance,
# and `ee curate candidates --type revalidate` surfaces a `revalidate`
# candidate -> then rename/move a second tracked file (`git mv`) and assert
# `freshness_sweep` records advisory `suspect`, NEVER `stale`.
#
# NOTE: no `set -e` — the harness assert_* helpers accumulate pass/fail and
# `harness_summary` decides the exit code, so a single failing assert must not
# abort the run before the summary is written.
set -uo pipefail

E2E_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/lib/e2e_harness.sh
source "$E2E_DIR/lib/e2e_harness.sh"

harness_init "anchors_freshness"

# ee_supports <subcommand words...> — true when `<words> --help` is accepted.
ee_supports() { "$EE_BIN" "$@" --help >/dev/null 2>&1; }

# ee_json <args...> — run ee, tolerate nonzero exit (assertions inspect output).
ee_json() { "$EE_BIN" "$@" 2>/dev/null || true; }

with_temp_workspace WS
# All commands, including memory show's default store resolution, address
# the same database.
export EE_DATABASE_PATH="$WS/.ee/ee.db"

step "seed a tiny source tree with a resolvable symbol"
mkdir -p "$WS/src"
cat >"$WS/src/widget.rs" <<'RUST'
pub struct Widget;

impl Widget {
    pub fn render(&self) -> &'static str {
        "v1"
    }
}
RUST
cat >"$WS/src/gadget.rs" <<'RUST'
pub struct Gadget;

impl Gadget {
    pub fn inspect(&self) -> &'static str {
        "gadget-v1"
    }
}
RUST
git -C "$WS" init -q
git -C "$WS" add src/widget.rs src/gadget.rs
git -C "$WS" -c user.name="ee test" -c user.email="ee@example.test" \
    -c commit.gpgsign=false commit -qm "capture the original renderer"
baseline="$(git -C "$WS" rev-parse HEAD)"

step "init workspace"
init_out="$(ee_json init --workspace "$WS" --json)"
assert_jq "$init_out" '.success == true' "ee init succeeds"

step "remember a memory anchored to the symbol Widget::render"
remembered="$(ee_json remember \
    "The renderer lives at \`src/widget.rs\`; entry point \`Widget::render\` returns the version string." \
    --workspace "$WS" --source "git-sha://$baseline" --level procedural --kind rule --json)"
assert_jq "$remembered" '.success == true' "remember succeeds"
mem_id="$(printf '%s' "$remembered" | jq -r '.data.memory_id // empty')"
assert_eq "$([ -n "$mem_id" ] && echo present || echo missing)" "present" \
    "remember returns a memory id"

step "remember a second memory anchored to src/gadget.rs for move conservatism"
moved_remembered="$(ee_json remember \
    "The gadget inspector lives at \`src/gadget.rs\`; entry point \`Gadget::inspect\` returns its version tag." \
    --workspace "$WS" --source "git-sha://$baseline" --level procedural --kind rule --json)"
assert_jq "$moved_remembered" '.success == true' "second anchored remember succeeds"
moved_mem_id="$(printf '%s' "$moved_remembered" | jq -r '.data.memory_id // empty')"
assert_eq "$([ -n "$moved_mem_id" ] && echo present || echo missing)" "present" \
    "second remember returns a memory id"

if ! ee_supports impact; then
    log_drop 1 "ee impact surface absent (bd-1n0np.3.5); symbol/path impact assertions skipped"
else
    step "ee impact --symbol returns the anchored memory"
    imp_sym="$(ee_json impact --symbol "Widget::render" --workspace "$WS" --json)"
    assert_jq "$imp_sym" '.data.surface.kind == "symbol"' "impact symbol surface kind"
    # A symbol anchor is only extracted when the symbol is ::-qualified in a code
    # span; the path anchor on src/widget.rs is the robust cross-binary check.
    step "ee impact <path> returns the anchored memory as an exact hit"
    imp_path="$(ee_json impact "src/widget.rs" --workspace "$WS" --limit 5 --json)"
    assert_jq "$imp_path" '.success == true' "ee impact succeeds"
    assert_jq "$imp_path" '.data.surface.kind == "path"' "impact path surface kind"
    assert_jq "$imp_path" "any(.data.results[]; .memoryId == \"$mem_id\")" \
        "impact returns the anchored memory"
fi

step "change the anchored symbol's text (freshness drift trigger)"
cat >"$WS/src/widget.rs" <<'RUST'
pub struct Widget;

impl Widget {
    pub fn render(&self) -> &'static str {
        "v2-changed-body"
    }
}
RUST

# --- Freshness lifecycle (bd-49mts: real assertions on shipped steward/pack/curate surfaces) ---

if ee_supports memory drift; then
    step "ee memory drift is a read-only freshness surface (workspace and one-memory modes)"
    drift_out="$(ee_json memory drift --workspace "$WS" --json)"
    assert_jq "$drift_out" '.success == true' "ee memory drift succeeds (read-only)"
    drift_one="$(ee_json memory drift "$mem_id" --workspace "$WS" --json)"
    assert_jq "$drift_one" '.success == true' "ee memory drift <id> succeeds (read-only)"
    assert_jq "$drift_one" "any(.data.items[]; .memoryId == \"$mem_id\" and (.driftStatus == \"changed\" or .driftStatus == \"stale_anchor\"))" \
        "ee memory drift <id> reports drifted status for changed source"
else
    log_drop 1 "ee memory drift surface absent; read-only drift assertion skipped"
fi

step "run the bounded freshness_sweep steward job over git-changed files"
sweep_out="$(ee_json job run freshness_sweep --item-limit 500 --workspace "$WS" --json)"
assert_jq "$sweep_out" '.success == true and .data.results[0].outcome == "success"' \
    "ee job run freshness_sweep succeeds"
assert_jq "$sweep_out" '.data.results[0].details.schema == "ee.steward.freshness_sweep.v1" and .data.results[0].details.boundedToGitChanged == true' \
    "freshness_sweep reports canonical bounded schema"
assert_jq "$sweep_out" '(.data.results[0].details.appliedTransitionCount // 0) >= 1 and .data.results[0].details.durableMutation == true' \
    "freshness_sweep commits an audited freshness transition"
assert_jq "$sweep_out" "any(.data.results[0].details.transitions[]; .auditId != null and (.auditId | length) > 0 and .transition.memoryId == \"$mem_id\" and .transition.previousState == \"current\" and .transition.newState == \"stale\")" \
    "freshness_sweep writes audited memory.freshness_transition (current -> stale) for changed source"
assert_jq "$sweep_out" '(.data.results[0].details.proposedRevalidateCandidateCount // 0) >= 1' \
    "freshness_sweep emits a revalidate curation candidate for the drifted memory"

step "inspect the changed file through memory show and the show alias"
show_out="$(ee_json memory show "$mem_id" --workspace "$WS" --json)"
assert_jq "$show_out" '.success and (.data.freshness | .state == "changed" and .topReason == "code_anchor_hash_changed" and .anchorCount > 0)' \
    "memory show reports changed bytes against the captured commit"
alias_out="$(ee_json show "$mem_id" --workspace "$WS" --json)"
assert_eq "$(jq -cS '.data.freshness' <<<"$alias_out")" "$(jq -cS '.data.freshness' <<<"$show_out")" \
    "show alias reports identical freshness evidence"

step "inspect the same database from another workspace"
mkdir -p "$WS/other/src"
cp "$WS/src/widget.rs" "$WS/other/src/widget.rs"
other_out="$(ee_json memory show "$mem_id" --database "$EE_DATABASE_PATH" --workspace "$WS/other" --json)"
assert_jq "$other_out" '.success and (.data.freshness | .state == "unverifiable" and .topReason == "code_anchor_workspace_mismatch")' \
    "a different workspace cannot supply freshness evidence for this memory"

step "pack still includes drifted memory with PackFreshnessFacet and provenance"
pack_out="$(ee_json pack "Inspect Widget::render renderer version in src/widget.rs" --workspace "$WS" --no-global --max-tokens 2000 --json)"
assert_jq "$pack_out" '.success == true' "ee pack succeeds on drifted workspace"
assert_jq "$pack_out" "any(.data.pack.items[]; .memoryId == \"$mem_id\")" \
    "drifted memory stays present in pack (rank-down, never silently dropped)"
assert_jq "$pack_out" "any(.data.pack.items[]; .memoryId == \"$mem_id\" and ((.freshnessFacets // []) | length) >= 1 and any(.freshnessFacets[]; (.kind == \"stale_anchor\" or .kind == \"memory_drift\") and .staleAnchor == true))" \
    "drifted pack item carries PackFreshnessFacet with staleAnchor=true"
assert_jq "$pack_out" "any(.data.pack.items[]; .memoryId == \"$mem_id\" and ((.provenance // []) | length) >= 1)" \
    "drifted pack item retains provenance entries"

step "ee curate candidates surfaces the pending revalidate candidate for the drifted memory"
cand_out="$(ee_json curate candidates --type revalidate --workspace "$WS" --json)"
assert_jq "$cand_out" '.success == true' "ee curate candidates --type revalidate succeeds"
assert_jq "$cand_out" "any(.data.candidates[]; .type == \"revalidate\" and .targetMemoryId == \"$mem_id\" and .status == \"pending\" and .proposalSource == \"freshness_sweep\")" \
    "curate queue surfaces pending freshness_sweep revalidate candidate for drifted memory"

# Conservatism: rename/move => suspect (advisory), NEVER stale (bd-1n0np.3.7, bd-49mts).
step "rename/move a tracked anchored file (refactor ambiguity must stay advisory, never stale)"
cat >"$WS/src/widget.rs" <<'RUST'
pub struct Widget;

impl Widget {
    pub fn render_version(&self) -> &'static str {
        "v2-changed-body"
    }
}
RUST
git -C "$WS" mv src/gadget.rs src/gadget_renamed.rs
move_sweep_out="$(ee_json job run freshness_sweep --item-limit 500 --workspace "$WS" --json)"
assert_jq "$move_sweep_out" '.success == true and .data.results[0].outcome == "success"' \
    "freshness_sweep after rename/move succeeds"
assert_jq "$move_sweep_out" "any(.data.results[0].details.transitions[]; .auditId != null and (.auditId | length) > 0 and .transition.memoryId == \"$moved_mem_id\" and .transition.previousState == \"current\" and .transition.newState == \"suspect\")" \
    "git mv transition stays advisory (suspect)"
assert_jq "$move_sweep_out" "all(.data.results[0].details.transitions[]; if .transition.memoryId == \"$moved_mem_id\" then .transition.newState != \"stale\" else true end)" \
    "git mv transition NEVER marks moved file stale"
moved_cand_out="$(ee_json curate candidates --type revalidate --workspace "$WS" --json)"
assert_jq "$moved_cand_out" "any(.data.candidates[]; .type == \"revalidate\" and .targetMemoryId == \"$moved_mem_id\" and .status == \"pending\")" \
    "moved-file memory also surfaces a revalidate curation candidate"

harness_summary
