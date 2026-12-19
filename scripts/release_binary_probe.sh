#!/usr/bin/env bash
# bd-reality-core-convergence-1azkt.7.1 -- does behaviour fixed in source reach
# the binary users actually download?
#
# WHY THIS EXISTS. The 2026-09-22 reality check (.ntm/swarm/REALITY_CHECK_2026-
# 09-22.md, proposal N1) found by hand what no gate checked: the published
# v0.15.2 archive reproduces a CLOSED P0 (bd-3h6bz, a validated rule that
# search finds but pack omits), admits every memory for an unrelated query, and
# reports a degraded status posture that doctor contradicts -- while the same
# binary passes the release-mode walking skeleton. Source-level tests cannot
# see this, because the defect is release lag: the fixes exist, the shipped
# bytes do not have them.
#
# WHAT IT DOES. Takes one release archive (URL or path), refuses to execute it
# unless its SHA-256 matches the published .sha256 (or --sha256), unpacks it,
# and drives the real binary in an isolated HOME/XDG tree with downloads off.
# Every response is captured to disk, then graded against PRE-REGISTERED
# expectations. The grader reads only the captured files, which is what lets
# --self-test prove each failure direction without a binary or a network.
#
# THE NEURAL PRECONDITION. The relevance and determinism findings were measured
# in the default neural configuration. A binary that silently fell back to hash
# embeddings would answer a different question, so `neural_backend_active` is a
# PRECONDITION: when it is false the verdict is `incomplete` (exit 3), never
# `pass`. Supply the Model2Vec cache with --model-cache <models-dir>; the
# default is $HOME/.local/share/ee/models when it holds the model. The cache is
# CLONED into the isolated tree (APFS clone / reflink when available), never
# linked, so the probe cannot mutate the operator's cache.
#
# Usage:
#   scripts/release_binary_probe.sh --archive <url|path> [--sha256 <hex>]
#       [--expected-target <triple>] [--output <file>]
#       [--model-cache <models-dir>] [--workdir <dir>] [--json]
#   scripts/release_binary_probe.sh --replay <capture-dir>
#       [--expected-target <triple>] [--output <file>] [--json]
#   scripts/release_binary_probe.sh --verify-release-dir <dir>
#       [--allow-compile-only <triple>]... [--proof-capsule <file>]
#   scripts/release_binary_probe.sh --verify-release-dir <dir>
#       --proof-capsule <file> --dsr-manifest <file>
#       --candidate-sha <commit> --candidate-version <version>
#   scripts/release_binary_probe.sh --self-test
#
# Only the candidate form verifies the entire private DSR staging directory
# against the committed target and stage policies. It grants no publication
# approval. The first directory form checks each supplied archive against
# its smoke receipt and, for native passes, the sibling .near-tie directory.
#
# Output (--json): one `ee.release_probe.v1` object on stdout, keyed by the
# archive SHA-256 and the binary's self-reported gitCommit, with one row per
# check: id, kind, expected, observed, pass.
# Live runs and replays require the near-tie pack stage. --output retains a sibling
# .near-tie directory. Stage both together in a fresh private directory.
#
# Exit: 0 every check passed, 1 a check failed, 2 self-test failure,
#       3 environment error or incomplete verdict (checksum, download, missing
#       tool, missing model, neural precondition false).
#
# The work directory must be new or empty. It is kept and its path printed
# on stderr. Keep work and output paths outside the model cache.
# Use --replay to inspect a previous capture.

set -uo pipefail
umask 077

SCHEMA="ee.release_probe.v1"
SCRIPT_DIR="$(CDPATH='' cd -P -- "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)" || exit 3
ROOT="$(CDPATH='' cd -P -- "$SCRIPT_DIR/.." && pwd -P)" || exit 3
PACK_STAGE_REQUIRED=1
# Captured before HOME is redirected into the isolated tree.
OPERATOR_HOME="${HOME:-}"

die_env() {
    printf 'release_binary_probe: %s\n' "$*" >&2
    exit 3
}

need() {
    command -v "$1" >/dev/null 2>&1 || die_env "required tool '$1' is not on PATH"
}

sha256_of() {
    # Hash stdin so a backslash or newline in a parent directory cannot
    # trigger filename escaping (and a leading backslash on the digest).
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum < "$1" | awk '{print $1}'
    else
        shasum -a 256 < "$1" | awk '{print $1}'
    fi
}

capture_digest() {
    # Live capture writes exactly 64 lowercase hex digits and a newline.
    # Checking the byte count also rejects a second record or embedded NUL.
    local file="$1" bytes digest
    if [ -f "$file" ] && [ ! -L "$file" ] && bytes="$(wc -c <"$file")" &&
        [ "$bytes" -eq 65 ] && IFS= read -r digest <"$file" && [[ "$digest" =~ ^[0-9a-f]{64}$ ]]; then
        printf '%s' "$digest"
    else
        die_env "expected one complete SHA-256 capture in $file"
    fi
}

# Resolve symlinks in the path itself. On macOS /tmp and /var are symlinks, and
# ee's store paths disagree with a symlinked workspace root.
physical_dir() {
    (CDPATH='' cd -P -- "$1" && pwd -P)
}

prepare_probe_workdir() {
    # No previous executable, receipts or index may contribute to this run.
    local root empty
    root="$(ee_storage_root "$1")" || exit 3
    mkdir -p "$root" || die_env "cannot create probe work directory"
    if ! empty="$(find "$root" -prune -type d -empty -print)" || [ "$empty" != "$root" ]; then
        die_env "probe work directory must be empty; use --replay for prior captures"
    fi
    mkdir "$root/capture" "$root/archive" "$root/unpacked" || die_env "cannot create probe directories"
    printf '%s' "$root"
}

probe_binary() {
    # Inspect the whole extraction, including directories and links named
    # ee. Never select a winner by traversal order or following a link.
    python3 -IBS - "$1" <<'PY'
import os
import stat
import sys

binary = None
for root, dirs, files in os.walk(sys.argv[1], onerror=sys.exit):
    if "ee" not in dirs and "ee" not in files:
        continue
    path = os.path.join(root, "ee")
    entry = os.lstat(path)
    if binary is not None or not stat.S_ISREG(entry.st_mode) or entry.st_nlink != 1 or not entry.st_size:
        sys.exit("expected exactly one nonempty, unlinked ee executable")
    binary = path
if binary is None:
    sys.exit("no ee executable in archive")
print(binary)
PY
}

copy_probe_model() {
    python3 -BI - "$SCRIPT_DIR/lib" "$1" "$2" <<'PY'
from pathlib import Path
import subprocess, sys
sys.path.insert(0, sys.argv[1])
from release_pack_determinism import copy_model
try:
    copy_model(Path(sys.argv[2]), Path(sys.argv[3]))
except (OSError, ValueError, subprocess.SubprocessError) as error:
    sys.exit(f"release_binary_probe: {error}")
PY
}

# --------------------------------------------------------------------------
# Fixed probe corpus. The first memory is the direct-hit target for search,
# pack and ask; the rest are plausible competitors so a top-hit check can fail.
# --------------------------------------------------------------------------
MEMORIES=(
    "Run cargo fmt --check before every release tag."
    "Never force-push to main; open a revert commit instead."
    "Pin the nightly toolchain in rust-toolchain.toml."
    "Use RCH for cargo builds on shared hosts."
    "Record the pack hash in every release note."
    "Keep degraded codes in the failure-mode catalog."
    "Rebuild the search index after bulk imports."
    "Prefer git commit --only in a shared checkout."
)
SKELETON_QUERY="run cargo fmt check before every release tag"
PACK_QUERY="format before release"
ASK_QUESTION="Which command must run before every release tag?"
FAILURE_MEMORY="Release tagging failed because flaky zebra-lattice tests were not quarantined."
RULE_TEXT="Quarantine flaky zebra-lattice tests before tagging a release."
RULE_SEARCH_QUERY="zebra-lattice flaky tests"
RULE_PACK_QUERY="tagging a release with flaky zebra-lattice tests"
UNRELATED_QUERY="kubernetes helm chart ingress annotations"
PARALLEL_SEARCHES=8
PARALLEL_PACKS=6
# The learn loop: three structured failures of one command in one session.
LEARN_TEXT="quartz-ledger integration shard failed: sqlite busy on the shared fixture db"
LEARN_CMD="cargo test --test quartz_ledger"
LEARN_STDERR="Error: database is locked (SQLITE_BUSY) on fixtures/quartz.db"
LEARN_PACK_QUERY="fix the flaky quartz-ledger integration shard"
CONCURRENT_WRITERS=6
PROBE_USER_AGENT="ee-release-probe (+https://github.com/Dicklesworthstone/eidetic_engine_cli)"

# Run one ee command, capturing stdout to <cap>/<name>.json and the exit code
# to <cap>/<name>.exit. stderr goes to <cap>/<name>.stderr.
capture() {
    local name="$1"
    shift
    # Release commands must not inherit operator settings such as
    # EE_TEST_LOG_PATH or EE_L2_PACK_CACHE_DISABLE. Only the deliberate
    # missing-model control gets an override.
    local extra=()
    if [ "$name" = model_missing ]; then extra=(EE_EMBED_MODEL_DIR=/nonexistent); fi
    (
        CDPATH='' cd -P -- "$WORK/workspace" || exit 3
        exec env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin \
            HOME="$HOME" USERPROFILE="$USERPROFILE" TMPDIR="$WORK/tmp" \
            XDG_CONFIG_HOME="$XDG_CONFIG_HOME" XDG_DATA_HOME="$XDG_DATA_HOME" \
            XDG_CACHE_HOME="$XDG_CACHE_HOME" XDG_STATE_HOME="$XDG_STATE_HOME" \
            XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" EE_WORKSPACE_REGISTRY="$WORK/workspace-registry.json" \
            EE_L2_PACK_CACHE_DIR="$XDG_CACHE_HOME/ee/pack-l2" \
            EE_EMBED_DOWNLOAD=off EE_NO_COLOR=1 "${extra[@]+"${extra[@]}"}" \
            "$EE_BIN" "$@"
    ) >"$CAP/$name.json" 2>"$CAP/$name.stderr"
    printf '%s\n' "$?" >"$CAP/$name.exit"
}

run_probe() {
    local ws="$WORK/workspace"
    mkdir "$ws" "$WORK/tmp" || die_env "cannot create a fresh probe workspace and temporary directory"
    ws="$(physical_dir "$ws")" || die_env "cannot resolve the probe workspace"

    capture version version --json
    capture init init --workspace "$ws" --json
    # A copied model directory is stale from birth: its .verified receipt binds
    # inode and ctime, so every later process would re-hash 512 MB and the
    # probe would measure a path users only hit after a chmod or chown. Re-mint
    # the receipt the way users do (the documented repair), with downloads
    # still off. It needs a store, so it runs after init.
    if [ -d "$XDG_DATA_HOME/ee/models/potion-multilingual-128M" ]; then
        capture model_fetch model fetch embedding-default --workspace "$ws" --json
    fi
    local i=0 text
    for text in "${MEMORIES[@]}"; do
        i=$((i + 1))
        capture "remember_$i" remember "$text" --workspace "$ws" \
            --level procedural --kind rule --json
    done
    capture index_rebuild index rebuild --workspace "$ws" --json
    capture search search "$SKELETON_QUERY" --workspace "$ws" --json
    capture pack pack "$PACK_QUERY" --workspace "$ws" --max-tokens 2000 --json
    local first_id
    first_id="$(jq -r '.data.memoryId // empty' "$CAP/remember_1.json" 2>/dev/null)"
    capture why why "${first_id:-missing-memory-id}" --workspace "$ws" --json
    capture status status --workspace "$ws" --json
    capture index_status index status --workspace "$ws" --json
    capture doctor doctor --workspace "$ws" --json

    # Concurrency: identical requests launched together must agree exactly.
    local pids=() n
    for n in $(seq 1 "$PARALLEL_SEARCHES"); do
        capture "parallel_search_$n" search "$PACK_QUERY" --workspace "$ws" --json &
        pids+=("$!")
    done
    for n in $(seq 1 "$PARALLEL_PACKS"); do
        capture "parallel_pack_$n" pack "$PACK_QUERY" --workspace "$ws" \
            --max-tokens 2000 --read-only --json &
        pids+=("$!")
    done
    wait "${pids[@]}"

    capture ask ask "$ASK_QUESTION" --workspace "$ws" --json
    capture unrelated search "$UNRELATED_QUERY" --workspace "$ws" --json

    # The bd-3h6bz loop: failure evidence -> validated rule -> pack.
    capture failure_memory remember "$FAILURE_MEMORY" --workspace "$ws" \
        --level episodic --kind failure --json
    local failure_id
    failure_id="$(jq -r '.data.memoryId // empty' "$CAP/failure_memory.json" 2>/dev/null)"
    capture rule_add rule add "$RULE_TEXT" --maturity validated \
        --source-memory "${failure_id:-missing-memory-id}" --workspace "$ws" --json
    capture rule_search search "$RULE_SEARCH_QUERY" --workspace "$ws" --json
    capture rule_pack pack "$RULE_PACK_QUERY" --workspace "$ws" --max-tokens 2000 --json

    capture model_missing search "$PACK_QUERY" \
        --workspace "$ws" --json

    # The learn loop through the public CLI, after every earlier check so its
    # memories cannot perturb them: repeated failure evidence -> journal
    # distill -> curation candidate -> validate -> apply -> a LATER read-only
    # pack carries the learned memory.
    for n in 1 2 3; do
        capture "journal_$n" journal append "$LEARN_TEXT" --workspace "$ws" \
            --source manual --cmd "$LEARN_CMD" --exit-code 101 \
            --stderr-tail "$LEARN_STDERR" --session probe-learn --json
    done
    capture distill journal distill --workspace "$ws" --session probe-learn --apply --json
    local candidate
    candidate="$(jq -r '.data.applied.candidateIds[0] // empty' "$CAP/distill.json" 2>/dev/null)"
    capture curate_validate curate validate "${candidate:-missing-candidate}" --workspace "$ws" --json
    capture curate_apply curate apply "${candidate:-missing-candidate}" --workspace "$ws" --json
    capture learn_pack pack "$LEARN_PACK_QUERY" --workspace "$ws" --max-tokens 2000 \
        --read-only --json

    # Concurrent writers: simultaneous remembers against one workspace while
    # read-only packs run; every write must land with its own id.
    local wpids=() k
    for k in $(seq 1 "$CONCURRENT_WRITERS"); do
        capture "cwrite_$k" remember "Concurrent probe lesson $k: keep release probes isolated." \
            --workspace "$ws" --level procedural --kind rule --json &
        wpids+=("$!")
    done
    for k in 1 2 3; do
        capture "cwrite_pack_$k" pack "$PACK_QUERY" --workspace "$ws" --max-tokens 2000 \
            --read-only --json &
        wpids+=("$!")
    done
    wait "${wpids[@]}"
    capture cwrite_list memory list --workspace "$ws" --limit 200 --json

    # The Python runner starts with its own private HOME and XDG tree.
    # Supply the cache explicitly. Never fall back to the caller's model.
    local model_args=()
    if [ -d "$XDG_DATA_HOME/ee/models/potion-multilingual-128M" ]; then
        model_args=(--model-cache "$XDG_DATA_HOME/ee/models")
    fi
    python3 -BI "$SCRIPT_DIR/lib/release_pack_determinism.py" capture \
        --binary "$EE_BIN" --work "$WORK/near-tie" --captures "$CAP/near-tie" \
        "${model_args[@]+"${model_args[@]}"}" \
        >"$CAP/near-tie.result.json" 2>"$CAP/near-tie.stderr"
}

