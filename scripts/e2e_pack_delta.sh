#!/usr/bin/env bash
# bd-7lvbg.6 — pack delta ergonomics E2E (real binary).
#
# Proves the `--since last` per-agent baseline ledger and the markdown
# delta rendering end to end:
#
#   * A persisted pack records this agent's baseline automatically
#     (EE_AGENT_NAME identity).
#   * After one remember (added) and one memory expire (removed),
#     `--since last --json` emits an ee.context.delta.v2 envelope whose
#     priorPackHash is exactly the recorded baseline, with the new
#     memory in items.added and the expired one in items.removed.
#   * `--since last --format markdown` emits the delta document:
#     added/changed/removed sections present, and unchanged memory text
#     is not re-emitted even when the item's rank changed.
#   * A different EE_AGENT_NAME has an independent (empty) baseline and
#     degrades honestly with context_delta_no_baseline, as does a run
#     with no agent identity at all.
#   * `--no-baseline-write` persists the pack but leaves the agent baseline
#     untouched (the next `--since last` still resolves the old
#     baseline).
#
# Read-only comparisons preserve the baseline. The final writable comparison
# must return the same prior and advance the baseline for the next invocation.
#
# NOTE: no `set -e` — assert_* accumulate and harness_summary decides.
set -uo pipefail

E2E_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/e2e_lib.sh
# shellcheck disable=SC1091
source "$E2E_DIR/e2e_lib.sh"

harness_init "pack_delta"

if ! command -v jq >/dev/null 2>&1; then
    echo "pack_delta: jq is required" >&2
    exit 3
fi

# Keep failures in the parent harness. A valid-looking response from a
# failed process cannot establish a baseline, a mutation or an absence.
run_ee() {
    local dest="$1" captured rc=0
    shift
    captured="$("$EE_BIN" --workspace "$WS" "$@")" || rc=$?
    if [[ "$rc" != 0 || -z "$captured" ]]; then
        _harness_fail "$dest returned exit $rc or no output"
        harness_summary
        exit 1
    fi
    printf -v "$dest" '%s' "$captured"
}

ee_json() {
    run_ee "$@" --json
    if ! jq -se 'length == 1 and .[0].success == true' <<<"${!1}" >/dev/null; then
        _harness_fail "$1 did not return one successful response"
        harness_summary
        exit 1
    fi
}

now_ms() { python3 -c 'import time; print(int(time.time()*1000))'; }

QUERY="release workflow clippy gates"
# Output variables assigned by run_ee with printf -v.
declare init_out seed_out pack1 added_out expire_out delta_json delta_md
declare other anon nbw replay after written next

with_temp_workspace WS
# Compare agents under the same default profile, regardless of caller settings.
unset EE_AGENT_NAME EE_PROFILE
if [[ "${EE_DATABASE_PATH:-}" != "$WS/db/ee.db" ]]; then
    _harness_fail "expected the temporary workspace database before initialization"
    harness_summary
    exit 1
fi

step "init + seed a small corpus"
ee_json init_out init
assert_json "$init_out" '.data.databasePath' "$EE_DATABASE_PATH" "init uses the isolated override"
for i in 1 2 3 4; do
    ee_json seed_out remember \
        "Pack delta seed row $i: the release workflow runs clippy gates before any tag." \
        --level semantic --kind fact --tags delta,e2e
    assert_json "$seed_out" '.data.database_path' "$EE_DATABASE_PATH" "seed $i uses the isolated override"
done

step "AgentOne pack persists and records the baseline"
t0="$(now_ms)"
EE_AGENT_NAME=AgentOne ee_json pack1 pack "$QUERY" --max-tokens 2000
pack1_ms=$(( $(now_ms) - t0 ))
assert_jq "$pack1" '(.data.ledgerPackId | startswith("pack_")) and
    ([.data.pack.items[]?.memoryId | strings] | unique | length) >= 2' \
    "pack 1 persists a baseline with at least one surviving memory"
