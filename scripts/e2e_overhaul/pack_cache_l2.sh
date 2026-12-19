#!/usr/bin/env bash
# L2 pack cache e2e harness.
#
# Covers the canonical public ee pack JSON path with a host-local L2 cache root:
# one fresh assembly seeds the cache, three read-only requests must hit that
# exact file and replay the same JSON without a new ledger ID. Cache faults must
# degrade while preserving a successful pack response. The deprecated context
# alias is checked separately for pack parity and confirmed not to populate L2.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/e2e_overhaul/lib/shared.sh
source "$SCRIPT_DIR/lib/shared.sh"

require_jq

START_SECONDS="$(python3 -c 'import time; print(time.monotonic())')"
# Agent-scoped retrieval deliberately bypasses shared response caching.
unset EE_AGENT_NAME
epic_setup "pack_cache_l2"
# epic_setup relaxes errexit. Stop on failed prerequisites and direct CLI
# calls. Let ee_workspace finish logging command_end before propagating errors.
set -e

e2e_log_assert_eq "$EE_L2_PACK_CACHE_DIR" "$EPIC_WORKSPACE/.xdg/cache/ee/pack-l2" \
    "pack_cache_l2_isolated_root"
export EE_L2_PACK_CACHE_BYTES=16777216
export EE_L2_PACK_CACHE_DISABLE=0

seed_corpus

ARTIFACT_DIR="$EPIC_WORKSPACE/pack-cache-l2-artifacts"
mkdir -p "$ARTIFACT_DIR" "$EE_L2_PACK_CACHE_DIR"
ee_workspace remember \
    --level procedural \
    --kind rule \
    --no-auto-link \
    "L2 pack cache e2e memory: identical pack requests should reuse cached JSON responses." \
    --json >"$ARTIFACT_DIR/rule.json" || exit $?
ee_workspace remember \
    --level semantic \
    --kind note \
    --no-auto-link \
    "L2 pack cache e2e memory: corruption and unavailable cache roots must degrade without failing pack." \
    --json >"$ARTIFACT_DIR/note.json" || exit $?
ee_workspace index rebuild --json >/dev/null || exit $?

QUERY="L2 pack cache e2e identical pack cache replay"
# Live validity and runtime embedding state both require fresh assembly.
# Pin the next UTC minute so even the last seed precedes the decision time.
AS_OF="$(python3 -c '
from datetime import datetime, timedelta, timezone
next_minute = datetime.now(timezone.utc) + timedelta(minutes=1)
print(next_minute.replace(second=0, microsecond=0).isoformat())')"
# An adaptive pool can change between the writer and readers on a busy host.
PACK_ARGS=(--as-of "$AS_OF" --source-mode lexical_only --max-tokens 1200
    --candidate-pool 32 --resource-profile swarm_heavy --json)

cache_file_count() {
    local cache_root="${1:-$EE_L2_PACK_CACHE_DIR}"
    find "$cache_root" -type f -name '*.json' | wc -l | tr -d ' '
}

assert_degraded_code() {
    local json="${1:?json required}"
    local code="${2:?code required}"
    local label="${3:?label required}" found
    found="$(jq --arg code "$code" '
        [.degraded[]?.code, .data.degraded[]?.code] | index($code) != null
    ' <<<"$json")"
    e2e_log_assert_eq "$found" true "$label"
}

# The shared corpus can produce plausible results even if our writes failed.
assert_private_recall() {
    local response="$1" label="$2" recalled
    recalled="$(jq -s '
        .[0:2] as $writes | [.[2].data.pack.items[].memoryId] as $ids |
        length == 3 and ($writes | map(.data.memoryId) | unique | length == 2)
        and all($writes[]; .success and .data.persisted and
            (.data.memoryId | type == "string" and length > 0) and
            (.data.memoryId as $id | $ids | index($id) != null))
    ' "$ARTIFACT_DIR/rule.json" "$ARTIFACT_DIR/note.json" "$response")"
    e2e_log_assert_eq "$recalled" true "$label"
}

