#!/usr/bin/env bash
# bd-1prrl.5.5 - zstd pack dictionary L2 cache e2e and perf evidence.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/e2e_overhaul/lib/shared.sh
source "$SCRIPT_DIR/lib/shared.sh"

export EE_E2E_KEEP_ARTIFACTS="${EE_E2E_KEEP_ARTIFACTS:-1}"
export EE_E2E_KEEP_WORKSPACE="${EE_E2E_KEEP_WORKSPACE:-1}"
export EE_E2E_ALLOW_WORKSPACE_DELETE=0

require_jq

for required in zstd b3sum base64 python3; do
    if ! command -v "$required" >/dev/null 2>&1; then
        echo "zstd_pack_dictionary: required command not found: $required" >&2
        exit 2
    fi
done

START_SECONDS="$(python3 -c 'import time; print(time.monotonic())')"
unset EE_AGENT_NAME
epic_setup "zstd_pack_dictionary"
# Every step below is a prerequisite for the final performance event.
set -e
e2e_log_assert_eq "$EE_L2_PACK_CACHE_DIR" "$EPIC_WORKSPACE/.xdg/cache/ee/pack-l2" \
    "zstd_pack_dictionary_isolated_root"

QUERY="zstd pack dictionary cache replay ledger hash markdown parity"
ARTIFACT_DIR="$EPIC_WORKSPACE/zstd-pack-dictionary-artifacts"
SEED_CACHE_ROOT="$EPIC_WORKSPACE/pack-l2-seed"
DICT_CACHE_ROOT="$EPIC_WORKSPACE/pack-l2-dictionary"
MISSING_CACHE_ROOT="$EPIC_WORKSPACE/pack-l2-missing-dictionary"
CORRUPT_CACHE_ROOT="$EPIC_WORKSPACE/pack-l2-corrupt-dictionary"
PERF_SAMPLES="$ARTIFACT_DIR/cache_hit_latencies.txt"
mkdir -p "$ARTIFACT_DIR"

export EE_L2_PACK_CACHE_BYTES="${EE_ZSTD_PACK_DICTIONARY_CACHE_BYTES:-16777216}"
export EE_L2_PACK_CACHE_DISABLE=0

hash_file_blake3() {
    local path="${1:?path required}"
    b3sum "$path" | awk '{print "blake3:" $1}'
}

write_training_samples() {
    local payload_path="${1:?payload path required}"
    local sample_dir="${2:?sample dir required}"
    mkdir -p "$sample_dir"
    python3 - "$payload_path" "$sample_dir" <<'PY'
import os
import sys

payload_path, sample_dir = sys.argv[1:]
with open(payload_path, "rb") as handle:
    payload = handle.read()
for index in range(64):
    sample = (
        payload
        + f"\ntraining-sample={index:03d} zstd pack dictionary cache replay ledger hash markdown parity\n".encode()
    )
    with open(os.path.join(sample_dir, f"sample-{index:03d}.json"), "wb") as handle:
        handle.write(sample)
PY
}

# A wrong body hash would reject the entry before dictionary validation.
# Keep the writer's real key, frame and response, changing only the fault.
write_dictionary_fault() {
    local root="$1" fault="$2" relative dir stem prefix
    local body="$ARTIFACT_DIR/$fault-entry.json"
    relative="${DICT_ENTRY_PATH#"$DICT_CACHE_ROOT/"}"
    dir="$root/${relative%/*}"
    stem="${relative##*/}"
    mkdir -p "$dir"
    case "$fault" in
        missing) jq -c 'del(.compression.dictionary.dictionaryBytesBase64)' "$DICT_ENTRY_PATH" >"$body" ;;
        corrupt) jq -c '.compression.dictionary.dictionaryByteHash = ("blake3:" + ("0" * 64))' \
            "$DICT_ENTRY_PATH" >"$body" ;;
        *) return 1 ;;
    esac
    prefix="$(b3sum <"$body" | awk '{print substr($1, 1, 16)}')"
    cp "$body" "$dir/${stem%%.*}.$prefix.json"
}

assert_dictionary_hit() {
    local trace="$1" label="$2" hit
    hit="$(jq -Rn --arg path "$DICT_ENTRY_PATH" --arg id "$DICTIONARY_ID" '
        [inputs | fromjson? | select(.target == "ee::pack_l2" and
            .fields.event == "pack_l2_cache_hit" and .fields.command == "pack")
            | [.fields.path, .fields.dictionary_id]] == [[$path, $id]]' <"$trace")"
    e2e_log_assert_eq "$hit" true "$label"
}

dictionary_fault_matches() {
    local response="$1" reason="$2"
    jq --arg reason "$reason" --arg id "$RULE_ID" '
        .success and any(.data.pack.items[]; .memoryId == $id) and
        any(.degraded[]?; .code == "l2_pack_cache_corruption" and
            (.message | contains($reason)))' "$response"
}

