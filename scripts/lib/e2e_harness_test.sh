#!/bin/bash
# Tests for scripts/lib/e2e_harness.sh. Currently: the vacuity contract.
#
# WHY THIS EXISTS. harness_summary computed `verdict = PASS if fail == 0`, with
# no reference to how many assertions actually succeeded. So a script that
# dropped every arm for a missing prerequisite emitted verdict PASS and exited
# 0, having verified nothing. Demonstrated directly before the change:
#
#     [harness] vacuity_demo: 0 pass, 0 fail, 0 steps, 1 drops, 49.351ms -> PASS
#     {'pass': 0, 'fail': 0, 'drops': 1, 'verdict': 'PASS'}   rc=0
#
# That is CORRECT for an ad-hoc run -- a host that genuinely cannot satisfy a
# script should not be forced to fake an answer, and several scripts here
# deliberately refuse to substitute an emulator -- and it is exactly the
# constant-green shape a verify.sh stage must never have
# (bd-unreachable-e2e-scripts-u14sr quantifies the exposure: 22 of 207 e2e
# scripts call log_drop, 16 of them already wired).
#
# So the FACT is always reported and the REFUSAL is opt-in:
#   * `asserted` is always in summary.json, and the human line says VACUOUS;
#   * EE_E2E_REFUSE_VACUOUS_PASS=1 turns it into verdict VACUOUS and rc 2.
#
# THE FIRST THREE ARMS ARE THE IMPORTANT ONES. They pin that the default is
# byte-for-byte what it was for all 207 callers; a change to a shared harness
# that alters any existing verdict is a change to every gate at once.
#
# Summary tests deliberately skip harness_init. It calls ee_require_current_binary,
# which correctly refuses on a host with no current native binary, and the
# summary contract does not depend on a binary. Setting the counters directly
# is what makes this runnable with no toolchain and no store.
set -u

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$REPO_ROOT" || exit 70

source scripts/lib/e2e_tmproot.sh
base="$(e2e_temp_root)" || exit 70
WORK="$(mktemp -d "$base/ee_harness_test.XXXXXX")" || exit 70
FAILURES=0

run_case() {
    local name="$1" refuse="$2" p="$3" f="$4" drops="$5"
    local dir="$WORK/$name"
    mkdir -p "$dir"
    (
        source scripts/lib/e2e_harness.sh >/dev/null 2>&1
        HARNESS_TEST_NAME="$name"
        LOG_DIR="$dir"
        EE_TEST_LOG_PATH="$dir/events.jsonl"
        : > "$EE_TEST_LOG_PATH"
        HARNESS_START_NS="$(_harness_now_ns)"
        HARNESS_PASS="$p"
        HARNESS_FAIL="$f"
        HARNESS_STEP=0
        HARNESS_DROPS="$drops"
        HARNESS_FAILURES=()
        if [ "$f" -gt 0 ]; then HARNESS_FAILURES=("synthetic failure"); fi
        export EE_E2E_REFUSE_VACUOUS_PASS="$refuse"
        harness_summary >"$dir/out.txt" 2>"$dir/err.txt"
        echo "$?" >"$dir/rc"
    )
}

expect() {
    local name="$1" want="$2" refuse="$3" p="$4" f="$5" drops="$6"
    run_case "$name" "$refuse" "$p" "$f" "$drops"
    local dir="$WORK/$name" rc got
    rc="$(cat "$dir/rc")"
    if [ ! -f "$dir/summary.json" ]; then
        printf '  FAIL  %-30s no summary.json was written\n' "$name"
        FAILURES=$((FAILURES + 1))
        return
    fi
    got="$rc|$(python3 - "$dir/summary.json" <<'PY'
import json
import sys
with open(sys.argv[1], encoding="utf-8") as stream:
    d = json.load(stream)
print(f"{d['verdict']}|{d['asserted']}")
PY
)"
    if [ "$got" = "$want" ]; then
        printf '  ok    %-30s %s\n' "$name" "$got"
    else
        printf '  FAIL  %-30s want=%s got=%s\n' "$name" "$want" "$got"
        FAILURES=$((FAILURES + 1))
    fi
}