pack1_hash="$(printf '%s' "$pack1" | jq -r '.data.pack.hash // empty')"
assert_eq "$([ -n "$pack1_hash" ] && echo present || echo missing)" "present" \
    "pack 1 carries data.pack.hash"
log_event "pack_delta_baseline" step baseline cmd "pack" exit 0 ms "$pack1_ms" \
    assertion "baseline recorded for AgentOne" hash "${pack1_hash:0:18}"

step "mutate the corpus: one added memory, one expired memory"
ee_json added_out remember \
    "Pack delta added row: clippy gate waivers now require a signed release ticket." \
    --level semantic --kind fact --tags delta,e2e
added_id="$(jq -r '.data.memory_id // empty' <<<"$added_out")"
assert_jq "$added_out" '.data.memory_id | startswith("mem_")' "added memory has an ID"
expire_id="$(printf '%s' "$pack1" | jq -r '[.data.pack.items[]?.memoryId | select(. != null)][0] // empty')"
assert_eq "$([ -n "$expire_id" ] && echo present || echo missing)" "present" \
    "found a seeded memory id to expire"
ee_json expire_out memory expire "$expire_id"
assert_json "$expire_out" '.data.memory_id' "$expire_id" "expired the selected baseline memory"
log_event "pack_delta_mutate" step mutate cmd "remember+expire" exit 0 ms 0 \
    assertion "corpus changed" expired "$expire_id"

step "--since last --json emits the delta against the recorded baseline"
t1="$(now_ms)"
EE_AGENT_NAME=AgentOne ee_json delta_json pack "$QUERY" --max-tokens 2000 --since last --read-only
delta_ms=$(( $(now_ms) - t1 ))
assert_jq "$delta_json" '.schema == "ee.context.delta.v2"' \
    "since-last response is an ee.context.delta.v2 envelope"
assert_jq "$delta_json" '.data.serverDecision.computedFromServerVerifiedPackRecord == true' \
    "real CLI delta marks its centrally verified persisted prior"
assert_json "$delta_json" '.data.priorPackHash' "$pack1_hash" \
    "delta priorPackHash equals the recorded baseline hash"
assert_json "$delta_json" '.data.items.added[].id' "$added_id" "delta adds the remembered ID"
assert_json "$delta_json" '.data.items.removed[]' "$expire_id" "delta removes the expired ID"
log_event "pack_delta_json" step delta_json cmd "pack --since last --json" exit 0 ms "$delta_ms" \
    assertion "added+removed present" \
    added "$(printf '%s' "$delta_json" | jq -r '.data.items.added | length')" \
    removed "$(printf '%s' "$delta_json" | jq -r '.data.items.removed | length')"

step "--since last --format markdown emits the delta document"
t2="$(now_ms)"
EE_AGENT_NAME=AgentOne run_ee delta_md pack "$QUERY" --max-tokens 2000 --since last --read-only --format markdown
md_ms=$(( $(now_ms) - t2 ))
assert_contains "$delta_md" "# context delta" "markdown delta header present"
assert_contains "$delta_md" "## added (" "markdown added section present"
assert_contains "$delta_md" "## changed (" "markdown changed section present"
assert_contains "$delta_md" "## removed (" "markdown removed section present"
assert_contains "$delta_md" "$added_id" "markdown identifies the new memory"
assert_contains "$delta_md" "$expire_id" "markdown identifies the expired memory"
if [[ "$delta_md" == *"Pack delta seed row "* ]]; then
    _harness_fail "markdown delta re-emitted seed text"
else
    _harness_pass "markdown delta does not re-emit unchanged content"
fi
log_event "pack_delta_markdown" step delta_markdown cmd "pack --since last --format markdown" \
    exit 0 ms "$md_ms" assertion "delta document sections present" bytes "${#delta_md}"