emit_zstd_pack_dictionary_event() {
    [ -z "${EE_TEST_LOG_PATH:-}" ] && return 0
    jq -cen --arg dict "$DICTIONARY_ID" --argjson compressed "$COMPRESSED_BYTES" \
        --argjson raw "$UNCOMPRESSED_BYTES" --argjson elapsed "$ELAPSED_MS" \
        --argjson p50 "$P50_MS" --argjson p95 "$P95_MS" --arg output "$OUTPUT_HASH" \
        --arg pack "$FRESH_PACK_HASH" --arg hit "$DICT_PACK_HASH" \
        --arg ledger "$LEDGER_HASH" --arg replay "$REPLAY_HASH" \
        --argjson matches "$MATCHES" --argjson markdown "$MARKDOWN_MATCHES" \
        --argjson missing "$MISSING_OK" --argjson corrupt "$CORRUPT_OK" '
        select($pack == $hit and $ledger == $replay and $matches and $markdown and
               $missing and $corrupt and $compressed > 0 and $raw > $compressed and
               $p50 > 0 and $p95 >= $p50) |
        {schema: "ee.test_event.v1", ts: (now | todateiso8601), test_id: "zstd_pack_dictionary",
         kind: "zstd_pack_dictionary_perf_proof", status: "passed", exitCode: 0,
         elapsedMs: $elapsed, fields: {
            bead_id: "bd-1prrl.5.5", dictionary_id: $dict, compressed_bytes: $compressed,
            uncompressed_bytes: $raw, compression_ratio: ($compressed / $raw),
            p50_cache_hit_latency_ms: $p50, p95_cache_hit_latency_ms: $p95,
            output_hash: $output, pack_hash: $pack, ledger_hash: $ledger,
            pack_hash_unchanged: ($pack == $hit), ledger_hash_unchanged: ($ledger == $replay),
            rendered_json_unchanged: $matches, markdown_output_unchanged: $markdown,
            missing_dictionary_fallback_specific: $missing,
            corrupt_dictionary_fallback_specific: $corrupt
         }}' >>"$EE_TEST_LOG_PATH"
}

seed_corpus
for index in $(seq 1 8); do
    ee_workspace remember \
        --level procedural \
        --kind rule \
        --no-auto-link \
        "zstd pack dictionary cache replay fixture ${index}: repeated release pack cache ledger hash pack hash markdown parity data for compression." \
        --json >"$ARTIFACT_DIR/rule-$index.json" || exit $?
done

RULE_ID="$(jq -er 'select(.success and .data.persisted) | .data.memoryId | strings | select(length > 0)' \
    "$ARTIFACT_DIR/rule-1.json")"
INDEX_JSON=$(ee_workspace index rebuild --json) || exit $?
assert_jq "$INDEX_JSON" '.success // false' "true" "zstd_pack_dictionary_index_rebuild_success"

# Pin validity after all writes. Only lexical, read-only requests may hit L2.
AS_OF="$(date -u +%Y-%m-%dT%H:%M:%S.999999999Z)"
PACK_ARGS=(--workspace "$EPIC_WORKSPACE" --as-of "$AS_OF" --source-mode lexical_only
    --max-tokens 1600 --candidate-pool 24 --resource-profile swarm_heavy)
FRESH_JSON_PATH="$ARTIFACT_DIR/fresh.json"
EE_L2_PACK_CACHE_DIR="$SEED_CACHE_ROOT" \
    "$EE_BINARY" pack "$QUERY" "${PACK_ARGS[@]}" \
        --json >"$FRESH_JSON_PATH" 2>"$ARTIFACT_DIR/fresh.stderr"
FRESH_PACK_HASH="$(jq -er --arg id "$RULE_ID" '
    select(.success and any(.data.pack.items[]; .memoryId == $id)) |
    .data.pack.hash | strings | select(length > 0)' "$FRESH_JSON_PATH")"
SEED_ENTRY="$(find "$SEED_CACHE_ROOT" -type f -name '*.json')"
test -f "$SEED_ENTRY"
assert_jq "$(cat "$SEED_ENTRY")" '.compression.dictionary == null' \
    true "zstd_pack_dictionary_plain_seed"

