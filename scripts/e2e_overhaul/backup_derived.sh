#!/usr/bin/env bash
# L6 - Backup --include-derived e2e coverage.
#
# This harness is intentionally no-build. It requires an existing ee binary via
# scripts/e2e_overhaul/lib/shared.sh and retains its temp workspace by default.

set -u -o pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=scripts/e2e_overhaul/lib/shared.sh
source "$SCRIPT_DIR/lib/shared.sh"

require_jq
START_SECONDS="$(python3 -c 'import time; print(time.monotonic())')"
epic_setup "backup_derived"

backup_manifest_digest() {
    local manifest_path="${1:?manifest path required}"
    # Both manifests are verified separately. The export and history
    # envelopes carry the capture time, which also changes their signatures.
    # Preserve hashes for unchanged raw files, sizes and inventory.
    jq -eS '
      del(.backupId, .createdAt, .label, .authentication.mac, .authentication.recordsRoot)
      | .artifacts |= map(if .kind == "jsonl_export" then del(.hash) else . end)
      | .derived |= (map(del(.captured_at)
          | if (.kind == "index_manifest" or .kind == "lab_episode") then . else del(.hash) end)
          | sort_by(.kind, .path))
    ' "$manifest_path"
}

seed_backup_derived_fixture() {
    local index_dir lab_dir capture
    index_dir="$EPIC_WORKSPACE/.ee/indexes/combined"
    lab_dir="$EPIC_WORKSPACE/.ee/lab/episodes"
    mkdir -p "$index_dir" "$lab_dir" || return 1

    ee_workspace remember \
        "Backup derived e2e memory proves source records survive alongside derived assets." \
        --level procedural \
        --kind rule \
        --confidence 0.93 \
        --json >/dev/null || return 1

    printf '%s\n' \
        '{"schema":"ee.index.manifest.v1","documents":1,"fixture":"backup_derived"}' \
        > "$index_dir/manifest.json" || return 1
    capture="$(ee_workspace lab capture --task-input 'Replay the backup fixture' --json)" || return 1
    EPISODE_ID="$(jq -er 'select(.success and .data.stored) | .data.episode_id
        | select(type == "string" and length > 0)' <<<"$capture")" || return 1
    # Put an unrelated file in the source directory and a valid capture in
    # the isolated home. Neither belongs to the selected store's inventory.
    printf '%s\n' 'unrelated' > "$lab_dir/notes.txt" || return 1
    mkdir -p "$HOME/.local/share/ee/lab/episodes" || return 1
    cp "$lab_dir/$EPISODE_ID.json" "$HOME/.local/share/ee/lab/episodes/"
}

create_backup_with_derived() {
    local label="${1:?label required}"
    ee_workspace backup create \
        --output-dir "$BACKUP_ROOT" \
        --label "$label" \
        --redaction none \
        --include-derived \
        --include-graph-cache \
        --json
}

seed_backup_derived_fixture || exit 1

BACKUP_ROOT="$EPIC_WORKSPACE/backups"
CREATE_JSON="$(create_backup_with_derived "derived-e2e-a")" || exit 1
assert_jq "$CREATE_JSON" '.schema' "ee.response.v2" "backup_derived_create_response_schema"
assert_jq "$CREATE_JSON" '.success' "true" "backup_derived_create_success"
assert_jq "$CREATE_JSON" '.data.schema' "ee.backup.create.v1" "backup_derived_create_schema"
assert_jq "$CREATE_JSON" '.data.includeDerived' "true" "backup_derived_create_include_derived"
assert_jq "$CREATE_JSON" '(.data.derived | map(.kind) | index("index_manifest") != null)' \
    "true" "backup_derived_index_manifest_included"
assert_jq "$CREATE_JSON" '[.data.derived[] | select(.path | startswith("derived/lab/episode_files/"))]
    | if length == 1 then .[0].path else null end' \
    "derived/lab/episode_files/workspace/$EPISODE_ID.json" "backup_derived_lab_episode_included"
assert_jq "$CREATE_JSON" '(.data.derived | map(.kind) | index("wal_holds") != null)' \
    "true" "backup_derived_wal_holds_included"