e2e_log_assert_num "$(cache_file_count)" -eq 0 "pack_cache_l2_initially_empty"
ee_workspace pack "$QUERY" "${PACK_ARGS[@]}" >"$ARTIFACT_DIR/fresh_seed.json" || exit $?
SEED_JSON="$(cat "$ARTIFACT_DIR/fresh_seed.json")"
assert_jq "$SEED_JSON" '.success' "true" "pack_cache_l2_seed_pack_success"
assert_jq "$SEED_JSON" '.data.request.candidatePool' 32 "pack_cache_l2_seed_pool"
assert_jq_nonempty "$SEED_JSON" '.schema // empty' "pack_cache_l2_seed_schema"
assert_jq_nonempty "$SEED_JSON" '.data.pack.hash // empty' "pack_cache_l2_seed_pack_hash"
assert_private_recall "$ARTIFACT_DIR/fresh_seed.json" "pack_cache_l2_seed_private_recall"
assert_jq_nonempty "$SEED_JSON" '.data.ledgerPackId' "pack_cache_l2_seed_persisted"
# Only the writer gets a ledger ID. Compare the rest of the entire envelope.
SEED_JSON_PATH="$ARTIFACT_DIR/expected_replay.json"
jq -cS 'del(.data.ledgerPackId)' "$ARTIFACT_DIR/fresh_seed.json" >"$SEED_JSON_PATH"

INITIAL_CACHE_FILES="$(cache_file_count)"
e2e_log_assert_num "${INITIAL_CACHE_FILES:-0}" -eq 1 "pack_cache_l2_seed_writes_cache_file"
CACHE_ENTRY="$(find "$EE_L2_PACK_CACHE_DIR" -type f -name '*.json' -print)"

HIT_PIDS=""
for index in 1 2 3; do
    (
        RUST_LOG=ee::pack_l2=info "$EE_BINARY" pack "$QUERY" \
            --workspace "$EPIC_WORKSPACE" \
            "${PACK_ARGS[@]}" --read-only >"$ARTIFACT_DIR/l2_hit_${index}.json" \
            2>"$ARTIFACT_DIR/l2_hit_${index}.stderr"
    ) &
    HIT_PIDS="$HIT_PIDS $!"
done

HIT_FAILURES=0
for pid in $HIT_PIDS; do
    if ! wait "$pid"; then
        HIT_FAILURES=$((HIT_FAILURES + 1))
    fi
done
e2e_log_assert_num "$HIT_FAILURES" -eq 0 "pack_cache_l2_parallel_hit_processes_exit_zero"

for index in 1 2 3; do
    HIT_JSON="$(cat "$ARTIFACT_DIR/l2_hit_${index}.json")"
    assert_jq "$HIT_JSON" '.success' "true" "pack_cache_l2_hit_${index}_pack_success"
    assert_jq "$HIT_JSON" '.data.request.candidatePool' 32 "pack_cache_l2_hit_${index}_pool"
    HIT_PATH="$ARTIFACT_DIR/l2_hit_${index}.canonical.json"
    jq -cS . "$ARTIFACT_DIR/l2_hit_${index}.json" >"$HIT_PATH"
    # Identical content alone can come from a fresh assembly. Require a
    # structured hit for the file created by this workspace's seed process.
    hit="$(jq -Rn --arg entry "$CACHE_ENTRY" '
        [inputs | fromjson? | select(.target == "ee::pack_l2" and
            .fields.event == "pack_l2_cache_hit" and .fields.command == "pack")
            | .fields.path] == [$entry]' <"$ARTIFACT_DIR/l2_hit_${index}.stderr")"
    e2e_log_assert_eq "$hit" true "pack_cache_l2_hit_${index}_private_entry"
    matches=false
    if cmp -s "$SEED_JSON_PATH" "$HIT_PATH"; then matches=true; fi
    e2e_log_assert_eq "$matches" true "pack_cache_l2_hit_${index}_matches_seed"
    if [ "$index" -gt 1 ]; then
        identical=false
        if cmp -s "$ARTIFACT_DIR/l2_hit_1.json" "$ARTIFACT_DIR/l2_hit_${index}.json"; then identical=true; fi
        e2e_log_assert_eq "$identical" true "pack_cache_l2_hit_${index}_byte_identical"
    fi
done

POST_HIT_CACHE_FILES="$(cache_file_count)"
e2e_log_assert_num "${POST_HIT_CACHE_FILES:-0}" -eq 1 "pack_cache_l2_hits_keep_cache_populated"