# --------------------------------------------------------------------------
# Grading. Reads only $CAP. Every check emits exactly one row.
# --------------------------------------------------------------------------
ROWS=""

row() {
    local id="$1" kind="$2" expected="$3" observed="$4" pass="$5"
    local one
    # A malformed field may itself contain a newline or another control
    # character. The failure must still be a readable JSON result.
    one="$(jq -cn --arg id "$id" --arg kind "$kind" --arg expected "$expected" \
        --arg observed "$observed" --argjson pass "$pass" \
        '{id:$id, kind:$kind, expected:$expected, observed:$observed, pass:$pass}')" ||
        die_env "could not encode check $id"
    ROWS="${ROWS}${one}"$'\n'
}

# Only the named field of one response counts. Compact JSON may contain
# identical field names in debug metadata or excluded candidates.
q_into() {
    local _var="$1" name="$2" filter="$3" _jq_val=""
    printf -v "$_var" '%s' ""
    [ -f "$CAP/$name.json" ] && [ ! -L "$CAP/$name.json" ] || return 0
    # Command substitution strips trailing newlines and Bash cannot store
    # NUL. Keep malformed strings quoted so they cannot match a valid ID.
    _jq_val="$(jq -rs "select(length == 1) | .[0] | ($filter)"'
        | if type == "string" and test("[\u0000-\u001f]") then tojson else . end' \
        "$CAP/$name.json" 2>/dev/null)" || return 0
    printf -v "$_var" '%s' "$_jq_val"
}

capture_line() {
    local value=""
    # Read through EOF. A NUL, missing newline or second record means
    # this is not the single line written by capture.
    [ -f "$1" ] && [ ! -L "$1" ] || return 1
    if IFS= read -r -d '' value <"$1"; then return 1; fi
    [[ "$value" == *$'\n' ]] || return 1
    value="${value%$'\n'}"
    [[ -n "$value" && "$value" != *$'\n'* ]] || return 1
    printf '%s' "$value"
}

exit_into() {
    local _var="$1" _name="$2" _v="missing"
    if [ -e "$CAP/$_name.exit" ] || [ -L "$CAP/$_name.exit" ]; then
        _v="$(capture_line "$CAP/$_name.exit")" || _v=invalid
    fi
    printf -v "$_var" '%s' "$_v"
}

ok_response() {
    local ex=""
    exit_into ex "$1"
    [ "$ex" = "0" ] && [[ " $valid_responses " == *" $1 "* ]]
}

codes_into() {
    # Preserve [] as evidence of a clean response. Empty output instead
    # means the codes could not be read and cannot establish freshness.
    q_into "$1" "$2" '[.degraded, .data.degraded] | map(select(. != null))
        | select(all(.[]; type == "array")) | [ .[][] | .code ]
        | select(all(.[]; type == "string" and test("^[A-Za-z0-9_.-]+\\z"))) | unique | tojson'
}

capture_summary() {
    # Parse the envelopes once with the staging verifier's strict decoder.
    # jq alone would silently accept a second, contradictory success field.
    # Compare structured selections with the pack consumer's identity rules.
    python3 -IBS - "$SCRIPT_DIR" "$CAP" "$PARALLEL_SEARCHES" "$PARALLEL_PACKS" <<'PY'
import math
from pathlib import Path
import re
import sys

sys.path.insert(0, sys.argv[1])
from agent_consume_pack import item_identity, valid_identifier
from lib.release_pack_determinism import evidence_json

root = Path(sys.argv[2])
responses = {}
for path in root.glob("*.json"):
    if not re.fullmatch("[a-z0-9_]+", path.stem) or path.is_symlink() or not path.is_file():
        continue
    if not path.with_suffix(".exit").is_file():
        continue
    try:
        doc = evidence_json(path.read_bytes())
    except (OSError, ValueError, RecursionError):
        continue
    if (isinstance(doc, dict) and doc.get("schema") == "ee.response.v2"
            and doc.get("success") is True and isinstance(doc.get("data"), dict)):
        responses[path.stem] = doc["data"]

def signature(name):
    try:
        data = responses[name]
        if name in ("search", "rule_search") or name.startswith("parallel_search_"):
            hits = data["results"]
            if (not isinstance(hits, list) or not hits
                    or type(data["resultCount"]) is not int or data["resultCount"] != len(hits)):
                return None
            result = []
            for hit in hits:
                key, score = hit["docId"], hit["score"]
                if not valid_identifier(key) or type(score) not in (int, float) or not math.isfinite(score):
                    return None
                result.append((key, score))
            return tuple(result)
        pack = data["pack"]
        items, digest = pack["items"], pack["hash"]
        if not isinstance(items, list) or not items or not re.fullmatch(r"blake3:[0-9a-f]{64}", digest):
            return None
        ids = tuple(item_identity(item) if isinstance(item, dict) else None for item in items)
        # Both pack modes use PACK_QUERY. Agreement on six identical
        # misses is still a failure to retrieve the direct hit.
        if name == "pack" or name.startswith("parallel_pack_"):
            if responses.get("remember_1", {}).get("memoryId") not in ids:
                return None
        return (digest, ids) if all(ids) else None
    except (OSError, ValueError, KeyError, TypeError, OverflowError, RecursionError):
        return None

def distinct(prefix, count):
    values = {signature(f"{prefix}_{i}") for i in range(1, int(count) + 1)}
    return 0 if None in values else len(values)

# Single-run retrieval must meet the same shape requirements as the
# concurrent runs.
for name in ("search", "rule_search", "rule_pack"):
    if not signature(name):
        responses.pop(name, None)
pack = signature("pack")
if not pack:
    responses.pop("pack", None)
print(len(pack[1]) if pack else 0, distinct("parallel_search", sys.argv[3]),
      distinct("parallel_pack", sys.argv[4]), *sorted(responses))
PY
}