# bd-5h8lh: `.data.outputPath` is the WRONG FIELD, and it was wrong at BOTH
# read sites, not just the second one.
#
# `ee backup create --json` emits `backupPath`. `outputPath` occurs exactly
# once in src/cli/mod.rs, at the `"command": "export"` envelope -- a different
# command. So this read has always produced jq's literal string "null", here as
# well as at the corrupt-backup read further down; it simply was not fatal here,
# because nothing writes to $BACKUP_PATH before the later site does.
#
# Measured 2026-10-19 by running the suite's own create invocation twice
# against ee 0.14.2: both creates return `success: true`, no `outputPath` key
# at all, and a populated `backupPath`. That contradicts this bead's reading
# that the FIRST create succeeded and only the second returned nothing usable
# -- both lacked the field, and the first read's null was simply harmless.
#
# jq_field refuses rather than returning the string "null", so a renamed or
# relocated field names ITSELF instead of becoming a path. That is the half of
# this bead that makes the other half self-diagnosing.
jq_field() {
    local json="$1"
    local filter="$2"
    local label="$3"
    local value
    value="$(printf '%s' "$json" | jq -r "$filter")"
    if [ -z "$value" ] || [ "$value" = "null" ]; then
        echo "backup_derived: $label: $filter was absent or null in the envelope." >&2
        echo "backup_derived: the envelope's data keys were:" >&2
        printf '%s' "$json" | jq -c '(.data // {}) | keys' >&2
        exit 1
    fi
    printf '%s' "$value"
}

BACKUP_ID="$(jq_field "$CREATE_JSON" '.data.backupId' "first create backup id")" || exit 1
BACKUP_PATH="$(jq_field "$CREATE_JSON" '.data.backupPath' "first create backup path")" || exit 1
MANIFEST_PATH="$(jq_field "$CREATE_JSON" '.data.manifestPath' "first manifest")" || exit 1
e2e_log_note "backup_create_derived_included backup_id=${BACKUP_ID} path=${BACKUP_PATH}"
e2e_log_artifact_manifest "backup_create_derived" "$EE_BINARY" \
    backup create --redaction none --include-derived --include-graph-cache --workspace "$EPIC_WORKSPACE" || exit 1

VERIFY_JSON="$(ee_workspace backup verify "$BACKUP_ID" --output-dir "$BACKUP_ROOT" --json)" || exit 1
assert_jq "$VERIFY_JSON" '.data.status' "verified" "backup_derived_verify_status"
assert_jq "$VERIFY_JSON" '(.data.checkedDerived | map(.kind) | index("lab_episode") != null)' \
    "true" "backup_derived_verify_lab_episode_checked"
e2e_log_note "backup_inspect_derived_summary backup_id=${BACKUP_ID}"

INSPECT_JSON="$(ee_workspace backup inspect "$BACKUP_ID" --output-dir "$BACKUP_ROOT" --json)" || exit 1
assert_jq "$INSPECT_JSON" '(.data.derived | length) >= 3' "true" \
    "backup_derived_inspect_reports_assets"

RESTORE_SIDE_PATH="$EPIC_WORKSPACE.restore"
RESTORE_JSON="$(ee_workspace backup restore "$BACKUP_ID" \
    --output-dir "$BACKUP_ROOT" \
    --side-path "$RESTORE_SIDE_PATH" \
    --json)" || exit 1
assert_jq "$RESTORE_JSON" '.data.status' "completed" "backup_derived_restore_status"
assert_jq "$RESTORE_JSON" '.data.counts.memoriesImported' "1" "backup_derived_restore_memory"
assert_jq "$RESTORE_JSON" '(.data.restoredDerived | map(.kind) | index("lab_episode") != null)' \
    "true" "backup_derived_restore_lab_episode_reported"
assert_jq "$RESTORE_JSON" \
    '.data.restoredDerived[] | select(.path | startswith("derived/lab/episode_files/")) | .labEpisodePath' \
    "$RESTORE_SIDE_PATH/.ee/lab/episodes/$EPISODE_ID.json" "backup_derived_restore_lab_episode_materialized"