# Train on the real response, then let ee select the workspace dictionary
# and write its own payload, compression metadata, key and body hash.
SAMPLES_DIR="$ARTIFACT_DIR/training-samples"
DICTIONARY_PATH="$ARTIFACT_DIR/pack-context.dict"
write_training_samples "$FRESH_JSON_PATH" "$SAMPLES_DIR"
zstd --train "$SAMPLES_DIR"/*.json --maxdict=8192 --dictID=0 -o "$DICTIONARY_PATH" \
    >"$ARTIFACT_DIR/zstd-train.stdout" 2>"$ARTIFACT_DIR/zstd-train.stderr"
DICT_DIR="$EPIC_WORKSPACE/.ee/derived/pack-compression/dictionaries"
DICT_HASH="$(hash_file_blake3 "$DICTIONARY_PATH")"
DICTIONARY_ID="zstd_dict_${DICT_HASH#blake3:}"
mkdir -p "$DICT_DIR"
cp "$DICTIONARY_PATH" "$DICT_DIR/$DICTIONARY_ID.dict"

WRITER="$ARTIFACT_DIR/dictionary-writer.json"
EE_L2_PACK_CACHE_DIR="$DICT_CACHE_ROOT" \
    "$EE_BINARY" pack "$QUERY" "${PACK_ARGS[@]}" --json >"$WRITER" 2>"$ARTIFACT_DIR/writer.stderr"
DICT_ENTRY_PATH="$(find "$DICT_CACHE_ROOT" -type f -name '*.json')"
test -f "$DICT_ENTRY_PATH"
assert_jq "$(cat "$DICT_ENTRY_PATH")" '.schema' "ee.pack.l2_cache.entry.v2" "zstd_pack_dictionary_entry"
assert_jq "$(cat "$DICT_ENTRY_PATH")" '.compression.dictionary.dictionaryId' \
    "$DICTIONARY_ID" "zstd_pack_dictionary_entry_has_dictionary_id"
COMPRESSED_BYTES="$(jq -er '.compression.compressedByteLen' "$DICT_ENTRY_PATH")"
UNCOMPRESSED_BYTES="$(jq -er '.compression.uncompressedByteLen' "$DICT_ENTRY_PATH")"
e2e_log_assert_num "$COMPRESSED_BYTES" -gt 0 "zstd_pack_dictionary_nonempty"
e2e_log_assert_num "$COMPRESSED_BYTES" -lt "$UNCOMPRESSED_BYTES" \
    "zstd_pack_dictionary_compressed_smaller_than_uncompressed"
ROUNDTRIP_PATH="$ARTIFACT_DIR/context-cache-payload.roundtrip.json"
jq -er '.compression.compressedPayloadBase64' "$DICT_ENTRY_PATH" | base64 -d \
    | zstd -qd -D "$DICTIONARY_PATH" -c >"$ROUNDTRIP_PATH"
ROUNDTRIP_HASH="$(hash_file_blake3 "$ROUNDTRIP_PATH")"
assert_jq "$(cat "$DICT_ENTRY_PATH")" '.compression.uncompressedHash' \
    "$ROUNDTRIP_HASH" "zstd_pack_dictionary_cli_roundtrip"

LEDGER_ID="$(jq -er 'select(.success) | .data.ledgerPackId | strings | select(length > 0)' "$WRITER")"
ledger_hash() {
    ee_workspace pack replay "$LEDGER_ID" --json | jq -er --arg id "$LEDGER_ID" --arg hash "$FRESH_PACK_HASH" '
        select(.success and .data.replay.status == "available" and .data.pack.id == $id and
               .data.pack.recordMetadataVerified and .data.pack.packHash == $hash) |
        .data.pack.ledgerHash | strings | select(length > 0)'
}
LEDGER_HASH="$(ledger_hash)" || exit $?

DICT_HIT_JSON_PATH="$ARTIFACT_DIR/dictionary-hit.json"
EE_L2_PACK_CACHE_DIR="$DICT_CACHE_ROOT" RUST_LOG=ee::pack_l2=info \
    "$EE_BINARY" pack "$QUERY" "${PACK_ARGS[@]}" --read-only \
        --json >"$DICT_HIT_JSON_PATH" 2>"$ARTIFACT_DIR/dictionary-hit.stderr"
assert_dictionary_hit "$ARTIFACT_DIR/dictionary-hit.stderr" "zstd_pack_dictionary_hit"
MATCHES="$(jq -s 'length == 2 and (.[0] | del(.data.ledgerPackId)) == .[1]' "$WRITER" "$DICT_HIT_JSON_PATH")"
e2e_log_assert_eq "$MATCHES" true "zstd_pack_dictionary_cached_json_matches_writer"
DICT_PACK_HASH="$(jq -er '.data.pack.hash' "$DICT_HIT_JSON_PATH")"
e2e_log_assert_eq "$DICT_PACK_HASH" "$FRESH_PACK_HASH" "zstd_pack_dictionary_pack_hash_unchanged"

FRESH_MARKDOWN_PATH="$ARTIFACT_DIR/fresh.md"
DICT_MARKDOWN_PATH="$ARTIFACT_DIR/dictionary.md"
EE_L2_PACK_CACHE_DISABLE=1 \
    "$EE_BINARY" pack "$QUERY" "${PACK_ARGS[@]}" --read-only \
        --format markdown >"$FRESH_MARKDOWN_PATH" 2>"$ARTIFACT_DIR/fresh-md.stderr"
# Markdown invocations bypass L2. Compare their output to the actual hit.
jq -ej '.data.pack.text | strings | select(length > 0)' "$DICT_HIT_JSON_PATH" >"$DICT_MARKDOWN_PATH"
MARKDOWN_MATCHES=false
if cmp -s "$FRESH_MARKDOWN_PATH" "$DICT_MARKDOWN_PATH"; then MARKDOWN_MATCHES=true; fi
e2e_log_assert_eq "$MARKDOWN_MATCHES" true "zstd_pack_dictionary_markdown_unchanged"

: >"$PERF_SAMPLES"
for index in 1 2 3; do
    sample_start="$(python3 -c 'import time; print(time.monotonic())')"
    EE_L2_PACK_CACHE_DIR="$DICT_CACHE_ROOT" RUST_LOG=ee::pack_l2=info \
        "$EE_BINARY" pack "$QUERY" "${PACK_ARGS[@]}" --read-only \
            --json >"$ARTIFACT_DIR/dictionary-hit-${index}.json" \
            2>"$ARTIFACT_DIR/dictionary-hit-${index}.stderr"
    python3 - "$sample_start" "$PERF_SAMPLES" <<'PY'
import sys
import time

start, path = sys.argv[1:]
elapsed_ms = int((time.monotonic() - float(start)) * 1000)
with open(path, "a", encoding="utf-8") as handle:
    handle.write(f"{elapsed_ms}\n")
PY
    assert_dictionary_hit "$ARTIFACT_DIR/dictionary-hit-$index.stderr" "zstd_pack_dictionary_sample_$index"
    cmp "$DICT_HIT_JSON_PATH" "$ARTIFACT_DIR/dictionary-hit-$index.json"
done
read -r P50_MS P95_MS < <(python3 - "$PERF_SAMPLES" <<'PY'
import math
import sys

with open(sys.argv[1], "r", encoding="utf-8") as handle:
    samples = sorted(int(line.strip()) for line in handle if line.strip())
def percentile(values, pct):
    if not values:
        return 0
    index = min(len(values) - 1, math.ceil((pct / 100) * len(values)) - 1)
    return values[index]
print(percentile(samples, 50), percentile(samples, 95))
PY
)

write_dictionary_fault "$MISSING_CACHE_ROOT" missing
EE_L2_PACK_CACHE_DIR="$MISSING_CACHE_ROOT" \
    "$EE_BINARY" pack "$QUERY" "${PACK_ARGS[@]}" --read-only --json \
    >"$ARTIFACT_DIR/missing.json" 2>"$ARTIFACT_DIR/missing.stderr"
MISSING_OK="$(dictionary_fault_matches "$ARTIFACT_DIR/missing.json" compression_dictionary_missing)"
e2e_log_assert_eq "$MISSING_OK" true "zstd_pack_dictionary_missing_dictionary_specific_fallback"

write_dictionary_fault "$CORRUPT_CACHE_ROOT" corrupt
EE_L2_PACK_CACHE_DIR="$CORRUPT_CACHE_ROOT" \
    "$EE_BINARY" pack "$QUERY" "${PACK_ARGS[@]}" --read-only --json \
    >"$ARTIFACT_DIR/corrupt.json" 2>"$ARTIFACT_DIR/corrupt.stderr"
CORRUPT_OK="$(dictionary_fault_matches "$ARTIFACT_DIR/corrupt.json" compression_dictionary_corrupt)"
e2e_log_assert_eq "$CORRUPT_OK" true "zstd_pack_dictionary_corrupt_dictionary_specific_fallback"

REPLAY_HASH="$(ledger_hash)" || exit $?
e2e_log_assert_eq "$REPLAY_HASH" "$LEDGER_HASH" "zstd_pack_dictionary_ledger_hash_unchanged"
if [ "$EE_TEST_LOG_ASSERTS_FAIL" -ne 0 ]; then
    exit 1
fi

OUTPUT_HASH="$(hash_file_blake3 "$DICT_HIT_JSON_PATH")"
ELAPSED_MS="$(python3 -c "import time; print(int((time.monotonic() - float('$START_SECONDS')) * 1000))")"
emit_zstd_pack_dictionary_event
e2e_log_note "zstd_pack_dictionary_summary passed=${EE_TEST_LOG_ASSERTS_PASS} failed=${EE_TEST_LOG_ASSERTS_FAIL} elapsed_ms=${ELAPSED_MS} dictionary_id=${DICTIONARY_ID} compressed_bytes=${COMPRESSED_BYTES} uncompressed_bytes=${UNCOMPRESSED_BYTES} p50_ms=${P50_MS} p95_ms=${P95_MS}"