grade() {
    ROWS=""
    local top="" pack_items="" distinct pdistinct summary valid_responses=""
    summary="$(capture_summary)" || die_env "cannot read captured responses"
    read -r pack_items distinct pdistinct valid_responses <<<"$summary" || die_env "cannot read capture summary"
    local first_id="" rule_id="" backend="" neural_pass="false"
    q_into first_id remember_1 '.data.memoryId | strings | select(test("^mem_[A-Za-z0-9_]+$"))'
    q_into rule_id rule_add '.data.ruleId | strings | select(test("^rule_[A-Za-z0-9_]+$"))'

    # PRECONDITION: the default neural configuration is what was calibrated.
    q_into backend search '.data.embed_backend // empty'
    [ "$backend" = "neural_local" ] && neural_pass="true"
    row neural_backend_active precondition "search embed_backend == neural_local" \
        "embed_backend=${backend:-<absent>}" "$neural_pass"

    # 1. Walking skeleton.
    local failed_steps="" step ex_val=""
    for step in init remember_1 remember_2 remember_3 remember_4 remember_5 \
        remember_6 remember_7 remember_8 index_rebuild search pack why status \
        index_status doctor; do
        if ! ok_response "$step"; then
            exit_into ex_val "$step"
            failed_steps="${failed_steps}${step}(exit=${ex_val}) "
        fi
    done
    q_into top search '.data.results[0].docId // empty'
    local skeleton_pass=false
    if [ -z "$failed_steps" ] && [ -n "$first_id" ] && [ "$top" = "$first_id" ] &&
        [ "${pack_items:-0}" -ge 1 ] 2>/dev/null; then
        skeleton_pass=true
    fi
    row walking_skeleton check \
        "16 steps exit 0 with ee.response.v2; search ranks the first memory first and pack includes it" \
        "failed=[${failed_steps% }] top=${top:-<none>} first=${first_id:-<none>} packItems=${pack_items:-<none>}" \
        "$skeleton_pass"

    # 2. Parallel searches agree on order and score.
    local n search_ok=true s_failed="" err_code=""
    for ((n = 1; n <= PARALLEL_SEARCHES; n++)); do
        if ! ok_response "parallel_search_$n"; then
            search_ok=false
            exit_into ex_val "parallel_search_$n"
            q_into err_code "parallel_search_$n" '.error.code // empty'
            s_failed="${s_failed}$n:exit=${ex_val}:${err_code} "
        fi
    done
    [ "$distinct" -eq 1 ] || search_ok=false
    row search_deterministic_parallel check \
        "$PARALLEL_SEARCHES parallel identical searches return one non-empty ordered id+score list" \
        "distinctResultLists=$distinct failed=[${s_failed% }]" "$search_ok"

    # 3. Parallel read-only packs agree on hash and items.
    local pack_ok=true p_failed=""
    for ((n = 1; n <= PARALLEL_PACKS; n++)); do
        if ! ok_response "parallel_pack_$n"; then
            pack_ok=false
            exit_into ex_val "parallel_pack_$n"
            q_into err_code "parallel_pack_$n" '.error.code // empty'
            p_failed="${p_failed}$n:exit=${ex_val}:${err_code} "
        fi
    done
    [ "$pdistinct" -eq 1 ] || pack_ok=false
    row pack_deterministic_parallel check \
        "$PARALLEL_PACKS parallel --read-only packs recall the first memory with identical hashes and ordered items" \
        "distinctHashItemSets=$pdistinct failed=[${p_failed% }]" "$pack_ok"

    # 4. Ask answers a direct hit and cites it.
    local abstained="" cited="" ask_ok=false
    q_into abstained ask '.data.abstained | tojson'
    q_into cited ask '[.data.citations[]?.memoryId] | tojson'
    if ok_response ask && [ "$abstained" = "false" ] && [ -n "$first_id" ] &&
        jq -e --arg id "$first_id" '(.data.citations | type == "array") and
            any(.data.citations[]; .memoryId == $id)' "$CAP/ask.json" >/dev/null 2>&1; then
        ask_ok=true
    fi
    row ask_direct_hit check \
        "ask does not abstain and cites the first remembered memory" \
        "abstained=${abstained:-<absent>} citations=${cited:-<absent>}" "$ask_ok"

    # 5. The validated rule is searchable (shipped-good in v0.15.2).
    local rule_top="" rule_search_ok=false
    q_into rule_top rule_search '.data.results[0].docId // empty'
    if ok_response rule_add && ok_response rule_search && [ -n "$rule_id" ] &&
        [ "$rule_top" = "$rule_id" ]; then
        rule_search_ok=true
    fi
    row rule_searchable check \
        "rule add --source-memory succeeds and the rule is the top search hit" \
        "rule=${rule_id:-<none>} top=${rule_top:-<none>}" "$rule_search_ok"

    # 6. The failure and its promoted rule must both be present. Native
    # rules carry a distinct identity and cite their source memory by URI.
    local matched=0 rule_pack_ok=false failure_id="" rp_items=""
    q_into failure_id failure_memory '.data.memoryId | strings | select(test("^mem_[A-Za-z0-9_]+$"))'
    q_into rp_items rule_pack '(.data.pack.items // []) | length'
    if ok_response failure_memory && ok_response rule_add && ok_response rule_pack &&
        [ -n "$failure_id" ] && [ -n "$rule_id" ] &&
        jq -e --arg m "$failure_id" '.data.sourceMemoryIds == [$m]' \
            "$CAP/rule_add.json" >/dev/null 2>&1; then
        matched="$(jq -r --arg r "$rule_id" --arg m "$failure_id" --arg t "$RULE_TEXT" '
            ("(^|[^A-Za-z0-9_])" + $r + "($|[^A-Za-z0-9_])") as $tok
            | .data.pack.items as $items
            | select($items | type == "array")
            | select(any($items[]; .section == "failures" and .memoryId == $m))
            | [$items[]
                | select(.section == "procedural_rules" and .content == $t)
                | select(if has("entityKind") or has("ruleId") then
                    .entityKind == "rule" and .ruleId == $r and (has("memoryId") | not)
                    and any(.provenance[]?; .scheme == "ee" and .uri == ("ee://rule/" + $r))
                    and any(.provenance[]?; .scheme == "ee" and .uri == ("ee://memory/" + $m))
                  else .memoryId == $m end)
                | select(any((.provenance[]?.note), .why; type == "string" and test($tok)))]
            | length' "$CAP/rule_pack.json" 2>/dev/null)" || matched=0
        if [ "$matched" = 1 ]; then rule_pack_ok=true; fi
    fi
    row rule_packs_beside_source check \
        "the source failure and exactly one linked procedural rule appear together" \
        "rule=${rule_id:-<none>} source=${failure_id:-<none>} matchingItems=${matched:-0} packItems=${rp_items}" \
        "$rule_pack_ok"

    # 7. An unrelated query abstains instead of admitting everything.
    local count="" codes="" unrelated_ok=false
    q_into count unrelated '.data | select((.results | type) == "array" and .resultCount == (.results | length)) | .resultCount'
    codes_into codes unrelated
    if ok_response unrelated && [ -n "$count" ] && [ -n "$codes" ]; then
        if [ "${count:-x}" = "0" ]; then
            unrelated_ok=true
        else
            case "$codes" in
                *'"no_relevant_results"'* | *'"weak_query_recall"'*) unrelated_ok=true ;;
            esac
        fi
    fi
    row unrelated_query_abstains check \
        "unrelated query returns 0 results or emits no_relevant_results / weak_query_recall" \
        "resultCount=${count:-<absent>} degraded=${codes:-<invalid>}" "$unrelated_ok"

    # 8. status and doctor agree on whether the store is healthy.
    local s_overall="" d_posture="" agree=false
    q_into s_overall status '.data.posture.overall | strings'
    q_into d_posture doctor '.data.posture | strings'
    if ok_response status && ok_response doctor && [ -n "$s_overall" ] && [ -n "$d_posture" ]; then
        if { [ "$s_overall" = "ok" ] && [ "$d_posture" = "ok" ]; } ||
            { [ "$s_overall" != "ok" ] && [ "$d_posture" != "ok" ]; }; then
            agree=true
        fi
    fi
    row status_doctor_agree check \
        "status posture.overall is ok exactly when doctor posture is ok" \
        "status=${s_overall:-<absent>} doctor=${d_posture:-<absent>}" "$agree"

    # 9. A missing model degrades honestly.
    local mm_backend="" mm_codes="" mm_ok=false
    q_into mm_backend model_missing '.data.embed_backend // empty'
    codes_into mm_codes model_missing
    if ok_response model_missing && [ "$mm_backend" = "hash_fallback" ]; then
        case "$mm_codes" in *'"embed_model_unavailable"'*) mm_ok=true ;; esac
    fi
    row model_missing_fallback check \
        "EE_EMBED_MODEL_DIR=/nonexistent yields hash_fallback plus embed_model_unavailable" \
        "embed_backend=${mm_backend:-<absent>} degraded=${mm_codes:-<invalid>}" "$mm_ok"

    # 10. The model receipt is fresh after the documented re-mint, so the other
    # rows ran on the path users run, not a re-hash-every-process path. A
    # fetch that was attempted must succeed; status must be a real response.
    local fetch_ok=true st_codes="" mf_exit="" receipt_ok=false
    for step in exit json stderr; do
        if [ -e "$CAP/model_fetch.$step" ] || [ -L "$CAP/model_fetch.$step" ]; then
            ok_response model_fetch || fetch_ok=false
            break
        fi
    done
    codes_into st_codes status
    exit_into mf_exit model_fetch
    if $fetch_ok && ok_response status && [ -n "$st_codes" ] && [[ "$st_codes" != *'"embed_model_receipt_stale"'* ]]; then
        receipt_ok=true
    fi
    row model_receipt_fresh check \
        "model fetch (when a model is present) succeeds and status carries no embed_model_receipt_stale" \
        "modelFetch=${mf_exit} status.degraded=${st_codes:-<invalid>}" "$receipt_ok"

    # 11. The learn loop: evidence becomes a memory that a later pack uses.
    local candidate="" learned="" learn_hits=0 learn_ok=false failed_learn=""
    for step in journal_1 journal_2 journal_3 distill curate_validate curate_apply learn_pack; do
        if ! ok_response "$step"; then
            exit_into ex_val "$step"
            failed_learn="${failed_learn}${step}(exit=${ex_val}) "
        fi
    done
    q_into candidate distill '.data.applied.candidateIds[0] | strings | select(test("^curate_[A-Za-z0-9_]+\\z"))'
    q_into learned curate_apply '.data.application.createdMemoryId | strings | select(test("^mem_[A-Za-z0-9_]+\\z"))'
    if [ -z "$failed_learn" ] && [ -n "$candidate" ] && [ -n "$learned" ] &&
        jq -e --arg id "$candidate" '.data | .candidateId == $id and .validation.status == "passed"' \
            "$CAP/curate_validate.json" >/dev/null 2>&1 &&
        jq -e --arg id "$candidate" '.data | .candidateId == $id and .durableMutation == true and .application.status == "applied"' \
            "$CAP/curate_apply.json" >/dev/null 2>&1 &&
        jq -e --arg id "$learned" \
            '(.data.pack.items | type == "array") and any(.data.pack.items[]; .memoryId == $id)' \
            "$CAP/learn_pack.json" >/dev/null 2>&1; then
        learn_hits=1
        learn_ok=true
    fi
    row learn_loop_applies check \
        "3 journal failures -> distill --apply -> curate validate+apply creates a memory that a later read-only pack carries" \
        "failed=[${failed_learn% }] candidate=${candidate:-<none>} learned=${learned:-<none>} linked=$learn_hits" "$learn_ok"

    # 12. Concurrent writers: every simultaneous remember lands, with its own id.
    local ids="" id="" w_failed="" w_distinct=0 w_listed=0 w_ok=false list_ok=false k
    ok_response cwrite_list && list_ok=true
    for ((k = 1; k <= CONCURRENT_WRITERS; k++)); do
        if ok_response "cwrite_$k"; then
            q_into id "cwrite_$k" '.data.memoryId | strings | select(test("^mem_[A-Za-z0-9_]+\\z"))'
            case " $ids " in *" $id "*) ;; *) [ -n "$id" ] && ids="$ids $id" && w_distinct=$((w_distinct + 1)) ;; esac
            if $list_ok && [ -n "$id" ] && jq -e --arg id "$id" \
                '(.data.memories | type == "array") and any(.data.memories[]; .id == $id)' \
                "$CAP/cwrite_list.json" >/dev/null 2>&1; then
                w_listed=$((w_listed + 1))
            fi
        else
            exit_into ex_val "cwrite_$k"
            w_failed="${w_failed}cwrite_$k(exit=${ex_val}) "
        fi
    done
    for k in 1 2 3; do
        if ! ok_response "cwrite_pack_$k"; then
            exit_into ex_val "cwrite_pack_$k"
            w_failed="${w_failed}cwrite_pack_$k(exit=${ex_val}) "
        fi
    done
    if [ -z "$w_failed" ] && [ "$w_distinct" -eq "$CONCURRENT_WRITERS" ] &&
        [ "$w_listed" -eq "$CONCURRENT_WRITERS" ]; then
        w_ok=true
    fi
    row concurrent_writes_intact check \
        "$CONCURRENT_WRITERS simultaneous remembers (with 3 read-only packs running) all succeed with distinct ids, all listed afterwards" \
        "failed=[${w_failed% }] distinctIds=$w_distinct listed=$w_listed" "$w_ok"

    # 13. Target triple binding (when --expected-target is supplied or inferred
    # from ee-<target>.tar.*): one target's capture cannot stand in for another's.
    local want_target="${EXPECTED_TARGET:-}" captured_target="" target_valid=true
    if [ -e "$CAP/expected_target" ] || [ -L "$CAP/expected_target" ]; then
        captured_target="$(capture_line "$CAP/expected_target")" || target_valid=false
        if [ -z "$want_target" ]; then want_target="$captured_target"; fi
        if [ "$want_target" != "$captured_target" ]; then target_valid=false; fi
    fi
    if ! $target_valid || [ -n "$want_target" ] || [ "$PACK_STAGE_REQUIRED" = 1 ]; then
        local got_target="" target_ok=false
        q_into got_target version '.data.build.targetTriple // empty'
        if $target_valid && [ -n "$want_target" ] && ok_response version && [ "$got_target" = "$want_target" ]; then
            target_ok=true
        fi
        row target_triple_matches check \
            "binary self-reported targetTriple matches archive target $want_target" \
            "targetTriple=${got_target:-<absent>} expected=$want_target" "$target_ok"
    fi

    if [ "$PACK_STAGE_REQUIRED" = 1 ] || [ -d "$CAP/near-tie" ]; then
        local near_tie="" near_tie_ok=false commit=""
        q_into commit version '.data.source.gitCommit // empty'
        if ! near_tie="$(python3 -BI "$SCRIPT_DIR/lib/release_pack_determinism.py" grade \
            --captures "$CAP/near-tie")"; then
            near_tie="${near_tie:-missing or invalid near-tie captures}"
        elif ! [[ "$commit" =~ ^[0-9a-f]{40}$ ]]; then
            near_tie="missing or invalid binary gitCommit for near-tie comparison"
        elif ! [[ "$BINARY_SHA" =~ ^[0-9a-f]{64}$ ]]; then
            near_tie="missing or invalid binary digest for near-tie comparison"
        elif ! ok_response version || ! jq -e --arg commit "$commit" --arg sha "$BINARY_SHA" \
                --slurpfile version "$CAP/version.json" '
                $version[0].data as $v | .sourceCommit == $commit and .binarySha256 == $sha
                and .version == $v.version and .targetTriple == $v.build.targetTriple
                and .gitDirty == false and $v.source.gitDirty == false' <<<"$near_tie" >/dev/null; then
            near_tie="near-tie captures require the same clean binary, version, commit and target"
        elif jq -e '.pass == true' <<<"$near_tie" >/dev/null; then
            near_tie_ok=true
        fi
        row pack_near_tie_determinism check \
            "12 live and 12 fixed packs per mode preserve decisions and durable state for the same commit and binary" \
            "${near_tie:-<missing pack stage>}" "$near_tie_ok"
    fi
}

# Assemble the verdict object from ROWS. Precondition false -> incomplete.
verdict_json() {
    local archive_src="$1" archive_sha="$2" version_data=""
    q_into version_data version '.data | objects | {version, gitCommit:.source.gitCommit,
        gitTag:.source.gitTag, gitDirty:.source.gitDirty, targetTriple:.build.targetTriple} | tojson'
    [ -n "$version_data" ] || version_data='{}'
    printf '%s' "$ROWS" | jq -cs \
        --arg schema "$SCHEMA" --arg src "$archive_src" --arg sha "$archive_sha" \
        --arg binary_sha "$BINARY_SHA" --argjson v "$version_data" '
        (map(select(.kind == "precondition" and .pass == false)) | length) as $pre
        | (map(select(.kind == "check" and .pass == false)) | map(.id)) as $failed
        | {
            schema: $schema,
            archive: {source: $src, sha256: $sha},
            binary: {
              version: ($v.version // null),
              gitCommit: $v.gitCommit,
              gitTag: $v.gitTag,
              gitDirty: $v.gitDirty,
              sha256: (if $binary_sha == "" then null else $binary_sha end),
              targetTriple: $v.targetTriple
            },
            verdict: (if $pre > 0 then "incomplete"
                      elif ($failed | length) > 0 then "fail" else "pass" end),
            failed: $failed,
            checks: .
          } + (if any(.[]; .id == "pack_near_tie_determinism") then {
            inventory: "ee.native_release_checks.v1"
          } else {} end)'
}

print_human() {
    printf '%s' "$1" | jq -r '
        "release probe: \(.verdict)  ee \(.binary.version // "?") gitCommit=\(.binary.gitCommit // "?")",
        "archive sha256: \(.archive.sha256)",
        (.checks[] | "  \(if .pass then "PASS" else "FAIL" end)  \(.id)  [\(.kind)]  observed: \(.observed)")'
}

emit() {
    local verdict_obj="$1" verdict
    verdict="$(printf '%s' "$verdict_obj" | jq -er .verdict)" || die_env "cannot read probe verdict"
    if [ "$verdict" = "pass" ]; then
        # Live generation and staging must accept the exact same inventory.
        # Retain a fresh copy before publishing any local pass receipt.
        python3 -B -I -c '
import pathlib, shutil, sys
sys.path.insert(0, sys.argv[1])
from emit_proof_capsule import validate_native_probe
from release_pack_determinism import capture_path
try:
    data = sys.stdin.buffer.read()
    captures = pathlib.Path(sys.argv[2])
    _, digest = validate_native_probe(data, captures)
    if sys.argv[3]:
        output = pathlib.Path(sys.argv[3])
        if output.is_symlink() or output.exists():
            raise ValueError("choose a new output path for native evidence")
        output = capture_path(output)
        staged = output.with_suffix(".near-tie")
        if output.parent.is_relative_to(captures.parent.resolve()):
            raise ValueError("choose an output outside the capture directory")
        if output == staged:
            raise ValueError("choose a new output path for native evidence")
        shutil.copytree(captures, staged, symlinks=True)
        if validate_native_probe(data, staged)[1] != digest:
            raise ValueError("staged captures differ from source")
        with output.open("xb") as receipt:
            receipt.write(data)
except (OSError, ValueError) as error:
    sys.exit(f"release_binary_probe: {error}")
' "$SCRIPT_DIR/lib" "$CAP/near-tie" "$OUTPUT_FILE" <<<"$verdict_obj" ||
            die_env "native evidence incomplete or output already staged"
    fi
    if [ "$JSON" = 1 ]; then
        printf '%s\n' "$verdict_obj"
    else
        print_human "$verdict_obj"
    fi
    case "$verdict" in
        pass) exit 0 ;;
        fail) exit 1 ;;
        *) exit 3 ;;
    esac
}