printf 'e2e_harness vacuity contract\n'

# --- the default must not move, for any caller ------------------------------
expect default_vacuous  "0|PASS|False" 0 0 0 3
expect default_passing  "0|PASS|True"  0 7 0 0
expect default_failing  "1|FAIL|True"  0 3 2 0

# --- opt-in refusal ---------------------------------------------------------
expect refuse_vacuous   "2|VACUOUS|False" 1 0 0 3
expect refuse_passing   "0|PASS|True"     1 7 0 0

# A real failure OUTRANKS vacuity: rc 1, so a caller that special-cases 2 as
# "answered nothing" never swallows a genuine red.
expect refuse_failing   "1|FAIL|True"     1 3 2 0

# Vacuity is "asserted nothing", NOT "dropped something". A run with no drops
# and no assertions is still vacuous; keying on HARNESS_DROPS would miss it.
expect refuse_no_drops  "2|VACUOUS|False" 1 0 0 0

# An unset flag must behave as 0 rather than tripping `set -u` in the caller.
(
    source scripts/lib/e2e_harness.sh >/dev/null 2>&1
    dir="$WORK/unset_flag"
    mkdir -p "$dir"
    HARNESS_TEST_NAME="unset_flag"
    LOG_DIR="$dir"
    EE_TEST_LOG_PATH="$dir/events.jsonl"
    : > "$EE_TEST_LOG_PATH"
    HARNESS_START_NS="$(_harness_now_ns)"
    HARNESS_PASS=0; HARNESS_FAIL=0; HARNESS_STEP=0; HARNESS_DROPS=1
    HARNESS_FAILURES=()
    unset EE_E2E_REFUSE_VACUOUS_PASS
    harness_summary >"$dir/out.txt" 2>"$dir/err.txt"
    echo "$?" >"$dir/rc"
)
if [ "$(cat "$WORK/unset_flag/rc")" = "0" ]; then
    printf '  ok    %-30s 0 (unset flag defaults to permissive)\n' "unset_flag"
else
    printf '  FAIL  %-30s rc=%s, expected 0\n' "unset_flag" "$(cat "$WORK/unset_flag/rc")"
    FAILURES=$((FAILURES + 1))
fi

# The human line must name vacuity even when refusal is OFF, or a reader has to
# know which flag was set to learn that nothing asserted.
if grep -q 'VACUOUS' "$WORK/default_vacuous/err.txt"; then
    printf '  ok    %-30s human line names vacuity with refusal off\n' "default_visibility"
else
    printf '  FAIL  %-30s human line hid vacuity: %s\n' "default_visibility" \
        "$(grep '\[harness\]' "$WORK/default_vacuous/err.txt" | head -1)"
    FAILURES=$((FAILURES + 1))
fi

