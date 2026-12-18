#!/usr/bin/env bash
# Seed the 2026-05-10 reference corpus into a workspace.
# Bead bd-17c65.10.2 (J2). Used by every per-epic e2e script (J3).
#
# Usage:
#   corpus_2026_05_10_seed.sh <workspace-path>
#
# Env:
#   EE_BINARY              path to ee binary (defaults to the Cargo release directory)
#   EE_TEST_LOG_PATH       if set, emits J1 events for each ee remember
#   CORPUS_TOLERATE_REJECT if 1, allows partial tag or secret-policy rejection
#
# Exit codes:
#   0 — all 15 memories seeded successfully or partial rejection was allowed
#   1 — usage error
#   2 — workspace does not exist
#   3 — invalid fixture, failed isolation, no successes or unexpected rejection
#
# Behavior under pre-overhaul binary:
#   Memories 13 and 15 (cancellation token note, secret-policy rule) fail
#   due to the keyword secret detector (bd-17c65.3.1 / C1 fixes this).
#   Memories 9 and 10 (release decisions with v0.1.0/v0.2.0 tags) fail due
#   to the dot-in-tags validator (bd-17c65.3.3 / C3 fixes this).
#   This script reports the failures structurally (via J1 if log path set,
#   via stderr otherwise) so callers can detect "pre-overhaul behavior" vs
#   "fully fixed".

set -u
set -o pipefail

WORKSPACE="${1:-}"
if [ -z "$WORKSPACE" ]; then
    echo "usage: $0 <workspace-path>" >&2
    exit 1
fi
if [ ! -d "$WORKSPACE" ]; then
    echo "workspace not found: $WORKSPACE" >&2
    exit 2
fi

SCRIPT_DIR="$(CDPATH='' cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)" || exit 2
REPO_ROOT="$(CDPATH='' cd "$SCRIPT_DIR/../../.." && pwd)" || exit 2
# shellcheck source=scripts/lib/ee_binary_resolution.sh
source "$REPO_ROOT/scripts/lib/ee_binary_resolution.sh" || exit 3
WORKSPACE="$(ee_storage_root "$WORKSPACE")" || exit 3
EE_BINARY="$(ee_resolve_binary release)" || exit 2

if [ ! -x "$EE_BINARY" ]; then
    echo "ee binary not executable at $EE_BINARY" >&2
    echo "set EE_BINARY to an executable ee binary" >&2
    exit 2
fi

# The caller chooses the workspace. Inherited CLI overrides must never
# redirect its writes, even when the loader is invoked without epic_setup.
seed_root="$(e2e_temp_root)" || exit 3
scratch="$(mktemp -d "$seed_root/ee-corpus-seed.XXXXXX")" || exit 3
ee_isolate_data_dirs "$scratch" || exit 3

# Source the J1 logger if available so per-memory events are recorded.
if [ -f "$REPO_ROOT/scripts/lib/e2e_logger.sh" ]; then
    # shellcheck disable=SC1091
    source "$REPO_ROOT/scripts/lib/e2e_logger.sh"
    e2e_log_start "corpus_seed_2026_05_10"
    LOGGING=1
else
    LOGGING=0
fi

CORPUS_FILE="$SCRIPT_DIR/corpus_2026_05_10.jsonl"
if [ ! -f "$CORPUS_FILE" ]; then
    echo "corpus file missing: $CORPUS_FILE" >&2
    exit 2
fi

# Keep diagnostics inspectable without mixing them into the machine-readable
# response body. `ee` correctly reserves stdout for JSON and may emit progress
# or degraded-capability notes on stderr; combining the streams makes valid
# success envelopes look like parse failures.
STDERR_LOG="$WORKSPACE/corpus_seed.stderr.log"
# A repeat must not truncate an earlier diagnostic or follow a planted link.
if [ -e "$STDERR_LOG" ] || [ -L "$STDERR_LOG" ]; then
    STDERR_LOG="$scratch/corpus_seed.stderr.log"
    printf 'corpus seed diagnostics: %s\n' "$STDERR_LOG" >&2
fi
set -C
if ! exec 3>"$STDERR_LOG"; then
    echo "cannot create corpus seed stderr log: $STDERR_LOG" >&2
    exit 2
fi
set +C

SEEDED=0
REJECTED=0
LINE_NO=0
# The empty sentinel also permits expansion under Bash 3.2 with nounset.
MEMORY_IDS=("")