# --------------------------------------------------------------------------
# Self-test: build one captured world where every check passes, then break
# each check in turn and prove that exactly that check fails. Also prove the
# empty world and a false precondition cannot read as a pass, and that a
# checksum mismatch refuses to execute.
# --------------------------------------------------------------------------
fixture_ok() {
    local d="$1" i
    mkdir -p "$d"
    local mem='mem_FIRST' rule='rule_R1'
    resp() { printf '{"schema":"ee.response.v2","success":true,"data":%s,"degraded":[]}\n' "$1"; }
    for f in init index_rebuild why index_status model_fetch; do resp '{}' >"$d/$f.json"; done
    for i in 1 2 3 4 5 6 7 8; do resp "{\"memoryId\":\"mem_$i\"}" >"$d/remember_$i.json"; done
    resp "{\"memoryId\":\"$mem\"}" >"$d/remember_1.json"
    resp '{"version":"9.9.9","source":{"gitCommit":"abc","gitTag":"v9.9.9","gitDirty":false},"build":{"targetTriple":"t"}}' >"$d/version.json"
    resp "{\"embed_backend\":\"neural_local\",\"resultCount\":2,\"results\":[{\"docId\":\"$mem\",\"score\":0.5},{\"docId\":\"mem_2\",\"score\":0.4}]}" >"$d/search.json"
    resp '{"pack":{"hash":"blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","items":[{"memoryId":"mem_FIRST"}]}}' >"$d/pack.json"
    for ((i = 1; i <= PARALLEL_SEARCHES; i++)); do cp "$d/search.json" "$d/parallel_search_$i.json"; done
    for ((i = 1; i <= PARALLEL_PACKS; i++)); do cp "$d/pack.json" "$d/parallel_pack_$i.json"; done
    resp "{\"abstained\":false,\"citations\":[{\"memoryId\":\"$mem\"}]}" >"$d/ask.json"
    resp '{"resultCount":0,"results":[]}' >"$d/unrelated.json"
    resp '{"memoryId":"mem_FAIL"}' >"$d/failure_memory.json"
    resp "{\"ruleId\":\"$rule\",\"sourceMemoryIds\":[\"mem_FAIL\"]}" >"$d/rule_add.json"
    resp "{\"resultCount\":1,\"results\":[{\"docId\":\"$rule\",\"score\":0.9}]}" >"$d/rule_search.json"
    # Memory-backed rule fixture. The native rule case below carries a
    # separate ruleId with two independently checked provenance URIs.
    jq -cn --arg rule "$rule" --arg text "$RULE_TEXT" '{schema:"ee.response.v2", success:true, degraded:[],
        data:{pack:{hash:("blake3:" + ("a"*64)), items:[
            {section:"failures", memoryId:"mem_FAIL", content:"Release tagging failed."},
            {section:"procedural_rules", memoryId:"mem_FAIL", content:$text,
             provenance:[{note:"Memory mem_FAIL selected for context pack"},
                         {note:("Promoted procedural rule " + $rule)}],
             why:("matched; via applied procedural rule " + $rule + " (bd-3h6bz)")}]}}}' >"$d/rule_pack.json"
    resp '{"posture":{"overall":"ok"}}' >"$d/status.json"
    resp '{"posture":"ok","healthy":true}' >"$d/doctor.json"
    jq -cn '{schema:"ee.response.v2", success:true, data:{embed_backend:"hash_fallback"}, degraded:[{code:"embed_model_unavailable"}]}' >"$d/model_missing.json"
    for i in 1 2 3; do resp '{}' >"$d/journal_$i.json"; done
    resp '{"applied":{"candidateIds":["curate_1"]}}' >"$d/distill.json"
    resp '{"candidateId":"curate_1","validation":{"status":"passed"}}' >"$d/curate_validate.json"
    resp '{"candidateId":"curate_1","durableMutation":true,"application":{"status":"applied","createdMemoryId":"mem_LEARNED"}}' >"$d/curate_apply.json"
    resp '{"pack":{"hash":"blake3:l","items":[{"memoryId":"mem_LEARNED"},{"memoryId":"mem_FIRST"}]}}' >"$d/learn_pack.json"
    for i in $(seq 1 "$CONCURRENT_WRITERS"); do resp "{\"memoryId\":\"mem_C$i\"}" >"$d/cwrite_$i.json"; done
    for i in 1 2 3; do cp "$d/pack.json" "$d/cwrite_pack_$i.json"; done
    resp "{\"memories\":[$(for i in $(seq 1 "$CONCURRENT_WRITERS"); do printf '{"id":"mem_C%s"},' "$i"; done){\"id\":\"mem_FIRST\"}]}" >"$d/cwrite_list.json"
    for f in "$d"/*.json; do printf '0\n' >"${f%.json}.exit"; done
}

# mutate <dir> <file-stem> <jq filter>
mutate() {
    DIRTY_FILES+=("$2.json")
    local tmp="$1/$2.json.tmp"
    jq -c "$3" "$1/$2.json" >"$tmp" && mv "$tmp" "$1/$2.json"
}

self_test() {
    need jq
    # Only the small, single-check fixtures omit native evidence. The
    # separate CLI processes below always grade the full native inventory.
    local PACK_STAGE_REQUIRED=0
    local root failures=0 tmp_base="${TMPDIR:-/tmp}"
    if [[ "$(uname -s 2>/dev/null || true)" == Darwin && "$tmp_base" == /Volumes/* && -d /private/tmp ]]; then
        tmp_base="/private/tmp"
    fi
    root="$(mktemp -d "${tmp_base}/ee-release-probe-selftest.XXXXXX")" || die_env "cannot create self-test directory"
    printf 'release_binary_probe self-test workdir: %s\n' "$root" >&2
    fixture_ok "$root/_template"
    cp -R "$root/_template" "$root/work"
    DIRTY_FILES=()

    expect() {
        # expect <label> <dir> <expected verdict> <expected failed ids csv>
        local label="$1" dir="$2" want_verdict="$3" want_failed="$4" got
        CAP="$dir"
        grade
        got="$(verdict_json fixture 0 | jq -r '.verdict + " " + (.failed | join(","))')"
        if [ "$got" = "$want_verdict $want_failed" ]; then
            printf '  ok    %-40s -> %s\n' "$label" "$got" >&2
        else
            printf '  FAIL  %-40s -> got [%s] want [%s %s]\n' "$label" "$got" "$want_verdict" "$want_failed" >&2
            failures=$((failures + 1))
        fi
        if [ "$dir" = "$root/work" ]; then
            local df ex_v
            for df in "${DIRTY_FILES[@]+"${DIRTY_FILES[@]}"}"; do
                cp "$root/_template/$df" "$root/work/$df"
            done
            DIRTY_FILES=()
            for df in index_status.exit doctor.exit rule_add.exit model_fetch.exit distill.exit cwrite_4.exit cwrite_pack_2.exit; do
                IFS= read -r ex_v <"$root/work/$df" || true
                if [ "$ex_v" != "0" ]; then
                    printf '0\n' >"$root/work/$df"
                fi
            done
        fi
    }
    case_dir() {
        case "$1" in
            empty_world | skeleton_top | no_model_no_fetch | rel_cap | target_match | target_mismatch | \
            repeated_exit | bad_search | bad_items | typed_packs | native_rule | missing_fetch_exit | duplicate_fields)
                local d="$root/$1"
                cp -R "$root/_template" "$d"
                printf '%s' "$d"
                ;;
            *)
                printf '%s' "$root/work"
                ;;
        esac
    }

    local d
    d="$(case_dir good)"; expect "all checks pass" "$d" pass ""
    local missing_pack_stage="$root/missing-pack-stage"
    cp -R "$root/_template" "$missing_pack_stage"
    mkdir "$missing_pack_stage/near-tie"
    printf 't\n' >"$missing_pack_stage/expected_target"
    expect "near-tie stage without captures fails" "$missing_pack_stage" fail "pack_near_tie_determinism"
    # Count the actual shell rows, including the failed stage. A producer
    # with a renamed check cannot silently diverge from the native verifier.
    if verdict_json fixture 0 | python3 -B -I -c '
import json, sys
sys.path.insert(0, sys.argv[1])
from emit_proof_capsule import NATIVE_INVENTORY, RELEASE_PROBE_CHECKS
probe = json.load(sys.stdin)
rows = probe["checks"]
sys.exit(0 if probe["inventory"] == NATIVE_INVENTORY
         and len(rows) == 15
         and {r["id"]: r["kind"] for r in rows} == RELEASE_PROBE_CHECKS else 1)
' "$SCRIPT_DIR/lib"; then
        printf '  ok    native 15-check inventory matches verifier\n' >&2
    else
        printf '  FAIL  native 15-check inventory differs from verifier\n' >&2
        failures=$((failures + 1))
    fi

    d="$(case_dir empty_world)"; command find "$d" -name '*.json' -exec sh -c ': >"$1"' _ {} \;
    expect "empty captures cannot pass" "$d" incomplete \
        "walking_skeleton,search_deterministic_parallel,pack_deterministic_parallel,ask_direct_hit,rule_searchable,rule_packs_beside_source,unrelated_query_abstains,status_doctor_agree,model_missing_fallback,model_receipt_fresh,learn_loop_applies,concurrent_writes_intact"

    d="$(case_dir hash_backend)"; mutate "$d" search '.data.embed_backend = "hash_fallback"'
    expect "non-neural backend is incomplete" "$d" incomplete ""

    d="$(case_dir malformed_backend)"; mutate "$d" search '.data.embed_backend = "bad\nvalue"'
    expect "control character in observed value" "$d" incomplete ""

    d="$(case_dir backend_suffix)"; mutate "$d" search '.data.embed_backend = "neural_local\n"'
    expect "trailing newline in backend name" "$d" incomplete ""

    d="$(case_dir duplicate_fields)"
    printf '%s\n' '{"schema":"ee.response.v2","success":false,"success":true,"data":{}}' >"$d/init.json"
    expect "conflicting success fields" "$d" fail "walking_skeleton"

    d="$(case_dir nested_backend)"; mutate "$d" search 'del(.data.embed_backend) | .debug.embed_backend = "neural_local"'
    expect "nested backend cannot satisfy precondition" "$d" incomplete ""

    d="$(case_dir nested_success)"; mutate "$d" init '.success = false | .data.success = true'
    expect "nested success cannot mask failure" "$d" fail "walking_skeleton"

    d="$(case_dir skeleton_exit)"; printf '1\n' >"$d/index_status.exit"
    expect "a skeleton step exiting 1" "$d" fail "walking_skeleton"

    d="$(case_dir repeated_exit)"; printf '0\n1\n' >"$d/index_status.exit"
    expect "two exit records for one command" "$d" fail "walking_skeleton"

    d="$(case_dir empty_item)"; mutate "$d" pack '.data.pack.items = [null]'
    expect "a null item cannot establish recall" "$d" fail "walking_skeleton"

    d="$(case_dir unrelated_item)"; mutate "$d" pack '.data.pack.items[0].memoryId = "mem_OTHER"'
    expect "pack contains only a different memory" "$d" fail "walking_skeleton"

    d="$(case_dir wrong_count)"; mutate "$d" search '.data.resultCount = 0'
    expect "direct-hit count contradicts results" "$d" fail "walking_skeleton"

    # doctor feeds two checks, so one failure must surface in both.
    d="$(case_dir doctor_exit)"; printf '1\n' >"$d/doctor.exit"
    expect "doctor exiting 1" "$d" fail "walking_skeleton,status_doctor_agree"

    d="$(case_dir skeleton_top)"; mutate "$d" search '.data.results |= reverse'
    for i in $(seq 1 "$PARALLEL_SEARCHES"); do cp "$d/search.json" "$d/parallel_search_$i.json"; done
    expect "wrong top hit" "$d" fail "walking_skeleton"

    d="$(case_dir search_order)"; mutate "$d" parallel_search_5 '.data.results |= reverse'
    expect "one parallel search reordered" "$d" fail "search_deterministic_parallel"

    d="$(case_dir search_score)"; mutate "$d" parallel_search_2 '.data.results[1].score = 0.41'
    expect "one parallel search re-scored" "$d" fail "search_deterministic_parallel"

    d="$(case_dir bad_search)"
    for i in $(seq 1 "$PARALLEL_SEARCHES"); do
        mutate "$d" "parallel_search_$i" '.data.results = [{},{}]'
    done
    expect "identical hits without IDs or scores" "$d" fail "search_deterministic_parallel"

    d="$(case_dir bad_items)"
    for i in $(seq 1 "$PARALLEL_PACKS"); do
        mutate "$d" "parallel_pack_$i" '.data.pack.items = [{memoryId:"mem_FIRST"},{}]'
    done
    expect "identical packs with an unidentified item" "$d" fail "pack_deterministic_parallel"
    for i in $(seq 1 "$PARALLEL_PACKS"); do
        mutate "$d" "parallel_pack_$i" '.data.pack = {hash:"blake3:x",items:[{memoryId:"mem_FIRST"}]}'
    done
    expect "identical malformed pack hashes" "$d" fail "pack_deterministic_parallel"
    for i in $(seq 1 "$PARALLEL_PACKS"); do
        mutate "$d" "parallel_pack_$i" '.data.pack = {hash:("blake3:" + ("a"*64)),items:[{memoryId:"mem_OTHER"}]}'
    done
    expect "identical packs missed the direct hit" "$d" fail "pack_deterministic_parallel"

    d="$(case_dir typed_packs)"
    for i in $(seq 1 "$PARALLEL_PACKS"); do
        mutate "$d" "parallel_pack_$i" '.data.pack.items = [
            {entityKind:"rule",ruleId:"rule_R1",entityRevision:("blake3:" + ("a"*64))},
            {entityKind:"evidence_span",evidenceSpanId:"ev_a",entityRevision:("blake3:" + ("b"*64)),
             sessionId:"test",startLine:1,endLine:2}, {memoryId:"mem_FIRST"}]'
    done
    expect "identical typed rule and evidence" "$d" pass ""
    mutate "$d" parallel_pack_1 '.data.pack.items[1].evidenceSpanId = "ev_b"'
    expect "evidence changed under the same hash" "$d" fail "pack_deterministic_parallel"
    mutate "$d" parallel_pack_1 '.data.pack.items[1].evidenceSpanId = "ev_a" |
        .data.pack.items[0].entityRevision = ("blake3:" + ("c"*64))'
    expect "typed rule revision changed" "$d" fail "pack_deterministic_parallel"

    d="$(case_dir pack_hash)"; mutate "$d" parallel_pack_6 '.data.pack.hash = ("blake3:" + ("b"*64))'
    expect "one parallel pack re-hashed" "$d" fail "pack_deterministic_parallel"

    d="$(case_dir ask_abstain)"; mutate "$d" ask '.data.abstained = true'
    expect "ask abstains" "$d" fail "ask_direct_hit"

    d="$(case_dir ask_wrong_cite)"; mutate "$d" ask '.data.citations = [{"memoryId":"mem_2"}]'
    expect "ask cites the wrong memory" "$d" fail "ask_direct_hit"

    d="$(case_dir ask_list)"; mutate "$d" ask '.data.citations[0].memoryId = "mem_2,mem_FIRST"'
    expect "one citation is not a list of IDs" "$d" fail "ask_direct_hit"

    d="$(case_dir ask_false)"; mutate "$d" ask '.data.abstained = "false"'
    expect "ask requires a boolean abstention" "$d" fail "ask_direct_hit"

    d="$(case_dir rule_not_top)"; mutate "$d" rule_search '.data.results = [{"docId":"mem_FAIL","score":0.9}]'
    expect "rule not the top search hit" "$d" fail "rule_searchable"

    d="$(case_dir rule_not_packed)"; mutate "$d" rule_pack '.data.pack.items = [{"memoryId":"mem_FAIL"}]'
    expect "rule omitted from pack (bd-3h6bz)" "$d" fail "rule_packs_beside_source"

    # bd-p4ia2: each clause of the predicate must be load-bearing.
    d="$(case_dir rule_bare_id_only)"; mutate "$d" rule_pack '.data.pack.items = [{"memoryId":"rule_R1"}]'
    expect "rule id as a bare value, no rule text" "$d" fail "rule_packs_beside_source"

    d="$(case_dir rule_text_unlinked)"; mutate "$d" rule_pack '.data.pack.items[1] |= (.provenance = [{"note":"Memory mem_FAIL selected for context pack"}] | .why = "matched")'
    expect "rule text with no id link" "$d" fail "rule_packs_beside_source"

    d="$(case_dir rule_link_other_text)"; mutate "$d" rule_pack '.data.pack.items[1].content = "Some other procedural text."'
    expect "id link on different content" "$d" fail "rule_packs_beside_source"

    d="$(case_dir rule_wrong_section)"; mutate "$d" rule_pack '.data.pack.items[1].section = "failures"'
    expect "rule item outside procedural_rules" "$d" fail "rule_packs_beside_source"

    d="$(case_dir rule_id_prefix)"; mutate "$d" rule_pack '.data.pack.items[1] |= (.provenance[1].note = "Promoted procedural rule rule_R12" | .why = "via applied procedural rule rule_R12")'
    expect "a longer id sharing the prefix" "$d" fail "rule_packs_beside_source"

    d="$(case_dir rule_linked_by_why)"; mutate "$d" rule_pack '.data.pack.items[1].provenance = [{"note":"Memory mem_FAIL selected for context pack"}]'
    expect "rule linked by why alone" "$d" pass ""

    d="$(case_dir rule_linked_by_note)"; mutate "$d" rule_pack '.data.pack.items[1].why = "matched"'
    expect "rule linked by provenance note alone" "$d" pass ""

    d="$(case_dir wrong_source)"; mutate "$d" rule_pack '.data.pack.items[1].memoryId = "mem_OTHER"'
    expect "rule attributed to the wrong memory" "$d" fail "rule_packs_beside_source"

    d="$(case_dir wrong_add)"; mutate "$d" rule_add '.data.sourceMemoryIds = ["mem_OTHER"]'
    expect "rule add reports another source" "$d" fail "rule_packs_beside_source"

    d="$(case_dir native_rule)"
    mutate "$d" rule_pack '.data.pack.items[1] |= (del(.memoryId) |
        .entityKind = "rule" | .ruleId = "rule_R1" | .entityRevision = ("blake3:" + ("a"*64)) |
        .provenance = [{scheme:"ee", uri:"ee://rule/rule_R1"}, {scheme:"ee", uri:"ee://memory/mem_FAIL"}])'
    expect "native rule alongside its source" "$d" pass ""
    mutate "$d" rule_pack '.data.pack.items[1].entityRevision = "blake3:short"'
    expect "native rule with a malformed revision" "$d" fail "rule_packs_beside_source"
    mutate "$d" rule_pack '.data.pack.items[1].entityRevision = ("blake3:" + ("a"*64))'
    mutate "$d" rule_pack '.data.pack.items[1].ruleId = "rule_R2"'
    expect "typed rule differs from explanation" "$d" fail "rule_packs_beside_source"
    mutate "$d" rule_pack '.data.pack.items[1] |= (.ruleId = "rule_R1" | .provenance[1].uri = "ee://memory/mem_OTHER")'
    expect "native rule cites another source" "$d" fail "rule_packs_beside_source"

    d="$(case_dir rule_add_refused)"; printf '1\n' >"$d/rule_add.exit"; mutate "$d" rule_add '.success = false | .data = {}'
    expect "rule add refused" "$d" fail "rule_searchable,rule_packs_beside_source"

    d="$(case_dir unrelated_admits)"; mutate "$d" unrelated '.data.resultCount = 8 | .data.results = [range(8) | {docId:"m"}]'
    expect "unrelated query admits 8" "$d" fail "unrelated_query_abstains"

    d="$(case_dir unrelated_flagged)"; mutate "$d" unrelated '.data.resultCount = 8 | .data.results = [range(8) | {docId:"m"}] | .degraded = [{"code":"no_relevant_results"}]'
    expect "unrelated query flagged no_relevant_results" "$d" pass ""

    d="$(case_dir bad_count)"; mutate "$d" unrelated '.data.results = [{docId:"mem_FIRST"}]'
    expect "zero count with a returned hit" "$d" fail "unrelated_query_abstains"

    d="$(case_dir posture_disagree)"; mutate "$d" status '.data.posture.overall = "degraded_recoverable"'
    expect "status degraded while doctor ok" "$d" fail "status_doctor_agree"

    d="$(case_dir posture_both_bad)"; mutate "$d" status '.data.posture.overall = "degraded_recoverable"'
    mutate "$d" doctor '.data.posture = "degraded"'
    expect "status and doctor both degraded" "$d" pass ""

    d="$(case_dir bad_posture)"; mutate "$d" status '.data.posture.overall = []'
    mutate "$d" doctor '.data.posture = {}'
    expect "malformed postures cannot agree" "$d" fail "status_doctor_agree"

    d="$(case_dir model_not_flagged)"; mutate "$d" model_missing '.degraded = []'
    expect "model missing but not flagged" "$d" fail "model_missing_fallback"

    d="$(case_dir model_still_neural)"; mutate "$d" model_missing '.data.embed_backend = "neural_local"'
    expect "model missing yet neural reported" "$d" fail "model_missing_fallback"

    d="$(case_dir receipt_stale)"; mutate "$d" status '.degraded = [{"code":"embed_model_receipt_stale"}]'
    expect "receipt still stale after re-mint" "$d" fail "model_receipt_fresh"

    d="$(case_dir bad_codes)"; mutate "$d" status '.degraded = [{code:"embed_model_receipt_stale"},{}]'
    expect "invalid code cannot hide stale receipt" "$d" fail "model_receipt_fresh"

    d="$(case_dir embedded_code)"; mutate "$d" model_missing '.degraded = [{code:"other,embed_model_unavailable"}]'
    expect "fallback code embedded in another code" "$d" fail "model_missing_fallback"

    d="$(case_dir fetch_fails)"; printf '1\n' >"$d/model_fetch.exit"; mutate "$d" model_fetch '.success = false'
    expect "model fetch (the documented repair) fails" "$d" fail "model_receipt_fresh"

    d="$(case_dir no_model_no_fetch)"; command find "$d" -name 'model_fetch.*' -exec sh -c 'mv "$1" "$1.skipped"' _ {} \;
    expect "no model present: fetch not attempted" "$d" pass ""

    d="$(case_dir missing_fetch_exit)"; mv "$d/model_fetch.exit" "$d/model_fetch.exit.skipped"
    expect "model output without exit status" "$d" fail "model_receipt_fresh"

    d="$(case_dir learn_not_packed)"; mutate "$d" learn_pack '.data.pack.items = [{"memoryId":"mem_FIRST"}]'
    expect "learned memory absent from later pack" "$d" fail "learn_loop_applies"

    d="$(case_dir learn_excluded)"; mutate "$d" learn_pack '.data.pack.items = [] | .data.excluded = [{"memoryId":"mem_LEARNED"}]'
    expect "excluded memory is not packed" "$d" fail "learn_loop_applies"

    d="$(case_dir learn_untyped)"; mutate "$d" learn_pack '.data.pack.items = [{id:"mem_LEARNED"}]'
    expect "learned id outside memoryId" "$d" fail "learn_loop_applies"

    d="$(case_dir learn_nothing_created)"; mutate "$d" curate_apply '.data.application = {}'
    expect "curate apply created no memory" "$d" fail "learn_loop_applies"

    d="$(case_dir learn_distill_failed)"; printf '1\n' >"$d/distill.exit"
    expect "journal distill exiting 1" "$d" fail "learn_loop_applies"

    d="$(case_dir other_candidate)"; mutate "$d" curate_validate '.data.candidateId = "curate_2"'
    expect "validation of a different candidate" "$d" fail "learn_loop_applies"

    d="$(case_dir simulated_apply)"; mutate "$d" curate_apply '.data.durableMutation = false'
    expect "curation without a durable write" "$d" fail "learn_loop_applies"

    d="$(case_dir cwrite_one_failed)"; printf '1\n' >"$d/cwrite_4.exit"
    expect "one concurrent remember exits 1" "$d" fail "concurrent_writes_intact"

    d="$(case_dir cwrite_lost)"; mutate "$d" cwrite_list '.data.memories |= map(select(.id != "mem_C3"))'
    expect "a concurrent write missing afterwards" "$d" fail "concurrent_writes_intact"

    d="$(case_dir cwrite_metadata)"; mutate "$d" cwrite_list '.data.memories |= map(select(.id != "mem_C3")) | .debug.id = "mem_C3"'
    expect "metadata cannot replace a lost write" "$d" fail "concurrent_writes_intact"

    d="$(case_dir cwrite_dup_id)"; mutate "$d" cwrite_2 '.data.memoryId = "mem_C1"'
    expect "two writers reported one id" "$d" fail "concurrent_writes_intact"

    d="$(case_dir cwrite_pack_failed)"; printf '1\n' >"$d/cwrite_pack_2.exit"
    expect "a pack beside the writers exits 1" "$d" fail "concurrent_writes_intact"

    d="$(case_dir target_match)"; printf 't\n' >"$d/expected_target"
    expect "matching target triple" "$d" pass ""

    d="$(case_dir target_mismatch)"; printf 'aarch64-apple-darwin\n' >"$d/expected_target"
    expect "mismatched target triple rejected" "$d" fail "target_triple_matches"
    printf 't\nother\n' >"$d/expected_target"
    expect "two records for expected target" "$d" fail "target_triple_matches"
    printf 't\n' >"$d/expected_target"
    printf '{broken\n' >"$d/version.json"
    expect "malformed version still yields JSON" "$d" fail "target_triple_matches"

    # Exercise the public replay path on the same input before and after
    # adding the mandatory pack stage. A missing directory cannot drop a check.
    local rdir="$root/rel-good" rsha sha_good="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    local out_pass="$rdir/release-probe-aarch64-apple-darwin.json" out_fail="$root/out-fail.json" rc_out
    mkdir -p "$rdir"
    printf 'probe executable fixture' >"$root/ee"
    COPYFILE_DISABLE=1 tar -cJf "$rdir/ee-aarch64-apple-darwin.tar.xz" -C "$root" ee ||
        die_env "cannot prepare native fixture archive"
    rsha="$(sha256_of "$rdir/ee-aarch64-apple-darwin.tar.xz")"
    d="$(case_dir rel_cap)"
    mutate "$d" version ".data.build.targetTriple = \"aarch64-apple-darwin\" | .data.source.gitCommit = \"$sha_good\""
    printf 'aarch64-apple-darwin\n' >"$d/expected_target"
    printf '%s\n' "$rsha" >"$d/archive.sha256"
    sha256_of "$root/ee" >"$d/binary.sha256" || die_env "cannot hash fixture binary"
    "$0" --replay "$d" --output "$out_fail" --json >"$root/partial.json" 2>"$root/partial.err"
    rc_out=$?
    if [ "$rc_out" -ne 1 ] || [ -e "$out_fail" ] ||
        ! jq -e '.failed == ["pack_near_tie_determinism"] and (.checks | length == 15)' "$root/partial.json" >/dev/null; then
        printf '  FAIL  replay without near-tie directory did not fail its pack check\n' >&2
        failures=$((failures + 1))
    fi
    python3 -BI - "$SCRIPT_DIR/lib" "$d" <<'PY' || die_env "cannot prepare native replay fixture"
import json, pathlib, sys
sys.path.insert(0, sys.argv[1])
from emit_proof_capsule import _near_tie_test_captures
root = pathlib.Path(sys.argv[2])
data = json.loads((root / "version.json").read_bytes())["data"]
_near_tie_test_captures(root / "near-tie", {
    "gitCommit": data["source"]["gitCommit"], "version": data["version"],
    "targetTriple": data["build"]["targetTriple"], "sha256": (root / "binary.sha256").read_text().strip(),
})
PY
    ( "$0" --replay "$d" --output "$out_pass" --json >/dev/null ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 0 ] && [ -s "${out_pass%.json}.near-tie/events.jsonl" ] &&
        jq -e '.verdict == "pass" and (.checks | length == 15)' "$out_pass" >/dev/null; then
        printf '  ok    %-40s -> exit 0 + file written\n' "--output written on pass" >&2
    else
        printf '  FAIL  %-40s -> exit %s file=%s\n' "--output written on pass" "$rc_out" "$out_pass" >&2
        failures=$((failures + 1))
    fi
    # Use a passing capture so silently ignoring a flag would return success.
    reject_invocation() {
        local label="$1" expected="$2" status=0
        shift 2
        (cd "$root" && "$SCRIPT_DIR/release_binary_probe.sh" "$@") \
            >"$root/$label.stdout" 2>"$root/$label.stderr" || status=$?
        if [ "$status" -ne 3 ] || [ -s "$root/$label.stdout" ] ||
            ! grep -qF -- "$expected" "$root/$label.stderr"; then
            printf '  FAIL  %s returned %s, expected usage error for %s\n' "$label" "$status" "$expected" >&2
            failures=$((failures + 1))
        fi
    }
    reject_invocation mixed "exactly one" --archive "$root/absent" --replay "$d"
    reject_invocation proof "require --verify-release-dir" --replay "$d" --proof-capsule "$root/absent"
    reject_invocation checksum "require --archive" --sha256 "$rsha" --replay "$d"
    reject_invocation staging "exactly one" --verify-release-dir "$rdir" --replay "$d"
    reject_invocation replay "duplicate --replay" --replay "$root/absent" --replay "$d"
    reject_invocation target "duplicate --expected-target" --replay "$d" \
        --expected-target wrong --expected-target aarch64-apple-darwin
    reject_invocation missing "requires a value before" --replay "$d" --output --json
    reject_invocation digest "64 hex digits" --archive "$root/absent" --sha256 bad

    ln -s "$root/uncreated" "$root/linked.json" || die_env "cannot prepare link control"
    "$0" --replay "$d" --output "$root/linked.json" --json >"$root/linked.out" 2>"$root/linked.err"
    rc_out=$?
    if [ "$rc_out" -ne 3 ] || [ -e "$root/uncreated" ] || [ -e "$root/linked.near-tie" ] ||
        ! grep -qF 'choose a new output path' "$root/linked.err"; then
        printf '  FAIL  replay must leave a dangling output link untouched\n' >&2
        failures=$((failures + 1))
    fi
    mkdir "$root/outside" || die_env "cannot prepare ancestor link target"
    ln -s "$root/outside" "$root/redirect" || die_env "cannot prepare ancestor link"
    reject_invocation linked_parent "linked capture directory" --replay "$d" --output "$root/redirect/probe.json"
    if [ -e "$root/outside/probe.json" ] || [ -e "$root/outside/probe.near-tie" ]; then
        printf '  FAIL  replay staged evidence under a linked parent\n' >&2
        failures=$((failures + 1))
    fi
    local invalid="$root/invalid-identity" name
    mkdir "$invalid" || die_env "cannot set up digest controls"
    for name in archive binary; do
        "$0" --replay "$invalid" --output "$out_fail" --json >"$root/$name.out" 2>"$root/$name.err"
        rc_out=$?
        if [ "$rc_out" -ne 3 ] || [ -e "$out_fail" ] ||
            ! grep -qF "expected one complete SHA-256 capture in $invalid/$name.sha256" "$root/$name.err"; then
            printf '  FAIL  replay did not reject invalid %s identity\n' "$name" >&2
            failures=$((failures + 1))
        fi
        if [ "$name" = archive ]; then
            cp "$d/archive.sha256" "$invalid/" || die_env "cannot prepare archive digest"
            cat "$d/binary.sha256" "$d/binary.sha256" >"$invalid/binary.sha256" || die_env "cannot duplicate digest"
        fi
    done
    printf '1\n' >"$d/index_status.exit"
    ( "$0" --replay "$d" --output "$out_fail" --json >/dev/null ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 1 ] && [ ! -e "$out_fail" ]; then
        printf '  ok    %-40s -> exit 1 + no file\n' "--output suppressed on fail" >&2
    else
        printf '  FAIL  %-40s -> exit %s file_exists=%s\n' "--output suppressed on fail" "$rc_out" "$([ -e "$out_fail" ] && echo yes || echo no)" >&2
        failures=$((failures + 1))
    fi

    # --verify-release-dir positive and negative controls.
    ( "$0" --verify-release-dir "$rdir" ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 0 ]; then
        printf '  ok    %-40s -> exit 0\n' "verify-release-dir valid capture" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 0\n' "verify-release-dir valid capture" "$rc_out" >&2
        failures=$((failures + 1))
    fi
    # Change one property of the accepted archive and receipt at a time.
    # The compile-only allowance must never downgrade a failed native check.
    local broken archive reason filter
    for name in placeholders failedrow missing_stage changed_binary; do
        broken="$root/rel-$name"
        mkdir "$broken" || die_env "cannot prepare $name"
        archive="$broken/ee-aarch64-apple-darwin.tar.xz"
        filter='.'
        case "$name" in
            placeholders) filter='.checks = [range(12) | {}]'; reason='unknown or duplicate check' ;;
            failedrow) filter='.checks[1].pass = false'; reason='walking_skeleton did not pass' ;;
            missing_stage) reason='invalid near-tie captures' ;;
            changed_binary) filter=".archive.sha256 = \$sha"; reason='archived executable SHA-256 differs' ;;
        esac
        if [ "$name" = changed_binary ]; then
            printf 'different bytes' >"$broken/ee"
            COPYFILE_DISABLE=1 tar -cJf "$archive" -C "$broken" ee || die_env "cannot prepare $name archive"
        else
            cp "$rdir/ee-aarch64-apple-darwin.tar.xz" "$archive" || die_env "cannot copy $name archive"
        fi
        if [ "$name" != missing_stage ]; then
            cp -R "${out_pass%.json}.near-tie" "$broken/" || die_env "cannot copy $name captures"
        fi
        jq --arg sha "$(sha256_of "$archive")" "$filter" "$out_pass" \
            >"$broken/${out_pass##*/}" || die_env "cannot prepare $name probe"
        "$0" --verify-release-dir "$broken" --allow-compile-only aarch64-apple-darwin 2>"$broken/error"
        rc_out=$?
        if [ "$rc_out" -ne 1 ] || ! grep -qF "$reason" "$broken/error"; then
            printf '  FAIL  verify-release-dir %s expected refusal for %s\n' "$name" "$reason" >&2
            failures=$((failures + 1))
        fi
    done
    local rdir_wrong_triple="$root/rel-wrong-triple"
    mkdir -p "$rdir_wrong_triple"
    cp "$rdir/ee-aarch64-apple-darwin.tar.xz" "$rdir_wrong_triple/"
    cp -R "${out_pass%.json}.near-tie" "$rdir_wrong_triple/"
    jq '.binary.targetTriple = "x86_64-unknown-linux-gnu"' "$rdir/release-probe-aarch64-apple-darwin.json" \
        >"$rdir_wrong_triple/release-probe-aarch64-apple-darwin.json"
    ( "$0" --verify-release-dir "$rdir_wrong_triple" ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 1 ]; then
        printf '  ok    %-40s -> exit 1\n' "verify-release-dir wrong targetTriple" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 1\n' "verify-release-dir wrong targetTriple" "$rc_out" >&2
        failures=$((failures + 1))
    fi
    local rdir_missing="$root/rel-missing"
    mkdir -p "$rdir_missing"
    cp "$rdir/ee-aarch64-apple-darwin.tar.xz" "$rdir_missing/"
    ( "$0" --verify-release-dir "$rdir_missing" ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 1 ]; then
        printf '  ok    %-40s -> exit 1\n' "verify-release-dir missing capture" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 1\n' "verify-release-dir missing capture" "$rc_out" >&2
        failures=$((failures + 1))
    fi

    # --verify-release-dir --proof-capsule positive and negative controls (.76).
    local sha_other="bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
    local cap_repo="$root/cap_repo"
    mkdir -p "$cap_repo/scripts"
    printf 'cargo-lock\n' >"$cap_repo/Cargo.lock"
    printf 'franken-lock\n' >"$cap_repo/franken-stack.lock"
    printf 'total_expected_seconds = 608\n' >"$cap_repo/scripts/verify-budget.toml"
    local cap_bin="$root/ee-cap-bin"
    printf 'fake-ee-binary\n' >"$cap_bin"
    local cap_log="$root/cap-lib.log"
    cat >"$cap_log" <<'EOF'
     Running unittests src/lib.rs (target/debug/deps/ee-aaa)