# bd-xuznt: with_temp_workspace isolates HOME, XDG_*, pack profile and model settings,
# and end_temp_workspace restores the caller's environment.
(
    source scripts/lib/e2e_harness.sh >/dev/null 2>&1
    HARNESS_TEST_NAME="xdg_isolation"
    orig_home="${HOME:-/orig/home}"
    export HOME="$orig_home" USERPROFILE="/orig/platform-home"
    export XDG_DATA_HOME="/orig/xdg-data" XDG_RUNTIME_DIR="/orig/xdg-runtime"
    export EE_PROFILE=thorough
    export EE_L2_PACK_CACHE_DIR="$WORK/parent-cache" EE_L2_PACK_CACHE_BYTES=2048 EE_L2_PACK_CACHE_DISABLE=1
    unset EE_EMBED_DOWNLOAD EE_EMBED_MODEL_DIR
    export EE_EMBED_MODEL_FIXTURE_DIR="$WORK/models"
    ws_isolated=
    with_temp_workspace ws_isolated
    physical_ws="$(cd "$ws_isolated" && pwd -P)" || exit 1
    if [ -z "$ws_isolated" ] || [ "$HOME" != "$physical_ws/home" ] || [ "$XDG_DATA_HOME" != "$physical_ws/xdg/data" ] \
        || [ "$XDG_CONFIG_HOME" != "$physical_ws/xdg/config" ] \
        || [ "$XDG_CACHE_HOME" != "$physical_ws/xdg/cache" ] \
        || [ "${EE_L2_PACK_CACHE_DIR:-}" != "$physical_ws/xdg/cache/ee/pack-l2" ] \
        || [ -n "${EE_L2_PACK_CACHE_BYTES+set}${EE_L2_PACK_CACHE_DISABLE+set}" ] \
        || [ "$XDG_STATE_HOME" != "$physical_ws/xdg/state" ] \
        || [ "${XDG_RUNTIME_DIR:-}" != "$physical_ws/xdg/run" ] \
        || [ "${USERPROFILE:-}" != "$HOME" ] \
        || [ -n "${EE_PROFILE+set}" ] \
        || [ "${EE_EMBED_MODEL_DIR:-}" != "$EE_EMBED_MODEL_FIXTURE_DIR" ] \
        || [ "${EE_EMBED_DOWNLOAD:-}" != "off" ]; then
        exit 1
    fi
    end_temp_workspace
    if [ "$HOME" != "$orig_home" ] || [ "$XDG_DATA_HOME" != "/orig/xdg-data" ] \
        || [ "${USERPROFILE:-}" != "/orig/platform-home" ] \
        || [ "${EE_PROFILE:-}" != thorough ] \
        || [ "${EE_L2_PACK_CACHE_DIR:-}" != "$WORK/parent-cache" ] \
        || [ "${EE_L2_PACK_CACHE_BYTES:-}" != 2048 ] || [ "${EE_L2_PACK_CACHE_DISABLE:-}" != 1 ] \
        || [ "${XDG_RUNTIME_DIR:-}" != "/orig/xdg-runtime" ] \
        || [ -n "${EE_EMBED_MODEL_DIR+set}" ] || [ -n "${EE_EMBED_DOWNLOAD+set}" ]; then
        exit 2
    fi
    unset USERPROFILE XDG_RUNTIME_DIR EE_PROFILE EE_L2_PACK_CACHE_DIR EE_L2_PACK_CACHE_BYTES EE_L2_PACK_CACHE_DISABLE
    export EE_EMBED_MODEL_DIR="$WORK/explicit"
    ws_second=
    with_temp_workspace ws_second
    [ -n "$ws_second" ] && [ "${USERPROFILE:-}" -ef "$ws_second/home" ] || exit 3
    export EE_PROFILE=compact EE_L2_PACK_CACHE_BYTES=1024 EE_L2_PACK_CACHE_DISABLE=0
    end_temp_workspace
    [ -z "${EE_L2_PACK_CACHE_DIR+set}${EE_L2_PACK_CACHE_BYTES+set}${EE_L2_PACK_CACHE_DISABLE+set}" ] || exit 4
    [ -z "${USERPROFILE+set}${XDG_RUNTIME_DIR+set}${EE_PROFILE+set}" ] && [ "${EE_EMBED_MODEL_DIR:-}" = "$WORK/explicit" ] || exit 4
)
if [ "$?" = "0" ]; then
    printf '  ok    %-30s with_temp_workspace isolates and restores HOME/XDG_*, profile and model\n' "xdg_isolation"
else
    printf '  FAIL  %-30s with_temp_workspace did not isolate/restore HOME/XDG_*, profile and model\n' "xdg_isolation"
    FAILURES=$((FAILURES + 1))
fi

# The workspace, DB and index must stay together if a test changes directory.
(
    source scripts/lib/e2e_harness.sh
    HARNESS_TEST_NAME="relative"
    cd -P "$WORK" || exit 1
    mkdir -p "temp parent/child" || exit 1
    export EE_E2E_TMPDIR="temp parent//./child/./" EE_E2E_KEEP=1
    ws=
    with_temp_workspace ws
    [[ "${ws%/*}" == "$PWD/temp parent/child" ]] || exit 1
    cd "$ws" || exit 1
    [[ "$ws" -ef . && "$HOME" -ef home && "$EE_INDEX_DIR" -ef index ]] || exit 1
    [[ "$EE_DATABASE_PATH" == "$ws/db/ee.db" && "${EE_DATABASE_PATH%/*}" -ef db ]] || exit 1
    (export EE_E2E_TMPDIR=..; with_temp_workspace other) 2>changed.err
    [ "$?" = 3 ] || exit 1
    end_temp_workspace
)
if [ "$?" = 0 ]; then
    printf '  ok    relative workspace survives cd\n'
