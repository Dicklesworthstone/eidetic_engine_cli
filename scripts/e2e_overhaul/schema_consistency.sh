#!/usr/bin/env bash
# J3 — Epic D: schema consistency e2e driver.
#
# Asserts canonical field names across every surface that returns memory text:
# `ee memory list`, `ee rule list`, `ee learn uncertainty`, and `ee why` all
# use `content` (D1) plus a truncation flag for list views. Also exercises
# workspace auto-discovery via EE_WORKSPACE + walk-up (D7).
#
# Shipped (real assertions): D1, D2, D3, D4, D5, D6, D7
# Deferred assertions:       none

set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
# shellcheck source=scripts/e2e_overhaul/lib/shared.sh
source "$SCRIPT_DIR/lib/shared.sh"
require_jq
epic_setup "epic_D_schema_consistency"
seed_corpus

# ------------------------------------------------------------
# D1 (shipped) — `ee memory list` items emit `content` and `content_truncated`.
# The legacy `content_preview` name must not appear.
# ------------------------------------------------------------
# D1 and D7 both need an actual memory from the explicitly selected workspace.
if ! MEMORY_LIST_JSON=$(ee_workspace memory list --json) ||
    ! FIRST_MEM_ID=$(printf '%s' "$MEMORY_LIST_JSON" | jq -esr '
        select(length == 1) | .[0] | select(.success == true)
        | .data.memories[0].id | select(type == "string" and startswith("mem_"))
    '); then
    e2e_log_assert_eq "missing" "seeded memory" "d1_memory_list_seeded"
    exit 1
fi

assert_jq "$MEMORY_LIST_JSON" '.data.memories[0] | has("content")' \
    "true" "d1_memory_list_has_content_field"
assert_jq "$MEMORY_LIST_JSON" '.data.memories[0] | has("content_truncated")' \
    "true" "d1_memory_list_has_content_truncated_field"
assert_jq "$MEMORY_LIST_JSON" '.data.memories[0] | has("content_preview")' \
    "false" "d1_memory_list_no_legacy_content_preview"

# ------------------------------------------------------------
# D1 — `ee rule list` items emit `content` and `contentTruncated` (camelCase).
# ------------------------------------------------------------
RULE_BODY="Check that the release manifest matches the build before publishing."
if RULE_ID=$(ee_workspace rule add "$RULE_BODY" --source-memory "$FIRST_MEM_ID" \
        --maturity validated --json | jq -esr '
            select(length == 1) | .[0] | select(.success == true and .data.persisted == true)
            | .data.ruleId | select(type == "string" and startswith("rule_"))
        ') &&
    RULE_ITEM=$(ee_workspace rule list --json | jq -esc --arg id "$RULE_ID" '
        select(length == 1) | .[0] | select(.success == true)
        | [.data.rules[] | select(.id == $id)] | select(length == 1) | .[0]
    '); then
    assert_jq "$RULE_ITEM" '.content' "$RULE_BODY" "d1_rule_list_has_content_field"
    assert_jq "$RULE_ITEM" '.contentTruncated == false' "true" "d1_rule_list_has_contentTruncated_field"
else
    e2e_log_assert_eq "missing" "seeded rule" "d1_rule_list_seeded"
fi

# Learning clusters require feedback. The uncertainty command returns its
# items at the top level, unlike memory list and rule list.
if ee_workspace outcome "$FIRST_MEM_ID" --signal helpful --json |
    jq -es --arg id "$FIRST_MEM_ID" 'length == 1 and (.[0] |
        .success == true and .data.status == "recorded" and .data.target.id == $id)' >/dev/null &&
    UNCERTAINTY_ITEM=$(ee_workspace learn uncertainty --min-uncertainty 0 --json |
        jq -esc --arg id "$FIRST_MEM_ID" '
            select(length == 1) | .[0] | select(.success == true)
            | [.items[] | select(.memory_id == $id)] | select(length == 1) | .[0]
        '); then
    assert_jq "$UNCERTAINTY_ITEM" '.content | type == "string" and length > 0' \
        "true" "d1_uncertainty_has_content_field"
    assert_jq "$UNCERTAINTY_ITEM" '.content_truncated | type' \
        "boolean" "d1_uncertainty_has_content_truncated_field"
else
    e2e_log_assert_eq "missing" "feedback observation" "d1_uncertainty_seeded"
fi

# ------------------------------------------------------------
# D1 — `ee why <id>` returns the full memory body as `content`.
# ------------------------------------------------------------
if WHY_JSON=$(ee_workspace why "$FIRST_MEM_ID" --json); then
    assert_jq "$WHY_JSON" '.data.memoryId' "$FIRST_MEM_ID" "d1_why_returns_requested_memory"
    assert_jq "$WHY_JSON" '.success == true and (.data | has("content"))' \
        "true" "d1_why_response_has_content_field"
    assert_jq "$WHY_JSON" '.data.content | type == "string" and length > 0' \
        "true" "d1_why_content_is_populated"
else
    e2e_log_assert_eq "failed" "success" "d1_why_response_has_content_field"
fi

# ------------------------------------------------------------
# D7 — require both implicit routes to return the seeded memory. A missing
# store also returns parseable JSON. Keep pipefail so a failed command or
# directory change cannot pass on the strength of its stdout.
# ------------------------------------------------------------
has_seed_memory() {
    jq -es --arg id "$FIRST_MEM_ID" '
        length == 1 and (.[0] | .success == true and
            (.data.memories | type == "array" and any(.id == $id)))
    ' >/dev/null
}

SUBDIR="$EPIC_WORKSPACE/nested/dir"
WALK_OK=false
if mkdir -p "$SUBDIR" &&
    (cd "$SUBDIR" && unset EE_WORKSPACE && ee_global memory list --json) | has_seed_memory; then
    WALK_OK=true
fi
e2e_log_assert_eq "$WALK_OK" "true" "d7_workspace_walk_up_from_subdir"

ENV_OK=false
if (cd / && EE_WORKSPACE="$EPIC_WORKSPACE" ee_global memory list --json) | has_seed_memory; then
    ENV_OK=true
fi
e2e_log_assert_eq "$ENV_OK" "true" "d7_workspace_resolves_via_env_var"

# ------------------------------------------------------------
# D6 (shipped) — every context format carries the same canonical pack hash.
# ------------------------------------------------------------
# The request digest includes rendered-text selection and the reference
# clock. Vary only the wire format, even if a run spans a minute boundary.
AS_OF=$(date -u '+%Y-%m-%dT%H:%M:%SZ') || exit 1
CONTEXT_ARGS=(context "release format renderer parity" --max-tokens 1500 --as-of "$AS_OF" --read-only)
if ! CONTEXT_JSON=$(ee_workspace "${CONTEXT_ARGS[@]}" --format json) ||
    ! CONTEXT_PACK_HASH=$(printf '%s' "$CONTEXT_JSON" | jq -esr '
        select(length == 1) | .[0] | select(.success == true and .schema == "ee.response.v2")
        | .data.pack.hash | select(type == "string" and test("^blake3:[0-9a-f]{64}$"))
    '); then
    e2e_log_assert_eq "invalid" "v2 pack hash" "d6_json_pack_hash_present"
    exit 1
fi
e2e_log_assert_eq "${#CONTEXT_PACK_HASH}" "71" "d6_json_pack_hash_present"

D2_CONTEXT_MARKDOWN=""
for FORMAT in human json toon jsonl compact hook markdown mermaid; do
    # A final dot preserves all trailing newlines through command substitution.
    HAS_HASH=false
    if FORMAT_OUTPUT=$(ee_workspace "${CONTEXT_ARGS[@]}" --format "$FORMAT" && printf .); then
        FORMAT_OUTPUT=${FORMAT_OUTPUT%.}
        if [[ "$FORMAT" == json || "$FORMAT" == jsonl || "$FORMAT" == hook ]]; then
            if printf '%s' "$FORMAT_OUTPUT" |
                jq -es --arg hash "$CONTEXT_PACK_HASH" --arg format "$FORMAT" '
                    if $format == "jsonl" then
                        .[0].schema == "ee.context.jsonl.header.v1" and
                        .[-1].schema == "ee.context.jsonl.footer.v1" and
                        .[0].itemCount == (length - 2) and all(.packHash == $hash)
                    elif $format == "hook" then
                        length == 1 and .[0].pack_id == $hash
                    else
                        length == 1 and .[0].success == true and .[0].data.pack.hash == $hash
                    end' >/dev/null; then
                HAS_HASH=true
            fi
        elif [[ "$FORMAT_OUTPUT" == *"$CONTEXT_PACK_HASH"* ]]; then
            HAS_HASH=true
        fi
        if [ "$FORMAT" = markdown ]; then
            D2_CONTEXT_MARKDOWN=$FORMAT_OUTPUT
        fi
    fi
    e2e_log_assert_eq "$HAS_HASH" "true" "d6_${FORMAT}_carries_pack_hash"
done

# ------------------------------------------------------------
# D2 (shipped) — JSON pack.text is byte-identical to standalone markdown.
# ------------------------------------------------------------
D2_MATCH=$(printf '%s' "$CONTEXT_JSON" | jq -r --arg markdown "$D2_CONTEXT_MARKDOWN" \
    '$markdown != "" and .data.pack.text == $markdown')
e2e_log_assert_eq "$D2_MATCH" "true" "d2_json_pack_text_matches_markdown"
D2_JSON_ITEM_COUNT=$(printf '%s' "$CONTEXT_JSON" | jq -r '.data.pack.items | arrays | length')
D2_MARKDOWN_ITEM_COUNT=$(grep -Ec '^### [0-9]+\. ' <<<"$D2_CONTEXT_MARKDOWN")
e2e_log_assert_eq "$D2_MARKDOWN_ITEM_COUNT" "$D2_JSON_ITEM_COUNT" \
    "d2_markdown_item_count_matches_json"

# ------------------------------------------------------------
# D3 (shipped) — markdown carries stable pack metadata comments.
# pack.generatedAt is intentionally omitted because wall-clock text would
# break D2 byte-equivalence between JSON pack.text and standalone markdown.
# ------------------------------------------------------------
if [[ "$D2_CONTEXT_MARKDOWN" == *"<!-- pack.hash: $CONTEXT_PACK_HASH -->"* ]]; then
    e2e_log_assert_eq "true" "true" "d3_markdown_contains_pack_hash_comment"
else
    e2e_log_assert_eq "missing" "$CONTEXT_PACK_HASH" \
        "d3_markdown_contains_pack_hash_comment"
fi

if [[ "$D2_CONTEXT_MARKDOWN" == *"<!-- pack.schema: ee.response.v2 -->"* ]]; then
    e2e_log_assert_eq "true" "true" "d3_markdown_contains_pack_schema_comment"
else
    e2e_log_assert_eq "missing" "pack.schema" \
        "d3_markdown_contains_pack_schema_comment"
fi

if [[ "$D2_CONTEXT_MARKDOWN" == *"<!-- pack.generatedAt:"* ]]; then
    e2e_log_assert_eq "present" "absent" "d3_markdown_omits_volatile_generatedAt"
else
    e2e_log_assert_eq "absent" "absent" "d3_markdown_omits_volatile_generatedAt"
fi

# ------------------------------------------------------------
# D4 (shipped) — schema-drift contract is registered in the Rust test harness.
# ------------------------------------------------------------
if [ -f "$REPO_ROOT/tests/contracts/schema_canonical_fields.rs" ]; then
    e2e_log_assert_eq "true" "true" "d4_schema_canonical_fields_contract_exists"
else
    e2e_log_assert_eq "missing" "present" "d4_schema_canonical_fields_contract_exists"
fi

if [ -f "$REPO_ROOT/tests/contracts.rs" ]; then
    D4_REGISTERED_COUNT=$(grep -Ec 'mod schema_canonical_fields;' \
        "$REPO_ROOT/tests/contracts.rs" 2>/dev/null || true)
else
    D4_REGISTERED_COUNT=0
fi
e2e_log_assert_num "$D4_REGISTERED_COUNT" -ge 1 \
    "d4_schema_canonical_fields_contract_registered"

if [ -f "$REPO_ROOT/tests/contracts/schema_canonical_fields.rs" ]; then
    D4_DRIFT_GUARD_COUNT=$(grep -Ec 'CANONICAL_FIELDS|assert_no_drift|content_preview' \
        "$REPO_ROOT/tests/contracts/schema_canonical_fields.rs" 2>/dev/null || true)
else
    D4_DRIFT_GUARD_COUNT=0
fi
e2e_log_assert_num "$D4_DRIFT_GUARD_COUNT" -ge 3 \
    "d4_schema_canonical_fields_guard_terms_present"

# ------------------------------------------------------------
# D5 (shipped) — --fields presets and explicit lists use canonical names.
# ------------------------------------------------------------
if D5_EXPLICIT_KEYS=$(ee_workspace status --fields command,version --json |
    jq -esr 'select(length == 1) | .[0] | select(.success == true) | .data | keys | join(",")'); then
    e2e_log_assert_eq "$D5_EXPLICIT_KEYS" "command,version" \
        "d5_explicit_field_list_exact_keys"
else
    e2e_log_assert_eq "invalid" "parseable" "d5_explicit_field_list_json_parses"
fi

if D5_MINIMAL_JSON=$(ee_workspace status --fields minimal --json |
    jq -esc 'select(length == 1) | .[0] | select(.success == true and .data.command == "status")'); then
    assert_jq "$D5_MINIMAL_JSON" '.fields' "minimal" "d5_minimal_fields_indicator"
    assert_jq "$D5_MINIMAL_JSON" '.data | has("runtime")' "false" \
        "d5_minimal_omits_runtime"
else
    e2e_log_assert_eq "invalid" "parseable" "d5_minimal_status_json_parses"
fi

D5_UNKNOWN_RC=0
D5_UNKNOWN_JSON=$(ee_workspace status --fields missingField --json) || D5_UNKNOWN_RC=$?
e2e_log_assert_eq "$D5_UNKNOWN_RC" "1" "d5_unknown_field_usage_exit"
if printf '%s' "$D5_UNKNOWN_JSON" | jq -es 'length == 1 and .[0].schema == "ee.error.v2"' >/dev/null; then
    assert_jq "$D5_UNKNOWN_JSON" '.error.code' "usage_unknown_field" \
        "d5_unknown_field_structured_code"
    assert_jq "$D5_UNKNOWN_JSON" '.error.details.acceptedFields | type == "array" and length > 0' \
        "true" "d5_unknown_field_accepted_fields_present"
else
    e2e_log_assert_eq "invalid" "parseable" "d5_unknown_field_json_parses"
fi

D5_CONFLICT_RC=0
D5_CONFLICT_JSON=$(ee_workspace status --fields minimal,summary --json) || D5_CONFLICT_RC=$?
e2e_log_assert_eq "$D5_CONFLICT_RC" "1" "d5_conflicting_presets_usage_exit"
if printf '%s' "$D5_CONFLICT_JSON" | jq -es 'length == 1 and .[0].schema == "ee.error.v2"' >/dev/null; then
    assert_jq "$D5_CONFLICT_JSON" '.error.code' "usage_conflicting_presets" \
        "d5_conflicting_presets_structured_code"
else
    e2e_log_assert_eq "invalid" "parseable" "d5_conflicting_presets_json_parses"
fi

# Standalone invocations must reflect earlier failures too.
test "$EE_TEST_LOG_ASSERTS_FAIL" -eq 0