# Preserve the good entry. Put a corrupt counterpart at the same relative
# key in a separate, private cache so the original remains inspectable.
CORRUPT_ROOT="$(mktemp -d "$ARTIFACT_DIR/corrupt.XXXXXX")"
CORRUPT_PATH="$CORRUPT_ROOT/${CACHE_ENTRY#"$EE_L2_PACK_CACHE_DIR/"}"
mkdir -p "$(dirname "$CORRUPT_PATH")"
printf '{"schema":"corrupt-pack-cache-l2-entry"}\n' >"$CORRUPT_PATH"
EE_L2_PACK_CACHE_DIR="$CORRUPT_ROOT" \
    "$EE_BINARY" pack "$QUERY" --workspace "$EPIC_WORKSPACE" "${PACK_ARGS[@]}" --read-only \
    >"$ARTIFACT_DIR/corrupt.json" 2>"$ARTIFACT_DIR/corrupt.stderr"
CORRUPTION_JSON="$(cat "$ARTIFACT_DIR/corrupt.json")"
assert_jq "$CORRUPTION_JSON" '.success' "true" "pack_cache_l2_corruption_pack_success"
assert_degraded_code "$CORRUPTION_JSON" "l2_pack_cache_corruption" "pack_cache_l2_corruption_degraded_code"
assert_private_recall "$ARTIFACT_DIR/corrupt.json" "pack_cache_l2_corruption_private_recall"

UNAVAILABLE_ROOT_FILE="$EPIC_WORKSPACE/l2-cache-root-is-file"
printf 'not a directory\n' >"$UNAVAILABLE_ROOT_FILE"
EE_L2_PACK_CACHE_DIR="$UNAVAILABLE_ROOT_FILE" \
    "$EE_BINARY" pack "$QUERY" --workspace "$EPIC_WORKSPACE" "${PACK_ARGS[@]}" --read-only \
    >"$ARTIFACT_DIR/unavailable.json" 2>"$ARTIFACT_DIR/unavailable.stderr"
UNAVAILABLE_JSON="$(cat "$ARTIFACT_DIR/unavailable.json")"
assert_jq "$UNAVAILABLE_JSON" '.success' "true" "pack_cache_l2_unavailable_pack_success"
assert_degraded_code "$UNAVAILABLE_JSON" "l2_pack_cache_unavailable" "pack_cache_l2_unavailable_degraded_code"
assert_private_recall "$ARTIFACT_DIR/unavailable.json" "pack_cache_l2_unavailable_private_recall"

ALIAS_CACHE_ROOT="$EPIC_WORKSPACE/context-alias-cache"
ALIAS_JSON_PATH="$ARTIFACT_DIR/context_alias.json"
mkdir -p "$ALIAS_CACHE_ROOT"
EE_L2_PACK_CACHE_DIR="$ALIAS_CACHE_ROOT" \
    "$EE_BINARY" context "$QUERY" \
        --workspace "$EPIC_WORKSPACE" \
        "${PACK_ARGS[@]}" >"$ALIAS_JSON_PATH" 2>"$ARTIFACT_DIR/context_alias.stderr"
ALIAS_JSON="$(cat "$ALIAS_JSON_PATH")"
assert_jq "$ALIAS_JSON" '.success' "true" "pack_cache_l2_context_alias_success"
assert_degraded_code "$ALIAS_JSON" "deprecated_alias" "pack_cache_l2_context_alias_degraded_code"
SEED_PACK_HASH="$(jq -r '.data.pack.hash // empty' "$SEED_JSON_PATH")"
ALIAS_PACK_HASH="$(jq -r '.data.pack.hash // empty' "$ALIAS_JSON_PATH")"
e2e_log_assert_eq "$ALIAS_PACK_HASH" "$SEED_PACK_HASH" "pack_cache_l2_context_alias_pack_hash_parity"
ALIAS_CACHE_FILES="$(cache_file_count "$ALIAS_CACHE_ROOT")"
e2e_log_assert_num "${ALIAS_CACHE_FILES:-0}" -eq 0 "pack_cache_l2_context_alias_writes_no_cache_file"

ELAPSED_MS="$(python3 -c "import time; print(int((time.monotonic() - float('$START_SECONDS')) * 1000))")"
e2e_log_note "pack_cache_l2_summary passed=${EE_TEST_LOG_ASSERTS_PASS} failed=${EE_TEST_LOG_ASSERTS_FAIL} elapsed_ms=${ELAPSED_MS} cache_files=${POST_HIT_CACHE_FILES:-0}"

if [ "${EE_TEST_LOG_ASSERTS_FAIL:-0}" -gt 0 ]; then
    exit 1
fi