running 4 tests
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
EOF
    local cap_log_sha
    cap_log_sha="$(sha256_of "$cap_log")"
    jq -n \
        --arg base "$sha_good" \
        --arg bin "$cap_bin" \
        --arg log "$cap_log" \
        --arg log_sha "$cap_log_sha" \
        '{
            base: $base,
            treeish: "main",
            dirty: 0,
            host: "worker-01",
            toolchain: {
                rustc: "rustc 1.90.0-nightly",
                cargo: "cargo 1.90.0-nightly",
                channel: "nightly",
                target: "aarch64-apple-darwin",
                features: ["fts5", "json", "embed-fast", "lexical-bm25", "graph"],
                evaluatedUnderCfg: "target_family=unix, target_os=darwin"
            },
            manifestPath: "scripts/verify-budget.toml",
            requiredStages: ["lib"],
            binaries: [{path: $bin, version: "0.19.0", target: "aarch64-apple-darwin", features: ["fts5"]}],
            siblingPins: [{crate: "fsqlite", resolved: "=0.4.10", path: null}],
            stages: [{
                stage: "lib",
                status: "PASS",
                exitCode: 0,
                terminatorClass: "product_verdict",
                target: "src/lib.rs",
                announced: 4,
                executed: 4,
                failed: 0,
                ignored: 0,
                workerHost: "worker-01",
                logPath: $log,
                logSha256: $log_sha,
                commit: $base
            }],
            evidencePaths: ["scripts/verify-budget.toml"],
            runIdentifiers: {rch: "self-test-run"}
        }' >"$root/cap_manifest.json"
    local cap_good="$root/good.capsule.json"
    python3 "$ROOT/scripts/lib/emit_proof_capsule.py" \
        --populate-candidate \
        --candidate-manifest "$root/cap_manifest.json" \
        --repo-root "$cap_repo" \
        --out "$cap_good" >/dev/null
    local rdir_cap="$root/rel-capsule"
    mkdir -p "$rdir_cap"
    cp "$rdir/ee-aarch64-apple-darwin.tar.xz" "$rdir_cap/"
    cp -R "${out_pass%.json}.near-tie" "$rdir_cap/"
    jq --arg sha "$sha_good" '.binary.gitCommit = $sha' "$rdir/release-probe-aarch64-apple-darwin.json" \
        >"$rdir_cap/release-probe-aarch64-apple-darwin.json"

    ( "$0" --verify-release-dir "$rdir_cap" --proof-capsule "$cap_good" ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 0 ]; then
        printf '  ok    %-40s -> exit 0\n' "verify-release-dir bound proof capsule" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 0\n' "verify-release-dir bound proof capsule" "$rc_out" >&2
        failures=$((failures + 1))
    fi
    # The smoke fixture above must never pass whole-candidate verification.
    # Native near-tie refusals run against the full matrix in the capsule tests.
    local candidate_args=(--verify-release-dir "$rdir_cap" --proof-capsule "$cap_good"
        --candidate-sha "$sha_good" --candidate-version 0.19.0)
    local manifest_args=(--dsr-manifest "$root/cap_manifest.json")
    "$0" "${candidate_args[@]}" 2>"$root/missing-dsr.stderr"
    rc_out=$?
    if [ "$rc_out" -ne 3 ] || ! grep -q -- '--dsr-manifest' "$root/missing-dsr.stderr"; then
        printf '  FAIL  candidate missing DSR manifest -> exit %s want usage refusal\n' "$rc_out" >&2
        failures=$((failures + 1))
    else
        printf '  ok    candidate requires DSR manifest -> exit 3\n' >&2
    fi
    "$0" "${candidate_args[@]}" "${manifest_args[@]}" --allow-compile-only aarch64-apple-darwin \
        2>"$root/override.stderr"
    rc_out=$?
    if [ "$rc_out" -ne 3 ] || ! grep -q -- '--allow-compile-only' "$root/override.stderr"; then
        printf '  FAIL  candidate target override -> exit %s want usage refusal\n' "$rc_out" >&2
        failures=$((failures + 1))
    else
        printf '  ok    candidate refuses target override -> exit 3\n' >&2
    fi
    "$0" "${candidate_args[@]}" "${manifest_args[@]}" 2>"$root/unbound-source.stderr"
    rc_out=$?
    if [ "$rc_out" -ne 1 ] || ! grep -q '^\[emit-proof-capsule\] VERIFY FAILED: could not read Cargo.toml from the candidate tree' "$root/unbound-source.stderr"; then
        printf '  FAIL  candidate missing committed source -> exit %s want verifier refusal\n' "$rc_out" >&2
        failures=$((failures + 1))
    else
        printf '  ok    candidate requires committed source -> exit 1\n' >&2
    fi

    local rdir_cap_bad_sha="$root/rel-capsule-bad-sha"
    mkdir -p "$rdir_cap_bad_sha"
    cp "$rdir_cap/ee-aarch64-apple-darwin.tar.xz" "$rdir_cap_bad_sha/"
    jq --arg sha "$sha_other" '.verdict = "compile_only" | .binary.gitCommit = $sha | .checks = []' "$out_pass" \
        >"$rdir_cap_bad_sha/release-probe-aarch64-apple-darwin.json"
    "$0" --verify-release-dir "$rdir_cap_bad_sha" 2>"$root/compile-denied.err"
    rc_out=$?
    if [ "$rc_out" -ne 1 ] ||
        ! "$0" --verify-release-dir "$rdir_cap_bad_sha" --allow-compile-only aarch64-apple-darwin 2>"$root/compile-allowed.err"; then
        printf '  FAIL  compile-only receipt must require its exact target allowance\n' >&2
        failures=$((failures + 1))
    fi
    "$0" --verify-release-dir "$rdir_cap_bad_sha" --allow-compile-only aarch64-apple-darwin \
        --proof-capsule "$cap_good" 2>"$root/compile-wrong-commit.err"
    rc_out=$?
    if [ "$rc_out" -eq 1 ] && grep -qF "failed proof capsule verification for $sha_other" "$root/compile-wrong-commit.err"; then
        printf '  ok    %-40s -> exit 1\n' "verify-release-dir mismatched gitCommit" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 1\n' "verify-release-dir mismatched gitCommit" "$rc_out" >&2
        failures=$((failures + 1))
    fi

    local cap_tampered="$root/tampered.capsule.json"
    jq '.results[0].workerHost = "worker-tampered"' "$cap_good" >"$cap_tampered"
    ( "$0" --verify-release-dir "$rdir_cap" --proof-capsule "$cap_tampered" ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 1 ]; then
        printf '  ok    %-40s -> exit 1\n' "verify-release-dir tampered capsule" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 1\n' "verify-release-dir tampered capsule" "$rc_out" >&2
        failures=$((failures + 1))
    fi

    local cap_skeleton="$root/skeleton.capsule.json"
    python3 "$ROOT/scripts/lib/emit_proof_capsule.py" \
        --log "$cap_log" --base "$sha_good" --dirty 0 --host "worker-01" \
        --run-exit 0 --command "self-test" --out "$cap_skeleton" >/dev/null
    ( "$0" --verify-release-dir "$rdir_cap" --proof-capsule "$cap_skeleton" ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 1 ]; then
        printf '  ok    %-40s -> exit 1\n' "verify-release-dir unpopulated skeleton" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 1\n' "verify-release-dir unpopulated skeleton" "$rc_out" >&2
        failures=$((failures + 1))
    fi

    local rdir_compile_empty_sha="$root/rel-compile-only-empty-sha"
    mkdir -p "$rdir_compile_empty_sha"
    cp "$rdir_cap/ee-aarch64-apple-darwin.tar.xz" "$rdir_compile_empty_sha/"
    jq '.verdict = "compile_only" | .binary.gitCommit = ""' \
        "$rdir/release-probe-aarch64-apple-darwin.json" \
        >"$rdir_compile_empty_sha/release-probe-aarch64-apple-darwin.json"
    ( "$0" --verify-release-dir "$rdir_compile_empty_sha" --allow-compile-only aarch64-apple-darwin --proof-capsule "$cap_good" ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 1 ]; then
        printf '  ok    %-40s -> exit 1\n' "verify-release-dir compile_only empty sha" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 1\n' "verify-release-dir compile_only empty sha" "$rc_out" >&2
        failures=$((failures + 1))
    fi

    ( "$0" --verify-release-dir "$rdir_cap" --proof-capsule ) 2>/dev/null
    rc_out=$?
    if [ "$rc_out" -eq 3 ]; then
        printf '  ok    %-40s -> exit 3\n' "missing --proof-capsule arg refuses" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 3\n' "missing --proof-capsule arg refuses" "$rc_out" >&2
        failures=$((failures + 1))
    fi

    # Checksum refusal: a mismatched digest must stop before anything executes.
    local blob="$root/archive.tar.xz" rc
    printf 'not an archive' >"$blob"
    ( verify_checksum "$blob" "0000000000000000000000000000000000000000000000000000000000000000" ) 2>/dev/null
    rc=$?
    if [ "$rc" -eq 3 ]; then
        printf '  ok    %-40s -> exit 3\n' "checksum mismatch refuses" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 3\n' "checksum mismatch refuses" "$rc" >&2
        failures=$((failures + 1))
    fi
    local digest observed
    digest="$(sha256_of "$blob")" || die_env "cannot hash self-test archive"
    observed="$(verify_checksum "$blob" "$(printf '%s' "$digest" | tr 'a-f' 'A-F')")"
    rc=$?
    if [ "$rc" -eq 0 ] && [ "$observed" = "$digest" ]; then
        printf '  ok    %-40s -> exit 0\n' "checksum match accepted" >&2
    else
        printf '  FAIL  %-40s -> exit %s want 0\n' "checksum match accepted" "$rc" >&2
        failures=$((failures + 1))
    fi

    local fresh payload nested
    fresh="$(prepare_probe_workdir "$root/isolated")" || die_env "cannot set up archive controls"
    # Observe the very first child of the standalone Python entry point.
    # This executable deliberately fails. It can never supply an ee pass.
    local observer="$root/observe-env" runner="$SCRIPT_DIR/lib/release_pack_determinism.py"
    local models="$root/models" model=potion-multilingual-128M
    mkdir -p "$models/$model" || die_env "cannot prepare private cache control"
    printf 'original\n' >"$models/$model/.verified"
    reject_invocation cache_work "outside the model cache" --archive "$root/absent" \
        --model-cache "$models" --workdir "$models/$model/archive-work"
    reject_invocation cache_output "outside the model cache" --archive "$root/absent" \
        --model-cache "$models" --workdir "$root/unused" --output "$models/probe.json"
    if [ -e "$models/$model/archive-work" ] || [ -e "$root/unused" ]; then
        printf '  FAIL  archive probe wrote before checking cache paths\n' >&2
        failures=$((failures + 1))
    fi
    mkdir "$root/alias-cache" || die_env "cannot prepare linked model control"
    ln -s "$models/$model" "$root/alias-cache/$model" || die_env "cannot link model"
    if copy_probe_model "$root/alias-cache" "$fresh/copied-link" 2>"$root/model-link.err" ||
        [ -e "$fresh/copied-link" ] || ! grep -qF 'invalid near-tie model directory' "$root/model-link.err"; then
        printf '  FAIL  linked model directory reached copy\n' >&2
        failures=$((failures + 1))
    fi
    chmod 400 "$models/$model/.verified" || die_env "cannot prepare read-only model receipt"
    copy_probe_model "$models" "$fresh/copied" || die_env "cannot copy model"
    if ! printf 'updated\n' >"$fresh/copied/$model/.verified" ||
        [ "$(cat "$models/$model/.verified")" != original ]; then
        printf '  FAIL  shell model receipt is not independently writable\n' >&2
        failures=$((failures + 1))
    fi
    cat >"$observer" <<'OBSERVER'