REPLAY_JSON="$(ee_global lab replay "$EPISODE_ID" --workspace "$RESTORE_SIDE_PATH" --json)" || exit 1
assert_jq "$REPLAY_JSON" '.data.episode_id' "$EPISODE_ID" "backup_derived_replay_identity"
assert_jq "$REPLAY_JSON" '.data.status == "replayed" and .data.frozenInputs and .data.episodeHashVerified' \
    "true" "backup_derived_replay_verified"
e2e_log_note "backup_restore_derived_validation backup_id=${BACKUP_ID}"

REDACTED_JSON="$(ee_workspace backup create --output-dir "$BACKUP_ROOT" --redaction standard \
    --include-derived --include-graph-cache=false --json)" || exit 1
assert_jq "$REDACTED_JSON" '.data.derived | any(.kind == "wal_holds") and
    all(.path | (startswith("derived/index/") or startswith("derived/lab/episode_files/")) | not)' \
    "true" "backup_derived_redaction_omits_raw_files"
REDACTED_PATH="$(jq_field "$REDACTED_JSON" '.data.backupPath' "redacted backup path")" || exit 1
if [[ ! -d "$REDACTED_PATH" || -e "$REDACTED_PATH/derived/index" || -e "$REDACTED_PATH/derived/lab/episode_files" ]]; then
    echo "Redacted backup missing or contains raw index or lab files" >&2
    exit 1
fi

CORRUPT_CREATE_JSON="$(create_backup_with_derived "derived-e2e-corrupt")" || exit 1
CORRUPT_BACKUP_ID="$(jq_field "$CORRUPT_CREATE_JSON" '.data.backupId' \
    "corrupt create backup id")" || exit 1
CORRUPT_BACKUP_PATH="$(jq_field "$CORRUPT_CREATE_JSON" '.data.backupPath' \
    "corrupt create backup path")" || exit 1
[[ "$CORRUPT_BACKUP_PATH" == "$BACKUP_ROOT/$CORRUPT_BACKUP_ID" && \
    -f "$CORRUPT_BACKUP_PATH/derived/wal_holds.json" ]] || exit 1
printf '%s\n' '{"schema":"tampered"}' >> "$CORRUPT_BACKUP_PATH/derived/wal_holds.json" || exit 1
CORRUPT_VERIFY_JSON="$(ee_workspace backup verify "$CORRUPT_BACKUP_ID" \
    --output-dir "$BACKUP_ROOT" \
    --json)"
assert_jq "$CORRUPT_VERIFY_JSON" '.data.status' "failed" \
    "backup_derived_corrupt_verify_fails"
assert_jq "$CORRUPT_VERIFY_JSON" \
    '(.data.issues | map(.code) | index("derived_asset_corrupt") != null)' \
    "true" "backup_derived_corrupt_code"
e2e_log_note "backup_derived_corrupt backup_id=${CORRUPT_BACKUP_ID}"

SECOND_CREATE_JSON="$(create_backup_with_derived "derived-e2e-b")" || exit 1
SECOND_ID="$(jq_field "$SECOND_CREATE_JSON" '.data.backupId' "second backup id")" || exit 1
SECOND_VERIFY_JSON="$(ee_workspace backup verify "$SECOND_ID" --output-dir "$BACKUP_ROOT" --json)" || exit 1
assert_jq "$SECOND_VERIFY_JSON" '.data.status' "verified" "backup_derived_second_verified"
SECOND_MANIFEST_PATH="$(jq_field "$SECOND_CREATE_JSON" '.data.manifestPath' "second manifest")" || exit 1
FIRST_DIGEST="$(backup_manifest_digest "$MANIFEST_PATH")" || exit 1
SECOND_DIGEST="$(backup_manifest_digest "$SECOND_MANIFEST_PATH")" || exit 1
e2e_log_assert_eq "$SECOND_DIGEST" "$FIRST_DIGEST" "backup_derived_manifest_deterministic_normalized"

ELAPSED_MS="$(python3 -c "import time; print(int((time.monotonic() - float('$START_SECONDS')) * 1000))")"
e2e_log_note "backup_derived_summary passed=${EE_TEST_LOG_ASSERTS_PASS} failed=${EE_TEST_LOG_ASSERTS_FAIL} elapsed_ms=${ELAPSED_MS}"

if [ "${EE_TEST_LOG_ASSERTS_FAIL:-0}" -gt 0 ]; then
    exit 1
fi