else
    printf '  FAIL  workspace paths changed after cd\n'
    FAILURES=$((FAILURES + 1))
fi

# Checking after mktemp is too late. Even a refusal can leave files outside.
(
    source scripts/lib/e2e_harness.sh
    HARNESS_TEST_NAME="linked"
    cd -P "$WORK" || exit 1
    mkdir outside || exit 1
    ln -s outside linked || exit 1
    export EE_E2E_TMPDIR=linked EE_BIN="${EE_BIN:-$PWD/no-executable}"
    (with_temp_workspace ws) 2>workspace.err
    [ "$?" = 3 ] || exit 1
    (_ee_isolate_version_probe) 2>version.err
    [ "$?" = 3 ] || exit 1
    (harness_init linked) 2>init.err
    [ "$?" = 3 ] || exit 1
    EE_BIN="$WORK/no-executable" bash "$REPO_ROOT/scripts/e2e_doctor_health.sh" 2>doctor.err
    [ "$?" = 3 ] || exit 1
    entries="$(find outside -mindepth 1 -print)" || exit 1
    [ -z "$entries" ] || exit 1
    for invalid in / // /./ .. $'outside\n'; do
        resolved="$(EE_E2E_TMPDIR="$invalid" e2e_temp_root 2>>invalid.err)"
        [[ "$?" == 3 && -z "$resolved" ]] || exit 1
    done
)
if [ "$?" = 0 ]; then
    printf '  ok    invalid temporary roots refused before creation\n'
else
    printf '  FAIL  unsafe temporary root handling\n'
    FAILURES=$((FAILURES + 1))
fi

# The overhaul setup writes diagnostics even when workspace creation fails.
# A refusal alone cannot establish that none escaped through a linked parent.
(
    export EE_AGENT_BUILD_ROOT="$WORK/unused" EE_BINARY="$WORK/no-binary"
    export EE_E2E_KEEP_WORKSPACE=1 EE_E2E_WORKSPACE_CREATE_FAKE_HANG=1
    export EE_E2E_WORKSPACE_CREATE_TIMEOUT_SECONDS=0.1 EE_TEST_LOG_PATH=""
    unset EE_E2E_SETUP_META_DIR EE_E2E_RETENTION_MANIFEST
    # shellcheck source=scripts/e2e_overhaul/lib/shared.sh
    source "$REPO_ROOT/scripts/e2e_overhaul/lib/shared.sh" || exit 1
    cd -P "$WORK" || exit 1
    mkdir external || exit 1
    ln -s external alias || exit 1
    export EE_E2E_TMPDIR="scratch"
    for dest in workspace metadata manifest name; do
        (
            case "$dest" in
                workspace) export EE_E2E_TMPDIR="alias/tmp" ;;
                metadata) export EE_E2E_SETUP_META_DIR="alias/meta" ;;
                manifest) export EE_E2E_RETENTION_MANIFEST="alias/manifest" ;;
                name) epic_setup "../unexpected"; exit 1 ;;
            esac
            epic_setup linked
        ) 2>"$dest-refusal.err"
        [ "$?" = 3 ] || exit 1
    done
    entries="$(find external -mindepth 1 -print)" || exit 1
    [[ -z "$entries" && ! -e scratch ]] || exit 1
    (epic_setup timeout) 2>timeout.err
    [ "$?" = 3 ] || exit 1
    python3 - "$PWD/scratch" <<'PY' || exit 1
import json
from pathlib import Path
import sys

root = Path(sys.argv[1])
manifest, = root.glob("ee-e2e-timeout-setup-*/e2e_retention_manifest.json")
report = json.loads(manifest.read_text(encoding="utf-8"))
meta = Path(report["workspace_meta_path"])
result = json.loads(meta.read_text(encoding="utf-8"))
if (report["phase"] != "workspace_create_failed" or meta.parent != manifest.parent
        or result["tmpRoot"] != str(root) or result["timedOut"] is not True):
    sys.exit("setup timeout lost its diagnostic files")