step "a different agent has an independent baseline (honest no-baseline fallback)"
EE_AGENT_NAME=AgentTwo ee_json other pack "$QUERY" --max-tokens 2000 --since last --read-only
assert_jq "$other" '.schema == "ee.response.v2"' "AgentTwo falls back to the full pack"
assert_jq "$other" '[(.degraded[]?, .data.degraded[]?) | .code] | index("context_delta_no_baseline") != null' \
    "AgentTwo reports context_delta_no_baseline"
log_event "pack_delta_isolation" step isolation cmd "pack --since last (AgentTwo)" exit 0 ms 0 \
    assertion "independent per-agent baseline"

step "no agent identity degrades honestly"
ee_json anon pack "$QUERY" --max-tokens 2000 --since last --read-only
assert_jq "$anon" '.schema == "ee.response.v2"' "anonymous request falls back to the full pack"
assert_jq "$anon" '[(.degraded[]?, .data.degraded[]?) | .code] | index("context_delta_no_baseline") != null' \
    "unset EE_AGENT_NAME reports context_delta_no_baseline"
log_event "pack_delta_anon" step anon cmd "pack --since last (no identity)" exit 0 ms 0 \
    assertion "no-identity fallback honest"

step "--no-baseline-write persists a replayable pack without advancing the baseline"
EE_AGENT_NAME=AgentOne ee_json nbw pack "$QUERY" --max-tokens 2000 --no-baseline-write
nbw_id="$(jq -r '.data.ledgerPackId // empty' <<<"$nbw")"
nbw_hash="$(jq -r '.data.pack.hash // empty' <<<"$nbw")"
if [[ "$nbw_id" == pack_?* && "$nbw_id" != "$(jq -r '.data.ledgerPackId' <<<"$pack1")" ]]; then
    _harness_pass "pack has its own ledger entry"
else
    _harness_fail "expected a new ledger entry"
fi
EE_AGENT_NAME=AgentOne ee_json replay pack replay "$nbw_id"
assert_jq "$replay" '.data.replay.status == "available" and .data.pack.recordMetadataVerified == true' \
    "no-baseline-write record is replayable"
assert_json "$replay" '.data.pack.id' "$nbw_id" "replay uses the new record"
assert_json "$replay" '.data.pack.packHash' "$nbw_hash" "replay verifies the new pack hash"
EE_AGENT_NAME=AgentOne ee_json after pack "$QUERY" --max-tokens 2000 --since last --read-only
after_prior="$(printf '%s' "$after" | jq -r '.data.priorPackHash // empty')"
assert_eq "$after_prior" "$pack1_hash" \
    "baseline still resolves to pack 1 after a --no-baseline-write pack"
log_event "pack_delta_no_write" step no_baseline_write cmd "pack --no-baseline-write" exit 0 ms 0 \
    assertion "pack replayed and prior baseline unchanged" prior "${after_prior:0:18}"

step "a writable delta compares against the old baseline and advances it"
EE_AGENT_NAME=AgentOne ee_json written pack "$QUERY" --max-tokens 2000 --since last
assert_json "$written" '.data.priorPackHash' "$pack1_hash" "writable delta uses the previous baseline"
assert_jq "$written" '(.data.newPackHash | startswith("blake3:")) and .data.newPackHash != .data.priorPackHash' \
    "writable delta includes the changed corpus"
assert_json "$written" '.data.items.added[].id' "$added_id" "writable delta adds the remembered ID"
assert_json "$written" '.data.items.removed[]' "$expire_id" "writable delta removes the expired ID"
new_hash="$(printf '%s' "$written" | jq -r '.data.newPackHash // empty')"
EE_AGENT_NAME=AgentOne ee_json next pack "$QUERY" --max-tokens 2000 --since last --read-only
assert_json "$next" '.data.priorPackHash' "$new_hash" "next comparison uses the newly persisted baseline"
assert_eq "$([ -f "$EE_DATABASE_PATH" ] && [ ! -e "$WS/.ee/ee.db" ] && echo yes || echo no)" yes \
    "pack history stays in the configured database"

end_temp_workspace
harness_summary
