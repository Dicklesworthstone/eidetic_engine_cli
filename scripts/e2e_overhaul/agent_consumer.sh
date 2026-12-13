#!/usr/bin/env bash
# J8 - reference agent-consumer contract test.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/e2e_overhaul/lib/shared.sh
source "$SCRIPT_DIR/lib/shared.sh"
require_jq
epic_setup "j8_agent_consumer"
set -e

CONSUMER="$REPO_ROOT/scripts/agent_consume_pack.py"
seed="Prepare release by checking the saffron manifest."
pack() {
    ee_workspace pack "prepare release" --max-tokens 1000 --json
}

# The query, title and echoed command cannot satisfy the evidence check.
empty="$(pack)"
assert_jq "$empty" '.success and (.data.pack.items == [])' true j8_empty_control
empty_text="$("$CONSUMER" --from-stdin <<<"$empty")"
[[ "$empty_text" != *"$seed"* ]] || exit 3

saved="$(ee_workspace remember "$seed" --level procedural --kind rule --no-propose-candidates --json)"
assert_jq "$saved" '.success and .data.persisted' true j8_seed_persisted
id="$(jq -er '.data.memoryId | select(startswith("mem_"))' <<<"$saved")"
pack > "$EPIC_WORKSPACE/pack.json"
response="$(cat "$EPIC_WORKSPACE/pack.json")"
assert_jq "$response" '.success and (.data.pack.items | length == 1)' true j8_selected_one
assert_jq "$response" '.data.pack.items[0].memoryId' "$id" j8_selected_id
assert_jq "$response" '.data.pack.items[0].content' "$seed" j8_selected_content
why="$(jq -er '.data.pack.items[0].why | strings | select(length > 0)' <<<"$response")"
source_uri="$(jq -er '.data.pack.items[0].provenance[0].uri | strings | select(length > 0)' <<<"$response")"

primary="$("$CONSUMER" --from-stdin <<<"$response")"
fallback="$(jq 'del(.data.pack.text)' <<<"$response" | "$CONSUMER" --from-stdin)"
e2e_log_assert_eq "$primary" "$(jq -er '.data.pack.text' <<<"$response")" j8_prefer_public_text
assert_contains() {
    local present=no
    if [[ "$1" == *"$2"* ]]; then present=yes; fi
    e2e_log_assert_eq "$present" yes "$3"
}

check_fragment() {
    local mode="$1" fragment="$2"
    printf '%s\n' "$fragment" > "$EPIC_WORKSPACE/$mode.md"
    e2e_log_assert_num "$(wc -c < "$EPIC_WORKSPACE/$mode.md")" -le 8000 "j8_${mode}_bytes"
    assert_contains "$fragment" "$seed" "j8_${mode}_seed"
    assert_contains "$fragment" "$id" "j8_${mode}_id"
    assert_contains "$fragment" "$source_uri" "j8_${mode}_source"
    assert_contains "$fragment" "$why" "j8_${mode}_why"
    [[ "$fragment" == "# Context Pack:"* && "$fragment" != *'\.'* ]] || exit 3
}
check_fragment primary "$primary"
check_fragment fallback "$fallback"

malformed="$(jq '.data.pack |= (del(.text) | .items = [null])' <<<"$response" | "$CONSUMER" --from-stdin)"
e2e_log_assert_eq "$malformed" '<!-- ee error: malformed_pack_response -->' j8_no_malformed_content
python3 -B "$REPO_ROOT/scripts/agent_consume_pack_test.py"