PY
    # Standalone calls after epic_setup run with errexit disabled. The
    # final exit would turn an ignored seed failure into a passing epic.
    EPIC_WORKSPACE="$WORK"
    for loader in "$WORK/missing-loader" /usr/bin/false /usr/bin/true; do
        (
            set +e
            CORPUS_SEED="$loader"
            seed_corpus
            exit 0
        ) 2>>"$WORK/seed.err"
        rc=$?
        if [ "$loader" = /usr/bin/true ]; then
            [ "$rc" = 0 ] || exit 1
        else
            [ "$rc" = 3 ] || exit 1
        fi
    done
)
if [ "$?" = 0 ]; then
    printf '  ok    overhaul setup confines diagnostics and stops on corpus failure\n'
else
    printf '  FAIL  overhaul setup isolation, timeout or corpus handling\n'
    FAILURES=$((FAILURES + 1))
fi

# Exercise the shared verifier without a CLI. The missing-writer case has
# exactly as many hits as writers, including one from the seed.
(
    source scripts/lib/e2e_harness.sh
    python3 - "$WORK" <<'PY' || exit 1
import json
from pathlib import Path
import sys

for case in ("ok", "missing", "duplicate", "foreign", "reader", "count", "unseeded", "workspace"):
    root = Path(sys.argv[1]) / case
    root.mkdir()
    db = str(root / "workspace" / ".ee" / "ee.db")

    def emit(name, command, **fields):
        with (root / name).open("x", encoding="utf-8") as handle:
            json.dump(dict(schema="ee.response.v2", success=True, data=dict(command=command, **fields)), handle)

    emit("status.json", "index_status", databasePath=db, dbMemoryCount=True if case == "count" else 3)
    hits = []
    for i in range(3):
        content = ("sample seed record for read coalescing" if i == 0
                   else f"sample concurrent contention record {i} durable-under-load")
        memory = f"mem_{i:026d}"
        emit("seed.json" if i == 0 else f"remember-{i}.json", "remember", persisted=True, dry_run=False,
             memoryId=memory, memory_id=memory, content=content,
             workspace_id="wsp_wrong" if case == "workspace" and i == 2 else "wsp_test",
             database_path="outside" if case == "foreign" and i == 2 else db)
        hits.append(dict(memoryId=memory, docId=memory, content=content))
    emit("read-1.json", "search", status="success", query="sample seed", errors=[],
         results=hits[1:2] if case == "unseeded" else hits[:1],
         resultCount=0 if case == "reader" else 1)
    if case == "missing":
        hits.pop()
    if case == "duplicate":
        hits[-1] = hits[1]
    emit("search.json", "search", status="success", query="sample", errors=[], results=hits, resultCount=len(hits))
PY
    count="$(ee_index_memory_count "$WORK/ok/status.json" "$WORK/ok/workspace")" || exit 1
    [ "$count" = 3 ] || exit 1
    if ee_index_memory_count "$WORK/count/status.json" "$WORK/count/workspace" 2>"$WORK/count.err"; then
        exit 1
    fi
    hits="$(ee_verify_concurrent_writes "$WORK/ok" sample 2 1)" || exit 1
    [ "$hits" = 3 ] || exit 1
    for invalid in missing duplicate foreign reader unseeded workspace; do
        if ee_verify_concurrent_writes "$WORK/$invalid" sample 2 1 2>"$WORK/$invalid.err"; then
            exit 1
        fi
    done
)
if [ "$?" = 0 ]; then
    printf '  ok    concurrent searches account for every writer\n'
else
    printf '  FAIL  inconsistent concurrent write or search verification\n'
    FAILURES=$((FAILURES + 1))
fi

printf '\n'
if [ "$FAILURES" -ne 0 ]; then
    printf 'e2e_harness_test: %d arm(s) FAILED (work kept at %s)\n' "$FAILURES" "$WORK"
    exit 1
fi
printf 'e2e_harness_test: 14/14 arms passed\n'
exit 0