#!/bin/sh
set -eu
test "$1" = --json && test "$2" = --workspace || exit 10
test "$(pwd -P)" = "$3" || exit 11
base="${3%/workspace}"
if [ "$4" = version ]; then base="$base/runtime"; fi
for dir in "$HOME" "$USERPROFILE" "$TMPDIR" "$XDG_CONFIG_HOME" "$XDG_CACHE_HOME" \
    "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_RUNTIME_DIR"; do
    case "$dir" in "$base"/*) test -d "$dir" ;; *) exit 12 ;; esac
done
test -z "${EE_DATABASE_PATH-}${EE_INDEX_DIR-}${EE_PROFILE-}${EE_TEST_LOG_PATH-}${EE_L2_PACK_CACHE_DISABLE-}" || exit 13
test "$EE_WORKSPACE_REGISTRY" = "$base/workspace-registry.json" || exit 14
test "$EE_L2_PACK_CACHE_DIR" = "$XDG_CACHE_HOME/ee/pack-l2" || exit 19
test "$EE_EMBED_DOWNLOAD" = off || exit 15
if [ "$4" = model_missing ]; then
    test "${EE_EMBED_MODEL_DIR-}" = /nonexistent || exit 17
    exit 77
fi
test -z "${EE_EMBED_MODEL_DIR-}" || exit 18
if [ "$4" = shell ]; then exit 77; fi
receipt="$XDG_DATA_HOME/ee/models/potion-multilingual-128M/.verified"
test "$(cat "$receipt")" = original || exit 16
printf 'private\n' >"$receipt"
printf '{"success":false}\n'
exit 77
OBSERVER
    chmod u+x "$observer" || die_env "cannot prepare environment observer"
    local child_work child_captures
    for name in work captures; do
        child_work="$root/valid-work"
        child_captures="$root/valid-captures"
        if [ "$name" = work ]; then
            child_work="$models/$model/work"
        else
            child_captures="$models/$model/captures"
        fi
        python3 -BI "$runner" capture --binary "$observer" --model-cache "$models" \
            --work "$child_work" --captures "$child_captures" >"$root/$name-cache.out" 2>"$root/$name-cache.err"
        rc_out=$?
        if [ "$rc_out" -ne 1 ] || [ -e "$child_work" ] || [ -e "$child_captures" ] ||
            ! jq -e '.pass == false and (.error | contains("outside the model cache"))' "$root/$name-cache.out" >/dev/null; then
            printf '  FAIL  near-tie %s polluted a model directory\n' "$name" >&2
            failures=$((failures + 1))
        fi
    done
    python3 -BI "$runner" capture --binary "$observer" --work "$root/intended" --work "$root/other" \
        --captures "$root/ignored" >"$root/duplicate.out" 2>"$root/duplicate.err"
    rc_out=$?
    if [ "$rc_out" -ne 2 ] || [ -e "$root/intended" ] || [ -e "$root/other" ] ||
        ! grep -qF 'duplicate --work' "$root/duplicate.err"; then
        printf '  FAIL  ambiguous near-tie work directory\n' >&2
        failures=$((failures + 1))
    fi
    python3 -BI "$runner" capture --binary "$observer" --work "$root/unused" \
        --captures "$fresh" >"$root/occupied.out" 2>"$root/occupied.err"
    rc_out=$?
    if [ "$rc_out" -ne 1 ] || [ -e "$root/unused" ] ||
        ! jq -e '.pass == false and .error == "choose a fresh capture directory"' "$root/occupied.out" >/dev/null; then
        printf '  FAIL  occupied near-tie captures left a partial workspace\n' >&2
        failures=$((failures + 1))
    fi
    if ! (
        WORK="$(physical_dir "$root")/shell work"
        CAP="$WORK/capture"
        EE_BIN="$observer"
        mkdir -p "$CAP" "$WORK/workspace" "$WORK/tmp" || exit 1
        ee_isolate_data_dirs "$WORK"
        export EE_TEST_LOG_PATH="$root/outside.log" EE_L2_PACK_CACHE_DISABLE=invalid
        for name in shell model_missing; do
            capture "$name" --json --workspace "$WORK/workspace" "$name"
            [ "$(capture_line "$CAP/$name.exit")" = 77 ] || exit 1
        done
    ); then
        printf '  FAIL  shell release child inherited settings or lost the model control\n' >&2
        failures=$((failures + 1))
    fi
    EE_DATABASE_PATH="$root/outside.db" EE_INDEX_DIR="$root/outside-index" EE_PROFILE=unexpected \
        EE_TEST_LOG_PATH="$root/outside.log" EE_L2_PACK_CACHE_DISABLE=invalid \
        EE_WORKSPACE_REGISTRY="$root/outside.json" EE_EMBED_DOWNLOAD=on EE_EMBED_MODEL_DIR="$models" \
        python3 -BI "$runner" capture --binary "$observer" --model-cache "$models" \
        --work "$root/child work" --captures "$root/child-captures" >"$root/child.out" 2>"$root/child.err"
    rc_out=$?
    if [ "$rc_out" -ne 1 ] || [ "$(cat "$models/$model/.verified")" != original ] ||
        ! jq -e '.pass == false and .error == "version failed (exit 77)"' "$root/child.out" >/dev/null; then
        printf '  FAIL  standalone near-tie process or private model isolation\n' >&2
        failures=$((failures + 1))
    fi
    ln -s "$blob" "$models/$model/linked" || die_env "cannot prepare nested link"
    python3 -BI "$runner" capture --binary "$observer" --model-cache "$models" \
        --work "$root/link-work" --captures "$root/link-captures" >"$root/link.out" 2>"$root/link.err"
    rc_out=$?
    if [ "$rc_out" -ne 1 ] || [ -e "$root/link-captures" ] || [ -e "$root/link-work" ] ||
        ! jq -e '.pass == false and .error == "linked near-tie model entry"' "$root/link.out" >/dev/null; then
        printf '  FAIL  near-tie model link reached a subprocess\n' >&2
        failures=$((failures + 1))
    fi
    for name in work captures; do
        child_work="$root/$name-private"
        child_captures="$root/$name-events"
        if [ "$name" = work ]; then
            child_work="$root/redirect/work"
        else
            child_captures="$root/redirect/captures"
        fi
        python3 -BI "$runner" capture --binary "$observer" --work "$child_work" --captures "$child_captures" \
            >"$root/$name-link.out" 2>"$root/$name-link.err"
        rc_out=$?
        if [ "$rc_out" -ne 1 ] || [ -e "$child_work" ] || [ -e "$child_captures" ] ||
            ! jq -e '.pass == false and .error == "linked capture directory"' "$root/$name-link.out" >/dev/null; then
            printf '  FAIL  near-tie %s followed a linked parent\n' "$name" >&2
            failures=$((failures + 1))
        fi
    done
    payload="$fresh/unpacked"
    nested="$payload/"$'nested\nrelease'
    mkdir "$nested" || die_env "cannot set up payload control"
    printf 'payload' > "$nested/ee" || die_env "cannot write payload control"
    if [ "$(probe_binary "$payload")" != "$nested/ee" ]; then
        printf '  FAIL  nested archive path did not survive selection\n' >&2
        failures=$((failures + 1))
    fi
    # An extraction alone loses the first copy of a repeated pathname.
    COPYFILE_DISABLE=1 tar -cf "$root/repeated.tar" -C "$nested" ee -C "$root" ee ||
        die_env "cannot create repeated archive path"
    "$0" --archive "$root/repeated.tar" --sha256 "$(sha256_of "$root/repeated.tar")" \
        --workdir "$root/repeated" --json >"$root/repeated.out" 2>"$root/repeated.err"
    rc_out=$?
    if [ "$rc_out" -ne 3 ] || [ -e "$root/repeated/unpacked/ee" ] ||
        ! grep -qF 'expected exactly one ee archive member' "$root/repeated.err"; then
        printf '  FAIL  repeated archive path reached extraction\n' >&2
        failures=$((failures + 1))
    fi
    if (prepare_probe_workdir "$fresh") >"$root/reuse.out" 2>"$root/reuse.err" ||
        ! grep -qF 'work directory must be empty' "$root/reuse.err"; then
        printf '  FAIL  prior work directory reached acquisition\n' >&2
        failures=$((failures + 1))
    fi
    local layout input
    for layout in missing empty duplicate linked directory hardlink; do
        input="$root/$layout-payload"
        mkdir -p "$input/other" || die_env "cannot set up $layout archive"
        case "$layout" in
            missing) ;;
            empty) : >"$input/ee" ;;
            duplicate) cp "$nested/ee" "$input/ee" && cp "$nested/ee" "$input/other/ee" ;;
            linked) cp "$nested/ee" "$input/ee" && ln -s ../ee "$input/other/ee" ;;
            directory) cp "$nested/ee" "$input/ee" && mkdir "$input/other/ee" ;;
            hardlink) ln "$nested/ee" "$input/ee" ;;
        esac || die_env "cannot create $layout archive control"
        if probe_binary "$input" >"$input/path" 2>"$input/error" || [ -s "$input/path" ]; then
            printf '  FAIL  accepted %s archive\n' "$layout" >&2
            failures=$((failures + 1))
        fi
    done

    if [ "$failures" -eq 0 ]; then
        printf 'release_binary_probe self-test: PASS\n' >&2
        exit 0
    fi
    printf 'release_binary_probe self-test: %s case(s) FAILED\n' "$failures" >&2
    exit 2
}

verify_checksum() {
    local file="$1" want="$2" got
    got="$(sha256_of "$file")" || die_env "cannot hash $file"
    want="$(printf '%s' "$want" | tr 'A-F' 'a-f')"
    if [ -z "$want" ] || [ "$got" != "$want" ]; then
        printf 'release_binary_probe: checksum mismatch for %s: got %s want %s; refusing to execute it\n' \
            "$file" "$got" "${want:-<none>}" >&2
        exit 3
    fi
    printf '%s' "$got"
}

infer_target_from_archive() {
    local base
    base="$(basename "$1")"
    case "$base" in
        ee-*.tar.xz)
            base="${base#ee-}"
            base="${base%.tar.xz}"
            printf '%s' "$base"
            ;;
        ee-*.tar.gz)
            base="${base#ee-}"
            base="${base%.tar.gz}"
            printf '%s' "$base"
            ;;
    esac
}

verify_release_dir() {
    local dir="$1"
    shift
    need python3
    [ -d "$dir" ] || die_env "--verify-release-dir directory not found: $dir"
    if [ -n "${PROOF_CAPSULE:-}" ] && [ ! -f "$PROOF_CAPSULE" ]; then
        printf 'release_binary_probe: proof capsule not found: %s\n' "$PROOF_CAPSULE" >&2
        exit 1
    fi
    if [ -n "$CANDIDATE_SHA" ]; then
        # Verify the complete inventory once, including archives missing from
        # this directory. Only the committed policy may assign platform roles.
        python3 "$ROOT/scripts/lib/emit_proof_capsule.py" \
            --verify-capsule "$PROOF_CAPSULE" --expected-sha "$CANDIDATE_SHA" --verify-logs \
            --dsr-manifest "$DSR_MANIFEST" --staging-dir "$dir" \
            --expected-version "$CANDIDATE_VERSION" >&2 || exit 1
        exit 0
    fi
    local found=0 failures=0 archive target probe_file got_commit
    for archive in "$dir"/ee-*.tar.xz; do
        [ -f "$archive" ] || continue
        found=$((found + 1))
        target="$(infer_target_from_archive "$archive")"
        probe_file="$dir/release-probe-$target.json"
        # This mode checks internal consistency for each supplied target.
        # Only the candidate path above has an independent target inventory.
        if ! got_commit="$(python3 -BI - "$SCRIPT_DIR/lib" "$archive" "$probe_file" "$target" "$@" <<'PY'
import pathlib, re, sys, tarfile
sys.path.insert(0, sys.argv[1])
from emit_proof_capsule import RELEASE_PROBE_SCHEMA, _sha256_file, native_release_artifact_bindings
from release_pack_determinism import evidence_json

archive, receipt = map(pathlib.Path, sys.argv[2:4])
target, *allowed = sys.argv[4:]
try:
    if not target or archive.is_symlink() or receipt.is_symlink() or not receipt.is_file():
        raise ValueError("expected a regular release archive and probe receipt")
    probe = evidence_json(receipt.read_bytes())
    if not isinstance(probe, dict) or probe.get("schema") != RELEASE_PROBE_SCHEMA:
        raise ValueError("invalid release probe schema")
    binary = probe.get("binary")
    if not isinstance(binary, dict) or binary.get("targetTriple") != target:
        raise ValueError("probe target differs from archive")
    commit = binary.get("gitCommit")
    if not isinstance(commit, str) or not re.fullmatch("[0-9a-f]{40}", commit):
        commit = ""
    if probe.get("verdict") == "compile_only" and target in allowed:
        if probe["archive"]["sha256"] != _sha256_file(archive):
            raise ValueError("compile-only archive digest differs from probe")
    else:
        if not commit or not isinstance(binary.get("version"), str) or not binary["version"].strip():
            raise ValueError("invalid native probe gitCommit or version")
        native_release_artifact_bindings(
            dict(target=target, version=binary["version"], sha256=binary["sha256"]),
            archive, receipt, commit,
        )
    print(commit)
except (OSError, EOFError, KeyError, TypeError, ValueError, tarfile.TarError) as error:
    sys.exit(f"release_binary_probe: {receipt}: {error}")
PY
        )"; then
            failures=$((failures + 1))
            continue
        fi
        if [ -n "$PROOF_CAPSULE" ] && { [ -z "$got_commit" ] ||
            ! python3 "$ROOT/scripts/lib/emit_proof_capsule.py" --verify-capsule "$PROOF_CAPSULE" --expected-sha "$got_commit" >&2; }; then
            printf 'release_binary_probe: %s failed proof capsule verification for %s\n' "$probe_file" "${got_commit:-<absent>}" >&2
            failures=$((failures + 1))
        fi
    done
    if [ "$found" -eq 0 ]; then
        printf 'release_binary_probe: no ee-*.tar.xz archives found in %s\n' "$dir" >&2
        exit 1
    fi
    if [ "$failures" -gt 0 ]; then
        printf 'release_binary_probe: %s release-probe capture check(s) failed in %s\n' "$failures" "$dir" >&2
        exit 1
    fi
    printf 'release_binary_probe: verified %s release-probe capture(s) in %s\n' "$found" "$dir" >&2
    exit 0
}

# --------------------------------------------------------------------------
# Main
# --------------------------------------------------------------------------
ARCHIVE="" SHA="" BINARY_SHA="" EXPECTED_TARGET="" OUTPUT_FILE="" VERIFY_RELEASE_DIR="" PROOF_CAPSULE=""
CANDIDATE_SHA="" CANDIDATE_VERSION="" DSR_MANIFEST=""
ALLOW_COMPILE_ONLY=() MODEL_CACHE="" WORKDIR="" REPLAY="" JSON=0 SELF_TEST=0
while [ $# -gt 0 ]; do
    # A missing argument must not consume the next option as a path.
    case "$1" in
        --self-test | --json | -h | --help) ;;
        *) [[ "${2:-}" != --* ]] || die_env "$1 requires a value before $2" ;;
    esac
    case "$1" in
        --archive)
            [ -z "$ARCHIVE" ] || die_env "duplicate --archive"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--archive requires a non-empty URL or path"
            ARCHIVE="$2"
            shift 2
            ;;
        --sha256)
            [ -z "$SHA" ] || die_env "duplicate --sha256"
            [ $# -ge 2 ] && [[ "$2" =~ ^[0-9a-fA-F]{64}$ ]] || die_env "--sha256 requires 64 hex digits"
            SHA="$2"
            shift 2
            ;;
        --expected-target)
            [ -z "$EXPECTED_TARGET" ] || die_env "duplicate --expected-target"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--expected-target requires a non-empty target triple"
            EXPECTED_TARGET="$2"
            shift 2
            ;;
        --output)
            [ -z "$OUTPUT_FILE" ] || die_env "duplicate --output"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--output requires a non-empty file path"
            OUTPUT_FILE="$2"
            shift 2
            ;;
        --verify-release-dir)
            [ -z "$VERIFY_RELEASE_DIR" ] || die_env "duplicate --verify-release-dir"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--verify-release-dir requires a non-empty directory path"
            VERIFY_RELEASE_DIR="$2"
            shift 2
            ;;
        --proof-capsule)
            [ -z "$PROOF_CAPSULE" ] || die_env "duplicate --proof-capsule"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--proof-capsule requires a non-empty file path"
            PROOF_CAPSULE="$2"
            shift 2
            ;;
        --dsr-manifest)
            [ -z "$DSR_MANIFEST" ] || die_env "duplicate --dsr-manifest"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--dsr-manifest requires a non-empty file path"
            DSR_MANIFEST="$2"
            shift 2
            ;;
        --candidate-sha)
            [ -z "$CANDIDATE_SHA" ] || die_env "duplicate --candidate-sha"
            [ $# -ge 2 ] && [[ "$2" =~ ^[0-9a-f]{40}$ ]] || die_env "--candidate-sha requires a full lowercase commit SHA"
            CANDIDATE_SHA="$2"
            shift 2
            ;;
        --candidate-version)
            [ -z "$CANDIDATE_VERSION" ] || die_env "duplicate --candidate-version"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--candidate-version requires the release version"
            CANDIDATE_VERSION="$2"
            shift 2
            ;;
        --allow-compile-only)
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--allow-compile-only requires a target triple"
            ALLOW_COMPILE_ONLY+=("$2")
            shift 2
            ;;
        --model-cache)
            [ -z "$MODEL_CACHE" ] || die_env "duplicate --model-cache"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--model-cache requires a non-empty directory path"
            MODEL_CACHE="$2"
            shift 2
            ;;
        --workdir)
            [ -z "$WORKDIR" ] || die_env "duplicate --workdir"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--workdir requires a non-empty directory path"
            WORKDIR="$2"
            shift 2
            ;;
        --replay)
            [ -z "$REPLAY" ] || die_env "duplicate --replay"
            [ $# -ge 2 ] && [ -n "${2:-}" ] || die_env "--replay requires a non-empty directory path"
            REPLAY="$2"
            shift 2
            ;;
        --json) JSON=1; shift ;;
        --self-test) SELF_TEST=1; shift ;;
        -h | --help) sed -n '2,58p' "$0"; exit 0 ;;
        *) die_env "unknown argument: $1 (see --help)" ;;
    esac
done

# A successful replay says nothing about a different archive or proof.
# Validate the whole request before creating directories or dispatching.
mode_count=$SELF_TEST
for input in "$ARCHIVE" "$REPLAY" "$VERIFY_RELEASE_DIR"; do
    if [ -n "$input" ]; then mode_count=$((mode_count + 1)); fi
done
[ "$mode_count" -eq 1 ] || die_env "choose exactly one of --archive, --replay, --verify-release-dir or --self-test"
if [ -z "$ARCHIVE" ] && [ -n "$SHA$MODEL_CACHE$WORKDIR" ]; then
    die_env "--sha256, --model-cache and --workdir require --archive"
fi
if [ -z "$ARCHIVE$REPLAY" ] && { [ -n "$EXPECTED_TARGET$OUTPUT_FILE" ] || [ "$JSON" = 1 ]; }; then
    die_env "--expected-target, --output and --json require --archive or --replay"
fi
if [ -z "$VERIFY_RELEASE_DIR" ] && [ -n "$PROOF_CAPSULE${ALLOW_COMPILE_ONLY[*]:-}" ]; then
    die_env "--proof-capsule and --allow-compile-only require --verify-release-dir"
fi
if [ -n "$CANDIDATE_SHA" ] || [ -n "$CANDIDATE_VERSION" ] || [ -n "$DSR_MANIFEST" ]; then
    [ -n "$VERIFY_RELEASE_DIR" ] && [ -n "$PROOF_CAPSULE" ] &&
        [ -n "$CANDIDATE_SHA" ] && [ -n "$CANDIDATE_VERSION" ] && [ -n "$DSR_MANIFEST" ] ||
        die_env "candidate verification requires --verify-release-dir, --proof-capsule, --candidate-sha, --candidate-version and --dsr-manifest"
    [ -z "${ALLOW_COMPILE_ONLY[*]:-}" ] || die_env "--allow-compile-only cannot override the candidate policy"
fi
# shellcheck source=scripts/lib/e2e_tmproot.sh
source "$SCRIPT_DIR/lib/e2e_tmproot.sh" || die_env "cannot load storage isolation"
[ "$SELF_TEST" = 1 ] && self_test

need jq
if [ -n "$VERIFY_RELEASE_DIR" ]; then
    verify_release_dir "$VERIFY_RELEASE_DIR" "${ALLOW_COMPILE_ONLY[@]+"${ALLOW_COMPILE_ONLY[@]}"}"
fi
if [ -n "$REPLAY" ]; then
    need python3
    [ -d "$REPLAY" ] || die_env "--replay directory not found: $REPLAY"
    CAP="$REPLAY"
    ARCHIVE_SHA="$(capture_digest "$CAP/archive.sha256")" || exit 3
    BINARY_SHA="$(capture_digest "$CAP/binary.sha256")" || exit 3
    grade
    emit "$(verdict_json "replay:$REPLAY" "$ARCHIVE_SHA")"
fi

need tar
need seq
need python3

if [ -z "$MODEL_CACHE" ]; then
    MODEL_CACHE="$OPERATOR_HOME/.local/share/ee/models"
fi
# Check the temporary parent too, before mktemp can write into the input.
python3 -BI - "$SCRIPT_DIR/lib" "$MODEL_CACHE" "${WORKDIR:-${TMPDIR:-/tmp}}" "$OUTPUT_FILE" <<'PY' || exit 3
from pathlib import Path
import sys
sys.path.insert(0, sys.argv[1])
from release_pack_determinism import check_model_paths
try:
    check_model_paths(Path(sys.argv[2]), *(Path(arg) for arg in sys.argv[3:] if arg))
except (OSError, ValueError) as error:
    sys.exit(f"release_binary_probe: {error}")
PY
if [ -z "$WORKDIR" ]; then
    WORKDIR="$(mktemp -d "${TMPDIR:-/tmp}/ee-release-probe.XXXXXX")" || die_env "cannot create a work directory"
fi
WORK="$(prepare_probe_workdir "$WORKDIR")" || exit 3
CAP="$WORK/capture"
printf 'release_binary_probe workdir: %s\n' "$WORK" >&2

archive_file="$WORK/archive/$(basename "$ARCHIVE")"
case "$ARCHIVE" in
    http://* | https://*)
        need curl
        # AGENTS.md: every web request sets this user agent.
        curl -fsSL -A "$PROBE_USER_AGENT" -o "$archive_file" "$ARCHIVE" || die_env "download failed: $ARCHIVE"
        if [ -z "$SHA" ]; then
            SHA="$(curl -fsSL -A "$PROBE_USER_AGENT" "$ARCHIVE.sha256" | awk '{print $1}')" ||
                die_env "no --sha256 given and $ARCHIVE.sha256 could not be fetched"
        fi
        ;;
    *)
        [ -f "$ARCHIVE" ] || die_env "archive not found: $ARCHIVE"
        cp "$ARCHIVE" "$archive_file" || die_env "cannot copy $ARCHIVE"
        if [ -z "$SHA" ]; then
            [ -f "$ARCHIVE.sha256" ] || die_env "no --sha256 given and $ARCHIVE.sha256 does not exist"
            SHA="$(awk '{print $1}' "$ARCHIVE.sha256")"
        fi
        ;;
esac
ARCHIVE_SHA="$(verify_checksum "$archive_file" "$SHA")" || exit 3
printf '%s\n' "$ARCHIVE_SHA" >"$CAP/archive.sha256" || die_env "cannot record archive digest"
if [ -z "$EXPECTED_TARGET" ]; then
    EXPECTED_TARGET="$(infer_target_from_archive "$ARCHIVE")"
fi
if [ -n "$EXPECTED_TARGET" ]; then
    printf '%s\n' "$EXPECTED_TARGET" >"$CAP/expected_target" || die_env "cannot record expected target"
fi

# The extracted tree alone cannot distinguish two members at the same path.
tar -tf "$archive_file" | LC_ALL=C awk -F/ '$NF == "ee" { count++ } END { exit (count != 1) }' ||
    die_env "expected exactly one ee archive member in $archive_file"
tar -xf "$archive_file" -C "$WORK/unpacked" || die_env "could not unpack $archive_file"
EE_BIN="$(probe_binary "$WORK/unpacked")" || die_env "invalid ee payload in $archive_file"
chmod u+x "$EE_BIN" || die_env "cannot make the extracted ee executable"
BINARY_SHA="$(sha256_of "$EE_BIN")" || die_env "cannot hash unpacked executable"
printf '%s\n' "$BINARY_SHA" >"$CAP/binary.sha256" || die_env "cannot record unpacked executable digest"

# An inherited database or index path takes precedence over --workspace.
# Prepare the CLI storage. The Python pack probe creates its own private tree.
ee_isolate_data_dirs "$WORK" || die_env "cannot isolate the release probe"
mkdir -p "$XDG_DATA_HOME/ee/models" || die_env "cannot prepare the model directory"

if [ -d "$MODEL_CACHE/potion-multilingual-128M" ]; then
    copy_probe_model "$MODEL_CACHE" "$XDG_DATA_HOME/ee/models" ||
        die_env "could not clone the model cache from $MODEL_CACHE"
else
    printf 'release_binary_probe: no Model2Vec cache at %s; the neural precondition will fail and the verdict will be incomplete\n' \
        "$MODEL_CACHE" >&2
fi

run_probe
grade
emit "$(verdict_json "$ARCHIVE" "$ARCHIVE_SHA")"