# Read corpus, one memory per line, invoke ee remember.
while IFS= read -r line || [ -n "$line" ]; do
    LINE_NO=$((LINE_NO + 1))
    [ -z "$line" ] && continue

    # Keep JSON strings as data, including embedded newlines and shell
    # punctuation. A failed decoder cannot produce a complete argument list.
    fields=()
    while IFS= read -r -d '' field; do
        fields+=("$field")
    done < <(python3 -BI - "$line" <<'PYEOF'
import json, sys
record = json.loads(sys.argv[1])
fields = [record["content"], record["level"], record["kind"],
          ",".join(record.get("tags", [])), str(record.get("confidence", 0.8))]
if any("\0" in field for field in fields):
    raise ValueError("NUL in corpus record")
sys.stdout.buffer.write(("\0".join(fields) + "\0").encode("utf-8"))
PYEOF
    )
    if [ "${#fields[@]}" -ne 5 ]; then
        printf 'invalid corpus record at line %d\n' "$LINE_NO" >&2
        exit 3
    fi
    args=(remember --workspace "$WORKSPACE" --level "${fields[1]}" --kind "${fields[2]}" \
        --confidence "${fields[4]}" --json)
    if [ -n "${fields[3]}" ]; then
        args+=(--tags "${fields[3]}")
    fi

    # Parse only the documented machine-readable stdout contract. Retain
    # stderr, with per-record boundaries, as an ordinary workspace artifact.
    printf '[seed_line_%d]\n' "$LINE_NO" >&3 || exit 3
    body=$("$EE_BINARY" "${args[@]}" -- "${fields[0]}" 2>&3)
    rc=$?

    if [ "$rc" -eq 0 ]; then
        # Tolerating policy rejections must never hide a dry run or a
        # successful write to the wrong store.
        if ! memory_id=$(printf '%s' "$body" | python3 -BI -c '
import json, sys
d = json.load(sys.stdin)
data = d["data"]
memory = data.get("memory_id")
if (d.get("schema") != "ee.response.v2" or d.get("success") is not True or "error" in d
        or data.get("command") != "remember" or data.get("persisted") is not True
        or data.get("dry_run") is not False or data.get("database_path") != sys.argv[1]
        or not isinstance(memory, str) or not memory.startswith("mem_") or len(memory) != 30
        or memory != data.get("memoryId") or memory in sys.argv[2:]):
    sys.exit(1)
print(memory)
' "$WORKSPACE/.ee/ee.db" "${MEMORY_IDS[@]}" 2>&3); then
            printf 'invalid remember receipt at line %d (see %s)\n' "$LINE_NO" "$STDERR_LOG" >&2
            exit 3
        fi
        MEMORY_IDS+=("$memory_id")
        SEEDED=$((SEEDED + 1))
        [ "$LOGGING" = "1" ] && e2e_log_assert_eq "True" "True" "seed_line_${LINE_NO}_ok"
    else
        REJECTED=$((REJECTED + 1))
        # Only the documented detector rejections may coexist with a
        # successful seed. A crashed process or a broken store must stop
        # the epic even if every other write succeeded.
        admissible=1
        diagnostic=$(printf '%s' "$body" | python3 -BI -c '
import json, sys
d = json.load(sys.stdin)
error = d["error"]
code = error["code"]
print("code={} msg={}".format(code, error.get("message", "")))
details = error.get("details") or {}
expected = {
    ("1", "usage", "policy_tag_rejected_with_details", "tag"),
    ("7", "policy_denied", "policy_secret_detected_with_offsets", "content"),
}
if (d.get("schema") != "ee.error.v2" or d.get("success", False) is not False or "data" in d
        or (sys.argv[1], code, details.get("detailCode"), details.get("rejectedKind")) not in expected):
    sys.exit(1)
' "$rc" 2>&3) || admissible=0
        diagnostic=${diagnostic:-code=parse_error}
        if [ "$LOGGING" = "1" ]; then
            e2e_log_note "seed_line_${LINE_NO}_rejected: $diagnostic"
        else
            printf '[line %d rejected] %s\n' "$LINE_NO" "$diagnostic" >&2
        fi
        if [ "${CORPUS_TOLERATE_REJECT:-0}" = 1 ] && [ "$admissible" != 1 ]; then
            printf 'unexpected remember failure at line %d (exit %d, %s)\n' "$LINE_NO" "$rc" "$diagnostic" >&2
            exit 3
        fi
    fi
done < "$CORPUS_FILE"

if [ "$LOGGING" = "1" ]; then
    e2e_log_note "corpus_seed_summary: seeded=$SEEDED rejected=$REJECTED total=$LINE_NO"
    e2e_log_end
fi

echo "[corpus_seed] seeded=$SEEDED  rejected=$REJECTED  total=$LINE_NO"

if [ "$SEEDED" -eq 0 ]; then
    echo "[corpus_seed] no memories seeded" >&2
    exit 3
fi
if [ "$((SEEDED + REJECTED))" -ne 15 ]; then
    echo "[corpus_seed] incomplete or unexpected fixture, expected 15 records" >&2
    exit 3
fi
if [ "$REJECTED" -gt 0 ] && [ "${CORPUS_TOLERATE_REJECT:-0}" != "1" ]; then
    echo "[corpus_seed] some memories rejected; CORPUS_TOLERATE_REJECT=1 permits tag or secret-policy rejections" >&2
    exit 3
fi
exit 0
