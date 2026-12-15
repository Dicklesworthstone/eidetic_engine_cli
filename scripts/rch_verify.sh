#!/usr/bin/env bash
# RCHVC.1 - stable remote verification wrapper for focused Rust checks.
#
# This script is intentionally repo-local. It makes the explicit RCH path the
# easy path for agents and emits a JSON proof that can be pasted into Beads.

set -euo pipefail

if [ "${RCH_VERIFY_STABLE_REEXEC:-0}" != "1" ]; then
    RCH_VERIFY_ORIGINAL_SCRIPT_PATH="${RCH_VERIFY_ORIGINAL_SCRIPT_PATH:-$0}"
    export RCH_VERIFY_ORIGINAL_SCRIPT_PATH
    RCH_VERIFY_STABLE_REEXEC=1
    export RCH_VERIFY_STABLE_REEXEC
    if ! RCH_VERIFY_SCRIPT_SOURCE="$(< "$0")"; then
        echo "rch_verify: failed to read stable script source from $0" >&2
        exit 2
    fi
    exec bash -s -- "$@" <<<"$RCH_VERIFY_SCRIPT_SOURCE"
fi

SCRIPT_PATH="${RCH_VERIFY_ORIGINAL_SCRIPT_PATH:-$0}"
SCRIPT_DIR="$(cd "$(dirname "$SCRIPT_PATH")" && pwd -P)"

usage() {
    cat <<'EOF'
Usage: scripts/rch_verify.sh [options] -- <verifier command...>

Options:
  --dry-run                 Do not execute; emit the planned explicit rch exec proof
  --allow-raw               Allow non-Cargo commands; still runs through rch exec
  --bead-id <id>            Optional bead id for ledger rows and summaries
  --ledger <path>           Append one derived JSONL evidence row
  --event-log <path>        Append one ee.test_event.v1 command_end event row
  --summary                 Include bead-ready Markdown summary in the JSON proof
  --no-write                Do not write --ledger; render proof/summary only
  --rch-bin <path>          RCH binary (default: $RCH_BIN or rch)
  --project-root <path>     Local project root (default: cwd)
  --env <NAME=VALUE>        Pass an explicit environment override to the remote verifier command
  --skip-build-admission    Skip local ee diag build-admission preflight with proof degradation
  --build-admission-ee-bin <path>
                            ee binary to use for build-admission preflight
  --build-admission-min-free-bytes <bytes>
                            Required local free bytes for build-admission checks
  --artifact-destination <path>
                            Extra local artifact destination checked by build-admission
  --require-clean-tree      Refuse before RCH when the working tree is dirty
  --committed-tree          Verify the committed --treeish from a generated source export when safe
  --pinned-franken-stack    Verify --treeish with sibling path dependencies materialized
                            at the exact franken-stack.lock revisions; implies
                            --committed-tree and requires Cargo --locked
  --treeish <ref>           Committed-tree ref to prove (default: HEAD)
  --known-blocker-store <path>
                            Override the known RCH blocker cache path
  --known-blocker-override  Run through RCH despite a matching active known blocker
  --evict-known-blocker <selector>
                            Evict matching known-blocker record(s) by blocker_fingerprint,
                            blocker_kind, or command_hash without disabling the rest of the store
  --skip-known-blocker      Disable known-blocker cache read/write for this run
  --proof-broker-ledger <path>
                            Override the always-on proof-broker ledger path
  --proof-broker-ee-bin <path>
                            ee binary to use for proof-broker admission
  --proof-broker-bypass <reason>
                            Continue despite a non-dispatch broker verdict, with degraded evidence
  --worker-root-canary      Run a bounded read-only RCH worker topology canary; no verifier command required
  --json                    Accepted for symmetry; output is always JSON
  -h, --help                Show this help

Environment:
  RCH_VERIFY_ATTEMPT_TIMEOUT_MS  Live rch exec timeout budget (default: 1800000)
  RCH_VERIFY_PREFLIGHT_TIMEOUT_MS  Local helper probe timeout budget (default: 10000)
  RCH_VERIFY_TAIL_BYTES          Diagnostic stdout/stderr tail size (default: 4000)
  RCH_VERIFY_TMPDIR              Retained diagnostic artifact directory (default: /tmp)
  RCH_BUILD_TIMEOUT_SEC          Remote build timeout forwarded to rch exec
                                 (default: 900 for cargo build/check/bench/clippy)
  RCH_TEST_TIMEOUT_SEC           Remote test timeout forwarded to rch exec
                                 (default: 1800 for cargo test)
  RCH_VERIFY_DEFAULT_BUILD_TIMEOUT_SEC
                                 Default RCH_BUILD_TIMEOUT_SEC when unset (default: 900)
  RCH_VERIFY_DEFAULT_TEST_TIMEOUT_SEC
                                 Default RCH_TEST_TIMEOUT_SEC when unset (default: 1800)

Accepted Cargo verifier shapes:
  cargo check ...
  cargo test ...
  cargo bench ...
  cargo clippy ...
  cargo fmt --check ...
EOF
}

DRY_RUN=0
ALLOW_RAW=0
BEAD_ID=""
LEDGER_PATH=""
EVENT_LOG_PATH=""
INCLUDE_SUMMARY=0
NO_WRITE=0
ENV_OVERRIDES=()
BUILD_ADMISSION_ENABLED="${RCH_VERIFY_BUILD_ADMISSION:-1}"
BUILD_ADMISSION_EE_BIN="${RCH_VERIFY_EE_BIN:-${EE_BIN:-${EE_BINARY:-}}}"
BUILD_ADMISSION_MIN_FREE_BYTES="${RCH_VERIFY_BUILD_ADMISSION_MIN_FREE_BYTES:-1073741824}"
BUILD_ADMISSION_ARTIFACT_DESTINATIONS=()
REQUIRE_CLEAN_TREE=0
COMMITTED_TREE=0
PINNED_FRANKEN_STACK=0
FRANKEN_STACK_PREFLIGHT_ENABLED="${RCH_VERIFY_FRANKEN_STACK_PREFLIGHT:-1}"
TREEISH="HEAD"
KNOWN_BLOCKER_ENABLED="${RCH_VERIFY_KNOWN_BLOCKER_ENABLED:-1}"
KNOWN_BLOCKER_OVERRIDE=0
KNOWN_BLOCKER_EVICT_SELECTOR="${RCH_VERIFY_EVICT_KNOWN_BLOCKER:-}"
KNOWN_BLOCKER_STORE="${RCH_VERIFY_KNOWN_BLOCKER_STORE:-}"
KNOWN_BLOCKER_STORE_EXPLICIT=0
if [ -n "${RCH_VERIFY_KNOWN_BLOCKER_STORE:-}" ]; then
    KNOWN_BLOCKER_STORE_EXPLICIT=1
fi
KNOWN_BLOCKER_TTL_SECONDS="${RCH_VERIFY_KNOWN_BLOCKER_TTL_SECONDS:-21600}"
KNOWN_BLOCKER_MAX_ENTRIES="${RCH_VERIFY_KNOWN_BLOCKER_MAX_ENTRIES:-128}"
KNOWN_BLOCKER_JSON="null"
PROOF_BROKER_LEDGER="${RCH_VERIFY_PROOF_BROKER_LEDGER:-}"
PROOF_BROKER_EE_BIN="${RCH_VERIFY_PROOF_BROKER_EE_BIN:-}"
PROOF_BROKER_BYPASS_REASON="${RCH_VERIFY_PROOF_BROKER_BYPASS_REASON:-}"
PROOF_BROKER_ENABLED="${RCH_VERIFY_PROOF_BROKER_ENABLED:-1}"
PROOF_BROKER_LEASE_SECONDS="${RCH_VERIFY_PROOF_BROKER_LEASE_SECONDS:-}"
PROOF_BROKER_JSON="null"
WORKER_ROOT_CANARY=0
RCH_VERIFY_ATTEMPT_TIMEOUT_MS="${RCH_VERIFY_ATTEMPT_TIMEOUT_MS:-1800000}"
RCH_VERIFY_PREFLIGHT_TIMEOUT_MS="${RCH_VERIFY_PREFLIGHT_TIMEOUT_MS:-10000}"
RCH_VERIFY_TAIL_BYTES="${RCH_VERIFY_TAIL_BYTES:-4000}"
RCH_VERIFY_TMPDIR="${RCH_VERIFY_TMPDIR:-/tmp}"
RCH_VERIFY_DEFAULT_BUILD_TIMEOUT_SEC="${RCH_VERIFY_DEFAULT_BUILD_TIMEOUT_SEC:-900}"
RCH_VERIFY_DEFAULT_TEST_TIMEOUT_SEC="${RCH_VERIFY_DEFAULT_TEST_TIMEOUT_SEC:-1800}"
RCH_ATTEMPT_TIMED_OUT=false
RCH_STDOUT_BYTES=0
RCH_STDERR_BYTES=0
RCH_ARTIFACT_KINDS=()
RCH_ARTIFACT_PATHS=()
RCH_ARTIFACT_ATTEMPTS=()
RCH_ATTEMPT_STDOUT_FILE=""
RCH_ATTEMPT_STDERR_FILE=""
RCH_ATTEMPT_META_FILE=""
RCH_RUNTIME_JSON='{"status":"not_checked","client_path":null,"client_version":null,"client_compat":null,"daemon_version":null,"daemon_compat":null,"daemon_socket_path":null,"message":null}'
LOCAL_CARGO_PROCESSES_JSON='{"schema":"ee.rch_local_cargo_tripwire.v1","mode":"probe_processes","status":"not_run","count":0,"processes":[],"detectedLocalBuilds":[],"reason":"not requested"}'
CARGO_CONFIG_PROVENANCE_JSON='{"schema":"ee.rch.cargo_config_provenance.v1","status":"not_computed","source_attested":false,"command_locked":false,"sources":[],"external_resolution_sources":[],"blocking_sources":[],"provenance_hash":null,"refusal_reason":null,"repair":null}'
FRANKEN_STACK_JSON='{"schema":"ee.rch.franken_stack.v1","status":"not_computed","mode":"live","applicable":false,"command_locked":false,"remote_source_verified":false,"repositories":[],"blocking_codes":[],"manifest_hash":null,"repair":null}'
PINNED_BUNDLE_CACHE_STATUS="not_applicable"
PINNED_BUNDLE_CONTENT_HASH=""
PINNED_BUNDLE_FINAL_ROOT=""
PINNED_BUNDLE_REUSED=0
COMMITTED_TREE_EXPORT_BASE=""
host_can_run_executable() {
    local candidate="${1:-}"
    [ -n "$candidate" ] || return 1
    [ -x "$candidate" ] || return 1
    command -v file >/dev/null 2>&1 || return 0

    local host_kind file_info
    host_kind="$(uname -s 2>/dev/null || printf unknown)"
    file_info="$(file -b "$candidate" 2>/dev/null || true)"
    case "$host_kind:$file_info" in
        Darwin:*Mach-O*) return 0 ;;
        Darwin:*script*|Darwin:*text*) return 0 ;;
        Darwin:*) return 1 ;;
        Linux:*ELF*) return 0 ;;
        Linux:*script*|Linux:*text*) return 0 ;;
        Linux:*) return 1 ;;
        *) return 0 ;;
    esac
}

# bd-reality-core-convergence-1azkt.18: "Cross-platform scripts converge
# without machine-specific absolute paths." These five candidates hardcoded one
# developer's home directory in the verification wrapper every agent runs.
#
# The chain below is resilient -- host_can_run_executable skips what does not
# exist and it falls back to bare `rch` -- so this was never BROKEN elsewhere,
# only wrong-by-name and silently degraded to the PATH lookup. Deriving from
# ${HOME} is byte-identical on the machine these were written for and correct
# on any other, so nothing about today's behaviour changes.
#
# Both expansions carry a default because this script runs under `set -u`, so a
# bare ${HOME} would ABORT on a host that does not export it -- containers and
# cron being the usual ones. Aborting here would be a worse portability failure
# than the hardcoded paths were: these are the first lines that execute, and
# the fallback below is the honest outcome anyway, since a nonexistent
# candidate is skipped and the chain lands on `rch` from PATH.
RCH_MANIFEST_FIX_SIDECAR_BIN="${HOME:-/nonexistent}/.local/bin/rch-manifestfix-20260605-5"
RCH_E327_SIDECAR_BIN="${HOME:-/nonexistent}/.local/bin/rch-33720a8"
# No portable derivation exists for this one: it names a specific external
# volume, not a location under $HOME. Made overridable instead of rewritten,
# so a host without that volume can point it somewhere real rather than
# relying on the candidate simply failing.
RCH_MACOS_SOURCE_BIN="${RCH_MACOS_SOURCE_BIN:-/Volumes/USBNVME16TB/temp_agent_space/rch-macos-target/debug/rch}"
DEFAULT_RCH_BIN="${HOME:-/nonexistent}/projects/remote_compilation_helper/target-local/release/rch"
RCH_LOCAL_BIN="${HOME:-/nonexistent}/.local/bin/rch"
RCH_PATH_BIN="$(command -v rch 2>/dev/null || true)"
if [ -z "${RCH_BIN:-}" ]; then
    # Prefer the currently installed client. Older sidecar clients are kept as
    # last-resort fallbacks because their worker wrappers may lag daemon fixes.
    for rch_candidate in \
        "$RCH_LOCAL_BIN" \
        "$RCH_PATH_BIN" \
        "$DEFAULT_RCH_BIN" \
        "$RCH_MACOS_SOURCE_BIN" \
        "$RCH_MANIFEST_FIX_SIDECAR_BIN" \
        "$RCH_E327_SIDECAR_BIN"
    do
        if host_can_run_executable "$rch_candidate"; then
            RCH_BIN="$rch_candidate"
            break
        fi
    done
fi
if [ -z "${RCH_BIN:-}" ]; then
    RCH_BIN="rch"
fi
PROJECT_ROOT="$PWD"
# Same acceptance line. This default only needs to be unique per user, and
# ${USER} is what the literal was spelling out by hand -- identical on the
# machine it was written for. Still overridable via RCH_ALIAS_PROJECT_ROOT.
#
# `id -un` rather than a bare ${USER}: this runs under `set -u`, and USER is
# routinely absent in containers, where LOGNAME usually is too. Falling back
# through both to `id -un` keeps the path per-user everywhere instead of
# aborting the script or collapsing every user onto one shared directory.
DEFAULT_RCH_ALIAS_PROJECT_ROOT="/tmp/rch-users-${USER:-${LOGNAME:-$(id -un 2>/dev/null || echo unknown)}}"

validate_env_override() {
    local item="${1:?environment override required}"
    local name="${item%%=*}"
    if [ "$item" = "$name" ] || [ -z "$name" ]; then
        echo "rch_verify: --env requires NAME=VALUE, got: $item" >&2
        exit 2
    fi
    case "$name" in
        [A-Za-z_]*)
            case "$name" in
                *[!A-Za-z0-9_]*)
                    echo "rch_verify: invalid --env name: $name" >&2
                    exit 2
                    ;;
            esac
            ;;
        *)
            echo "rch_verify: invalid --env name: $name" >&2
            exit 2
            ;;
    esac
    printf '%s' "$item"
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --dry-run) DRY_RUN=1; shift ;;
        --allow-raw) ALLOW_RAW=1; shift ;;
        --bead-id) BEAD_ID="${2:?--bead-id requires a value}"; shift 2 ;;
        --ledger) LEDGER_PATH="${2:?--ledger requires a value}"; shift 2 ;;
        --event-log) EVENT_LOG_PATH="${2:?--event-log requires a value}"; shift 2 ;;
        --summary) INCLUDE_SUMMARY=1; shift ;;
        --no-write) NO_WRITE=1; shift ;;
        --rch-bin) RCH_BIN="${2:?--rch-bin requires a value}"; shift 2 ;;
        --project-root) PROJECT_ROOT="${2:?--project-root requires a value}"; shift 2 ;;
        --env) ENV_OVERRIDES+=("$(validate_env_override "${2:?--env requires NAME=VALUE}")"); shift 2 ;;
        --skip-build-admission) BUILD_ADMISSION_ENABLED=0; shift ;;
        --build-admission-ee-bin) BUILD_ADMISSION_EE_BIN="${2:?--build-admission-ee-bin requires a value}"; shift 2 ;;
        --build-admission-min-free-bytes) BUILD_ADMISSION_MIN_FREE_BYTES="${2:?--build-admission-min-free-bytes requires a value}"; shift 2 ;;
        --artifact-destination) BUILD_ADMISSION_ARTIFACT_DESTINATIONS+=("${2:?--artifact-destination requires a value}"); shift 2 ;;
        --require-clean-tree) REQUIRE_CLEAN_TREE=1; shift ;;
        --committed-tree) COMMITTED_TREE=1; shift ;;
        --pinned-franken-stack) PINNED_FRANKEN_STACK=1; COMMITTED_TREE=1; shift ;;
        --treeish) TREEISH="${2:?--treeish requires a value}"; shift 2 ;;
        --known-blocker-store) KNOWN_BLOCKER_STORE="${2:?--known-blocker-store requires a value}"; KNOWN_BLOCKER_STORE_EXPLICIT=1; shift 2 ;;
        --known-blocker-override) KNOWN_BLOCKER_OVERRIDE=1; shift ;;
        --evict-known-blocker) KNOWN_BLOCKER_EVICT_SELECTOR="${2:?--evict-known-blocker requires a selector}"; shift 2 ;;
        --skip-known-blocker) KNOWN_BLOCKER_ENABLED=0; shift ;;
        --proof-broker-ledger) PROOF_BROKER_LEDGER="${2:?--proof-broker-ledger requires a value}"; PROOF_BROKER_ENABLED=1; shift 2 ;;
        --proof-broker-ee-bin) PROOF_BROKER_EE_BIN="${2:?--proof-broker-ee-bin requires a value}"; shift 2 ;;
        --proof-broker-bypass) PROOF_BROKER_BYPASS_REASON="${2:?--proof-broker-bypass requires a value}"; shift 2 ;;
        --worker-root-canary) WORKER_ROOT_CANARY=1; shift ;;
        --json) shift ;;
        -h|--help) usage; exit 0 ;;
        --) shift; break ;;
        *)
            echo "rch_verify: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ "$#" -eq 0 ] && [ "$WORKER_ROOT_CANARY" -ne 1 ]; then
    echo "rch_verify: verifier command is required after --" >&2
    usage >&2
    exit 2
fi

if [ -z "$KNOWN_BLOCKER_STORE" ]; then
    KNOWN_BLOCKER_STORE="$PROJECT_ROOT/.ee/derived/rch/known_blockers.jsonl"
fi
if [ "$PROOF_BROKER_ENABLED" = "1" ] && [ -z "$PROOF_BROKER_LEDGER" ]; then
    PROOF_BROKER_LEDGER="$PROJECT_ROOT/.ee/derived/rch/proof_broker_ledger.json"
fi

SOURCE_PROJECT_ROOT="$PROJECT_ROOT"
COMMAND=("$@")

command_string() {
    local out="" arg
    for arg in "$@"; do
        if [ -z "$out" ]; then
            out="$arg"
        else
            out="$out $arg"
        fi
    done
    printf '%s' "$out"
}

contains_forbidden_text() {
    local text
    text="$(command_string "$@")"
    case "$text" in
        *"rm -rf"*|*"rm -f"*|*"git reset"*|*"git clean"*|*"git checkout"*|*"git stash"*|*"mkfs"*|*" dd "*|*"drop database"*)
            return 0
            ;;
        *)
            return 1
            ;;
    esac
}

classify_command() {
    if [ "${COMMAND[0]}" != "cargo" ]; then
        if [ "$ALLOW_RAW" -eq 1 ]; then
            printf 'raw'
            return 0
        fi
        printf 'rejected'
        return 0
    fi

    local subcommand="${COMMAND[1]:-}"
    case "$subcommand" in
        build) printf 'cargo_build' ;;
        check) printf 'cargo_check' ;;
        test) printf 'cargo_test' ;;
        bench) printf 'cargo_bench' ;;
        clippy) printf 'cargo_clippy' ;;
        fmt)
            local arg
            for arg in "${COMMAND[@]}"; do
                if [ "$arg" = "--check" ]; then
                    printf 'cargo_fmt_check'
                    return 0
                fi
            done
            printf 'rejected'
            ;;
        *) printf 'rejected' ;;
    esac
}

command_uses_locked() {
    local index arg
    for ((index = 2; index < ${#COMMAND[@]}; index++)); do
        arg="${COMMAND[$index]}"
        if [ "$arg" = "--" ]; then
            break
        fi
        if [ "$arg" = "--locked" ]; then
            return 0
        fi
    done
    return 1
}

json_array() {
    python3 -c 'import json, sys; print(json.dumps(sys.argv[1:], separators=(",", ":")))' "$@"
}

json_quote() {
    python3 -c 'import json, sys; print(json.dumps(sys.argv[1]))' "$1"
}

positive_integer_or_die() {
    local name="$1"
    local value="$2"
    case "$value" in
        ''|*[!0-9]*)
            echo "rch_verify: $name must be a positive integer, got: $value" >&2
            exit 2
            ;;
        0)
            echo "rch_verify: $name must be greater than zero" >&2
            exit 2
            ;;
    esac
}

positive_integer_if_set_or_die() {
    local name="$1"
    local value="${2:-}"
    if [ -z "$value" ]; then
        return 0
    fi
    positive_integer_or_die "$name" "$value"
}

apply_default_remote_timeouts() {
    case "$COMMAND_KIND" in
        cargo_build|cargo_check|cargo_bench|cargo_clippy)
            if [ -z "${RCH_BUILD_TIMEOUT_SEC:-}" ]; then
                RCH_BUILD_TIMEOUT_SEC="$RCH_VERIFY_DEFAULT_BUILD_TIMEOUT_SEC"
            fi
            ;;
        cargo_test)
            if [ -z "${RCH_TEST_TIMEOUT_SEC:-}" ]; then
                RCH_TEST_TIMEOUT_SEC="$RCH_VERIFY_DEFAULT_TEST_TIMEOUT_SEC"
            fi
            ;;
    esac
}

remote_timeout_fingerprint() {
    printf 'build:%s,test:%s' "${RCH_BUILD_TIMEOUT_SEC:-unset}" "${RCH_TEST_TIMEOUT_SEC:-unset}"
}

json_file_field() {
    local path="$1"
    local field="$2"
    python3 - "$path" "$field" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    payload = json.load(handle)
value = payload.get(sys.argv[2])
if isinstance(value, bool):
    print("true" if value else "false")
elif value is None:
    print("")
else:
    print(value)
PY
}

json_text_field() {
    local payload="$1"
    local field="$2"
    JSON_INPUT="$payload" JSON_FIELD="$field" python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["JSON_INPUT"])
value = payload.get(os.environ["JSON_FIELD"])
if isinstance(value, bool):
    print("true" if value else "false")
elif value is None:
    print("")
else:
    print(value)
PY
}

file_bytes() {
    local path="$1"
    if [ -z "$path" ] || [ ! -e "$path" ]; then
        printf '0'
        return 0
    fi
    wc -c <"$path" | tr -d ' '
}

capture_command_with_timeout() {
    local timeout_ms="$1"
    local cwd="$2"
    shift 2
    python3 - "$timeout_ms" "$cwd" "$@" <<'PY'
import json
import os
import signal
import subprocess
import sys
import time

timeout_ms = int(sys.argv[1])
cwd = sys.argv[2]
argv = sys.argv[3:]
started = time.monotonic()
timed_out = False
status = 0
output = b""

try:
    process = subprocess.Popen(
        argv,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
except OSError as error:
    elapsed_ms = int((time.monotonic() - started) * 1000)
    print(json.dumps({
        "status": 126,
        "timed_out": False,
        "elapsed_ms": elapsed_ms,
        "output": f"{type(error).__name__}: {error}",
    }, sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)
try:
    output, _ = process.communicate(timeout=timeout_ms / 1000)
    status = process.returncode
except subprocess.TimeoutExpired:
    timed_out = True
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    except Exception:
        process.terminate()
    try:
        output, _ = process.communicate(timeout=1)
    except subprocess.TimeoutExpired:
        try:
            os.killpg(process.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        except Exception:
            process.kill()
        output, _ = process.communicate()
    status = 124

elapsed_ms = int((time.monotonic() - started) * 1000)
print(json.dumps({
    "status": status,
    "timed_out": timed_out,
    "elapsed_ms": elapsed_ms,
    "output": output.decode("utf-8", "replace"),
}, sort_keys=True, separators=(",", ":")))
PY
}

prepare_attempt_artifacts() {
    local attempt="$1"
    RCH_ATTEMPT_STDOUT_FILE="$(mktemp "$RCH_VERIFY_TMPDIR/rch-verify-${attempt}-stdout.XXXXXX")" || exit 2
    RCH_ATTEMPT_STDERR_FILE="$(mktemp "$RCH_VERIFY_TMPDIR/rch-verify-${attempt}-stderr.XXXXXX")" || exit 2
    RCH_ATTEMPT_META_FILE="$(mktemp "$RCH_VERIFY_TMPDIR/rch-verify-${attempt}-meta.XXXXXX")" || exit 2
}

record_attempt_artifacts() {
    local attempt="$1"
    if [ -n "$RCH_ATTEMPT_STDOUT_FILE" ]; then
        RCH_ARTIFACT_KINDS+=("stdout")
        RCH_ARTIFACT_PATHS+=("$RCH_ATTEMPT_STDOUT_FILE")
        RCH_ARTIFACT_ATTEMPTS+=("$attempt")
    fi
    if [ -n "$RCH_ATTEMPT_STDERR_FILE" ]; then
        RCH_ARTIFACT_KINDS+=("stderr")
        RCH_ARTIFACT_PATHS+=("$RCH_ATTEMPT_STDERR_FILE")
        RCH_ARTIFACT_ATTEMPTS+=("$attempt")
    fi
}

attempt_artifacts_json() {
    python3 - "$@" <<'PY'
import hashlib
import json
import sys
from pathlib import Path

items = []
args = sys.argv[1:]
for index in range(0, len(args), 3):
    try:
        kind, path, attempt = args[index:index + 3]
    except ValueError:
        continue
    if path:
        artifact = {"kind": kind, "path": path, "attempt": attempt}
        try:
            with Path(path).open("rb") as stream:
                digest = hashlib.sha256()
                size = 0
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(chunk)
                    size += len(chunk)
                artifact.update(sha256=digest.hexdigest(), bytes=size)
        except OSError:
            pass
        items.append(artifact)
print(json.dumps(items, sort_keys=True, separators=(",", ":")))
PY
}

artifact_tail() {
    local kind="$1"
    local index
    for index in "${!RCH_ARTIFACT_KINDS[@]}"; do
        if [ "${RCH_ARTIFACT_KINDS[$index]}" = "$kind" ] && [ -r "${RCH_ARTIFACT_PATHS[$index]}" ]; then
            cat "${RCH_ARTIFACT_PATHS[$index]}"
        fi
    done | tail_text
}

run_process_with_timeout() {
    local stdout_file="$1"
    local stderr_file="$2"
    local meta_file="$3"
    local cwd="$4"
    shift 4
    python3 - "$RCH_VERIFY_ATTEMPT_TIMEOUT_MS" "$stdout_file" "$stderr_file" "$meta_file" "$cwd" "$@" <<'PY'
import json
import os
import signal
import subprocess
import sys
import time

timeout_ms = int(sys.argv[1])
stdout_path = sys.argv[2]
stderr_path = sys.argv[3]
meta_path = sys.argv[4]
cwd = sys.argv[5]
argv = sys.argv[6:]
started = time.monotonic()
timed_out = False
status = 0

with open(stdout_path, "wb") as stdout_file, open(stderr_path, "wb") as stderr_file:
    process = subprocess.Popen(
        argv,
        cwd=cwd,
        stdout=stdout_file,
        stderr=stderr_file,
        start_new_session=True,
    )
    try:
        status = process.wait(timeout=timeout_ms / 1000)
    except subprocess.TimeoutExpired:
        timed_out = True
        try:
            os.killpg(process.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        except Exception:
            process.terminate()
        try:
            process.wait(timeout=1)
        except subprocess.TimeoutExpired:
            # Kill only the process group this wrapper created; never scan for peers.
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            except Exception:
                process.kill()
            process.wait()
        status = 124

elapsed_ms = int((time.monotonic() - started) * 1000)
meta = {
    "status": status,
    "timed_out": timed_out,
    "elapsed_ms": elapsed_ms,
    "stdout_bytes": os.path.getsize(stdout_path) if os.path.exists(stdout_path) else 0,
    "stderr_bytes": os.path.getsize(stderr_path) if os.path.exists(stderr_path) else 0,
}
with open(meta_path, "w", encoding="utf-8") as handle:
    json.dump(meta, handle, sort_keys=True, separators=(",", ":"))
sys.exit(status)
PY
}

json_object_not_run() {
    printf '{"status":"not_run","admitted":null,"ee_bin":null,"min_free_bytes":null,"checks":[],"degraded_codes":[],"message":null}'
}

local_cargo_processes_not_run_json() {
    local reason="${1:-not requested}"
    LOCAL_CARGO_PROCESSES_REASON="$reason" python3 - <<'PY'
import json
import os

payload = {
    "schema": "ee.rch_local_cargo_tripwire.v1",
    "mode": "probe_processes",
    "status": "not_run",
    "count": 0,
    "processes": [],
    "detectedLocalBuilds": [],
    "reason": os.environ.get("LOCAL_CARGO_PROCESSES_REASON") or "not requested",
}
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

local_cargo_processes_unavailable_json() {
    local reason="${1:-local cargo tripwire unavailable}"
    LOCAL_CARGO_PROCESSES_REASON="$reason" python3 - <<'PY'
import json
import os

payload = {
    "schema": "ee.rch_local_cargo_tripwire.v1",
    "mode": "probe_processes",
    "status": "unavailable",
    "count": 0,
    "processes": [],
    "detectedLocalBuilds": [],
    "reason": os.environ.get("LOCAL_CARGO_PROCESSES_REASON") or "local cargo tripwire unavailable",
}
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

compute_local_cargo_processes_json() {
    if [ -n "${RCH_VERIFY_LOCAL_CARGO_PROCESSES_JSON:-}" ]; then
        printf '%s\n' "$RCH_VERIFY_LOCAL_CARGO_PROCESSES_JSON"
        return 0
    fi
    if [ "${RCH_VERIFY_LOCAL_CARGO_SCAN:-1}" = "0" ]; then
        local_cargo_processes_not_run_json "disabled by RCH_VERIFY_LOCAL_CARGO_SCAN=0"
        return 0
    fi
    if [ "$INCLUDE_SUMMARY" -ne 1 ] && [ "${RCH_VERIFY_LOCAL_CARGO_SCAN:-0}" != "1" ] && [ -z "$PROOF_BROKER_LEDGER" ]; then
        local_cargo_processes_not_run_json "only scanned for --summary unless RCH_VERIFY_LOCAL_CARGO_SCAN=1"
        return 0
    fi
    if [ -n "${RCH_VERIFY_FAKE_OUTPUT:-}" ] && [ "${RCH_VERIFY_LOCAL_CARGO_SCAN:-0}" != "1" ]; then
        local_cargo_processes_not_run_json "fake RCH transcript without explicit local Cargo scan"
        return 0
    fi
    if [ "$DRY_RUN" -eq 1 ] && [ "${RCH_VERIFY_LOCAL_CARGO_SCAN:-0}" != "1" ]; then
        local_cargo_processes_not_run_json "dry-run skips active process scan because wrapper argv contains the planned remote cargo payload"
        return 0
    fi

    local tripwire="$SCRIPT_DIR/check-local-cargo-tripwire.sh"
    if [ ! -r "$tripwire" ]; then
        local_cargo_processes_unavailable_json "check-local-cargo-tripwire.sh is not readable"
        return 0
    fi

    local output exit_code
    set +e
    output="$(bash "$tripwire" --probe-processes --json 2>/dev/null)"
    exit_code=$?
    set -e
    if [ -z "$output" ]; then
        local_cargo_processes_unavailable_json "check-local-cargo-tripwire.sh emitted no JSON"
        return 0
    fi
    LOCAL_CARGO_PROCESSES_OUTPUT="$output" \
    LOCAL_CARGO_PROCESSES_EXIT_CODE="$exit_code" \
    python3 - <<'PY'
import json
import os
import re

raw = os.environ.get("LOCAL_CARGO_PROCESSES_OUTPUT", "")
exit_code = int(os.environ.get("LOCAL_CARGO_PROCESSES_EXIT_CODE") or "0")
# `[^/\s...]`, NOT `[^\\s...]`. In a RAW string `\\s` inside a character class
# is not the whitespace class -- it is the two literal characters `\` and `s`.
# So the old class excluded the LETTER s and did not exclude `/`, which broke
# redaction three ways (measured 2026-10-19):
#   /Users/sam/x       -> /Users/sam/x            NOT REDACTED AT ALL
#   /Users/jessica/w   -> /Users/<r>ssica/w       username partly leaked
#   /Users/bob/notes   -> /Users/<r>s             path eaten past the user
# A username that merely STARTS with `s` was published verbatim. The correct
# form is already used three times in this same file (:945, :1215, :5615).
user_path = re.compile(r"/Users/[^/\s\"'`,;:]+")

def redact_local_paths(value):
    if isinstance(value, str):
        return user_path.sub("<redacted-user-path>", value)
    if isinstance(value, list):
        return [redact_local_paths(item) for item in value]
    if isinstance(value, dict):
        return {key: redact_local_paths(item) for key, item in value.items()}
    return value

try:
    payload = json.loads(raw)
except Exception:
    payload = {
        "schema": "ee.rch_local_cargo_tripwire.v1",
        "mode": "probe_processes",
        "status": "unavailable",
        "count": 0,
        "processes": [],
        "detectedLocalBuilds": [],
        "reason": "check-local-cargo-tripwire.sh emitted invalid JSON",
        "exit_code": exit_code,
    }
else:
    payload.setdefault("schema", "ee.rch_local_cargo_tripwire.v1")
    payload.setdefault("mode", "probe_processes")
    payload.setdefault("processes", [])
    payload.setdefault("detectedLocalBuilds", [])
    payload["exit_code"] = exit_code
payload = redact_local_paths(payload)
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

csv_json_array() {
    CSV_INPUT="${1:-}" python3 - <<'PY'
import json
import os

seen = []
for item in os.environ.get("CSV_INPUT", "").split(","):
    item = item.strip()
    if item and item not in seen:
        seen.append(item)
print(json.dumps(seen, separators=(",", ":")))
PY
}

build_admission_skipped_json() {
    local reason="${1:?skip reason required}"
    local ee_bin="${2:-}"
    BUILD_ADMISSION_REASON="$reason" \
    BUILD_ADMISSION_EE_BIN_VALUE="$ee_bin" \
    BUILD_ADMISSION_MIN_FREE_BYTES_VALUE="$BUILD_ADMISSION_MIN_FREE_BYTES" \
    python3 - <<'PY'
import json
import os

payload = {
    "status": "skipped",
    "admitted": None,
    "ee_bin": os.environ.get("BUILD_ADMISSION_EE_BIN_VALUE") or None,
    "min_free_bytes": int(os.environ.get("BUILD_ADMISSION_MIN_FREE_BYTES_VALUE") or 0),
    "checks": [],
    "degraded_codes": [],
    "message": os.environ.get("BUILD_ADMISSION_REASON") or None,
}
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

# EXECUTES-HERE, NOT MERELY EXECUTABLE (bd-reality-core-convergence-1azkt.5, B2
# escape 5). scripts/lib/ee_binary_resolution.sh already owns this question and
# 24 scripts source it, including scripts/verify.sh. Neither RCH harness did --
# and the pinned lane is exactly where a wrong-platform artifact lands, because
# an RCH run can exit 0 having written a LINUX ELF over a macOS target dir.
#
# Sourced lazily inside the resolver so the top-of-file re-exec block is
# untouched; the lib defines functions only.
ee_binary_executes_here_or_lib_missing() {
    local binary="$1"
    if ! declare -F ee_binary_executes_here >/dev/null 2>&1; then
        # shellcheck source=scripts/lib/ee_binary_resolution.sh
        . "$SCRIPT_DIR/lib/ee_binary_resolution.sh" 2>/dev/null || return 0
    fi
    ee_binary_executes_here "$binary"
}

candidate_ee_bin() {
    if [ -n "$BUILD_ADMISSION_EE_BIN" ]; then
        # An EXPLICITLY supplied binary was returned blind: no check at all.
        if ! ee_binary_executes_here_or_lib_missing "$BUILD_ADMISSION_EE_BIN"; then
            return 1
        fi
        printf '%s' "$BUILD_ADMISSION_EE_BIN"
        return 0
    fi

    local candidate version_probe version_output version_timed_out
    for candidate in \
        "${CARGO_TARGET_DIR:-}/debug/ee" \
        "${CARGO_TARGET_DIR:-}/release/ee" \
        "$PROJECT_ROOT/target/debug/ee" \
        "$PROJECT_ROOT/target/release/ee"
    do
        # `-x` IS THE EXECUTABLE BIT, NOT "CAN RUN HERE": a Linux ELF has it set
        # on macOS. And the probe below accepted any NON-EMPTY output, which an
        # error message satisfies -- capture_command_with_timeout folds stderr
        # into `output` (stderr=subprocess.STDOUT), so a foreign binary returned
        # "exec format error: <path>" and PASSED this guard. Measured: that
        # candidate exits 126 with non-empty output, which is why the run got as
        # far as "ee diag build-admission did not emit valid JSON: OSError:
        # [Errno 8] Exec format error" instead of naming the real cause here.
        if [ -n "$candidate" ] && [ -x "$candidate" ] \
            && ee_binary_executes_here_or_lib_missing "$candidate"; then
            version_probe="$(capture_command_with_timeout "$RCH_VERIFY_PREFLIGHT_TIMEOUT_MS" "$PROJECT_ROOT" "$candidate" --version)"
            version_timed_out="$(json_text_field "$version_probe" timed_out)"
            version_output="$(json_text_field "$version_probe" output)"
            if [ "$version_timed_out" != "true" ] && [ -n "${version_output//[[:space:]]/}" ]; then
                printf '%s' "$candidate"
                return 0
            fi
        fi
    done
    return 1
}

compute_build_admission_json() {
    if [ "$BUILD_ADMISSION_ENABLED" != "1" ]; then
        build_admission_skipped_json "disabled by --skip-build-admission or RCH_VERIFY_BUILD_ADMISSION=0" ""
        return 0
    fi
    if [ "$DRY_RUN" -eq 1 ]; then
        build_admission_skipped_json "dry-run does not execute build-admission" ""
        return 0
    fi
    if [ -n "${RCH_VERIFY_FAKE_OUTPUT:-}" ] && [ -z "$BUILD_ADMISSION_EE_BIN" ]; then
        build_admission_skipped_json "fake RCH transcript without explicit ee binary" ""
        return 0
    fi

    local ee_bin
    if ! ee_bin="$(candidate_ee_bin)"; then
        BUILD_ADMISSION_MESSAGE="no executable ee binary found for build-admission preflight" \
        BUILD_ADMISSION_MIN_FREE_BYTES_VALUE="$BUILD_ADMISSION_MIN_FREE_BYTES" \
        python3 - <<'PY'
import json
import os

payload = {
    "status": "unavailable",
    "admitted": None,
    "ee_bin": None,
    "min_free_bytes": int(os.environ.get("BUILD_ADMISSION_MIN_FREE_BYTES_VALUE") or 0),
    "checks": [],
    "degraded_codes": [],
    "message": os.environ.get("BUILD_ADMISSION_MESSAGE"),
}
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
        return 0
    fi

    local args=(
        "$ee_bin" "--workspace" "$PROJECT_ROOT" "diag" "build-admission" "--json"
        "--mode" "remote-dispatch"
        "--min-free-bytes" "$BUILD_ADMISSION_MIN_FREE_BYTES"
    )
    local destination
    for destination in "${BUILD_ADMISSION_ARTIFACT_DESTINATIONS[@]}"; do
        args+=("--artifact-destination" "$destination")
    done

    local output exit_code admission_probe admission_timed_out
    admission_probe="$(capture_command_with_timeout "$RCH_VERIFY_PREFLIGHT_TIMEOUT_MS" "$PROJECT_ROOT" "${args[@]}")"
    output="$(json_text_field "$admission_probe" output)"
    exit_code="$(json_text_field "$admission_probe" status)"
    admission_timed_out="$(json_text_field "$admission_probe" timed_out)"
    if { [ "$exit_code" -eq 1 ] || [ "$exit_code" -eq 2 ]; } && [ "$admission_timed_out" != "true" ] && printf '%s' "$output" | grep -q -- '--mode'; then
        local legacy_args=(
            "$ee_bin" "--workspace" "$PROJECT_ROOT" "diag" "build-admission" "--json"
            "--min-free-bytes" "$BUILD_ADMISSION_MIN_FREE_BYTES"
        )
        for destination in "${BUILD_ADMISSION_ARTIFACT_DESTINATIONS[@]}"; do
            legacy_args+=("--artifact-destination" "$destination")
        done
        admission_probe="$(capture_command_with_timeout "$RCH_VERIFY_PREFLIGHT_TIMEOUT_MS" "$PROJECT_ROOT" "${legacy_args[@]}")"
        output="$(json_text_field "$admission_probe" output)"
        exit_code="$(json_text_field "$admission_probe" status)"
        admission_timed_out="$(json_text_field "$admission_probe" timed_out)"
    fi
    if [ "$admission_timed_out" = "true" ]; then
        output="${output}
[RCH_VERIFY] build-admission preflight timed out after ${RCH_VERIFY_PREFLIGHT_TIMEOUT_MS}ms"
    fi

    BUILD_ADMISSION_OUTPUT="$output" \
    BUILD_ADMISSION_EXIT_CODE="$exit_code" \
    BUILD_ADMISSION_EE_BIN_VALUE="$ee_bin" \
    BUILD_ADMISSION_MIN_FREE_BYTES_VALUE="$BUILD_ADMISSION_MIN_FREE_BYTES" \
    python3 - <<'PY'
import hashlib
import json
import os
import re

raw = os.environ.get("BUILD_ADMISSION_OUTPUT", "")
exit_code = int(os.environ.get("BUILD_ADMISSION_EXIT_CODE") or 0)
ee_bin = os.environ.get("BUILD_ADMISSION_EE_BIN_VALUE") or None
min_free = int(os.environ.get("BUILD_ADMISSION_MIN_FREE_BYTES_VALUE") or 0)

def redact(text):
    text = re.sub(r"\x1b\[[0-9;]*m", "", text or "")
    text = re.sub(r"/Users/[^/\s]+", "/Users/<redacted>", text)
    text = re.sub(r"(?i)(token|secret|password|api[_-]?key)=\S+", r"\1=<redacted>", text)
    return text[-1200:]

base = {
    "status": "unavailable",
    "admitted": None,
    "ee_bin": ee_bin,
    "min_free_bytes": min_free,
    "checks": [],
    "degraded_codes": [],
    "message": None,
    "exit_code": exit_code,
    "raw_hash": "sha256:" + hashlib.sha256(raw.encode("utf-8", "replace")).hexdigest(),
}

try:
    payload = json.loads(raw)
except Exception:
    base["message"] = "ee diag build-admission did not emit valid JSON: " + redact(raw)
    print(json.dumps(base, sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)

data = payload.get("data") if isinstance(payload, dict) else None
if exit_code != 0 or not isinstance(data, dict) or payload.get("success") is not True:
    base["message"] = "ee diag build-admission did not return a successful response"
    print(json.dumps(base, sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)

checks = []
for check in data.get("checks") or []:
    if not isinstance(check, dict):
        continue
    checks.append({
        "label": check.get("label"),
        "path": check.get("path"),
        "bytes_available": check.get("bytesAvailable"),
        "min_free_bytes": check.get("minFreeBytes"),
        "admitted": check.get("admitted"),
        "external_required": check.get("externalRequired"),
        "external": check.get("external"),
        "posix_compatible": check.get("posixCompatible"),
        "admission_reason": check.get("admissionReason"),
    })

degraded_codes = []
for item in data.get("degraded") or []:
    if isinstance(item, dict) and item.get("code"):
        degraded_codes.append(str(item["code"]))

admitted = data.get("admitted")
base.update({
    "status": "passed" if admitted is True else "denied",
    "mode": data.get("mode"),
    "admitted": admitted,
    "checks": checks,
    "degraded_codes": degraded_codes,
    "message": None if admitted is True else "ee diag build-admission denied local verification admission",
})
print(json.dumps(base, sort_keys=True, separators=(",", ":")))
PY
}

build_admission_status() {
    BUILD_ADMISSION_JSON_INPUT="${1:?build-admission JSON required}" python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["BUILD_ADMISSION_JSON_INPUT"])
print(payload.get("status") or "")
PY
}

proof_broker_request_fields_json() {
    SOURCE_STATE_JSON_INPUT="${SOURCE_STATE_JSON:-}" \
    BUILD_ADMISSION_JSON_INPUT="${BUILD_ADMISSION_JSON:-}" \
    RCH_RUNTIME_JSON_INPUT="${RCH_RUNTIME_JSON:-}" \
    LOCAL_CARGO_PROCESSES_JSON_INPUT="${LOCAL_CARGO_PROCESSES_JSON:-}" \
    REQUESTED_WORKERS_VALUE="${REQUESTED_WORKERS_CSV:-}" \
    CONFIGURED_WORKERS_VALUE="${CONFIGURED_WORKERS_CSV:-}" \
    COMMAND_KIND_VALUE="$COMMAND_KIND" \
    COMMAND_JSON="$(json_array "${ENV_OVERRIDES[@]}" "${COMMAND[@]}")" \
    python3 - <<'PY'
import hashlib
import json
import os
import re

def load_env_json(name, default):
    try:
        return json.loads(os.environ.get(name) or default)
    except Exception:
        return json.loads(default)

def class_fragment(value):
    text = str(value or "").strip()
    if not text:
        return "unknown"
    text = re.sub(r"[^A-Za-z0-9_.:-]+", "_", text)
    return text.strip("_") or "unknown"

source_state = load_env_json("SOURCE_STATE_JSON_INPUT", "{}")
build_admission = load_env_json("BUILD_ADMISSION_JSON_INPUT", "{}")
runtime = load_env_json("RCH_RUNTIME_JSON_INPUT", "{}")
tripwire = load_env_json("LOCAL_CARGO_PROCESSES_JSON_INPUT", "{}")
command = load_env_json("COMMAND_JSON", "[]")

source_hash = (
    source_state.get("source_bundle_hash")
    or source_state.get("source_manifest_hash")
    or source_state.get("dirty_status_hash")
    or source_state.get("git_tree")
    or "class:unknown_source"
)
source_materialization = (
    source_state.get("source_materialization")
    or "class:unknown_materialization"
)
dirty_status_hash = (
    source_state.get("dirty_status_hash")
    or "class:clean_or_unknown_dirty_state"
)

runtime_status = runtime.get("status") or "unknown"
client_compat = runtime.get("client_compat")
daemon_compat = runtime.get("daemon_compat")
client_version = runtime.get("client_version")
daemon_version = runtime.get("daemon_version")
if runtime_status == "checked" and client_compat and daemon_compat:
    if client_compat == daemon_compat:
        rch_runtime_class = f"class:rch_compat_{class_fragment(client_compat)}"
    else:
        rch_runtime_class = (
            f"class:rch_mismatch_client_{class_fragment(client_compat)}"
            f"_daemon_{class_fragment(daemon_compat)}"
        )
elif runtime_status == "skipped":
    rch_runtime_class = "class:rch_runtime_skipped_fake_transcript"
elif client_version or daemon_version:
    rch_runtime_class = (
        f"class:rch_partial_client_{class_fragment(client_version)}"
        f"_daemon_{class_fragment(daemon_version)}"
    )
else:
    rch_runtime_class = "class:unknown_rch_runtime"

requested_workers = [
    item.strip()
    for item in os.environ.get("REQUESTED_WORKERS_VALUE", "").split(",")
    if item.strip()
]
configured_workers = [
    item.strip()
    for item in os.environ.get("CONFIGURED_WORKERS_VALUE", "").split(",")
    if item.strip()
]
if requested_workers:
    worker_requirement = "workers:" + ",".join(requested_workers)
elif configured_workers:
    worker_requirement = "class:any_configured_worker"
else:
    worker_requirement = "class:any_worker"

tripwire_status = str(tripwire.get("status") or "unknown")
try:
    tripwire_count = int(tripwire.get("count") or 0)
except (TypeError, ValueError):
    tripwire_count = 0
detected_builds = []
for field in ("detectedLocalBuilds", "processes"):
    rows = tripwire.get(field)
    if isinstance(rows, list):
        detected_builds.extend(item for item in rows if isinstance(item, dict))
informational_policy_statuses = {
    "editor_tooling_informational",
    "unkillable_stale_informational",
}
blocking_policy_statuses = {
    "local_cargo_disallowed",
    "local_cargo_read_only_lock_holder",
    "local_rust_tool_disallowed",
}
observed_policy_statuses = {
    str(item.get("policyStatus") or "")
    for item in detected_builds
    if isinstance(item, dict)
}
unknown_policy_statuses = {
    status
    for status in observed_policy_statuses
    if status not in informational_policy_statuses | blocking_policy_statuses
}
if unknown_policy_statuses:
    local_cargo_tripwire_class = "class:tripwire_unknown"
elif (
    tripwire_status == "ok"
    and tripwire_count == 0
    and not (observed_policy_statuses & blocking_policy_statuses)
):
    local_cargo_tripwire_class = "class:tripwire_clean"
elif (
    tripwire_count > 0
    or bool(observed_policy_statuses & blocking_policy_statuses)
    or "bypass" in tripwire_status
    or "blocked" in tripwire_status
):
    local_cargo_tripwire_class = "class:local_cargo_bypass_detected"
else:
    local_cargo_tripwire_class = "class:tripwire_unknown"

admission_status = str(build_admission.get("status") or "unknown")
if admission_status == "passed":
    build_admission_posture = "class:admission_passed"
elif admission_status == "denied":
    build_admission_posture = "class:admission_blocked"
elif admission_status == "skipped":
    build_admission_posture = "class:admission_skipped"
elif admission_status == "unavailable":
    build_admission_posture = "class:admission_unavailable_nonblocking"
else:
    build_admission_posture = "class:admission_unknown"

normalized_argv_hash = "sha256:" + hashlib.sha256(
    json.dumps(command, separators=(",", ":")).encode("utf-8")
).hexdigest()

payload = {
    "command_class": os.environ.get("COMMAND_KIND_VALUE") or "class:unknown_command",
    "normalized_argv_hash": normalized_argv_hash,
    "source_hash": source_hash,
    "source_materialization": source_materialization,
    "dirty_status_hash": dirty_status_hash,
    "env_fingerprint_class": "class:rch_verify_wrapper",
    "target_profile": "debug",
    "execution_substrate": "rch",
    "rch_runtime_class": rch_runtime_class,
    "worker_requirement": worker_requirement,
    "local_cargo_tripwire_class": local_cargo_tripwire_class,
    "build_admission_posture": build_admission_posture,
}
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

proof_broker_wrap_json() {
    local raw="${1:-}"
    local exit_code="${2:-0}"
    local timed_out="${3:-false}"
    local elapsed_ms="${4:-0}"
    PROOF_BROKER_RAW="$raw" \
    PROOF_BROKER_EXIT_CODE="$exit_code" \
    PROOF_BROKER_TIMED_OUT="$timed_out" \
    PROOF_BROKER_ELAPSED_MS="$elapsed_ms" \
    PROOF_BROKER_BYPASS_REASON_VALUE="$PROOF_BROKER_BYPASS_REASON" \
    python3 - <<'PY'
import hashlib
import json
import os
import re

raw = os.environ.get("PROOF_BROKER_RAW") or ""
try:
    exit_code = int(os.environ.get("PROOF_BROKER_EXIT_CODE") or "0")
except ValueError:
    exit_code = 0
try:
    elapsed_ms = int(os.environ.get("PROOF_BROKER_ELAPSED_MS") or "0")
except ValueError:
    elapsed_ms = 0
timed_out = os.environ.get("PROOF_BROKER_TIMED_OUT") == "true"

def redact(text):
    text = re.sub(r"\x1b\[[0-9;]*m", "", text or "")
    text = re.sub(r"/Users/[^/\s]+", "/Users/<redacted>", text)
    text = re.sub(r"(?i)(token|secret|password|api[_-]?key)=\S+", r"\1=<redacted>", text)
    return text[-1600:]

payload = {
    "enabled": True,
    "status": "checked",
    "exitCode": exit_code,
    "timedOut": timed_out,
    "elapsedMs": elapsed_ms,
    "verdict": None,
    "reasonCodes": [],
    "nextAction": None,
    "nextCommand": None,
    "reuseRunId": None,
    "waitOwner": None,
    "remoteCargoLaunched": False,
    "readOnly": None,
    "rawHash": "sha256:" + hashlib.sha256(raw.encode("utf-8", "replace")).hexdigest(),
}
bypass = os.environ.get("PROOF_BROKER_BYPASS_REASON_VALUE") or None
if bypass:
    payload["bypassReason"] = bypass
try:
    response = json.loads(raw)
except Exception:
    payload.update({
        "status": "unavailable",
        "verdict": "unknown_insufficient_evidence",
        "reasonCodes": ["proof_broker_invalid_json"],
        "nextAction": "repair_proof_broker_response",
        "message": "ee proof admit did not emit valid JSON: " + redact(raw),
    })
else:
    payload["response"] = response
    if exit_code != 0 or response.get("success") is not True or timed_out:
        payload["status"] = "unavailable"
        payload["verdict"] = "unknown_insufficient_evidence"
        payload["reasonCodes"] = ["proof_broker_command_failed"]
        payload["nextAction"] = "repair_proof_broker_before_dispatch"
    data = response.get("data") if isinstance(response, dict) else None
    if isinstance(data, dict):
        admission = data.get("admission") if isinstance(data.get("admission"), dict) else {}
        payload["schema"] = data.get("schema")
        payload["fingerprint"] = data.get("fingerprint")
        payload["ledger"] = data.get("ledger")
        payload["matchedRecord"] = data.get("matchedRecord")
        payload["freshness"] = data.get("freshness")
        payload["verdict"] = admission.get("verdict") or payload["verdict"]
        payload["reasonCodes"] = admission.get("reasonCodes") or admission.get("reason_codes") or payload["reasonCodes"]
        payload["nextAction"] = admission.get("nextAction") or admission.get("next_action") or payload["nextAction"]
        payload["reuseRunId"] = admission.get("reuseRunId") or admission.get("reuse_run_id")
        payload["waitOwner"] = admission.get("waitOwner") or admission.get("wait_owner")
        payload["nextCommand"] = data.get("nextCommand")
        payload["readOnly"] = data.get("readOnly")
    if not payload.get("verdict"):
        payload["status"] = "unavailable"
        payload["verdict"] = "unknown_insufficient_evidence"
        payload["reasonCodes"] = ["proof_broker_verdict_missing"]
        payload["nextAction"] = "repair_proof_broker_response"
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

run_native_proof_broker_admission() {
    local fields command_text
    fields="$(proof_broker_request_fields_json)"
    command_text="$(command_string "${ENV_OVERRIDES[@]}" "${COMMAND[@]}")"
    PROOF_BROKER_FIELDS="$fields" \
    PROOF_BROKER_COMMAND_TEXT="$command_text" \
    PROOF_BROKER_LEDGER_PATH="$PROOF_BROKER_LEDGER" \
    PROOF_BROKER_BEAD_ID="$BEAD_ID" \
    PROOF_BROKER_NOW="${RCH_VERIFY_NOW:-}" \
    python3 - <<'PY'
import datetime as dt
import fcntl
import hashlib
import json
import os
import shutil
import subprocess
from pathlib import Path

SCHEMA = "ee.proof_broker.v1"

def normalized(value, fallback):
    value = str(value or "").strip()
    return value or fallback

def blake3_hex(payload):
    executable = shutil.which("b3sum")
    if executable:
        result = subprocess.run(
            [executable], input=payload, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL
        )
        if result.returncode == 0:
            return result.stdout.decode("ascii", "replace").split()[0], "blake3"
    try:
        import blake3
    except Exception:
        return hashlib.sha256(payload).hexdigest(), "sha256_fallback"
    return blake3.blake3(payload).hexdigest(), "blake3"

def fingerprint_digest(values):
    payload = bytearray()
    for value in values:
        encoded = value.encode("utf-8")
        payload.extend(str(len(encoded)).encode("ascii"))
        payload.extend(b":")
        payload.extend(encoded)
        payload.extend(b"\0")
    return blake3_hex(bytes(payload))

def utc_now():
    configured = os.environ.get("PROOF_BROKER_NOW", "").strip()
    if configured:
        try:
            return dt.datetime.fromisoformat(configured.replace("Z", "+00:00"))
        except ValueError:
            pass
    return dt.datetime.now(dt.timezone.utc)

def semantic_fingerprint(value):
    if not isinstance(value, dict):
        return None
    return {key: item for key, item in value.items() if key != "fingerprintId"}

def admission(verdict, reasons, next_action, reuse_run_id=None, wait_owner=None):
    return {
        "verdict": verdict,
        "reasonCodes": reasons,
        "nextAction": next_action,
        "reuseRunId": reuse_run_id,
        "waitOwner": wait_owner,
    }

fields = json.loads(os.environ.get("PROOF_BROKER_FIELDS") or "{}")
command_text = os.environ.get("PROOF_BROKER_COMMAND_TEXT") or ""
command_hash_hex, command_hash_algorithm = blake3_hex(command_text.encode("utf-8"))
command_hash = f"blake3:{command_hash_hex}" if command_hash_algorithm == "blake3" else f"sha256:{command_hash_hex}"
fingerprint = {
    "fingerprintId": "",
    "beadId": os.environ.get("PROOF_BROKER_BEAD_ID") or None,
    "commandClass": normalized(fields.get("command_class"), "class:unknown_command"),
    "commandHash": command_hash,
    "normalizedArgvHash": normalized(fields.get("normalized_argv_hash"), "class:unknown_argv_hash"),
    "sourceTreeFingerprint": normalized(fields.get("source_hash"), "class:unknown_source"),
    "sourceMaterialization": normalized(fields.get("source_materialization"), "class:unknown_materialization"),
    "dirtyStatusHash": normalized(fields.get("dirty_status_hash"), "class:clean_or_unknown_dirty_state"),
    "envFingerprintClass": normalized(fields.get("env_fingerprint_class"), "class:unknown_env"),
    "targetProfile": str(fields.get("target_profile") or "").strip() or None,
    "executionSubstrate": normalized(fields.get("execution_substrate"), "unknown"),
    "rchRuntimeClass": normalized(fields.get("rch_runtime_class"), "class:unknown_rch_runtime"),
    "workerRequirement": normalized(fields.get("worker_requirement"), "class:any_worker"),
    "localCargoTripwireClass": normalized(fields.get("local_cargo_tripwire_class"), "class:tripwire_unknown"),
    "buildAdmissionPosture": normalized(fields.get("build_admission_posture"), "class:admission_unknown"),
}
digest, fingerprint_algorithm = fingerprint_digest([
    SCHEMA,
    fingerprint["beadId"] or "",
    fingerprint["commandClass"],
    fingerprint["commandHash"],
    fingerprint["normalizedArgvHash"],
    fingerprint["sourceTreeFingerprint"],
    fingerprint["sourceMaterialization"],
    fingerprint["dirtyStatusHash"],
    fingerprint["envFingerprintClass"],
    fingerprint["targetProfile"] or "",
    fingerprint["executionSubstrate"],
    fingerprint["rchRuntimeClass"],
    fingerprint["workerRequirement"],
    fingerprint["localCargoTripwireClass"],
    fingerprint["buildAdmissionPosture"],
])
fingerprint["fingerprintId"] = ("proof_" if fingerprint_algorithm == "blake3" else "proof_sha256_") + digest[:26]

path = Path(os.environ["PROOF_BROKER_LEDGER_PATH"])
try:
    records = json.loads(path.read_text(encoding="utf-8")) if path.exists() else []
    if not isinstance(records, list):
        raise ValueError("ledger root must be a JSON array")
except Exception as error:
    print(json.dumps({
        "enabled": True,
        "status": "unavailable",
        "admissionSurface": "rch_verify_native",
        "verdict": "unknown_insufficient_evidence",
        "reasonCodes": ["proof_broker_ledger_invalid"],
        "nextAction": "repair_proof_broker_ledger_before_dispatch",
        "remoteCargoLaunched": False,
        "readOnly": True,
        "message": f"proof broker ledger is invalid: {type(error).__name__}",
    }, sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)

matched = next((record for record in records if isinstance(record, dict) and (
    (record.get("fingerprint") or {}).get("fingerprintId") == fingerprint["fingerprintId"]
    or semantic_fingerprint(record.get("fingerprint")) == semantic_fingerprint(fingerprint)
)), None)
unknown = []
if fingerprint["sourceTreeFingerprint"] == "class:unknown_source":
    unknown.append("source_fingerprint_missing")
if fingerprint["envFingerprintClass"] == "class:unknown_env":
    unknown.append("env_class_missing")
if fingerprint["rchRuntimeClass"] == "class:unknown_rch_runtime":
    unknown.append("rch_runtime_unknown")
if fingerprint["localCargoTripwireClass"] == "class:tripwire_unknown":
    unknown.append("tripwire_unknown")
if fingerprint["buildAdmissionPosture"] == "class:admission_unknown":
    unknown.append("build_admission_unknown")

if unknown:
    decision = admission(
        "unknown_insufficient_evidence",
        unknown,
        "collect_source_and_environment_evidence",
    )
elif "mismatch" in fingerprint["rchRuntimeClass"] or "no_worker" in fingerprint["workerRequirement"] or "blocked" in fingerprint["buildAdmissionPosture"]:
    decision = admission(
        "environment_blocked",
        ["environment_or_worker_blocked"],
        "repair_remote_runtime_before_dispatch",
    )
elif "bypass" in fingerprint["localCargoTripwireClass"] or "blocked" in fingerprint["localCargoTripwireClass"]:
    decision = admission(
        "proof_unusable",
        ["local_cargo_tripwire_blocked", "remote_required"],
        "discard_local_cargo_evidence_and_rerun_remote",
    )
else:
    decision = None
now = utc_now()
if decision is None and matched:
    state = matched.get("state")
    prior = matched.get("admission") if isinstance(matched.get("admission"), dict) else {}
    if state == "in_flight":
        expires_at = matched.get("expiresAt")
        try:
            expiry = dt.datetime.fromisoformat(str(expires_at).replace("Z", "+00:00"))
        except (TypeError, ValueError):
            expiry = None
        if expiry is not None and expiry <= now:
            decision = admission(
                "dispatch_allowed",
                ["equivalent_inflight_expired", "owner_expired"],
                "dispatch_fresh_proof_or_refresh_owner",
            )
        elif expiry is None:
            decision = admission(
                "unknown_insufficient_evidence",
                ["equivalent_inflight_expiry_invalid"],
                "repair_owner_expiry_timestamp",
                wait_owner=matched.get("owner") or prior.get("waitOwner"),
            )
        else:
            decision = admission(
                "wait_for_inflight",
                ["equivalent_inflight", "owner_active"],
                "wait_for_owner_or_watch_job",
                wait_owner=matched.get("owner") or prior.get("waitOwner"),
            )
    elif state == "completed":
        decision = admission(
            "reuse_existing",
            ["fingerprint_match", "completed_remote_proof"],
            "cite_existing_proof",
            reuse_run_id=matched.get("runId") or prior.get("reuseRunId"),
        )
    else:
        decision = admission(
            prior.get("verdict") or "proof_unusable",
            prior.get("reasonCodes") or ["matched_nonreusable_record"],
            prior.get("nextAction") or "inspect_failure_before_rerun",
            reuse_run_id=prior.get("reuseRunId"),
            wait_owner=prior.get("waitOwner"),
        )
if decision is None:
    command_match = next((record for record in records if isinstance(record, dict) and
        isinstance(record.get("fingerprint"), dict) and
        record["fingerprint"].get("commandHash") == fingerprint["commandHash"] and
        record["fingerprint"].get("commandClass") == fingerprint["commandClass"] and
        record["fingerprint"].get("executionSubstrate") == fingerprint["executionSubstrate"]), None)
    if command_match:
        decision = admission("source_state_mismatch", ["command_match", "fingerprint_mismatch"], "rerun_current_source")
    else:
        decision = admission("dispatch_allowed", ["no_equivalent_record", "read_only_admission"], "launch_single_rch_proof")

print(json.dumps({
    "enabled": True,
    "status": "checked",
    "admissionSurface": "rch_verify_native",
    "fingerprintAlgorithm": fingerprint_algorithm,
    "fingerprint": fingerprint,
    "ledger": {
        "source": "ledger_json",
        "recordCount": len(records),
        "matchedRowId": matched.get("rowId") if matched else None,
        "matchedState": matched.get("state") if matched else None,
    },
    "matchedRecord": matched,
    "verdict": decision["verdict"],
    "reasonCodes": decision["reasonCodes"],
    "nextAction": decision["nextAction"],
    "reuseRunId": decision.get("reuseRunId"),
    "waitOwner": decision.get("waitOwner"),
    "remoteCargoLaunched": False,
    "readOnly": True,
}, sort_keys=True, separators=(",", ":")))
PY
}

proof_broker_json_field() {
    local field="${1:?proof broker field required}"
    JSON_INPUT="${PROOF_BROKER_JSON:-null}" JSON_FIELD="$field" python3 - <<'PY'
import json
import os

try:
    payload = json.loads(os.environ.get("JSON_INPUT") or "null")
except Exception:
    payload = None
value = payload.get(os.environ["JSON_FIELD"]) if isinstance(payload, dict) else None
if isinstance(value, bool):
    print("true" if value else "false")
elif value is None:
    print("")
else:
    print(value)
PY
}

proof_broker_mark_json() {
    local dispatch_attempted="${1:?dispatch attempted bool required}"
    local bypass_reason="${2:-}"
    JSON_INPUT="${PROOF_BROKER_JSON:-null}" \
    PROOF_BROKER_DISPATCH_ATTEMPTED="$dispatch_attempted" \
    PROOF_BROKER_BYPASS_REASON_MARK="$bypass_reason" \
    python3 - <<'PY'
import json
import os

try:
    payload = json.loads(os.environ.get("JSON_INPUT") or "null")
except Exception:
    payload = None
if not isinstance(payload, dict):
    payload = {"enabled": False}
payload["dispatchAttempted"] = os.environ.get("PROOF_BROKER_DISPATCH_ATTEMPTED") == "true"
payload["remoteCargoLaunched"] = False
bypass = os.environ.get("PROOF_BROKER_BYPASS_REASON_MARK") or None
if bypass:
    payload["bypassReason"] = bypass
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

proof_broker_promote_source_mismatch_json() {
    JSON_INPUT="${PROOF_BROKER_JSON:-null}" python3 - <<'PY'
import json
import os

try:
    payload = json.loads(os.environ.get("JSON_INPUT") or "null")
except Exception:
    payload = None
if not isinstance(payload, dict):
    payload = {"enabled": False}
if payload.get("verdict") == "source_state_mismatch":
    payload["originalVerdict"] = "source_state_mismatch"
    payload["verdict"] = "dispatch_allowed"
    payload["nextAction"] = "reserve_and_rerun_current_source"
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

proof_broker_remote_result_json() {
    local remote_launched="${1:?remote launched bool required}"
    JSON_INPUT="${PROOF_BROKER_JSON:-null}" \
    PROOF_BROKER_REMOTE_LAUNCHED="$remote_launched" \
    python3 - <<'PY'
import json
import os

try:
    payload = json.loads(os.environ.get("JSON_INPUT") or "null")
except Exception:
    payload = None
if not isinstance(payload, dict):
    payload = {"enabled": False}
payload["remoteCargoLaunched"] = os.environ.get("PROOF_BROKER_REMOTE_LAUNCHED") == "true"
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

proof_broker_degraded_code() {
    case "${1:-}" in
        dispatch_allowed) printf '' ;;
        reuse_existing) printf 'rch_verify_proof_broker_reuse_existing' ;;
        wait_for_inflight) printf 'rch_verify_proof_broker_wait_for_inflight' ;;
        source_state_mismatch) printf 'rch_verify_proof_broker_source_state_mismatch' ;;
        environment_blocked) printf 'rch_verify_proof_broker_environment_blocked' ;;
        proof_unusable) printf 'rch_verify_proof_broker_proof_unusable' ;;
        unknown_insufficient_evidence) printf 'rch_verify_proof_broker_unknown_insufficient_evidence' ;;
        *) printf 'rch_verify_proof_broker_unavailable' ;;
    esac
}

run_proof_broker_admission() {
    if [ -z "$PROOF_BROKER_LEDGER" ]; then
        PROOF_BROKER_JSON="null"
        return 0
    fi

    local ee_bin=""
    if [ "${RCH_VERIFY_PROOF_BROKER_NATIVE:-0}" = "1" ]; then
        PROOF_BROKER_JSON="$(run_native_proof_broker_admission)"
        return 0
    elif [ -n "$PROOF_BROKER_EE_BIN" ]; then
        ee_bin="$PROOF_BROKER_EE_BIN"
    elif ! ee_bin="$(candidate_ee_bin)"; then
        PROOF_BROKER_JSON="$(run_native_proof_broker_admission)"
        return 0
    fi

    local fields command_class normalized_argv_hash source_hash source_materialization dirty_status_hash env_fingerprint_class target_profile execution_substrate rch_runtime_class worker_requirement local_cargo_tripwire_class build_admission_posture
    fields="$(proof_broker_request_fields_json)"
    command_class="$(json_text_field "$fields" command_class)"
    normalized_argv_hash="$(json_text_field "$fields" normalized_argv_hash)"
    source_hash="$(json_text_field "$fields" source_hash)"
    source_materialization="$(json_text_field "$fields" source_materialization)"
    dirty_status_hash="$(json_text_field "$fields" dirty_status_hash)"
    env_fingerprint_class="$(json_text_field "$fields" env_fingerprint_class)"
    target_profile="$(json_text_field "$fields" target_profile)"
    execution_substrate="$(json_text_field "$fields" execution_substrate)"
    rch_runtime_class="$(json_text_field "$fields" rch_runtime_class)"
    worker_requirement="$(json_text_field "$fields" worker_requirement)"
    local_cargo_tripwire_class="$(json_text_field "$fields" local_cargo_tripwire_class)"
    build_admission_posture="$(json_text_field "$fields" build_admission_posture)"

    local args=(
        "$ee_bin" "--workspace" "$PROJECT_ROOT" "--json" "proof" "admit"
        "--ledger-json" "$PROOF_BROKER_LEDGER"
        "--command-class" "$command_class"
        "--normalized-argv-hash" "$normalized_argv_hash"
        "--source-hash" "$source_hash"
        "--source-materialization" "$source_materialization"
        "--dirty-status-hash" "$dirty_status_hash"
        "--env-fingerprint-class" "$env_fingerprint_class"
        "--target-profile" "$target_profile"
        "--execution-substrate" "$execution_substrate"
        "--rch-runtime-class" "$rch_runtime_class"
        "--worker-requirement" "$worker_requirement"
        "--local-cargo-tripwire-class" "$local_cargo_tripwire_class"
        "--build-admission-posture" "$build_admission_posture"
    )
    if [ -n "$BEAD_ID" ]; then
        args+=("--bead-id" "$BEAD_ID")
    fi
    args+=("--" "${ENV_OVERRIDES[@]}" "${COMMAND[@]}")

    local broker_probe broker_output broker_exit broker_timed_out broker_elapsed
    broker_probe="$(capture_command_with_timeout "$RCH_VERIFY_PREFLIGHT_TIMEOUT_MS" "$PROJECT_ROOT" "${args[@]}")"
    broker_output="$(json_text_field "$broker_probe" output)"
    broker_exit="$(json_text_field "$broker_probe" status)"
    broker_timed_out="$(json_text_field "$broker_probe" timed_out)"
    broker_elapsed="$(json_text_field "$broker_probe" elapsed_ms)"
    PROOF_BROKER_JSON="$(proof_broker_wrap_json "$broker_output" "$broker_exit" "$broker_timed_out" "$broker_elapsed")"

    if [ "$broker_timed_out" = "true" ] || [ "$broker_exit" != "0" ]; then
        if [ -z "$PROOF_BROKER_EE_BIN" ]; then
            PROOF_BROKER_JSON="$(run_native_proof_broker_admission)"
            return 0
        fi
        return 1
    fi
    case "$(proof_broker_json_field verdict)" in
        dispatch_allowed|reuse_existing|wait_for_inflight|source_state_mismatch|environment_blocked|proof_unusable|unknown_insufficient_evidence)
            return 0
            ;;
        *)
            return 1
            ;;
    esac
}

reserve_proof_broker_inflight() {
    PROOF_BROKER_JSON_INPUT="${PROOF_BROKER_JSON:-null}" \
    PROOF_BROKER_LEDGER_PATH="$PROOF_BROKER_LEDGER" \
    PROOF_BROKER_LEASE_SECONDS_VALUE="$PROOF_BROKER_LEASE_SECONDS" \
    PROOF_BROKER_NOW="${RCH_VERIFY_NOW:-}" \
    PROOF_BROKER_AGENT_NAME="${AGENT_NAME:-rch_verify}" \
    PROOF_BROKER_BEAD_ID="$BEAD_ID" \
    python3 - <<'PY'
import datetime as dt
import fcntl
import hashlib
import json
import os
from pathlib import Path

def utc_now():
    configured = os.environ.get("PROOF_BROKER_NOW", "").strip()
    if configured:
        try:
            return dt.datetime.fromisoformat(configured.replace("Z", "+00:00"))
        except ValueError:
            pass
    return dt.datetime.now(dt.timezone.utc)

def iso8601(value):
    return value.astimezone(dt.timezone.utc).isoformat(timespec="microseconds").replace("+00:00", "Z")

def semantic_fingerprint(value):
    if not isinstance(value, dict):
        return None
    return {key: item for key, item in value.items() if key != "fingerprintId"}

def set_collision(payload, verdict, reasons, next_action, record):
    admission = record.get("admission") if isinstance(record.get("admission"), dict) else {}
    payload["verdict"] = verdict
    payload["reasonCodes"] = reasons
    payload["nextAction"] = next_action
    payload["reuseRunId"] = record.get("runId") or admission.get("reuseRunId") if verdict == "reuse_existing" else None
    payload["waitOwner"] = record.get("owner") or admission.get("waitOwner") if verdict == "wait_for_inflight" else None
    payload["reservation"] = {
        "status": "not_acquired",
        "reason": "equivalent_record_won_atomic_reservation",
        "matchedRowId": record.get("rowId"),
        "matchedState": record.get("state"),
    }
    return payload

payload = json.loads(os.environ.get("PROOF_BROKER_JSON_INPUT") or "null")
if not isinstance(payload, dict) or payload.get("verdict") != "dispatch_allowed":
    print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)
fingerprint = payload.get("fingerprint")
if not isinstance(fingerprint, dict) or not fingerprint.get("fingerprintId"):
    payload.update({
        "status": "unavailable",
        "verdict": "unknown_insufficient_evidence",
        "reasonCodes": ["proof_broker_fingerprint_missing"],
        "nextAction": "repair_proof_broker_response_before_dispatch",
        "reservation": {"status": "failed", "reason": "fingerprint_missing"},
    })
    print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)
fingerprint.setdefault("beadId", os.environ.get("PROOF_BROKER_BEAD_ID") or None)

path = Path(os.environ["PROOF_BROKER_LEDGER_PATH"])
path.parent.mkdir(parents=True, exist_ok=True)
lock_path = path.with_name(path.name + ".lock")
now = utc_now()
lease_seconds = max(60, int(os.environ.get("PROOF_BROKER_LEASE_SECONDS_VALUE") or "60"))
expires_at = now + dt.timedelta(seconds=lease_seconds)

try:
    with lock_path.open("a+", encoding="utf-8") as lock_handle:
        fcntl.flock(lock_handle.fileno(), fcntl.LOCK_EX)
        records = json.loads(path.read_text(encoding="utf-8")) if path.exists() else []
        if not isinstance(records, list):
            raise ValueError("ledger root must be a JSON array")
        matched = next((record for record in records if isinstance(record, dict) and (
            (record.get("fingerprint") or {}).get("fingerprintId") == fingerprint["fingerprintId"]
            or semantic_fingerprint(record.get("fingerprint")) == semantic_fingerprint(fingerprint)
        )), None)
        if matched and matched.get("state") == "completed":
            print(json.dumps(set_collision(
                payload,
                "reuse_existing",
                ["fingerprint_match", "completed_remote_proof", "atomic_reservation_collision"],
                "cite_existing_proof",
                matched,
            ), sort_keys=True, separators=(",", ":")))
            raise SystemExit(0)
        if matched and matched.get("state") == "in_flight":
            try:
                expiry = dt.datetime.fromisoformat(str(matched.get("expiresAt")).replace("Z", "+00:00"))
            except (TypeError, ValueError):
                expiry = None
            if expiry is None or expiry > now:
                print(json.dumps(set_collision(
                    payload,
                    "wait_for_inflight" if expiry is not None else "unknown_insufficient_evidence",
                    ["equivalent_inflight", "atomic_reservation_collision"] if expiry is not None else ["equivalent_inflight_expiry_invalid"],
                    "wait_for_owner_or_watch_job" if expiry is not None else "repair_owner_expiry_timestamp",
                    matched,
                ), sort_keys=True, separators=(",", ":")))
                raise SystemExit(0)

        run_seed = f"{fingerprint['fingerprintId']}\0{iso8601(now)}\0{os.getpid()}"
        run_id = "vrun_inflight_" + hashlib.sha256(run_seed.encode("utf-8")).hexdigest()[:24]
        row_id = "proof_row_" + hashlib.sha256((fingerprint["fingerprintId"] + "\0" + run_id).encode("utf-8")).hexdigest()[:26]
        owner = {
            "agentName": os.environ.get("PROOF_BROKER_AGENT_NAME") or "rch_verify",
            "beadId": os.environ.get("PROOF_BROKER_BEAD_ID") or None,
            "mailThreadId": None,
            "buildSlot": "proof:" + (os.environ.get("PROOF_BROKER_BEAD_ID") or fingerprint["fingerprintId"]),
            "rchJobId": None,
        }
        row = {
            "schema": "ee.proof_broker.v1",
            "rowId": row_id,
            "fingerprint": fingerprint,
            "state": "in_flight",
            "admission": {
                "verdict": "wait_for_inflight",
                "reasonCodes": ["atomic_pre_dispatch_reservation", "equivalent_inflight"],
                "nextAction": "wait_for_owner_or_watch_job",
                "reuseRunId": None,
                "waitOwner": owner,
            },
            "runId": run_id,
            "owner": owner,
            "createdAt": iso8601(now),
            "startedAt": iso8601(now),
            "completedAt": None,
            "expiresAt": iso8601(expires_at),
            "sourceStateValidUntil": iso8601(expires_at),
            "invalidationReasons": [],
            "evidenceRefs": [],
            "rawOutputIncluded": False,
        }
        records = [record for record in records if not (
            isinstance(record, dict) and (
                (record.get("fingerprint") or {}).get("fingerprintId") == fingerprint["fingerprintId"]
                or semantic_fingerprint(record.get("fingerprint")) == semantic_fingerprint(fingerprint)
            )
        )]
        records.append(row)
        temporary = path.with_name(path.name + f".tmp.{os.getpid()}")
        with temporary.open("w", encoding="utf-8") as handle:
            json.dump(records, handle, sort_keys=True, separators=(",", ":"))
            handle.write("\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
        payload["reservation"] = {
            "status": "acquired",
            "rowId": row_id,
            "runId": run_id,
            "expiresAt": row["expiresAt"],
            "owner": owner,
        }
        payload["coordinationMutation"] = True
except SystemExit:
    raise
except Exception as error:
    payload.update({
        "status": "unavailable",
        "verdict": "unknown_insufficient_evidence",
        "reasonCodes": ["proof_broker_reservation_failed"],
        "nextAction": "repair_proof_broker_reservation_before_dispatch",
        "reservation": {"status": "failed", "reason": type(error).__name__},
    })

print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

csv_contains() {
    CSV_INPUT="${1:-}" CSV_NEEDLE="${2:-}" python3 - <<'PY'
import os
import sys

needle = os.environ.get("CSV_NEEDLE", "").strip()
items = {
    item.strip()
    for item in os.environ.get("CSV_INPUT", "").split(",")
    if item.strip()
}
sys.exit(0 if needle and needle in items else 1)
PY
}

tail_text() {
    RCH_VERIFY_TAIL_BYTES="$RCH_VERIFY_TAIL_BYTES" python3 -c 'import os, sys; text=sys.stdin.read(); print(text[-int(os.environ["RCH_VERIFY_TAIL_BYTES"]):])'
}

extract_worker_id() {
    sed -n \
        -e 's/^.*Selected worker: \([A-Za-z0-9_.-][A-Za-z0-9_.-]*\) .*/\1/p' \
        -e 's/^\[RCH\] remote \([A-Za-z0-9_.-][A-Za-z0-9_.-]*\) (.*/\1/p' \
        -e 's/^\[RCH\] remote \([A-Za-z0-9_.-][A-Za-z0-9_.-]*\) failed.*/\1/p' \
        | tail -n 1
}

# A worker deadline can expire before our local watchdog does. Exit 137
# alone also covers other kills, and tests can print example diagnostics.
# Require RCH's terminal line and the same nonzero process exit.
deadline_worker_id() {
    local rc="$1" terminal
    [ "$rc" -ne 0 ] || return 1
    terminal="$(printf '%s' "$2" | tail -n 1)"
    local pattern='^\[RCH\] remote ([A-Za-z0-9_.-]+) exceeded its configured deadline \(exit ([0-9]+)\); not retrying$'
    [[ "$terminal" =~ $pattern ]] || return 1
    [[ "${BASH_REMATCH[2]}" == "$rc" ]] || return 1
    printf '%s' "${BASH_REMATCH[1]}"
}

extract_dependency_planner_worker_id() {
    sed -n \
        -e 's/^.*Dependency planner fail-open on \([A-Za-z0-9_.-][A-Za-z0-9_.-]*\) \[RCH-E[0-9][0-9][0-9]\].*/\1/p' \
        | tail -n 1
}

# bd-0v23w face 3: bind {proof digest -> worker}.
#
# The oracle writes its content-addressed capsule REMOTELY and cannot name the
# host it ran on; rch names the host CLIENT-side, before it syncs. Both halves
# already land in the transcript this script captures, and until now the
# digest half survived only inside stdout_tail -- prose, truncated to
# RCH_VERIFY_TAIL_BYTES. Recording it as a field is what makes the binding a
# fact on the receipt rather than a coincidence of tail budget.
#
# tests/retrieval_index_regression_oracle.rs:1295 and :1303 print the same
# `evidence: <path>` line on BOTH the passing and the failing branch, so one
# extractor covers a green and a red alike.
ORACLE_EMPTY_EVIDENCE_DIGEST="af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"

extract_oracle_evidence_paths() {
    sed -n -e 's/^[[:space:]]*evidence: \(.*[^[:space:]]\)[[:space:]]*$/\1/p'
}

# Classify by the NAME's shape rather than by trusting the prefix that carried
# it: only a 64-hex content address yields a digest. An `<evidence unwritable:
# ...>` line (oracle :1287) is still reported, as `unaddressed`, because the
# oracle having tried and failed to write its capsule is itself a finding.
oracle_evidence_json() {
    local transcript="$1"
    local worker="$2"
    local paths count path base digest status empty
    paths="$(printf '%s' "$transcript" | extract_oracle_evidence_paths)"
    if [ -z "$paths" ]; then
        printf '{"schema":"ee.rch.oracle_evidence.v1","status":"not_observed","observed_count":0,"proof_path":null,"proof_digest":null,"digest_is_empty_content":false,"worker_id":%s}' \
            "$([ -n "$worker" ] && json_quote "$worker" || printf 'null')"
        return 0
    fi
    count="$(printf '%s\n' "$paths" | wc -l | tr -d ' ')"
    path="$(printf '%s\n' "$paths" | tail -n 1)"
    base="${path##*/}"
    digest="${base%.ee-test-event.jsonl}"
    if [ "$digest" != "$base" ] && printf '%s' "$digest" | grep -Eq '^[0-9a-f]{64}$'; then
        status="recorded"
    else
        status="unaddressed"
        digest=""
    fi
    if [ -n "$digest" ] && [ "$digest" = "$ORACLE_EMPTY_EVIDENCE_DIGEST" ]; then
        empty=true
    else
        empty=false
    fi
    printf '{"schema":"ee.rch.oracle_evidence.v1","status":"%s","observed_count":%s,"proof_path":%s,"proof_digest":%s,"digest_is_empty_content":%s,"worker_id":%s}' \
        "$status" \
        "$count" \
        "$(json_quote "$path")" \
        "$([ -n "$digest" ] && json_quote "$digest" || printf 'null')" \
        "$empty" \
        "$([ -n "$worker" ] && json_quote "$worker" || printf 'null')"
}

is_worker_disk_full_output() {
    grep -Eiq "No space left on device|disk full|ENOSPC"
}

is_cargo_workspace_inheritance_output() {
    grep -Eiq "error inheriting .+ from workspace root manifest|workspace\.package\.[A-Za-z0-9_.-]+.*was not defined"
}

is_cargo_path_dependency_version_output() {
    local text
    text="$(cat)"
    printf '%s' "$text" | grep -Eiq "failed to select a version for the requirement" &&
        printf '%s' "$text" | grep -Eiq "candidate versions found which didn't match:" &&
        printf '%s' "$text" | grep -Eiq "location searched: /data/projects/"
}

is_all_workers_preflight_failed_output() {
    grep -Eiq "all workers failed preflight checks|all workers failed preflight|no worker selected.*all workers failed preflight"
}

is_no_workers_passed_health_output() {
    grep -Eiq "no workers passed health thresholds|no_workers_passed_health"
}

is_active_project_exclusion_output() {
    grep -Eiq '^[[:space:]]*\[RCH\][[:space:]]+.*(active_project_exclusion[[:space:]]*[=:]|active project exclusion([[:space:]]*[=:]|[[:space:]]|$))'
}

is_explicit_capacity_admission_output() {
    grep -Eiq '^[[:space:]]*\[RCH\][[:space:]]+local[[:space:]]+\(no admissible workers:[^)]*(critical_pressure|insufficient_slots)[[:space:]]*='
}

# rch's disk-budget admission refusal: "[RCH] remote <worker> stopped [RCH-E330]:
# remote_build_disk_budget_exceeded: admission (...); free space cannot cover active
# build reservations and protected floor". A capacity condition that clears as other
# builds retire their reservations. No test runs.
is_remote_disk_budget_refusal_output() {
    # RCH may relocate the build after an admission refusal. An earlier
    # worker's E330 must not hide a test failure on the worker that ran it.
    tail -n 1 | grep -Eq '^\[RCH\] remote [A-Za-z0-9_.-]+ stopped \[RCH-E330\]: '
}

is_client_daemon_unknown_variant_output() {
    grep -Eiq "Failed to parse daemon response: unknown variant"
}

# The last two alternatives are rch saying it does not know the outcome: "Remote
# execution failed on <worker>; refusing local fallback: remote execution
# completion is unconfirmed; automatic replay is unsafe: SSH execution exit 255
# does not prove remote completion", then "[RCH] remote <worker> completion
# unconfirmed; ownership retained for recovery". Measured 2026-11-26 when the
# client lost its network 377 crates into a build: exit 1, no test ran. Left as
# remote_failure, the ledger records it proof_unusable with no expiry.
is_remote_transport_timeout_output() {
    grep -Eiq "RCH-E104|SSH command timed out|Remote execution failed .*SSH timeout|completion (is )?unconfirmed|does not prove remote completion"
}

configured_workers() {
    CONFIGURED_WORKERS="${RCH_VERIFY_CONFIGURED_WORKERS:-}" \
    FAKE_OUTPUT_PRESENT="${RCH_VERIFY_FAKE_OUTPUT:+1}" \
    RCH_BIN_PATH="$RCH_BIN" \
    python3 - <<'PY'
import json
import os
import subprocess

explicit = os.environ.get("CONFIGURED_WORKERS", "")

def emit(ids):
    seen = []
    for item in ids:
        item = item.strip()
        if item and item not in seen:
            seen.append(item)
    print(",".join(seen))

if explicit:
    emit(explicit.split(","))
    raise SystemExit(0)

if os.environ.get("FAKE_OUTPUT_PRESENT"):
    print("")
    raise SystemExit(0)

try:
    listed = subprocess.run(
        [os.environ["RCH_BIN_PATH"], "workers", "list", "--json"],
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=10,
    )
    payload = json.loads(listed.stdout)
    workers = payload.get("data", {}).get("workers", [])
    emit(worker.get("id", "") for worker in workers)
except Exception:
    print("")
PY
}

daemon_workers() {
    DAEMON_WORKERS="${RCH_VERIFY_DAEMON_WORKERS:-}" \
    FAKE_OUTPUT_PRESENT="${RCH_VERIFY_FAKE_OUTPUT:+1}" \
    RCH_BIN_PATH="$RCH_BIN" \
    python3 - <<'PY'
import json
import os
import subprocess

explicit = os.environ.get("DAEMON_WORKERS", "")

def emit(ids):
    seen = []
    for item in ids:
        item = item.strip()
        if item and item not in seen:
            seen.append(item)
    print(",".join(seen))

if explicit:
    emit(explicit.split(","))
    raise SystemExit(0)

if os.environ.get("FAKE_OUTPUT_PRESENT"):
    print("")
    raise SystemExit(0)

try:
    status = subprocess.run(
        [os.environ["RCH_BIN_PATH"], "status", "--workers", "--jobs", "--json"],
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=10,
    )
    payload = json.loads(status.stdout)
    workers = payload.get("data", {}).get("daemon", {}).get("workers", [])
    emit(worker.get("id", "") for worker in workers)
except Exception:
    print("")
PY
}

rch_runtime_json() {
    FAKE_OUTPUT_PRESENT="${RCH_VERIFY_FAKE_OUTPUT:+1}" \
    RCH_BIN_PATH="$RCH_BIN" \
    STATUS_JSON="${RCH_VERIFY_STATUS_JSON:-}" \
    python3 - <<'PY'
import json
import os
import re
import subprocess

client_path = os.environ.get("RCH_BIN_PATH") or None
base = {
    "status": "not_checked",
    "client_path": client_path,
    "client_version": None,
    "client_compat": None,
    "daemon_version": None,
    "daemon_compat": None,
    "daemon_socket_path": None,
    "message": None,
}

def compat(version):
    if not version:
        return None
    match = re.search(r"(\d+)\.(\d+)(?:\.\d+)?", str(version))
    if not match:
        return None
    return f"{match.group(1)}.{match.group(2)}"

def emit(payload):
    print(json.dumps(payload, sort_keys=True, separators=(",", ":")))

if os.environ.get("FAKE_OUTPUT_PRESENT"):
    base["status"] = "skipped"
    base["message"] = "fake RCH transcript without live client/daemon inspection"
    emit(base)
    raise SystemExit(0)

try:
    version = subprocess.run(
        [os.environ["RCH_BIN_PATH"], "--version"],
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=10,
    )
    if version.returncode == 0:
        version_text = "\n".join((version.stdout, version.stderr))
        match = re.search(
            r"(?:^|\s)v?(\d+\.\d+(?:\.\d+)?(?:[-+][0-9A-Za-z.-]+)?)",
            version_text,
        )
        base["client_version"] = match.group(1) if match else None
        base["client_compat"] = compat(base["client_version"])
except Exception as error:
    base["status"] = "unavailable"
    base["message"] = f"client version unavailable: {error}"
    emit(base)
    raise SystemExit(0)

try:
    status_json = os.environ.get("STATUS_JSON", "")
    if status_json:
        payload = json.loads(status_json)
    else:
        status = subprocess.run(
            [os.environ["RCH_BIN_PATH"], "status", "--workers", "--jobs", "--json"],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=10,
        )
        payload = json.loads(status.stdout)
    daemon_container = payload.get("data", {}).get("daemon", {})
    daemon = daemon_container.get("daemon") if isinstance(daemon_container.get("daemon"), dict) else daemon_container
    base["daemon_version"] = daemon.get("version") or daemon_container.get("version")
    base["daemon_compat"] = compat(base["daemon_version"])
    base["daemon_socket_path"] = daemon.get("socket_path") or daemon_container.get("socket_path")
except Exception as error:
    base["status"] = "unavailable"
    base["message"] = f"daemon status unavailable: {error}"
    emit(base)
    raise SystemExit(0)

if base["client_compat"] and base["daemon_compat"]:
    base["status"] = "checked"
elif base["client_version"] or base["daemon_version"]:
    base["status"] = "partial"
    base["message"] = "client or daemon version was present but not parseable"
else:
    base["status"] = "unavailable"
    base["message"] = "client and daemon versions unavailable"

emit(base)
PY
}

rch_runtime_skew_code() {
    RCH_RUNTIME_JSON_INPUT="${1:?runtime JSON required}" python3 - <<'PY'
import json
import os

runtime = json.loads(os.environ["RCH_RUNTIME_JSON_INPUT"])
if (
    runtime.get("status") == "checked"
    and runtime.get("client_compat")
    and runtime.get("daemon_compat")
    and runtime.get("client_compat") != runtime.get("daemon_compat")
):
    print("rch_verify_client_daemon_version_skew")
PY
}

# Find a client on disk whose compat class matches the DAEMON's (bd-k2fkz).
#
# WHY THIS EXISTS. On version skew this wrapper refused at preflight with
# elapsed_ms=0 -- nothing ran, no verdict, and six agents told to verify with it
# got no answer. Meanwhile a client in the daemon's own compat class was sitting
# in the same directory. A verifier that halts while it holds the means to
# answer is declining a question it could settle.
#
# THIS IS NOT GATE-WEAKENING, and the distinction is worth stating because
# "more permissive" and "weaker" look identical from a diff. Execution stays
# remote, stays --locked, stays on the same pinned export. What changes is
# WHICH CLIENT BINARY speaks to the daemon. The assertion being relaxed is the
# client's claim about its own version, not any claim about the code under test.
#
# Prints the chosen path, or nothing. Never picks $RCH_BIN itself.
rch_compatible_client_for_daemon() {
    local want="$1"
    [ -n "$want" ] || return 1
    local dir seen_real cand real ver comp best=""
    dir="$(dirname "$RCH_BIN")"
    seen_real=""
    for cand in "$dir"/rch "$dir"/rch.*; do
        [ -f "$cand" ] && [ -x "$cand" ] || continue
        real="$(cd "$(dirname "$cand")" 2>/dev/null && printf '%s/%s' "$PWD" "$(basename "$cand")")"
        # The same binary is hard-linked under several names here, so dedupe by
        # inode: probing one candidate five times is five subprocess spawns and
        # five chances to hang.
        local ino
        ino="$(stat -f %i "$cand" 2>/dev/null || stat -c %i "$cand" 2>/dev/null || printf '%s' "$cand")"
        case " $seen_real " in *" $ino "*) continue ;; esac
        seen_real="$seen_real $ino"
        [ "$real" = "$RCH_BIN" ] && continue
        ver="$(timeout 10 "$cand" --version 2>/dev/null | head -1)" || continue
        # SAME SEMANTICS AS rch_runtime_json's compat(): the FIRST major.minor
        # in the string. My first attempt used a greedy sed and read "rch 2.0.0"
        # as compat 0.0 and "rch 1.0.63" as 0.63 -- a second spelling of one
        # rule, drifting from the first the moment it was written. Shelling to
        # the same regex is slower and cannot disagree.
        comp="$(RCH_VER_INPUT="$ver" python3 -c 'import os,re
m = re.search(r"(\d+)\.(\d+)(?:\.\d+)?", os.environ.get("RCH_VER_INPUT", ""))
print(f"{m.group(1)}.{m.group(2)}" if m else "")' 2>/dev/null)"
        [ -n "$comp" ] || continue
        if [ "$comp" = "$want" ]; then
            # Prefer the lexically greatest match: within one compat class that
            # is the later patch level, and a newer patch of the same class is
            # strictly the safer of two equally-compatible clients.
            if [ -z "$best" ] || [ "$cand" \> "$best" ]; then
                best="$cand"
            fi
        fi
    done
    [ -n "$best" ] && printf '%s' "$best"
}

known_blocker_lookup_json() {
    if [ "$KNOWN_BLOCKER_ENABLED" != "1" ]; then
        printf 'null'
        return 0
    fi
    if [ -n "${RCH_VERIFY_FAKE_OUTPUT:-}" ] && [ "$KNOWN_BLOCKER_STORE_EXPLICIT" != "1" ]; then
        printf 'null'
        return 0
    fi
    KNOWN_BLOCKER_STORE_PATH="$KNOWN_BLOCKER_STORE" \
    KNOWN_BLOCKER_EVICT_SELECTOR_VALUE="${KNOWN_BLOCKER_EVICT_SELECTOR:-}" \
    KNOWN_BLOCKER_NO_WRITE_VALUE="${NO_WRITE:-0}" \
    SOURCE_STATE_JSON_INPUT="${1:?source state JSON required}" \
    COMMAND_KIND_VALUE="$COMMAND_KIND" \
    COMMAND_TEXT_VALUE="$(command_string "${ENV_OVERRIDES[@]}" "${COMMAND[@]}")" \
    REQUESTED_WORKERS_VALUE="${REQUESTED_WORKERS_CSV:-}" \
    CONFIGURED_WORKERS_VALUE="${CONFIGURED_WORKERS_CSV:-}" \
    RCH_RUNTIME_JSON_INPUT="${RCH_RUNTIME_JSON:-}" \
    REMOTE_TIMEOUT_FINGERPRINT_VALUE="$(remote_timeout_fingerprint)" \
    KNOWN_BLOCKER_NOW="${RCH_VERIFY_NOW:-}" \
    python3 - <<'PY'
import datetime as dt
import hashlib
import json
import os
from pathlib import Path

def csv_items(raw):
    seen = []
    for item in (raw or "").split(","):
        item = item.strip()
        if item and item not in seen:
            seen.append(item)
    return seen

def parse_time(value):
    if not value:
        return None
    text = str(value)
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = dt.datetime.fromisoformat(text)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.astimezone(dt.timezone.utc)

def now_utc():
    explicit = parse_time(os.environ.get("KNOWN_BLOCKER_NOW"))
    return explicit or dt.datetime.now(dt.timezone.utc)

def emit(payload):
    print(json.dumps(payload, sort_keys=True, separators=(",", ":")))

def is_non_gating_entry(entry):
    if not isinstance(entry, dict):
        return True
    if entry.get("retryable") is True or entry.get("shared_consequence") is True:
        return True
    if entry.get("blocker_kind") == "local_fallback_refused":
        return True
    reason = str(entry.get("remediation_reason") or "").lower()
    if "shared consequence" in reason:
        return True
    return False

def matches_evict_selector(entry, selector):
    if not selector or not isinstance(entry, dict):
        return False
    return selector in (
        entry.get("blocker_fingerprint"),
        entry.get("blocker_kind"),
        entry.get("command_hash"),
        entry.get("normalized_argv_hash"),
    )

store_path = os.environ.get("KNOWN_BLOCKER_STORE_PATH", "")
if not store_path:
    print("null")
    raise SystemExit(0)

path = Path(store_path)
if not path.exists():
    print("null")
    raise SystemExit(0)

evict_selector = (os.environ.get("KNOWN_BLOCKER_EVICT_SELECTOR_VALUE") or "").strip()
no_write = os.environ.get("KNOWN_BLOCKER_NO_WRITE_VALUE") == "1"

try:
    source_state = json.loads(os.environ.get("SOURCE_STATE_JSON_INPUT") or "{}")
except Exception:
    source_state = {}
try:
    runtime = json.loads(os.environ.get("RCH_RUNTIME_JSON_INPUT") or "{}")
except Exception:
    runtime = {}

command_text = os.environ.get("COMMAND_TEXT_VALUE", "")
command_hash = hashlib.sha256(command_text.encode("utf-8")).hexdigest()
source_state_hash = (
    source_state.get("source_bundle_hash")
    or source_state.get("source_manifest_hash")
    or source_state.get("dirty_status_hash")
    or ""
)
verifier_source_mode = source_state.get("verification_attribution") or None
requested_workers = csv_items(os.environ.get("REQUESTED_WORKERS_VALUE", ""))
configured_workers = csv_items(os.environ.get("CONFIGURED_WORKERS_VALUE", ""))
remote_timeout_fingerprint = (
    os.environ.get("REMOTE_TIMEOUT_FINGERPRINT_VALUE")
    or "build:unset,test:unset"
)
runtime_fingerprint = {
    "client_compat": runtime.get("client_compat"),
    "daemon_compat": runtime.get("daemon_compat"),
    "status": runtime.get("status"),
}
current = {
    "command_kind": os.environ.get("COMMAND_KIND_VALUE") or None,
    "command_hash": command_hash,
    "source_state_hash": source_state_hash,
    "verifier_source_mode": verifier_source_mode,
    "requested_workers": requested_workers,
    "configured_workers": configured_workers,
    "remote_timeout_fingerprint": remote_timeout_fingerprint,
    "runtime_fingerprint": runtime_fingerprint,
}

now = now_utc()
matches = []
retained_entries = []
evicted_any = False
try:
    lines = path.read_text(encoding="utf-8").splitlines()
except OSError:
    print("null")
    raise SystemExit(0)

for line in lines:
    if not line.strip():
        continue
    try:
        entry = json.loads(line)
    except Exception:
        continue
    if evict_selector and matches_evict_selector(entry, evict_selector):
        evicted_any = True
        continue
    if is_non_gating_entry(entry):
        evicted_any = True
        continue
    expires_at = parse_time(entry.get("expires_at"))
    if expires_at is None or expires_at <= now:
        continue
    retained_entries.append(entry)
    if entry.get("command_kind") != current["command_kind"]:
        continue
    if entry.get("command_hash") != current["command_hash"]:
        continue
    if entry.get("source_state_hash") != current["source_state_hash"]:
        continue
    if entry.get("verifier_source_mode") != current["verifier_source_mode"]:
        continue
    if (entry.get("requested_workers") or []) != current["requested_workers"]:
        continue
    if (entry.get("configured_workers") or []) != current["configured_workers"]:
        continue
    if entry.get("remote_timeout_fingerprint") != current["remote_timeout_fingerprint"]:
        continue
    if (entry.get("runtime_fingerprint") or {}) != current["runtime_fingerprint"]:
        continue
    matches.append(entry)

if evicted_any and not no_write:
    try:
        path.write_text(
            "".join(
                json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n"
                for record in retained_entries
            ),
            encoding="utf-8",
        )
    except OSError:
        pass

if not matches:
    print("null")
    raise SystemExit(0)

matches.sort(key=lambda item: item.get("last_seen") or item.get("first_seen") or "")
matched = dict(matches[-1])
matched["matched_at"] = now.isoformat(timespec="microseconds").replace("+00:00", "Z")
matched["override_used"] = False
emit(matched)
PY
}

known_blocker_override_json() {
    KNOWN_BLOCKER_JSON_INPUT="${1:?known blocker JSON required}" python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["KNOWN_BLOCKER_JSON_INPUT"])
payload["override_used"] = True
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

stale_disk_full_daemon_workers() {
    CONFIGURED_WORKERS="${1:-}" \
    DAEMON_WORKERS="${2:-}" \
    DISK_FULL_WORKERS="${3:-}" \
    python3 - <<'PY'
import os

configured = {
    item.strip()
    for item in os.environ.get("CONFIGURED_WORKERS", "").split(",")
    if item.strip()
}
daemon = [
    item.strip()
    for item in os.environ.get("DAEMON_WORKERS", "").split(",")
    if item.strip()
]
disk_full = {
    item.strip()
    for item in os.environ.get("DISK_FULL_WORKERS", "").split(",")
    if item.strip()
}
stale = [
    item
    for item in daemon
    if item not in configured and item in disk_full
]
print(",".join(dict.fromkeys(stale)))
PY
}

recent_failed_effective_candidate_workers() {
    ALLOWED_WORKERS="${1:-}" \
    DAEMON_WORKERS="${2:-}" \
    RECENT_FAILURE_MAX_MS="${3:-${RCH_VERIFY_RECENT_FAILURE_MAX_MS:-10000}}" \
    STATUS_JSON="${RCH_VERIFY_STATUS_JSON:-}" \
    FAKE_OUTPUT_PRESENT="${RCH_VERIFY_FAKE_OUTPUT:+1}" \
    RCH_BIN_PATH="$RCH_BIN" \
    python3 - <<'PY'
import json
import os
import subprocess

allowed = [
    item.strip()
    for item in os.environ.get("ALLOWED_WORKERS", "").split(",")
    if item.strip()
]
daemon = {
    item.strip()
    for item in os.environ.get("DAEMON_WORKERS", "").split(",")
    if item.strip()
}

try:
    max_duration_ms = int(os.environ.get("RECENT_FAILURE_MAX_MS") or "10000")
except ValueError:
    max_duration_ms = 10000

status_json = os.environ.get("STATUS_JSON", "")
if not status_json and os.environ.get("FAKE_OUTPUT_PRESENT"):
    print("")
    raise SystemExit(0)

try:
    if status_json:
        payload = json.loads(status_json)
    else:
        result = subprocess.run(
            [os.environ["RCH_BIN_PATH"], "status", "--workers", "--jobs", "--json"],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=10,
        )
        payload = json.loads(result.stdout)
except Exception:
    print("")
    raise SystemExit(0)

recent = payload.get("data", {}).get("daemon", {}).get("recent_builds", [])
candidates = [worker for worker in allowed if worker in daemon]
failed = set()
for build in recent:
    worker = str(build.get("worker_id") or "").strip()
    if not worker or worker not in candidates:
        continue
    exit_code = build.get("exit_code")
    try:
        duration_ms = int(build.get("duration_ms") or 0)
    except (TypeError, ValueError):
        duration_ms = 0
    if exit_code not in (None, 0) and 0 < duration_ms <= max_duration_ms:
        failed.add(worker)

if candidates and all(worker in failed for worker in candidates):
    print(",".join(candidates))
else:
    print("")
PY
}

healthy_alternate_workers() {
    local failed_worker="${1:?failed worker required}"
    local allowed_workers="${2:-}"
    HEALTHY_WORKERS="${RCH_VERIFY_HEALTHY_WORKERS:-}" \
    ALLOWED_WORKERS="$allowed_workers" \
    FAILED_WORKER="$failed_worker" \
    RCH_BIN_PATH="$RCH_BIN" \
    python3 - <<'PY'
import json
import os
import subprocess

failed = os.environ["FAILED_WORKER"]
explicit = os.environ.get("HEALTHY_WORKERS", "")
allowed_raw = os.environ.get("ALLOWED_WORKERS", "")
allowed = [
    item.strip()
    for item in allowed_raw.split(",")
    if item.strip()
]

def emit(ids):
    seen = []
    for item in ids:
        item = item.strip()
        if allowed and item not in allowed:
            continue
        if item and item != failed and item not in seen:
            seen.append(item)
    print(",".join(seen))

if explicit:
    emit(explicit.split(","))
    raise SystemExit(0)

rch_bin = os.environ["RCH_BIN_PATH"]
try:
    status = subprocess.run(
        [rch_bin, "status", "--workers", "--jobs", "--json"],
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=10,
    )
    payload = json.loads(status.stdout)
    workers = payload.get("data", {}).get("daemon", {}).get("workers", [])
    healthy = [
        worker.get("id", "")
        for worker in workers
        if worker.get("status") == "healthy"
    ]
    if healthy:
        emit(healthy)
        raise SystemExit(0)
except Exception:
    pass

try:
    listed = subprocess.run(
        [rch_bin, "workers", "list", "--json"],
        check=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        timeout=10,
    )
    payload = json.loads(listed.stdout)
    workers = payload.get("data", {}).get("workers", [])
    emit(worker.get("id", "") for worker in workers)
except Exception:
    print("")
PY
}

critical_checkout_manifest() {
    GIT_LS_FILES="${RCH_VERIFY_GIT_LS_FILES:-}" \
    PROJECT_ROOT_PATH="$PROJECT_ROOT" \
    python3 - <<'PY'
import os
import subprocess

explicit = os.environ.get("GIT_LS_FILES", "")
project_root = os.environ["PROJECT_ROOT_PATH"]

if explicit:
    tracked = explicit.splitlines()
else:
    try:
        result = subprocess.run(
            ["git", "-C", project_root, "ls-files"],
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=10,
        )
        tracked = result.stdout.splitlines()
    except Exception:
        tracked = []

critical = set()
for path in tracked:
    path = path.strip()
    if not path:
        continue
    if path in {"src/lib.rs", "src/main.rs"}:
        critical.add(path)
        continue
    if path.startswith("src/") and path.endswith(".rs"):
        parts = path.split("/")
        if len(parts) == 2 or (len(parts) == 3 and parts[2] == "mod.rs"):
            critical.add(path)

for path in sorted(critical):
    print(path)
PY
}

compute_source_state_json() {
    PROJECT_ROOT_PATH="$PROJECT_ROOT" \
    REQUIRE_CLEAN_TREE="$REQUIRE_CLEAN_TREE" \
    python3 - <<'PY'
import hashlib
import json
import os
import subprocess

project_root = os.environ["PROJECT_ROOT_PATH"]
require_clean = os.environ.get("REQUIRE_CLEAN_TREE") == "1"

def git(args):
    try:
        return subprocess.run(
            ["git", "-C", project_root, *args],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=10,
        )
    except Exception:
        return None

def git_stdout(args):
    result = git(args)
    if result is None or result.returncode != 0:
        return None
    return result.stdout.strip()

def path_from_porcelain_v2(line):
    if line.startswith("? ") or line.startswith("! "):
        return line[2:].strip()
    if line.startswith("#"):
        return ""
    if "\t" in line:
        return line.rsplit("\t", 1)[-1].strip()
    parts = line.split()
    return parts[-1] if parts else ""

def status_kind(line, path):
    if path == ".beads/issues.jsonl" or path.startswith(".beads/"):
        return "beads"
    if line.startswith("? "):
        name = path.rsplit("/", 1)[-1]
        if (
            path in {"--help", ".plan-drift-report.json", "critical.json", "functions.txt"}
            or name.startswith("ubs")
            or name.startswith("test_ln_")
            or name.startswith("test_multibyte")
        ):
            return "scratch"
        if any(token in path.lower() for token in ("secret", "token", "credential", "password")):
            return "secret_risk"
        return "untracked"
    if line.startswith("! "):
        return "ignored"
    return "tracked"

def tracked_state(line):
    if not (line.startswith("1 ") or line.startswith("2 ") or line.startswith("u ")):
        return False, False
    xy = line[2:4]
    if len(xy) != 2:
        return False, False
    return xy[0] != ".", xy[1] != "."

head = git_stdout(["rev-parse", "HEAD"])
tree = git_stdout(["rev-parse", "HEAD^{tree}"]) if head else None
status = git(["status", "--porcelain=v2", "--untracked-files=all", "--ignored=no"])
status_lines = []
if status is not None and status.returncode == 0:
    status_lines = [line.rstrip("\n") for line in status.stdout.splitlines() if line.strip()]

normalized = "\n".join(sorted(status_lines))
dirty_hash = "sha256:" + hashlib.sha256(normalized.encode("utf-8")).hexdigest()
summary = {
    "total": 0,
    "tracked": 0,
    "tracked_staged": 0,
    "tracked_unstaged": 0,
    "untracked": 0,
    "beads": 0,
    "scratch": 0,
    "secret_risk": 0,
    "ignored": 0,
    "unknown": 0,
}

sample = []
for line in sorted(status_lines):
    path = path_from_porcelain_v2(line)
    if not path:
        continue
    kind = status_kind(line, path)
    if kind not in summary:
        kind = "unknown"
    summary["total"] += 1
    summary[kind] += 1
    staged, unstaged = tracked_state(line)
    if kind == "tracked" and staged:
        summary["tracked_staged"] += 1
    if kind == "tracked" and unstaged:
        summary["tracked_unstaged"] += 1
    if len(sample) < 12:
        item = {"path": path, "kind": kind}
        if kind == "tracked":
            item["staged"] = staged
            item["unstaged"] = unstaged
        sample.append(item)

def add_dirty_shape_codes():
    if summary["tracked"]:
        source_codes.append("rch_verify_dirty_tracked_paths")
    if summary["tracked_staged"]:
        source_codes.append("rch_verify_dirty_staged_paths")
    if summary["tracked_unstaged"]:
        source_codes.append("rch_verify_dirty_unstaged_paths")
    if summary["beads"]:
        source_codes.append("rch_verify_dirty_beads_metadata")
    if summary["scratch"]:
        source_codes.append("rch_verify_dirty_untracked_scratch")
    if summary["untracked"] or summary["secret_risk"] or summary["unknown"]:
        source_codes.append("rch_verify_dirty_untracked_paths")

source_codes = []
if require_clean and summary["total"]:
    attribution = "source_state_refused"
    source_codes.append("rch_verify_dirty_tree_refused")
    add_dirty_shape_codes()
elif require_clean:
    attribution = "strict_clean_tree"
else:
    attribution = "local_checkout_observed_remote_source_unknown"
    if summary["total"]:
        source_codes.append("rch_verify_dirty_source_not_materialized")
        add_dirty_shape_codes()

print(json.dumps({
    "verification_attribution": attribution,
    "git_head": head,
    "git_tree": tree,
    "dirty_status_hash": dirty_hash,
    "dirty_summary": summary,
    "dirty_paths_sample": sample,
    "remote_source_materialized": False,
    "source_materialization": "remote_checkout_unverified",
    "source_state_degraded_codes": source_codes,
}, sort_keys=True, separators=(",", ":")))
PY
}

compute_committed_tree_state_json() {
    PROJECT_ROOT_PATH="$PROJECT_ROOT" \
    REQUESTED_TREEISH="$TREEISH" \
    PINNED_FRANKEN_STACK="$PINNED_FRANKEN_STACK" \
    python3 - <<'PY'
import hashlib
import json
import os
import subprocess

project_root = os.environ["PROJECT_ROOT_PATH"]
treeish = os.environ.get("REQUESTED_TREEISH") or "HEAD"
pinned_franken_stack = os.environ.get("PINNED_FRANKEN_STACK") == "1"

def git(args):
    try:
        return subprocess.run(
            ["git", "-C", project_root, *args],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=10,
        )
    except Exception as error:
        return subprocess.CompletedProcess(args, 1, "", str(error))

def empty_state(codes):
    return {
        "verification_attribution": "committed_tree",
        "git_head": None,
        "git_tree": None,
        "dirty_status_hash": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        "dirty_summary": {
            "total": 0,
            "tracked": 0,
            "untracked": 0,
            "beads": 0,
            "scratch": 0,
            "secret_risk": 0,
            "ignored": 0,
            "unknown": 0,
        },
        "dirty_paths_sample": [],
        "remote_source_materialized": False,
        "source_materialization": "none",
        "source_state_degraded_codes": codes,
        "requested_treeish": treeish,
        "resolved_commit": None,
        "source_manifest_hash": None,
        "source_manifest_file_count": 0,
        "source_manifest_byte_count": 0,
        "source_manifest_excluded_path_classes": ["dirty_tracked", "untracked", "ignored"],
    }

commit_result = git(["rev-parse", "--verify", "--quiet", f"{treeish}^{{commit}}"])
if commit_result.returncode != 0:
    print(json.dumps(empty_state([
        "rch_verify_committed_tree_ref_unresolved",
        "rch_verify_committed_tree_unsupported",
    ]), sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)

commit = commit_result.stdout.strip()
tree_result = git(["rev-parse", "--verify", "--quiet", f"{commit}^{{tree}}"])
if tree_result.returncode != 0:
    print(json.dumps(empty_state([
        "rch_verify_committed_tree_ref_unresolved",
        "rch_verify_committed_tree_unsupported",
    ]), sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)
tree = tree_result.stdout.strip()

ls_tree = subprocess.run(
    ["git", "-C", project_root, "ls-tree", "-r", "-l", "-z", "--full-tree", commit],
    check=False,
    stdout=subprocess.PIPE,
    stderr=subprocess.DEVNULL,
    timeout=10,
)

entries = []
byte_count = 0
if ls_tree.returncode == 0:
    for raw in ls_tree.stdout.split(b"\0"):
        if not raw:
            continue
        meta, _, raw_path = raw.partition(b"\t")
        parts = meta.decode("utf-8", "replace").split()
        if len(parts) < 4:
            continue
        mode, kind, object_id, size_text = parts[:4]
        path = raw_path.decode("utf-8", "replace")
        try:
            size = int(size_text)
        except ValueError:
            size = 0
        byte_count += max(size, 0)
        entries.append((path, mode, kind, object_id, size))

manifest = "\n".join(
    f"{path}\0{mode}\0{kind}\0{object_id}\0{size}"
    for path, mode, kind, object_id, size in sorted(entries)
)
manifest_hash = "sha256:" + hashlib.sha256(manifest.encode("utf-8")).hexdigest()

def manifest_declares_path_dependencies(manifest_text):
    """bd-e5h7g: does this Cargo.toml declare a path DEPENDENCY?

    This used to be `"path" in text and "path =" in text`, a substring test over
    the whole manifest. That conflated two unrelated things: a path DEPENDENCY
    (`[dependencies] foo = { path = "../foo" }`), which genuinely cannot be
    materialised from a committed tree alone, and a TARGET path (`[[test]] path =
    "tests/suites/integration_a_d.rs"`), which names a file inside this very
    repository and says nothing about external sources. A repo that spells out
    its cargo targets was refused for a property it did not have, in preflight,
    before RCH was ever contacted.

    Returns True, False, or None. None means the manifest could not be parsed or
    the helper could not be loaded, and callers MUST treat it exactly as True.
    This repair makes a refusing gate more permissive, and more permissive is
    indistinguishable from weaker unless the widening is confined to cases that
    are proven; so the gate relaxes only where the ABSENCE of path dependencies
    is established, never where it is merely unobserved.
    """
    helper = os.path.join(project_root, "scripts", "cargo_path_deps.py")
    try:
        import importlib.util

        spec = importlib.util.spec_from_file_location("ee_cargo_path_deps", helper)
        if spec is None or spec.loader is None:
            return None
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module.declares_path_dependencies(manifest_text)
    except Exception:
        return None


codes = []
show_cargo = git(["show", f"{commit}:Cargo.toml"])
# `is not False` is deliberate: True (path deps present) and None (cannot tell)
# both keep the old refusal. Only a proven False relaxes it.
if show_cargo.returncode == 0 and manifest_declares_path_dependencies(show_cargo.stdout) is not False:
    lock_result = git(["show", f"{commit}:franken-stack.lock"])
    if not pinned_franken_stack or lock_result.returncode != 0:
        codes.append("rch_verify_committed_tree_unsupported")
        codes.append("rch_verify_committed_tree_path_deps_unsupported")

print(json.dumps({
    "verification_attribution": "committed_tree",
    "git_head": commit,
    "git_tree": tree,
    "dirty_status_hash": "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
    "dirty_summary": {
        "total": 0,
        "tracked": 0,
        "untracked": 0,
        "beads": 0,
        "scratch": 0,
        "secret_risk": 0,
        "ignored": 0,
        "unknown": 0,
    },
    "dirty_paths_sample": [],
    "remote_source_materialized": True,
    "source_materialization": "git_archive",
    "source_state_degraded_codes": codes,
    "requested_treeish": treeish,
    "resolved_commit": commit,
    "source_manifest_hash": manifest_hash,
    "source_manifest_file_count": len(entries),
    "source_manifest_byte_count": byte_count,
    "source_manifest_excluded_path_classes": ["dirty_tracked", "untracked", "ignored"],
}, sort_keys=True, separators=(",", ":")))
PY
}

json_field_string() {
    JSON_INPUT="${1:?json input required}" \
    JSON_FIELD="${2:?json field required}" \
    python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["JSON_INPUT"])
value = payload.get(os.environ["JSON_FIELD"])
print("" if value is None else str(value))
PY
}

pinned_bundle_content_hash() {
    PINNED_BUNDLE_ROOT_PATH="${1:?pinned bundle root required}" \
    python3 - <<'PY'
import hashlib
import os
import stat
from pathlib import Path

root = Path(os.environ["PINNED_BUNDLE_ROOT_PATH"])
excluded = {
    ".ee-rch-franken-stack.tsv",
    ".ee-rch-pinned-bundle.json",
}
entries = []
for current, directory_names, file_names in os.walk(root, followlinks=False):
    directory_names.sort()
    file_names.sort()
    current_path = Path(current)
    for name in [*directory_names, *file_names]:
        path = current_path / name
        relative = path.relative_to(root).as_posix()
        if relative in excluded:
            continue
        try:
            metadata = path.lstat()
        except OSError as error:
            raise SystemExit(f"could not stat pinned bundle entry {relative}: {error}")
        executable = stat.S_IMODE(metadata.st_mode) & 0o111
        if stat.S_ISLNK(metadata.st_mode):
            entries.append(("L", relative, executable, os.readlink(path)))
        elif stat.S_ISDIR(metadata.st_mode):
            entries.append(("D", relative, executable, None))
        elif stat.S_ISREG(metadata.st_mode):
            entries.append(("F", relative, executable, path))
        else:
            raise SystemExit(f"unsupported pinned bundle entry type: {relative}")

digest = hashlib.sha256()
for entry_kind, relative, executable, value in sorted(
    entries,
    key=lambda item: (item[1], item[0]),
):
    digest.update(entry_kind.encode("ascii"))
    digest.update(b"\0")
    digest.update(relative.encode("utf-8", "surrogateescape"))
    digest.update(b"\0")
    digest.update(str(executable).encode("ascii"))
    digest.update(b"\0")
    if entry_kind == "L":
        digest.update(value.encode("utf-8", "surrogateescape"))
    elif entry_kind == "F":
        with value.open("rb") as handle:
            while chunk := handle.read(1024 * 1024):
                digest.update(chunk)
    digest.update(b"\0")
print("sha256:" + digest.hexdigest())
PY
}

pinned_bundle_is_valid() {
    local candidate_root="${1:?pinned bundle candidate required}"
    local ready_path expected_content_hash observed_content_hash
    ready_path="$candidate_root/.ee-rch-pinned-bundle.json"
    [ -f "$ready_path" ] || return 1
    expected_content_hash="$(
        PINNED_BUNDLE_READY_PATH="$ready_path" \
        SOURCE_STATE_JSON_INPUT="$SOURCE_STATE_JSON" \
        python3 - <<'PY'
import json
import os
from pathlib import Path

try:
    ready = json.loads(
        Path(os.environ["PINNED_BUNDLE_READY_PATH"]).read_text(encoding="utf-8")
    )
    source = json.loads(os.environ["SOURCE_STATE_JSON_INPUT"])
except (OSError, UnicodeDecodeError, json.JSONDecodeError):
    raise SystemExit(1)

if (
    ready.get("schema") != "ee.rch.pinned_bundle.v1"
    or ready.get("resolved_commit") != source.get("resolved_commit")
    or ready.get("git_tree") != source.get("git_tree")
    or ready.get("source_manifest_hash") != source.get("source_manifest_hash")
):
    raise SystemExit(1)
content_hash = ready.get("content_hash")
if not isinstance(content_hash, str) or not content_hash.startswith("sha256:"):
    raise SystemExit(1)
print(content_hash)
PY
    )" || return 1
    observed_content_hash="$(pinned_bundle_content_hash "$candidate_root")" || return 1
    [ "$observed_content_hash" = "$expected_content_hash" ] || return 1
    PINNED_BUNDLE_CONTENT_HASH="$observed_content_hash"
}

# Where committed-tree exports are materialized, as an absolute resolved path.
#
# Extracted from materialize_committed_tree so the AppleDouble guard below can
# ask the same question the exporter will answer, rather than re-deriving the
# base and drifting from it.
resolve_committed_tree_export_base() {
    local export_base project_parent

    if [ -n "${RCH_VERIFY_COMMITTED_TREE_BASE:-}" ]; then
        export_base="$RCH_VERIFY_COMMITTED_TREE_BASE"
    elif [ "$PINNED_FRANKEN_STACK" -eq 1 ]; then
        project_parent="$(
            cd "$(dirname "$SOURCE_PROJECT_ROOT")" || exit 1
            pwd -P
        )" || return 1
        export_base="$project_parent/.ee-rch-committed-tree"
    else
        export_base="${TMPDIR:-/tmp}/ee-rch-committed-tree"
    fi
    mkdir -p "$export_base" || return 1
    (
        cd "$export_base" || exit 1
        pwd -P
    )
}

# Refuse before exporting when the export base shims extended attributes into
# AppleDouble `._*` sidecars (bd-r4iwj).
#
# WHAT THIS PREVENTS. rch's dependency-closure preflight globs required package
# source entrypoints out of the LOCAL export and demands them on the worker,
# while `.rchignore:203-206` deliberately excludes `._*` from the transfer
# (vendored C crates compile a `._foo.c` sibling and poison the build,
# bd-1h8ji.4). Both halves are derived locally, so when the export carries
# sidecars NO worker can satisfy the closure: every dispatch dies
#
#   [RCH-E410] missing source_entrypoint .../benches/._adaptive_budget.rs
#
# after ~4 minutes of export and ~29 seconds of preflight, and rch labels that
# refusal `— retryable`. It is not retryable on any worker.
#
# WHY A GUARD AND NOT JUST THE RECIPE IN CLAUDE.md. The documented fix is to
# point RCH_VERIFY_COMMITTED_TREE_BASE at a sparse APFS image, which has to be
# re-attached after a reboot. If it is not attached, this script happily
# `mkdir -p`s the path on whatever filesystem the mount point's parent is --
# which is the ExFAT volume -- and the lane silently returns to the broken
# state with nothing saying the arrangement lapsed. That is the failure this
# guard exists to make loud.
#
# SCOPE IS DELIBERATELY NARROW, not an oversight: pinned dispatches only. The
# tar extraction is the same on the plain `--committed-tree` path, but the E410
# closure refusal has only been measured on the pinned rail, and the plain
# path's default base is `${TMPDIR:-/tmp}/...` -- which on this host IS the
# ExFAT volume, by AGENTS.md's per-invocation TMPDIR rule. Refusing there would
# break a rail nobody has shown to be broken. Widening this needs a measurement
# on that rail first.
#
# Indeterminate probes do NOT refuse; see the probe's own header for why.
assert_committed_tree_base_stores_xattrs() {
    [ "$PINNED_FRANKEN_STACK" -eq 1 ] || return 0
    [[ "$(uname -s 2>/dev/null)" == Darwin ]] || return 0

    . "$SCRIPT_DIR/lib/appledouble_sidecar_probe.sh" 2>/dev/null || return 0

    local base base_origin
    base="$(resolve_committed_tree_export_base)" || return 0

    # Name WHERE the value came from. On this host RCH_VERIFY_COMMITTED_TREE_BASE
    # is exported from ~/.zshenv, so the operator who reads this refusal did not
    # type the path and will not find it on their command line. "Point
    # RCH_VERIFY_COMMITTED_TREE_BASE somewhere else" is unactionable advice to
    # someone who does not know it is already set.
    if [ -n "${RCH_VERIFY_COMMITTED_TREE_BASE:-}" ]; then
        base_origin="from RCH_VERIFY_COMMITTED_TREE_BASE in the environment, which on this host is exported by the shell profile rather than passed on the command line"
    else
        base_origin="derived by this script, since RCH_VERIFY_COMMITTED_TREE_BASE is unset"
    fi

    if ee_dir_creates_appledouble_sidecars "$base"; then
        RCH_INVOCATION=()
        emit_json true 1 0 \
            "committed-tree export base is on a filesystem that shims extended attributes into AppleDouble ._* sidecar files: $base ($base_origin). rch's dependency-closure preflight requires every globbed source entrypoint on the worker while .rchignore excludes ._* from the transfer, so every dispatch from this base is refused with [RCH-E410] missing source_entrypoint on every worker. Point RCH_VERIFY_COMMITTED_TREE_BASE at an xattr-native path -- on this host a sparse APFS image, created and attached per the recipe in CLAUDE.md -- and re-run. If that image is configured already, it is not currently attached." \
            "" \
            "rch_verify_committed_tree_base_appledouble_shim"
        exit 1
    fi
}

# Stamp the candidate binary with the commit it is built from (bd-reality-core-
# convergence-1azkt.10 acceptance bullet 2).
#
# WHAT WAS ALREADY BUILT, AND WHAT WAS MISSING. `build.rs:76` passes
# VERGEN_GIT_SHA / VERGEN_GIT_DESCRIBE / VERGEN_GIT_DIRTY through to rustc with
# `rerun-if-env-changed` on each, `ee version --json` reports them at
# `data.source.{gitCommit,gitTag,gitDirty}`, and TWO consumers already depend on
# them: tests/retrieval_index_regression_oracle.rs refuses a candidate reporting
# `gitCommit=null` under ORACLE_REQUIRE_ATTESTATION=1, and
# tests/e2e_artifact_manifest_contract.rs:116 asserts
# `/data/source/gitCommit == source_commit`.
#
# Nothing populated them. Measured 2026-10-26: the only setter anywhere in the
# tree is `.github/workflows/macos-ee-artifact.yml:52`, and Actions is disabled
# repo-wide (bd-actions-disabled-repo-wide-33mfm). The installed binary reports
# `{"gitCommit":null,"gitTag":null,"gitDirty":null,"state":"unavailable"}`. The
# oracle's own refusal text says this script "sets no VERGEN_* of its own, so
# the forwarding above is still required there" -- so the acceptance bullet that
# demands an attested candidate, through the runner bullet 1 mandates, could not
# be met without hand-assembling the variables on every dispatch.
#
# WHY IT IS HONEST HERE AND ONLY HERE. On the committed-tree path the export is
# `git archive` of exactly this commit, so the tree IS that commit and
# `DIRTY=false` is true by construction. On the live-working-tree path it would
# be a claim about a tree nobody checked, which is why this is scoped to
# COMMITTED_TREE and must stay scoped.
#
# AN EXPLICIT --env ALWAYS WINS. If the caller passed any VERGEN_GIT_* override,
# none are added: a caller stamping deliberately -- the oracle recipe, a
# reproduction of a historical build -- must not have it silently rewritten.
#
# THE GOLDEN THIS APPEARS TO CONFLICT WITH DOES NOT ASSERT IT. build.rs:51 says
# the null state is "precisely what tests/fixtures/golden/version/version.golden
# has always asserted". It is not: that fixture's only consumer is
# `golden_version_fixture_is_valid_json` (src/output/mod.rs:26586), which checks
# that it parses and that `schema == ee.response.v2` and compares nothing to
# live output. Its own `"version"` field reads 0.13.1 against a 0.18.0 tree,
# which is what five minor versions of unasserted drift looks like. Checked by
# reading the test rather than the comment next to it.
stamp_committed_tree_build_provenance() {
    local commit override
    commit="$(json_field_string "$SOURCE_STATE_JSON" "resolved_commit")"
    [ -n "$commit" ] || return 0

    # Expected source is independent of the build stamp being checked. Keep it
    # even when an explicit VERGEN override intentionally builds a negative
    # provenance control.
    ENV_OVERRIDES+=("EE_VERIFICATION_SOURCE_COMMIT=$commit")

    for override in "${ENV_OVERRIDES[@]+"${ENV_OVERRIDES[@]}"}"; do
        case "$override" in
            VERGEN_GIT_*) return 0 ;;
        esac
    done

    ENV_OVERRIDES+=(
        "VERGEN_GIT_SHA=$commit"
        "VERGEN_GIT_DESCRIBE=rch-verify-$commit"
        "VERGEN_GIT_DIRTY=false"
    )
}

materialize_committed_tree() {
    local commit export_base export_root short_commit
    commit="$(json_field_string "$SOURCE_STATE_JSON" "resolved_commit")"
    if [ -z "$commit" ]; then
        echo "rch_verify: committed-tree materialization missing resolved commit" >&2
        return 1
    fi

    short_commit="${commit:0:12}"
    COMMITTED_TREE_EXPORT_BASE="$(resolve_committed_tree_export_base)" || return 1
    export_base="$COMMITTED_TREE_EXPORT_BASE"
    if [ "$PINNED_FRANKEN_STACK" -eq 1 ]; then
        local bundle_cache_root bundle_index bundle_root
        bundle_cache_root="$export_base/pinned-v1"
        mkdir -p "$bundle_cache_root"
        bundle_index=0
        while [ "$bundle_index" -lt 32 ]; do
            if [ "$bundle_index" -eq 0 ]; then
                bundle_root="$bundle_cache_root/$commit"
            else
                bundle_root="$bundle_cache_root/$commit.recovery-$bundle_index"
            fi
            if [ -d "$bundle_root" ] && pinned_bundle_is_valid "$bundle_root"; then
                PINNED_BUNDLE_CACHE_STATUS="reused"
                PINNED_BUNDLE_FINAL_ROOT="$bundle_root"
                PINNED_BUNDLE_REUSED=1
                PROJECT_ROOT="$bundle_root/eidetic_engine_cli"
                REMOTE_PROJECT_ROOT="/data/projects/$(basename "$PROJECT_ROOT")"
                REMOTE_PROJECT_ROOT_JSON="$(json_quote "$REMOTE_PROJECT_ROOT")"
                return 0
            fi
            if [ ! -e "$bundle_root" ]; then
                PINNED_BUNDLE_FINAL_ROOT="$bundle_root"
                break
            fi
            bundle_index=$((bundle_index + 1))
        done
        if [ -z "$PINNED_BUNDLE_FINAL_ROOT" ]; then
            echo "rch_verify: no trustworthy pinned bundle cache slot is available" >&2
            return 1
        fi
        bundle_root="$(mktemp -d "$export_base/.pinned-staging.$short_commit.XXXXXX")"
        export_root="$bundle_root/eidetic_engine_cli"
        mkdir "$export_root"
        PINNED_BUNDLE_CACHE_STATUS="materializing"
    else
        export_root="$(mktemp -d "$export_base/$short_commit.XXXXXX")"
    fi

    git -C "$PROJECT_ROOT" archive --format=tar "$commit" | tar -x -f - -C "$export_root"
    PROJECT_ROOT="$export_root"
    REMOTE_PROJECT_ROOT="/data/projects/$(basename "$PROJECT_ROOT")"
    REMOTE_PROJECT_ROOT_JSON="$(json_quote "$REMOTE_PROJECT_ROOT")"
}

compute_franken_stack_json() {
    case "$COMMAND_KIND" in
        cargo_build|cargo_check|cargo_test|cargo_bench|cargo_clippy)
            ;;
        *)
            printf '%s\n' \
                '{"schema":"ee.rch.franken_stack.v1","status":"not_applicable","mode":"live","applicable":false,"command_locked":false,"remote_source_verified":false,"repositories":[],"blocking_codes":[],"degraded_codes":[],"manifest_hash":null,"repair":null}'
            return 0
            ;;
    esac
    if [ "$FRANKEN_STACK_PREFLIGHT_ENABLED" != "1" ] \
        && [ "$PINNED_FRANKEN_STACK" -ne 1 ]; then
        printf '%s\n' \
            '{"schema":"ee.rch.franken_stack.v1","status":"not_applicable","mode":"live","applicable":false,"command_locked":false,"remote_source_verified":false,"repositories":[],"blocking_codes":[],"degraded_codes":[],"manifest_hash":null,"repair":null}'
        return 0
    fi
    local command_locked=0
    if command_uses_locked; then
        command_locked=1
    fi

    PROJECT_ROOT_PATH="$PROJECT_ROOT" \
    SOURCE_PROJECT_ROOT_PATH="$SOURCE_PROJECT_ROOT" \
    PINNED_FRANKEN_STACK="$PINNED_FRANKEN_STACK" \
    COMMAND_LOCKED="$command_locked" \
    python3 - <<'PY'
import hashlib
import json
import os
import re
import subprocess
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None
if os.environ.get("RCH_VERIFY_FORCE_TOML_FALLBACK") == "1":
    tomllib = None

project_root = Path(os.environ["PROJECT_ROOT_PATH"]).resolve(strict=False)
source_project_root = Path(os.environ["SOURCE_PROJECT_ROOT_PATH"]).resolve(strict=False)
dependency_root = source_project_root.parent
pinned = os.environ.get("PINNED_FRANKEN_STACK") == "1"
command_locked = os.environ.get("COMMAND_LOCKED") == "1"
lock_path = project_root / "franken-stack.lock"
cargo_lock_path = project_root / "Cargo.lock"
known = (
    "asupersync",
    "franken_agent_detection",
    "franken_networkx",
    "frankensearch",
    "frankensqlite",
    "sqlmodel_rust",
    "toon_rust",
)
package_manifests = {
    "asupersync": (("asupersync", "Cargo.toml"),),
    "franken_agent_detection": (("franken-agent-detection", "Cargo.toml"),),
    "franken_networkx": (
        ("fnx-algorithms", "crates/fnx-algorithms/Cargo.toml"),
        ("fnx-classes", "crates/fnx-classes/Cargo.toml"),
        ("fnx-runtime", "crates/fnx-runtime/Cargo.toml"),
    ),
    "frankensearch": (("frankensearch", "frankensearch/Cargo.toml"),),
    "frankensqlite": (
        ("fsqlite", "crates/fsqlite/Cargo.toml"),
        ("fsqlite-core", "crates/fsqlite-core/Cargo.toml"),
        ("fsqlite-error", "crates/fsqlite-error/Cargo.toml"),
    ),
    "sqlmodel_rust": (
        ("sqlmodel-core", "crates/sqlmodel-core/Cargo.toml"),
        ("sqlmodel-frankensqlite", "crates/sqlmodel-frankensqlite/Cargo.toml"),
    ),
    "toon_rust": (("tru", "Cargo.toml"),),
}

def sha256_bytes(value):
    return "sha256:" + hashlib.sha256(value).hexdigest()

def run_git(path, args):
    try:
        return subprocess.run(
            ["git", "-C", str(path), *args],
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            timeout=10,
        )
    except Exception:
        return None

def git_text(path, args):
    result = run_git(path, args)
    if result is None or result.returncode != 0:
        return None
    return result.stdout.strip()

def canonical_origin(repository):
    return f"https://github.com/Dicklesworthstone/{repository}.git"

def origin_matches(repository, actual):
    expected = canonical_origin(repository)
    return actual in {
        expected,
        expected.removesuffix(".git"),
        f"git@github.com:Dicklesworthstone/{repository}.git",
    }

def fallback_manifest_version(text):
    section = None
    package_version_value = None
    workspace_version_value = None
    package_uses_workspace = False
    for raw_line in text.splitlines():
        line = raw_line.split("#", 1)[0].strip()
        if not line:
            continue
        section_match = re.fullmatch(r"\[([A-Za-z0-9_.-]+)\]", line)
        if section_match:
            section = section_match.group(1)
            continue
        if section == "package":
            direct = re.fullmatch(r'version\s*=\s*"([^"]+)"', line)
            if direct:
                package_version_value = direct.group(1)
                continue
            if re.fullmatch(r"version\.workspace\s*=\s*true", line):
                package_uses_workspace = True
                continue
            if re.fullmatch(
                r"version\s*=\s*\{\s*workspace\s*=\s*true\s*,?\s*\}",
                line,
            ):
                package_uses_workspace = True
                continue
        if section == "workspace.package":
            workspace = re.fullmatch(r'version\s*=\s*"([^"]+)"', line)
            if workspace:
                workspace_version_value = workspace.group(1)
    if package_version_value is not None:
        return package_version_value, "ok_fallback"
    if package_uses_workspace and workspace_version_value is not None:
        return workspace_version_value, "ok_fallback"
    return None, (
        "workspace_version_unavailable"
        if package_uses_workspace
        else "version_missing"
    )

def package_version(checkout, manifest_relative):
    manifest_path = checkout / manifest_relative
    try:
        manifest_text = manifest_path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None, "missing"
    except (OSError, UnicodeDecodeError):
        return None, "invalid"
    if tomllib is None:
        version, status = fallback_manifest_version(manifest_text)
        if status == "workspace_version_unavailable":
            try:
                root_text = (checkout / "Cargo.toml").read_text(encoding="utf-8")
            except (OSError, UnicodeDecodeError):
                return None, status
            root_version, root_status = fallback_manifest_version(
                "[package]\nversion.workspace = true\n" + root_text
            )
            return root_version, root_status
        return version, status
    try:
        payload = tomllib.loads(manifest_text)
    except tomllib.TOMLDecodeError:
        return None, "invalid"
    package = payload.get("package")
    if not isinstance(package, dict):
        return None, "package_missing"
    version = package.get("version")
    if isinstance(version, str):
        return version, "ok"
    if isinstance(version, dict) and version.get("workspace") is True:
        try:
            root_payload = tomllib.loads(
                (checkout / "Cargo.toml").read_text(encoding="utf-8")
            )
        except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError):
            return None, "workspace_version_unavailable"
        workspace_version = (
            root_payload.get("workspace", {})
            .get("package", {})
            .get("version")
        )
        if isinstance(workspace_version, str):
            return workspace_version, "ok"
        return None, "workspace_version_unavailable"
    return None, "version_missing"

def base_payload(status, applicable, blocking_codes, repair):
    return {
        "schema": "ee.rch.franken_stack.v1",
        "status": status,
        "mode": "pinned" if pinned else "live",
        "applicable": applicable,
        "command_locked": command_locked,
        "lock_path": "<project>/franken-stack.lock",
        "lock_hash": None,
        "cargo_lock_hash": None,
        "expected_repository_count": len(known),
        "observed_repository_count": 0,
        "remote_source_verified": False,
        "repositories": [],
        "blocking_codes": sorted(set(blocking_codes)),
        "degraded_codes": [],
        "manifest_hash": None,
        "repair": repair,
    }

if not lock_path.exists():
    if pinned:
        print(json.dumps(base_payload(
            "blocked",
            True,
            ["rch_verify_franken_stack_lock_missing"],
            "Commit a valid franken-stack.lock before using --pinned-franken-stack.",
        ), sort_keys=True, separators=(",", ":")))
    else:
        print(json.dumps(base_payload(
            "not_applicable",
            False,
            [],
            None,
        ), sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)

try:
    lock_bytes = lock_path.read_bytes()
except OSError:
    print(json.dumps(base_payload(
        "blocked",
        True,
        ["rch_verify_franken_stack_lock_unreadable"],
        "Restore a readable franken-stack.lock and rerun.",
    ), sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)

rows = {}
lock_invalid = False
for raw_line in lock_bytes.decode("utf-8", "replace").splitlines():
    line = raw_line.strip()
    if not line or line.startswith("#"):
        continue
    parts = raw_line.split("\t")
    if (
        len(parts) != 2
        or parts[0] not in known
        or parts[0] in rows
        or re.fullmatch(r"[0-9a-f]{40}", parts[1]) is None
    ):
        lock_invalid = True
        continue
    rows[parts[0]] = parts[1]
if set(rows) != set(known):
    lock_invalid = True

payload = base_payload(
    "blocked" if lock_invalid else "inspecting",
    True,
    ["rch_verify_franken_stack_lock_invalid"] if lock_invalid else [],
    "Repair franken-stack.lock to contain each supported repository exactly once."
    if lock_invalid else None,
)
payload["lock_hash"] = sha256_bytes(lock_bytes)
if lock_invalid:
    print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)

expected_versions = {}
if not cargo_lock_path.exists():
    payload["blocking_codes"].append("rch_verify_franken_stack_cargo_lock_missing")
else:
    try:
        cargo_lock_bytes = cargo_lock_path.read_bytes()
        cargo_lock_text = cargo_lock_bytes.decode("utf-8")
    except (OSError, UnicodeDecodeError):
        payload["blocking_codes"].append("rch_verify_franken_stack_cargo_lock_invalid")
    else:
        packages = []
        if tomllib is None:
            current = None
            for raw_line in cargo_lock_text.splitlines():
                line = raw_line.split("#", 1)[0].strip()
                if line == "[[package]]":
                    if current:
                        packages.append(current)
                    current = {}
                    continue
                if current is None:
                    continue
                assignment = re.fullmatch(
                    r'(name|version)\s*=\s*"([^"]+)"',
                    line,
                )
                if assignment:
                    current[assignment.group(1)] = assignment.group(2)
            if current:
                packages.append(current)
        else:
            try:
                cargo_lock = tomllib.loads(cargo_lock_text)
            except tomllib.TOMLDecodeError:
                payload["blocking_codes"].append(
                    "rch_verify_franken_stack_cargo_lock_invalid"
                )
                cargo_lock = {}
            packages = cargo_lock.get("package", [])
        payload["cargo_lock_hash"] = sha256_bytes(cargo_lock_bytes)
        for package in packages:
            name = package.get("name")
            version = package.get("version")
            if isinstance(name, str) and isinstance(version, str):
                expected_versions.setdefault(name, set()).add(version)

repositories = []
for repository in known:
    checkout = dependency_root / repository
    expected_revision = rows[repository]
    expected_origin = canonical_origin(repository)
    codes = []
    actual_head = None
    actual_tree = None
    actual_origin = None
    dirty = None
    dirty_count = None
    dirty_status_hash = None
    git_status = "missing"
    exists = checkout.is_dir()
    if not exists:
        codes.append("rch_verify_franken_stack_repository_missing")
    elif not (checkout / ".git").exists():
        git_status = "not_git"
        codes.append("rch_verify_franken_stack_repository_not_git")
    else:
        git_status = "ok"
        actual_head = git_text(checkout, ["rev-parse", "HEAD"])
        actual_tree = git_text(checkout, ["rev-parse", "HEAD^{tree}"])
        actual_origin = git_text(checkout, ["config", "--local", "--get", "remote.origin.url"])
        status_result = run_git(
            checkout,
            ["status", "--porcelain=v1", "--untracked-files=normal"],
        )
        if status_result is None or status_result.returncode != 0:
            codes.append("rch_verify_franken_stack_repository_unreadable")
        else:
            normalized_status = "\n".join(sorted(status_result.stdout.splitlines()))
            dirty_count = len([line for line in normalized_status.splitlines() if line])
            dirty = dirty_count > 0
            dirty_status_hash = sha256_bytes(normalized_status.encode("utf-8"))
            if dirty:
                codes.append("rch_verify_franken_stack_repository_dirty")
        if actual_head != expected_revision:
            codes.append("rch_verify_franken_stack_revision_mismatch")
        if not origin_matches(repository, actual_origin):
            codes.append("rch_verify_franken_stack_origin_mismatch")

    packages = []
    for package_name, manifest_relative in package_manifests[repository]:
        expected = sorted(expected_versions.get(package_name, set()))
        actual = None
        version_status = "checkout_missing"
        if exists:
            actual, version_status = package_version(checkout, manifest_relative)
        matches = actual is not None and actual in expected and bool(expected)
        if not matches:
            codes.append("rch_verify_franken_stack_version_mismatch")
        packages.append({
            "name": package_name,
            "manifest": manifest_relative,
            "expected_versions": expected,
            "actual_version": actual,
            "status": version_status,
            "matches": matches,
        })

    path_material = str(checkout.resolve(strict=False)).encode("utf-8", "replace")
    # bd-405lm: `<unexpected>` IS A REDACTION, NOT AN OBSERVED VALUE.
    #
    # When the origin matches one of the accepted forms we echo the expected
    # URL, which is already public. When it does NOT match we deliberately
    # withhold what we actually read and substitute this placeholder, because
    # an unrecognised remote URL can carry credentials -- a git `insteadOf`
    # rewrite can inject a token into the URL that `git remote get-url`
    # returns (:3475), and this JSON is pasted into beads and commit messages
    # as evidence. `None` means there was no origin at all, which is a
    # different fact from "there was one and we are not printing it".
    #
    # TO IDENTIFY THE WITHHELD VALUE WITHOUT EMITTING IT: compare
    # `origin_hash` below -- sha256 of the raw origin -- against the sha256 of
    # each form `origin_matches` accepts. That narrows it to "one of the
    # expected spellings" or "something else entirely" while keeping the
    # string out of the artifact. That check is what diagnosed bd-fcuvh.
    #
    # DO NOT "FIX" THIS BY PRINTING actual_origin. A reader who reads the
    # placeholder as corrupted data and removes it turns a containment
    # boundary into a credential leak in a committed file. It looked like a
    # data anomaly to me for two turns before I recognised the mechanism,
    # which is why this comment exists.
    origin_display = expected_origin if origin_matches(repository, actual_origin) else (
        "<unexpected>" if actual_origin else None
    )
    repository_payload = {
        "name": repository,
        "canonical_path": f"<dependency_root>/{repository}",
        "canonical_path_hash": sha256_bytes(path_material),
        "expected_origin": expected_origin,
        "origin": origin_display,
        "origin_hash": sha256_bytes(actual_origin.encode("utf-8", "replace"))
        if actual_origin else None,
        "origin_matches": origin_matches(repository, actual_origin),
        "expected_revision": expected_revision,
        "head": actual_head,
        "tree": actual_tree,
        "revision_matches": actual_head == expected_revision,
        "exists": exists,
        "git_status": git_status,
        "dirty": dirty,
        "dirty_entry_count": dirty_count,
        "dirty_status_hash": dirty_status_hash,
        "packages": packages,
        "state": "clean" if not codes else "mismatch",
        "codes": sorted(set(codes)),
    }
    repositories.append(repository_payload)

payload["repositories"] = repositories
payload["observed_repository_count"] = sum(1 for item in repositories if item["exists"])
observed_codes = sorted({
    code
    for item in repositories
    for code in item["codes"]
})
payload["observed_codes"] = observed_codes
structural_codes = list(payload["blocking_codes"])
if pinned:
    if not command_locked:
        structural_codes.append("rch_verify_franken_stack_locked_required")
    payload["blocking_codes"] = sorted(set(structural_codes))
    payload["status"] = "blocked" if payload["blocking_codes"] else "materialization_required"
    payload["repair"] = (
        "Use --pinned-franken-stack with a Cargo verifier command containing --locked."
        if "rch_verify_franken_stack_locked_required" in payload["blocking_codes"]
        else None
    )
else:
    payload["blocking_codes"] = sorted(set([*structural_codes, *observed_codes]))
    payload["status"] = "blocked" if payload["blocking_codes"] else "clean_remote_unverified"
    payload["repair"] = (
        "Use --pinned-franken-stack --treeish <commit> with Cargo --locked; "
        "the managed lane leaves live sibling checkouts untouched."
        if payload["blocking_codes"] else
        "Use --pinned-franken-stack for remote-verified dependency source attribution."
    )
    if not payload["blocking_codes"]:
        payload["degraded_codes"] = [
            "rch_verify_franken_stack_remote_source_unverified"
        ]

manifest_material = {
    "lock_hash": payload["lock_hash"],
    "cargo_lock_hash": payload["cargo_lock_hash"],
    "mode": payload["mode"],
    "repositories": [
        {
            "name": item["name"],
            "expected_revision": item["expected_revision"],
            "head": item["head"],
            "tree": item["tree"],
            "dirty_status_hash": item["dirty_status_hash"],
            "packages": [
                {
                    "name": package["name"],
                    "manifest": package["manifest"],
                    "expected_versions": package["expected_versions"],
                    "actual_version": package["actual_version"],
                    "matches": package["matches"],
                }
                for package in item["packages"]
            ],
        }
        for item in repositories
    ],
}
payload["manifest_hash"] = sha256_bytes(
    json.dumps(manifest_material, sort_keys=True, separators=(",", ":")).encode("utf-8")
)
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

franken_stack_rows() {
    FRANKEN_STACK_JSON_INPUT="$FRANKEN_STACK_JSON" \
    python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["FRANKEN_STACK_JSON_INPUT"])
for repository in payload.get("repositories") or []:
    print("\t".join((
        repository["name"],
        repository["expected_revision"],
        repository["expected_origin"],
    )))
PY
}

mark_franken_stack_materialization_failed() {
    local message="${1:-pinned Franken-stack materialization failed}"
    FRANKEN_STACK_JSON_INPUT="$FRANKEN_STACK_JSON" \
    FRANKEN_STACK_FAILURE_MESSAGE="$message" \
    python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["FRANKEN_STACK_JSON_INPUT"])
codes = list(payload.get("blocking_codes") or [])
codes.append("rch_verify_franken_stack_materialization_failed")
payload["blocking_codes"] = sorted(set(codes))
payload["status"] = "materialization_failed"
payload["remote_source_verified"] = False
payload["repair"] = (
    "Ensure the locked revisions are available from canonical origins or the "
    "managed pinned-stack cache, then rerun. Existing sibling checkouts were not changed."
)
payload["materialization_error"] = os.environ.get(
    "FRANKEN_STACK_FAILURE_MESSAGE",
    "pinned Franken-stack materialization failed",
)
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

finalize_franken_stack_json() {
    local metadata_path="${1:?materialization metadata path required}"
    FRANKEN_STACK_JSON_INPUT="$FRANKEN_STACK_JSON" \
    FRANKEN_STACK_METADATA_PATH="$metadata_path" \
    PINNED_DEPENDENCY_ROOT="$(dirname "$PROJECT_ROOT")" \
    python3 - <<'PY'
import hashlib
import json
import os
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None
if os.environ.get("RCH_VERIFY_FORCE_TOML_FALLBACK") == "1":
    tomllib = None

payload = json.loads(os.environ["FRANKEN_STACK_JSON_INPUT"])
dependency_root = Path(os.environ["PINNED_DEPENDENCY_ROOT"])
metadata = {}
for line in Path(os.environ["FRANKEN_STACK_METADATA_PATH"]).read_text(
    encoding="utf-8"
).splitlines():
    if not line:
        continue
    name, revision, tree, file_count, byte_count, source = line.split("\t")
    metadata[name] = {
        "revision": revision,
        "tree": tree,
        "file_count": int(file_count),
        "byte_count": int(byte_count),
        "source": source,
    }

def fallback_manifest_version(text):
    import re

    section = None
    package_version_value = None
    workspace_version_value = None
    package_uses_workspace = False
    for raw_line in text.splitlines():
        line = raw_line.split("#", 1)[0].strip()
        if not line:
            continue
        section_match = re.fullmatch(r"\[([A-Za-z0-9_.-]+)\]", line)
        if section_match:
            section = section_match.group(1)
            continue
        if section == "package":
            direct = re.fullmatch(r'version\s*=\s*"([^"]+)"', line)
            if direct:
                package_version_value = direct.group(1)
                continue
            if re.fullmatch(r"version\.workspace\s*=\s*true", line):
                package_uses_workspace = True
                continue
            if re.fullmatch(
                r"version\s*=\s*\{\s*workspace\s*=\s*true\s*,?\s*\}",
                line,
            ):
                package_uses_workspace = True
                continue
        if section == "workspace.package":
            workspace = re.fullmatch(r'version\s*=\s*"([^"]+)"', line)
            if workspace:
                workspace_version_value = workspace.group(1)
    if package_version_value is not None:
        return package_version_value, "ok_fallback"
    if package_uses_workspace and workspace_version_value is not None:
        return workspace_version_value, "ok_fallback"
    return None, (
        "workspace_version_unavailable"
        if package_uses_workspace
        else "version_missing"
    )

def package_version(checkout, manifest_relative):
    try:
        manifest_text = (checkout / manifest_relative).read_text(encoding="utf-8")
    except FileNotFoundError:
        return None, "missing"
    except (OSError, UnicodeDecodeError):
        return None, "invalid"
    if tomllib is None:
        version, status = fallback_manifest_version(manifest_text)
        if status == "workspace_version_unavailable":
            try:
                root_text = (checkout / "Cargo.toml").read_text(encoding="utf-8")
            except (OSError, UnicodeDecodeError):
                return None, status
            return fallback_manifest_version(
                "[package]\nversion.workspace = true\n" + root_text
            )
        return version, status
    try:
        payload = tomllib.loads(manifest_text)
    except tomllib.TOMLDecodeError:
        return None, "invalid"
    package = payload.get("package")
    if not isinstance(package, dict):
        return None, "package_missing"
    version = package.get("version")
    if isinstance(version, str):
        return version, "ok"
    if isinstance(version, dict) and version.get("workspace") is True:
        try:
            root_payload = tomllib.loads(
                (checkout / "Cargo.toml").read_text(encoding="utf-8")
            )
        except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError):
            return None, "workspace_version_unavailable"
        workspace_version = (
            root_payload.get("workspace", {})
            .get("package", {})
            .get("version")
        )
        if isinstance(workspace_version, str):
            return workspace_version, "ok"
        return None, "workspace_version_unavailable"
    return None, "version_missing"

blocking = list(payload.get("blocking_codes") or [])
manifest_repositories = []
for repository in payload.get("repositories") or []:
    name = repository["name"]
    record = metadata.get(name)
    if record is None:
        blocking.append("rch_verify_franken_stack_materialization_incomplete")
        continue
    if record["revision"] != repository.get("expected_revision"):
        blocking.append("rch_verify_franken_stack_materialization_incomplete")
        blocking.append("rch_verify_franken_stack_revision_mismatch")
    checkout = dependency_root / name
    materialized_packages = []
    for package in repository.get("packages") or []:
        actual, status = package_version(checkout, package["manifest"])
        expected = package.get("expected_versions") or []
        matches = actual is not None and actual in expected and bool(expected)
        if not matches:
            blocking.append("rch_verify_franken_stack_version_mismatch")
        materialized_packages.append({
            **package,
            "actual_version": actual,
            "status": status,
            "matches": matches,
        })
    repository["materialized"] = {
        "revision": record["revision"],
        "tree": record["tree"],
        "file_count": record["file_count"],
        "byte_count": record["byte_count"],
        "source": record["source"],
        "packages": materialized_packages,
    }
    identity_packages = [
        {
            "name": package["name"],
            "manifest": package["manifest"],
            "expected_versions": package["expected_versions"],
            "actual_version": package["actual_version"],
            "matches": package["matches"],
        }
        for package in materialized_packages
    ]
    manifest_repositories.append({
        "name": name,
        "revision": record["revision"],
        "tree": record["tree"],
        "packages": identity_packages,
    })

payload["blocking_codes"] = sorted(set(blocking))
payload["status"] = "pinned" if not payload["blocking_codes"] else "blocked"
payload["remote_source_verified"] = not payload["blocking_codes"]
# Name the offending rows. The generic form is accurate but leaves the reader
# to audit all twelve packages by hand to find the one that moved; on
# 2026-10-13 a single stale row (franken_agent_detection, whose locked commit
# declares 0.3.3 against a =0.3.8 pin) refused every pinned dispatch, and
# finding it meant reading each locked revision's manifest one at a time. The
# materialized verdict already knows which package disagreed, so say so.
_mismatched = [
    "{}/{} locked={} expected={}".format(
        _repository.get("name"),
        _package.get("name"),
        _package.get("actual_version") or "unreadable",
        ",".join(_package.get("expected_versions") or []) or "none",
    )
    for _repository in payload.get("repositories") or []
    for _package in ((_repository.get("materialized") or {}).get("packages") or [])
    if not _package.get("matches")
]
if not payload["blocking_codes"]:
    payload["repair"] = None
elif _mismatched:
    payload["repair"] = (
        "The archived locked dependency graph does not match Cargo.lock for: "
        + "; ".join(sorted(_mismatched))
        + ". Each locked revision's own manifest must declare the version "
        "Cargo.toml pins, so repair that row of franken-stack.lock (or the pin) "
        "before retrying. Live sibling checkouts are NOT the subject here and "
        "do not need changing."
    )
else:
    payload["repair"] = (
        "The archived locked dependency graph does not match Cargo.lock; repair "
        "franken-stack.lock or Cargo.lock before retrying."
    )
manifest_material = {
    "lock_hash": payload.get("lock_hash"),
    "cargo_lock_hash": payload.get("cargo_lock_hash"),
    "mode": "pinned",
    "repositories": manifest_repositories,
}
payload["manifest_hash"] = "sha256:" + hashlib.sha256(
    json.dumps(manifest_material, sort_keys=True, separators=(",", ":")).encode("utf-8")
).hexdigest()
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

attach_pinned_bundle_cache_json() {
    FRANKEN_STACK_JSON_INPUT="$FRANKEN_STACK_JSON" \
    PINNED_BUNDLE_CACHE_STATUS_VALUE="$PINNED_BUNDLE_CACHE_STATUS" \
    PINNED_BUNDLE_CONTENT_HASH_VALUE="$PINNED_BUNDLE_CONTENT_HASH" \
    python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["FRANKEN_STACK_JSON_INPUT"])
payload["bundle_cache"] = {
    "schema": "ee.rch.pinned_bundle_cache.v1",
    "status": os.environ.get("PINNED_BUNDLE_CACHE_STATUS_VALUE") or "unknown",
    "content_hash": os.environ.get("PINNED_BUNDLE_CONTENT_HASH_VALUE") or None,
    "validation": "full_content_hash",
}
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

pinned_bundle_ready_matches_franken_stack() {
    PINNED_BUNDLE_READY_PATH="$PINNED_BUNDLE_FINAL_ROOT/.ee-rch-pinned-bundle.json" \
    PINNED_BUNDLE_CONTENT_HASH_VALUE="$PINNED_BUNDLE_CONTENT_HASH" \
    FRANKEN_STACK_JSON_INPUT="$FRANKEN_STACK_JSON" \
    python3 - <<'PY'
import json
import os
from pathlib import Path

try:
    ready = json.loads(
        Path(os.environ["PINNED_BUNDLE_READY_PATH"]).read_text(encoding="utf-8")
    )
    stack = json.loads(os.environ["FRANKEN_STACK_JSON_INPUT"])
except (OSError, UnicodeDecodeError, json.JSONDecodeError):
    raise SystemExit(1)

if (
    ready.get("dependency_manifest_hash") != stack.get("manifest_hash")
    or ready.get("cargo_lock_hash") != stack.get("cargo_lock_hash")
    or ready.get("content_hash")
        != os.environ.get("PINNED_BUNDLE_CONTENT_HASH_VALUE")
):
    raise SystemExit(1)
PY
}

publish_pinned_bundle() {
    local staging_root ready_path publish_result
    staging_root="$(dirname "$PROJECT_ROOT")"
    ready_path="$staging_root/.ee-rch-pinned-bundle.json"
    PINNED_BUNDLE_CONTENT_HASH="$(pinned_bundle_content_hash "$staging_root")" || return 1
    PINNED_BUNDLE_READY_PATH="$ready_path" \
    PINNED_BUNDLE_CONTENT_HASH_VALUE="$PINNED_BUNDLE_CONTENT_HASH" \
    SOURCE_STATE_JSON_INPUT="$SOURCE_STATE_JSON" \
    FRANKEN_STACK_JSON_INPUT="$FRANKEN_STACK_JSON" \
    python3 - <<'PY'
import json
import os
from pathlib import Path

source = json.loads(os.environ["SOURCE_STATE_JSON_INPUT"])
stack = json.loads(os.environ["FRANKEN_STACK_JSON_INPUT"])
payload = {
    "schema": "ee.rch.pinned_bundle.v1",
    "resolved_commit": source.get("resolved_commit"),
    "git_tree": source.get("git_tree"),
    "source_manifest_hash": source.get("source_manifest_hash"),
    "dependency_manifest_hash": stack.get("manifest_hash"),
    "cargo_lock_hash": stack.get("cargo_lock_hash"),
    "content_hash": os.environ["PINNED_BUNDLE_CONTENT_HASH_VALUE"],
}
Path(os.environ["PINNED_BUNDLE_READY_PATH"]).write_text(
    json.dumps(payload, sort_keys=True, separators=(",", ":")) + "\n",
    encoding="utf-8",
)
PY
    publish_result="$(
        PINNED_BUNDLE_STAGING_ROOT="$staging_root" \
        PINNED_BUNDLE_FINAL_ROOT_VALUE="$PINNED_BUNDLE_FINAL_ROOT" \
        python3 - <<'PY'
import errno
import os

source = os.environ["PINNED_BUNDLE_STAGING_ROOT"]
destination = os.environ["PINNED_BUNDLE_FINAL_ROOT_VALUE"]
try:
    os.rename(source, destination)
except OSError as error:
    if error.errno in {errno.EEXIST, errno.ENOTEMPTY}:
        print("destination_exists")
    else:
        raise
else:
    print("published")
PY
    )" || return 1
    case "$publish_result" in
        published)
            PINNED_BUNDLE_CACHE_STATUS="created"
            ;;
        destination_exists)
            if ! pinned_bundle_is_valid "$PINNED_BUNDLE_FINAL_ROOT"; then
                return 1
            fi
            # A concurrent run published this commit first, so our staging
            # copy is a redundant duplicate of a valid bundle. Nothing reads
            # it again: PROJECT_ROOT moves to the final root below, and on the
            # published path the rename already retires every staging path.
            # Left in place, each lost race leaked a full ~1.7 GiB bundle;
            # nine of them filled a Mac's internal disk on 2026-12-12
            # (bd-pinned-export-cache-unbounded-7ole2). Only our own mktemp
            # staging directory can match the pattern.
            case "$staging_root" in
                */.pinned-staging.*) rm -rf -- "$staging_root" ;;
            esac
            PINNED_BUNDLE_CACHE_STATUS="reused_after_race"
            ;;
        *)
            return 1
            ;;
    esac
    PROJECT_ROOT="$PINNED_BUNDLE_FINAL_ROOT/eidetic_engine_cli"
    REMOTE_PROJECT_ROOT="/data/projects/$(basename "$PROJECT_ROOT")"
    REMOTE_PROJECT_ROOT_JSON="$(json_quote "$REMOTE_PROJECT_ROOT")"
}

materialize_pinned_franken_stack() {
    local bundle_root cache_root metadata_path repository revision expected_origin
    local source_repository archive_repository destination tree file_count byte_count source_kind
    bundle_root="$(dirname "$PROJECT_ROOT")"
    cache_root="${RCH_VERIFY_PINNED_STACK_CACHE:-$COMMITTED_TREE_EXPORT_BASE/git-cache}"
    metadata_path="$bundle_root/.ee-rch-franken-stack.tsv"

    if [ "$PINNED_BUNDLE_REUSED" -eq 1 ]; then
        if [ ! -f "$metadata_path" ]; then
            FRANKEN_STACK_JSON="$(mark_franken_stack_materialization_failed "reused pinned bundle metadata is missing")"
            return 1
        fi
        FRANKEN_STACK_JSON="$(finalize_franken_stack_json "$metadata_path")"
        if [ "$(json_text_field "$FRANKEN_STACK_JSON" status)" != "pinned" ] \
            || ! pinned_bundle_ready_matches_franken_stack; then
            FRANKEN_STACK_JSON="$(mark_franken_stack_materialization_failed "reused pinned bundle evidence does not match the requested source graph")"
            return 1
        fi
        FRANKEN_STACK_JSON="$(attach_pinned_bundle_cache_json)"
        [ "$(json_text_field "$FRANKEN_STACK_JSON" status)" = "pinned" ]
        return
    fi
    [ ! -e "$metadata_path" ] || return 1
    : > "$metadata_path"

    while IFS=$'\t' read -r repository revision expected_origin; do
        [ -n "$repository" ] || continue
        source_repository="$(dirname "$SOURCE_PROJECT_ROOT")/$repository"
        archive_repository=""
        source_kind=""

        if [ -d "$source_repository/.git" ]; then
            local source_origin
            source_origin="$(git -C "$source_repository" config --local --get remote.origin.url 2>/dev/null || true)"
            case "$source_origin" in
                "$expected_origin"|"${expected_origin%.git}"|"git@github.com:Dicklesworthstone/${repository}.git")
                    if git -C "$source_repository" cat-file -e "$revision^{commit}" 2>/dev/null; then
                        archive_repository="$source_repository"
                        source_kind="canonical_sibling_object"
                    fi
                    ;;
            esac
        fi

        if [ -z "$archive_repository" ]; then
            local cache_repository marker cache_origin
            cache_repository="$cache_root/$repository.git"
            marker="$cache_repository/ee-franken-stack-cache"
            if [ -e "$cache_repository" ]; then
                if [ ! -d "$cache_repository" ] \
                    || [[ "$(git -C "$cache_repository" rev-parse --is-bare-repository 2>/dev/null)" != true ]] \
                    || [ ! -f "$marker" ] \
                    || [ "$(< "$marker")" != "$repository"$'\t'"$expected_origin" ]; then
                    FRANKEN_STACK_JSON="$(mark_franken_stack_materialization_failed "managed cache path has unexpected provenance: $repository")"
                    return 1
                fi
            else
                mkdir -p "$cache_root"
                git init --bare -q "$cache_repository"
                git -C "$cache_repository" remote add origin "$expected_origin"
                printf '%s\t%s\n' "$repository" "$expected_origin" > "$marker"
            fi
            cache_origin="$(git -C "$cache_repository" config --local --get remote.origin.url 2>/dev/null || true)"
            case "$cache_origin" in
                "$expected_origin"|"${expected_origin%.git}"|"git@github.com:Dicklesworthstone/${repository}.git")
                    ;;
                *)
                    FRANKEN_STACK_JSON="$(mark_franken_stack_materialization_failed "managed cache origin mismatch: $repository")"
                    return 1
                    ;;
            esac
            if ! git -C "$cache_repository" cat-file -e "$revision^{commit}" 2>/dev/null; then
                if ! git -C "$cache_repository" fetch --depth 1 origin "$revision"; then
                    FRANKEN_STACK_JSON="$(mark_franken_stack_materialization_failed "could not fetch locked revision for $repository")"
                    return 1
                fi
            fi
            archive_repository="$cache_repository"
            source_kind="canonical_managed_cache"
        fi

        destination="$bundle_root/$repository"
        if [ -e "$destination" ]; then
            FRANKEN_STACK_JSON="$(mark_franken_stack_materialization_failed "fresh pinned bundle destination already exists: $repository")"
            return 1
        fi
        mkdir "$destination"
        if ! git -C "$archive_repository" archive --format=tar "$revision" \
            | tar -x -f - -C "$destination"; then
            FRANKEN_STACK_JSON="$(mark_franken_stack_materialization_failed "could not archive locked revision for $repository")"
            return 1
        fi
        tree="$(git -C "$archive_repository" rev-parse "$revision^{tree}")"
        file_count="$(git -C "$archive_repository" ls-tree -r --name-only "$revision" | wc -l | tr -d ' ')"
        byte_count="$(git -C "$archive_repository" ls-tree -r -l "$revision" \
            | awk '{ if ($4 ~ /^[0-9]+$/) total += $4 } END { print total + 0 }')"
        printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
            "$repository" "$revision" "$tree" "$file_count" "$byte_count" "$source_kind" \
            >> "$metadata_path"
    done < <(franken_stack_rows)

    # Captured sibling trees are immutable. SQLModel 0.5.0 already declares
    # asupersync 0.5.0; rewriting Cargo.toml after archive would make the
    # pinned bundle differ from franken-stack.lock (bd-1azkt.18).

    FRANKEN_STACK_JSON="$(finalize_franken_stack_json "$metadata_path")"
    if [ "$(json_text_field "$FRANKEN_STACK_JSON" status)" != "pinned" ]; then
        return 1
    fi
    if ! publish_pinned_bundle; then
        FRANKEN_STACK_JSON="$(mark_franken_stack_materialization_failed "could not publish content-addressed pinned bundle")"
        return 1
    fi
    FRANKEN_STACK_JSON="$(attach_pinned_bundle_cache_json)"
    [ "$(json_text_field "$FRANKEN_STACK_JSON" status)" = "pinned" ]
}

merge_franken_stack_source_state_json() {
    SOURCE_STATE_JSON_INPUT="$SOURCE_STATE_JSON" \
    FRANKEN_STACK_JSON_INPUT="$FRANKEN_STACK_JSON" \
    python3 - <<'PY'
import hashlib
import json
import os

source = json.loads(os.environ["SOURCE_STATE_JSON_INPUT"])
stack = json.loads(os.environ["FRANKEN_STACK_JSON_INPUT"])
if not stack.get("applicable"):
    print(json.dumps(source, sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)

dependency_hash = stack.get("manifest_hash")
source_identity = (
    source.get("source_manifest_hash")
    or source.get("dirty_status_hash")
    or "source:unknown"
)
bundle_material = json.dumps({
    "source": source_identity,
    "dependencies": dependency_hash,
    "cargo_lock": stack.get("cargo_lock_hash"),
}, sort_keys=True, separators=(",", ":"))
source["dependency_manifest_hash"] = dependency_hash
source["source_bundle_hash"] = "sha256:" + hashlib.sha256(
    bundle_material.encode("utf-8")
).hexdigest()
codes = list(source.get("source_state_degraded_codes") or [])
codes.extend(stack.get("blocking_codes") or [])
codes.extend(stack.get("degraded_codes") or [])
source["source_state_degraded_codes"] = sorted(set(codes))
if stack.get("mode") == "pinned" and stack.get("status") == "pinned":
    source["verification_attribution"] = "pinned_franken_stack"
    source["remote_source_materialized"] = True
    source["source_materialization"] = "git_archive_with_pinned_franken_stack"
print(json.dumps(source, sort_keys=True, separators=(",", ":")))
PY
}

franken_stack_blocking_codes() {
    FRANKEN_STACK_JSON_INPUT="$FRANKEN_STACK_JSON" \
    python3 - <<'PY'
import json
import os

payload = json.loads(os.environ["FRANKEN_STACK_JSON_INPUT"])
for code in payload.get("blocking_codes") or []:
    print(code)
PY
}

refresh_franken_stack_cargo_lock_json() {
    FRANKEN_STACK_JSON_INPUT="$FRANKEN_STACK_JSON" \
    PROJECT_ROOT_PATH="$PROJECT_ROOT" \
    python3 - <<'PY'
import hashlib
import json
import os
from pathlib import Path

payload = json.loads(os.environ["FRANKEN_STACK_JSON_INPUT"])
if not payload.get("applicable"):
    print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
    raise SystemExit(0)

path = Path(os.environ["PROJECT_ROOT_PATH"]) / "Cargo.lock"
try:
    current_hash = "sha256:" + hashlib.sha256(path.read_bytes()).hexdigest()
except OSError:
    current_hash = None
payload["cargo_lock_hash_after"] = current_hash
expected_hash = payload.get("cargo_lock_hash")
payload["cargo_lock_unchanged"] = (
    None if expected_hash is None else
    current_hash is not None and current_hash == expected_hash
)
if payload["cargo_lock_unchanged"] is False:
    codes = list(payload.get("blocking_codes") or [])
    codes.append("rch_verify_franken_stack_cargo_lock_changed")
    payload["blocking_codes"] = sorted(set(codes))
    payload["status"] = "blocked"
    payload["remote_source_verified"] = False
    payload["repair"] = (
        "Restore Cargo.lock to the source-attested hash and rerun with --locked."
    )
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

compute_cargo_config_provenance_json() {
    local command_locked=0
    local source_attested=0
    if command_uses_locked; then
        command_locked=1
    fi
    if [ "$COMMITTED_TREE" -eq 1 ] || [ "$REQUIRE_CLEAN_TREE" -eq 1 ]; then
        source_attested=1
    fi

    PROJECT_ROOT_PATH="$PROJECT_ROOT" \
    CARGO_HOME_VALUE="${CARGO_HOME:-}" \
    HOME_VALUE="${HOME:-}" \
    COMMAND_KIND_VALUE="$COMMAND_KIND" \
    COMMAND_JSON="$(json_array "${COMMAND[@]}")" \
    COMMAND_LOCKED="$command_locked" \
    SOURCE_ATTESTED="$source_attested" \
    python3 - <<'PY'
import hashlib
import json
import os
import re
from pathlib import Path

try:
    import tomllib
except ModuleNotFoundError:
    tomllib = None
if os.environ.get("RCH_VERIFY_FORCE_TOML_FALLBACK") == "1":
    tomllib = None

project_root = Path(os.environ["PROJECT_ROOT_PATH"]).resolve(strict=False)
home_value = os.environ.get("HOME_VALUE", "")
home = Path(home_value).expanduser().resolve(strict=False) if home_value else None
cargo_home_value = os.environ.get("CARGO_HOME_VALUE", "")
if cargo_home_value:
    cargo_home_candidate = Path(cargo_home_value).expanduser()
    if not cargo_home_candidate.is_absolute():
        cargo_home_candidate = project_root / cargo_home_candidate
    cargo_home = cargo_home_candidate.resolve(strict=False)
elif home is not None:
    cargo_home = (home / ".cargo").resolve(strict=False)
else:
    cargo_home = (project_root / ".cargo").resolve(strict=False)

command_kind = os.environ.get("COMMAND_KIND_VALUE", "")
command_locked = os.environ.get("COMMAND_LOCKED") == "1"
source_attested = os.environ.get("SOURCE_ATTESTED") == "1"
command = json.loads(os.environ.get("COMMAND_JSON") or "[]")
sources = []
seen_effective = {}

def is_within(path, root):
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False

def display_path(path):
    # bd-405lm, on placeholder vocabulary: the `<project>`, `<cargo_home>` and
    # `<home>` tokens below are PATH NORMALISATIONS -- the path was observed
    # and is shown, with a machine-specific prefix replaced so the proof is
    # stable across checkouts. That is a DIFFERENT class from `<unexpected>`
    # at the origin field (:3536), which means "a value was observed and is
    # being WITHHELD because it may carry credentials". Both render as
    # angle-bracket tokens; only one of them is hiding something.
    path = path.resolve(strict=False)
    if is_within(path, project_root):
        relative = path.relative_to(project_root)
        return "<project>" if not relative.parts else f"<project>/{relative.as_posix()}"
    if is_within(path, cargo_home):
        relative = path.relative_to(cargo_home)
        return "<cargo_home>" if not relative.parts else f"<cargo_home>/{relative.as_posix()}"
    if home is not None and is_within(path, home):
        relative = path.relative_to(home)
        return "<home>" if not relative.parts else f"<home>/{relative.as_posix()}"
    return str(path)

def path_hash(path):
    return "sha256:" + hashlib.sha256(
        display_path(path).encode("utf-8", "replace")
    ).hexdigest()

def resolution_controls(payload):
    controls = []
    paths = payload.get("paths")
    if isinstance(paths, list) and paths:
        controls.append("paths")

    patch = payload.get("patch")
    if isinstance(patch, dict):
        for source_name, entries in patch.items():
            if entries:
                controls.append(f"patch.{source_name}")

    replace = payload.get("replace")
    if isinstance(replace, dict) and replace:
        controls.append("replace")

    source = payload.get("source")
    if isinstance(source, dict):
        for source_name, settings in source.items():
            if not isinstance(settings, dict):
                continue
            for key in (
                "replace-with",
                "registry",
                "local-registry",
                "directory",
                "git",
                "branch",
                "tag",
                "rev",
            ):
                if settings.get(key):
                    controls.append(f"source.{source_name}.{key}")
    return sorted(set(controls))

def include_specs(payload):
    raw = payload.get("include")
    if raw is None:
        return []
    if isinstance(raw, (str, dict)):
        raw = [raw]
    if not isinstance(raw, list):
        return []
    specs = []
    for item in raw:
        if isinstance(item, str):
            specs.append((item, False))
        elif isinstance(item, dict) and isinstance(item.get("path"), str):
            specs.append((item["path"], bool(item.get("optional"))))
    return specs

def strip_toml_comment(line):
    quote = None
    escaped = False
    output = []
    for character in line:
        if quote == '"':
            output.append(character)
            if escaped:
                escaped = False
            elif character == "\\":
                escaped = True
            elif character == '"':
                quote = None
            continue
        if quote == "'":
            output.append(character)
            if character == "'":
                quote = None
            continue
        if character in {'"', "'"}:
            quote = character
            output.append(character)
            continue
        if character == "#":
            break
        output.append(character)
    return "".join(output).strip()

def value_is_complete(value):
    quote = None
    escaped = False
    square_depth = 0
    brace_depth = 0
    for character in value:
        if quote == '"':
            if escaped:
                escaped = False
            elif character == "\\":
                escaped = True
            elif character == '"':
                quote = None
            continue
        if quote == "'":
            if character == "'":
                quote = None
            continue
        if character in {'"', "'"}:
            quote = character
        elif character == "[":
            square_depth += 1
        elif character == "]":
            square_depth -= 1
        elif character == "{":
            brace_depth += 1
        elif character == "}":
            brace_depth -= 1
        if square_depth < 0 or brace_depth < 0:
            return None
    if quote is not None:
        return False
    return square_depth == 0 and brace_depth == 0

def split_top_level(value):
    items = []
    current = []
    quote = None
    escaped = False
    square_depth = 0
    brace_depth = 0
    for character in value:
        if quote == '"':
            current.append(character)
            if escaped:
                escaped = False
            elif character == "\\":
                escaped = True
            elif character == '"':
                quote = None
            continue
        if quote == "'":
            current.append(character)
            if character == "'":
                quote = None
            continue
        if character in {'"', "'"}:
            quote = character
            current.append(character)
            continue
        if character == "[":
            square_depth += 1
        elif character == "]":
            square_depth -= 1
        elif character == "{":
            brace_depth += 1
        elif character == "}":
            brace_depth -= 1
        if (
            character == ","
            and square_depth == 0
            and brace_depth == 0
        ):
            items.append("".join(current).strip())
            current = []
        else:
            current.append(character)
        if square_depth < 0 or brace_depth < 0:
            return None
    if quote is not None or square_depth != 0 or brace_depth != 0:
        return None
    items.append("".join(current).strip())
    return [item for item in items if item]

def parse_fallback_string(value):
    value = value.strip()
    if len(value) < 2:
        return None
    if value.startswith('"') and value.endswith('"'):
        try:
            parsed = json.loads(value)
        except json.JSONDecodeError:
            return None
        return parsed if isinstance(parsed, str) else None
    if value.startswith("'") and value.endswith("'"):
        return value[1:-1]
    return None

def parse_fallback_include_item(value):
    string_value = parse_fallback_string(value)
    if string_value is not None:
        return (string_value, False)
    value = value.strip()
    if not (value.startswith("{") and value.endswith("}")):
        return None
    fields = split_top_level(value[1:-1])
    if fields is None:
        return None
    parsed_fields = {}
    for field in fields:
        match = re.fullmatch(r"([A-Za-z0-9_-]+)\s*=\s*(.+)", field, re.DOTALL)
        if match is None:
            return None
        parsed_fields[match.group(1)] = match.group(2).strip()
    path = parse_fallback_string(parsed_fields.get("path", ""))
    if path is None:
        return None
    optional_value = parsed_fields.get("optional", "false")
    if optional_value not in {"true", "false"}:
        return None
    return (path, optional_value == "true")

def parse_fallback_include(value):
    value = value.strip()
    if value.startswith("[") and value.endswith("]"):
        items = split_top_level(value[1:-1])
        if items is None:
            return None
        parsed = [parse_fallback_include_item(item) for item in items]
        return None if any(item is None for item in parsed) else parsed
    item = parse_fallback_include_item(value)
    return None if item is None else [item]

def fallback_resolution_scan(text):
    if '"""' in text or "'''" in text:
        return "unsupported_toml_fallback", [], []
    controls = []
    includes = []
    section = ""
    lines = text.splitlines()
    index = 0
    while index < len(lines):
        line = strip_toml_comment(lines[index])
        index += 1
        if not line:
            continue
        if line.startswith("["):
            match = re.fullmatch(r"\[\s*([^\[\]]+)\s*\]", line)
            if match is None:
                return "unsupported_toml_fallback", [], []
            section = re.sub(r"[\"']", "", match.group(1).strip())
            continue
        assignment = re.fullmatch(
            r"([A-Za-z0-9_.-]+)\s*=\s*(.*)",
            line,
            re.DOTALL,
        )
        if assignment is None:
            return "unsupported_toml_fallback", [], []
        key = assignment.group(1)
        value = assignment.group(2).strip()
        complete = value_is_complete(value)
        while complete is False and index < len(lines):
            continuation = strip_toml_comment(lines[index])
            index += 1
            value = f"{value}\n{continuation}"
            complete = value_is_complete(value)
        if complete is not True or not value:
            return "unsupported_toml_fallback", [], []

        full_key = f"{section}.{key}" if section else key
        key_parts = full_key.split(".")
        value_present = value not in {"false", '""', "''", "[]", "{}"}
        if full_key == "include":
            parsed_includes = parse_fallback_include(value)
            if parsed_includes is None:
                return "unsupported_toml_fallback", [], []
            includes.extend(parsed_includes)
        elif key_parts[0] == "paths" and value_present:
            controls.append("paths")
        elif key_parts[0] == "patch" and len(key_parts) >= 2 and value_present:
            controls.append(f"patch.{key_parts[1]}")
        elif key_parts[0] == "replace" and value_present:
            controls.append("replace")
        elif (
            key_parts[0] == "source"
            and len(key_parts) >= 3
            and key_parts[-1] in {
                "replace-with",
                "registry",
                "local-registry",
                "directory",
                "git",
                "branch",
                "tag",
                "rev",
            }
            and value_present
        ):
            controls.append(
                f"source.{'.'.join(key_parts[1:-1])}.{key_parts[-1]}"
            )
    return "ok_fallback", sorted(set(controls)), includes

def shadowed_record(path, origin, precedence):
    resolved = path.resolve(strict=False)
    record = {
        "path": display_path(resolved),
        "path_hash": path_hash(resolved),
        "origin": origin,
        "precedence": precedence,
        "effective": False,
        "external": not is_within(resolved, project_root),
        "included_by": None,
        "optional": False,
        "parse_status": "shadowed_by_legacy_config",
        "content_hash": None,
        "byte_count": None,
        "resolution_controls": [],
    }
    try:
        raw = resolved.read_bytes()
    except OSError:
        pass
    else:
        record["content_hash"] = "sha256:" + hashlib.sha256(raw).hexdigest()
        record["byte_count"] = len(raw)
    sources.append(record)

def process_config(
    path,
    origin,
    precedence,
    *,
    included_by=None,
    optional=False,
    inherited_external=False,
):
    resolved = path.resolve(strict=False)
    key = str(resolved)
    external = inherited_external or not is_within(resolved, project_root)
    if key in seen_effective:
        record = sources[seen_effective[key]]
        if external:
            record["external"] = True
        return

    record = {
        "path": display_path(resolved),
        "path_hash": path_hash(resolved),
        "origin": origin,
        "precedence": precedence,
        "effective": True,
        "external": external,
        "included_by": included_by,
        "optional": optional,
        "parse_status": "not_read",
        "content_hash": None,
        "byte_count": None,
        "resolution_controls": [],
    }
    seen_effective[key] = len(sources)
    sources.append(record)

    if not resolved.exists():
        record["parse_status"] = "optional_missing" if optional else "required_missing"
        return
    try:
        raw = resolved.read_bytes()
    except OSError:
        record["parse_status"] = "unreadable"
        return
    record["content_hash"] = "sha256:" + hashlib.sha256(raw).hexdigest()
    record["byte_count"] = len(raw)
    try:
        config_text = raw.decode("utf-8")
    except UnicodeDecodeError:
        record["parse_status"] = "invalid_toml"
        return
    if tomllib is None:
        parse_status, controls, parsed_includes = fallback_resolution_scan(
            config_text
        )
        record["parse_status"] = parse_status
        record["resolution_controls"] = controls
        if parse_status != "ok_fallback":
            return
    else:
        try:
            payload = tomllib.loads(config_text)
        except tomllib.TOMLDecodeError:
            record["parse_status"] = "invalid_toml"
            return
        record["parse_status"] = "ok"
        record["resolution_controls"] = resolution_controls(payload)
        parsed_includes = include_specs(payload)

    for include_path, include_optional in parsed_includes:
        candidate = Path(include_path).expanduser()
        if not candidate.is_absolute():
            candidate = resolved.parent / candidate
        process_config(
            candidate,
            "include",
            precedence,
            included_by=record["path"],
            optional=include_optional,
            inherited_external=external,
        )

def select_config(config_dir, origin, precedence):
    legacy = config_dir / "config"
    preferred = config_dir / "config.toml"
    if legacy.exists():
        process_config(legacy, origin, precedence)
        if preferred.exists():
            shadowed_record(preferred, origin, precedence)
    elif preferred.exists():
        process_config(preferred, origin, precedence)

cursor = project_root
depth = 0
while True:
    origin = "project" if depth == 0 else "ancestor"
    select_config(cursor / ".cargo", origin, f"hierarchy:{depth}")
    if cursor.parent == cursor:
        break
    cursor = cursor.parent
    depth += 1

select_config(cargo_home, "cargo_home", "cargo_home:lowest")

config_values = []
index = 2
while index < len(command):
    argument = command[index]
    if argument == "--":
        break
    if argument == "--config" and index + 1 < len(command):
        config_values.append(command[index + 1])
        index += 2
        continue
    if isinstance(argument, str) and argument.startswith("--config="):
        config_values.append(argument.split("=", 1)[1])
    index += 1

for config_index, value in enumerate(config_values, start=1):
    candidate = Path(value).expanduser()
    if not candidate.is_absolute():
        candidate = project_root / candidate
    if candidate.exists():
        process_config(candidate, "command_file", f"command:{config_index}")
        continue

    raw = value.encode("utf-8", "replace")
    record = {
        "path": f"<command-line:{config_index}>",
        "path_hash": None,
        "origin": "command_inline",
        "precedence": f"command:{config_index}",
        "effective": True,
        "external": False,
        "included_by": None,
        "optional": False,
        "parse_status": "not_read",
        "content_hash": "sha256:" + hashlib.sha256(raw).hexdigest(),
        "byte_count": len(raw),
        "resolution_controls": [],
    }
    if tomllib is None:
        parse_status, controls, _ = fallback_resolution_scan(value)
        record["parse_status"] = parse_status
        record["resolution_controls"] = controls
    else:
        try:
            payload = tomllib.loads(value)
        except tomllib.TOMLDecodeError:
            record["parse_status"] = "invalid_toml"
        else:
            record["parse_status"] = "ok"
            record["resolution_controls"] = resolution_controls(payload)
    sources.append(record)

external_controls = [
    source
    for source in sources
    if source["effective"]
    and source["external"]
    and source["resolution_controls"]
]
indeterminate_statuses = {
    "required_missing",
    "unreadable",
    "invalid_toml",
    "parser_unavailable",
    "unsupported_toml_fallback",
}
external_indeterminate = [
    source
    for source in sources
    if source["effective"]
    and source["external"]
    and source["parse_status"] in indeterminate_statuses
]
should_block = (
    source_attested
    and command_locked
    and bool(external_controls or external_indeterminate)
)
if not command_kind.startswith("cargo_"):
    status = "not_applicable"
elif should_block:
    status = "blocked"
elif external_indeterminate:
    status = "indeterminate"
elif external_controls:
    status = "observed"
else:
    status = "clean"

external_resolution_sources = []
for source in [*external_controls, *external_indeterminate]:
    summary = {
        "path": source["path"],
        "path_hash": source["path_hash"],
        "content_hash": source["content_hash"],
        "parse_status": source["parse_status"],
        "resolution_controls": source["resolution_controls"],
    }
    if summary not in external_resolution_sources:
        external_resolution_sources.append(summary)
blocking_sources = external_resolution_sources if should_block else []

provenance_material = json.dumps(
    {
        "project_root": "<project>",
        "cargo_home": display_path(cargo_home),
        "sources": sources,
        "source_attested": source_attested,
        "command_locked": command_locked,
    },
    sort_keys=True,
    separators=(",", ":"),
)
provenance_hash = "sha256:" + hashlib.sha256(
    provenance_material.encode("utf-8")
).hexdigest()
refusal_reason = None
repair = None
if should_block:
    refusal_reason = (
        "source-attested --locked verification depends on external Cargo "
        "configuration that can alter dependency resolution"
    )
    repair = (
        "Use an isolated CARGO_HOME and project/export ancestry with registry/git "
        "cache access but no resolution-altering Cargo config, then rerun. For a "
        "checkout below HOME, committed-tree mode can materialize outside HOME."
    )

payload = {
    "schema": "ee.rch.cargo_config_provenance.v1",
    "status": status,
    "source_attested": source_attested,
    "command_locked": command_locked,
    "project_root": "<project>",
    "cargo_home": display_path(cargo_home),
    "cargo_home_explicit": bool(cargo_home_value),
    "sources": sources,
    "external_resolution_sources": external_resolution_sources,
    "blocking_sources": blocking_sources,
    "provenance_hash": provenance_hash,
    "refusal_reason": refusal_reason,
    "repair": repair,
}
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

remote_checkout_missing_tracked_paths() {
    # A full test listing exceeds execve's environment limit. Save the
    # pipe on fd 3 before replacing stdin with the Python source.
    printf '%s' "${1:-}" | \
    CRITICAL_MANIFEST="$(critical_checkout_manifest)" \
    python3 - 3<&0 <<'PY'
import os
import re

ansi = re.compile(r"\x1b\[[0-9;]*m")
with os.fdopen(3, encoding="utf-8", errors="replace") as transcript:
    text = ansi.sub("", transcript.read())
manifest = {
    line.strip()
    for line in os.environ.get("CRITICAL_MANIFEST", "").splitlines()
    if line.strip()
}

if "E0583" not in text:
    raise SystemExit(0)

candidates = []
for match in re.finditer(r'"(src/[^"]+\.rs)"', text):
    candidates.append(match.group(1))

missing = []
for path in candidates:
    if path in manifest and path not in missing:
        missing.append(path)

print(",".join(missing))
PY
}

rch_canonical_project_root() {
    local configured_root="${RCH_CANONICAL_PROJECT_ROOT:-}"
    local topology_root
    if [ -n "$configured_root" ]; then
        topology_root="$configured_root"
    elif [ "$PINNED_FRANKEN_STACK" -eq 1 ]; then
        topology_root="$(dirname "$PROJECT_ROOT")"
    else
        topology_root="$(dirname "$(dirname "$PROJECT_ROOT")")"
    fi
    if [ -d "$topology_root" ]; then
        (
            cd "$topology_root" || exit 1
            pwd -P
        )
    else
        printf '%s\n' "$topology_root"
    fi
}

rch_alias_project_root() {
    local configured_root="${RCH_ALIAS_PROJECT_ROOT:-}"
    local topology_hash topology_root
    if [ -n "$configured_root" ]; then
        printf '%s\n' "$configured_root"
        return
    fi
    if [ "$PINNED_FRANKEN_STACK" -ne 1 ]; then
        printf '%s\n' "$DEFAULT_RCH_ALIAS_PROJECT_ROOT"
        return
    fi

    topology_root="$(rch_canonical_project_root)"
    topology_hash="$(
        RCH_PINNED_TOPOLOGY_ROOT="$topology_root" python3 - <<'PY'
import hashlib
import os

root = os.environ["RCH_PINNED_TOPOLOGY_ROOT"].encode("utf-8")
print(hashlib.sha256(root).hexdigest()[:16])
PY
    )"
    printf '/tmp/ee-rch-pinned-%s\n' "$topology_hash"
}

run_rch_invocation_once() {
    if [ -n "${RCH_VERIFY_FAKE_OUTPUT:-}" ]; then
        printf '%s' "$RCH_VERIFY_FAKE_OUTPUT"
        return "${RCH_VERIFY_FAKE_EXIT_CODE:-0}"
    fi

    run_process_with_timeout \
        "$RCH_ATTEMPT_STDOUT_FILE" \
        "$RCH_ATTEMPT_STDERR_FILE" \
        "$RCH_ATTEMPT_META_FILE" \
        "$PROJECT_ROOT" \
        env \
        "RCH_WORKER=${RCH_WORKER:-}" \
        "RCH_WORKERS=${RCH_WORKERS:-}" \
        "RCH_COMPRESSION=${RCH_COMPRESSION:-0}" \
        "CARGO_INCREMENTAL=${CARGO_INCREMENTAL:-0}" \
        "RCH_ENV_ALLOWLIST=$(rch_env_allowlist)" \
        "RCH_REQUIRE_REMOTE=1" \
        "RCH_QUEUE_WHEN_BUSY=${RCH_QUEUE_WHEN_BUSY:-1}" \
        "RCH_TEST_SLOTS=${RCH_TEST_SLOTS:-2}" \
        "RCH_BUILD_TIMEOUT_SEC=${RCH_BUILD_TIMEOUT_SEC:-}" \
        "RCH_TEST_TIMEOUT_SEC=${RCH_TEST_TIMEOUT_SEC:-}" \
        "RCH_DAEMON_WAIT_RESPONSE_TIMEOUT_SECS=${RCH_DAEMON_WAIT_RESPONSE_TIMEOUT_SECS:-900}" \
        "RCH_DAEMON_RESPONSE_TIMEOUT_SECS=${RCH_DAEMON_RESPONSE_TIMEOUT_SECS:-900}" \
        "RCH_CANONICAL_PROJECT_ROOT=$(rch_canonical_project_root)" \
        "RCH_ALIAS_PROJECT_ROOT=$(rch_alias_project_root)" \
        "RCH_VISIBILITY=${RCH_VISIBILITY:-summary}" \
        "${RCH_INVOCATION[@]}"
    local status=$?
    cat "$RCH_ATTEMPT_STDOUT_FILE"
    cat "$RCH_ATTEMPT_STDERR_FILE"
    return "$status"
}

run_rch_invocation_retry() {
    local preferred_workers="${1:?preferred workers required}"
    if [ -n "${RCH_VERIFY_FAKE_RETRY_OUTPUT:-}" ]; then
        printf '%s' "$RCH_VERIFY_FAKE_RETRY_OUTPUT"
        return "${RCH_VERIFY_FAKE_RETRY_EXIT_CODE:-0}"
    fi

    run_process_with_timeout \
        "$RCH_ATTEMPT_STDOUT_FILE" \
        "$RCH_ATTEMPT_STDERR_FILE" \
        "$RCH_ATTEMPT_META_FILE" \
        "$PROJECT_ROOT" \
        env \
        "RCH_WORKER=" \
        "RCH_WORKERS=$preferred_workers" \
        "RCH_COMPRESSION=${RCH_COMPRESSION:-0}" \
        "CARGO_INCREMENTAL=${CARGO_INCREMENTAL:-0}" \
        "RCH_ENV_ALLOWLIST=$(rch_env_allowlist)" \
        "RCH_REQUIRE_REMOTE=1" \
        "RCH_QUEUE_WHEN_BUSY=${RCH_QUEUE_WHEN_BUSY:-1}" \
        "RCH_TEST_SLOTS=${RCH_TEST_SLOTS:-2}" \
        "RCH_BUILD_TIMEOUT_SEC=${RCH_BUILD_TIMEOUT_SEC:-}" \
        "RCH_TEST_TIMEOUT_SEC=${RCH_TEST_TIMEOUT_SEC:-}" \
        "RCH_DAEMON_WAIT_RESPONSE_TIMEOUT_SECS=${RCH_DAEMON_WAIT_RESPONSE_TIMEOUT_SECS:-900}" \
        "RCH_DAEMON_RESPONSE_TIMEOUT_SECS=${RCH_DAEMON_RESPONSE_TIMEOUT_SECS:-900}" \
        "RCH_CANONICAL_PROJECT_ROOT=$(rch_canonical_project_root)" \
        "RCH_ALIAS_PROJECT_ROOT=$(rch_alias_project_root)" \
        "RCH_VISIBILITY=${RCH_VISIBILITY:-summary}" \
        "${RCH_INVOCATION[@]}"
    local status=$?
    cat "$RCH_ATTEMPT_STDOUT_FILE"
    cat "$RCH_ATTEMPT_STDERR_FILE"
    return "$status"
}

rch_queue_snapshot_json() {
    local queue_output queue_status queue_timed_out queue_elapsed queue_probe
    if [ -n "${RCH_VERIFY_FAKE_QUEUE_JSON:-}" ]; then
        queue_output="$RCH_VERIFY_FAKE_QUEUE_JSON"
        queue_status=0
        queue_timed_out=false
        queue_elapsed=0
    elif [ -n "${RCH_VERIFY_FAKE_OUTPUT:-}" ]; then
        printf 'null'
        return 0
    else
        queue_probe="$(capture_command_with_timeout "$RCH_VERIFY_PREFLIGHT_TIMEOUT_MS" "$PROJECT_ROOT" "$RCH_BIN" queue --json)"
        queue_output="$(json_text_field "$queue_probe" output)"
        queue_status="$(json_text_field "$queue_probe" status)"
        queue_timed_out="$(json_text_field "$queue_probe" timed_out)"
        queue_elapsed="$(json_text_field "$queue_probe" elapsed_ms)"
    fi

    RCH_QUEUE_OUTPUT="$queue_output" \
    RCH_QUEUE_STATUS="$queue_status" \
    RCH_QUEUE_TIMED_OUT="$queue_timed_out" \
    RCH_QUEUE_ELAPSED="$queue_elapsed" \
    python3 - <<'PY'
import json
import os

def parse_int(value, default=0):
    try:
        return int(value)
    except (TypeError, ValueError):
        return default

status = parse_int(os.environ.get("RCH_QUEUE_STATUS"))
timed_out = (os.environ.get("RCH_QUEUE_TIMED_OUT") or "").lower() == "true"
elapsed_ms = parse_int(os.environ.get("RCH_QUEUE_ELAPSED"))
raw_output = os.environ.get("RCH_QUEUE_OUTPUT") or ""

try:
    parsed = json.loads(raw_output)
except Exception:
    parsed = None

if isinstance(parsed, dict):
    data = parsed.get("data") if isinstance(parsed.get("data"), dict) else parsed
else:
    data = {}

payload = {
    "status": "ok" if status == 0 and isinstance(data, dict) else "unavailable",
    "exit_code": status,
    "timed_out": timed_out,
    "elapsed_ms": elapsed_ms,
    "data": data if isinstance(data, dict) else {},
}
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

now_iso() {
    if [ -n "${RCH_VERIFY_NOW:-}" ]; then
        printf '%s' "$RCH_VERIFY_NOW"
    else
        python3 -c 'from datetime import datetime, timezone; print(datetime.now(timezone.utc).isoformat(timespec="microseconds").replace("+00:00","Z"))'
    fi
}

now_ms() {
    python3 -c 'import time; print(int(time.time() * 1000))'
}

emit_worker_root_canary_json() {
    WORKER_ROOT_CANARY_NOW="$(now_iso)" \
    PROJECT_ROOT_PATH="$PROJECT_ROOT" \
    RCH_BIN_PATH="$RCH_BIN" \
    CANARY_TIMEOUT_MS="$RCH_VERIFY_PREFLIGHT_TIMEOUT_MS" \
    CANARY_STATUS_JSON="${RCH_VERIFY_WORKER_ROOT_CANARY_STATUS_JSON:-}" \
    CANARY_DIAGNOSE_JSON="${RCH_VERIFY_WORKER_ROOT_CANARY_DIAGNOSE_JSON:-}" \
    CANARY_STATUS_TIMEOUT="${RCH_VERIFY_WORKER_ROOT_CANARY_STATUS_TIMEOUT:-0}" \
    CANARY_DIAGNOSE_TIMEOUT="${RCH_VERIFY_WORKER_ROOT_CANARY_DIAGNOSE_TIMEOUT:-0}" \
    python3 - <<'PY'
import json
import os
import re
import subprocess
import time

now = os.environ["WORKER_ROOT_CANARY_NOW"]
project_root = os.environ.get("PROJECT_ROOT_PATH") or ""
rch_bin = os.environ.get("RCH_BIN_PATH") or "rch"
timeout_ms = int(os.environ.get("CANARY_TIMEOUT_MS") or "10000")

def redact(text):
    if text is None:
        return None
    text = str(text)
    text = re.sub(r"\x1b\[[0-9;]*m", "", text)
    # See the note at the `user_path` compile earlier in this file: `\\s` in a
    # raw character class excludes the LETTER s, not whitespace, and omitting
    # `/` lets the match run past the username. `/Users/sam/x` was emitted
    # unredacted by this exact line.
    text = re.sub(r"/Users/[^/\s\"'`,;:]+", "/Users/<redacted>", text)
    return text

def probe(name, argv, env_var, timeout_var):
    started = time.monotonic()
    forced = os.environ.get(timeout_var) == "1"
    injected = os.environ.get(env_var)
    if forced:
        return {
            "status": "timeout",
            "exit_code": 124,
            "timed_out": True,
            "elapsed_ms": timeout_ms,
            "payload": None,
            "raw_excerpt": "",
        }
    if injected:
        try:
            payload = json.loads(injected)
        except Exception as error:
            return {
                "status": "unavailable",
                "exit_code": 0,
                "timed_out": False,
                "elapsed_ms": int((time.monotonic() - started) * 1000),
                "payload": None,
                "raw_excerpt": redact(f"{name} fixture JSON parse error: {error}"),
            }
        return {
            "status": "ok",
            "exit_code": 0,
            "timed_out": False,
            "elapsed_ms": int((time.monotonic() - started) * 1000),
            "payload": payload,
            "raw_excerpt": "",
        }
    try:
        result = subprocess.run(
            argv,
            check=False,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            timeout=timeout_ms / 1000,
        )
    except subprocess.TimeoutExpired as error:
        return {
            "status": "timeout",
            "exit_code": 124,
            "timed_out": True,
            "elapsed_ms": timeout_ms,
            "payload": None,
            "raw_excerpt": redact((error.stdout or "") + (error.stderr or ""))[-1200:],
        }
    except OSError as error:
        return {
            "status": "unavailable",
            "exit_code": 126,
            "timed_out": False,
            "elapsed_ms": int((time.monotonic() - started) * 1000),
            "payload": None,
            "raw_excerpt": redact(f"{type(error).__name__}: {error}")[-1200:],
        }
    raw = result.stdout or ""
    try:
        payload = json.loads(raw)
    except Exception:
        return {
            "status": "unavailable",
            "exit_code": result.returncode,
            "timed_out": False,
            "elapsed_ms": int((time.monotonic() - started) * 1000),
            "payload": None,
            "raw_excerpt": redact((raw + (result.stderr or ""))[-1200:]),
        }
    return {
        "status": "ok" if result.returncode == 0 else "unavailable",
        "exit_code": result.returncode,
        "timed_out": False,
        "elapsed_ms": int((time.monotonic() - started) * 1000),
        "payload": payload,
        "raw_excerpt": "" if result.returncode == 0 else redact((raw + (result.stderr or ""))[-1200:]),
    }

status_probe = probe(
    "status",
    [rch_bin, "status", "--workers", "--jobs", "--json"],
    "CANARY_STATUS_JSON",
    "CANARY_STATUS_TIMEOUT",
)
diagnose_probe = probe(
    "diagnose",
    [rch_bin, "diagnose", "--dry-run", "--json", "cargo", "check", "--lib"],
    "CANARY_DIAGNOSE_JSON",
    "CANARY_DIAGNOSE_TIMEOUT",
)

def payload_data(probe_payload):
    payload = probe_payload.get("payload")
    if not isinstance(payload, dict):
        return {}
    data = payload.get("data")
    return data if isinstance(data, dict) else payload

status_data = payload_data(status_probe)
diagnose_data = payload_data(diagnose_probe)
daemon_container = status_data.get("daemon") if isinstance(status_data.get("daemon"), dict) else {}
daemon_workers = daemon_container.get("workers")
if not isinstance(daemon_workers, list):
    daemon_workers = []

selection = diagnose_data.get("worker_selection") if isinstance(diagnose_data.get("worker_selection"), dict) else {}
diagnostics = selection.get("diagnostics") if isinstance(selection.get("diagnostics"), dict) else {}
diag_workers = diagnostics.get("workers") if isinstance(diagnostics.get("workers"), list) else []
selected = selection.get("worker")
if isinstance(selected, dict):
    selected_worker = selected.get("id") or selected.get("worker_id")
elif selected:
    selected_worker = str(selected)
else:
    selected_worker = None

workers_by_id = {}
for worker in daemon_workers:
    if isinstance(worker, dict) and worker.get("id"):
        workers_by_id[str(worker.get("id"))] = {
            "worker_id": str(worker.get("id")),
            "status": worker.get("status"),
            "pressure_state": worker.get("pressure_state"),
            "available_slots": max(int(worker.get("total_slots") or 0) - int(worker.get("used_slots") or 0), 0),
            "reason_codes": [],
            "final_decision": None,
            "final_reason": None,
        }

for worker in diag_workers:
    if not isinstance(worker, dict):
        continue
    worker_id = str(worker.get("worker_id") or worker.get("id") or "")
    if not worker_id:
        continue
    item = workers_by_id.setdefault(worker_id, {"worker_id": worker_id})
    item["status"] = item.get("status") or worker.get("status")
    item["pressure_state"] = item.get("pressure_state") or worker.get("pressure_state")
    item["final_decision"] = worker.get("final_decision")
    item["final_reason"] = redact(worker.get("final_reason"))
    item["reason_codes"] = [
        str(code)
        for code in (worker.get("reason_codes") or [])
        if code is not None
    ]
    if "available_slots" not in item:
        try:
            item["available_slots"] = int(worker.get("available_slots") or 0)
        except (TypeError, ValueError):
            item["available_slots"] = None

def root_status(root_id, path):
    return {
        "id": root_id,
        "path": path,
        "status": "unknown",
        "accepted_by_policy": None,
        "worker_ids": [],
        "evidence": [],
    }

roots = {
    "projects_root": root_status("projects_root", "/data/projects"),
    "dp_root": root_status("dp_root", "/dp"),
    "isolated_sync_parent": root_status("isolated_sync_parent", "<worker-isolated-sync-parent>"),
}
degraded = []

def mark(root_id, status, worker_id, evidence, accepted=None):
    root = roots[root_id]
    precedence = {
        "unknown": 0,
        "accepted": 1,
        "active_project_exclusion": 2,
        "missing_root": 3,
        "outer_workspace_shadowed": 4,
        "permission_denied": 5,
        "timeout": 6,
        "unavailable": 7,
    }
    if precedence.get(status, 0) >= precedence.get(root["status"], 0):
        root["status"] = status
        root["accepted_by_policy"] = accepted
    if worker_id and worker_id not in root["worker_ids"]:
        root["worker_ids"].append(worker_id)
    if evidence and evidence not in root["evidence"]:
        root["evidence"].append(evidence)

if status_probe["timed_out"] or diagnose_probe["timed_out"]:
    for root_id in roots:
        mark(root_id, "timeout", None, "bounded canary probe timed out", False)
    degraded.append("rch_worker_root_canary_timeout")
elif status_probe["status"] != "ok" or diagnose_probe["status"] != "ok":
    for root_id in roots:
        mark(root_id, "unavailable", None, "RCH status or diagnose JSON unavailable", False)
    degraded.append("rch_worker_root_canary_unavailable")
elif selected_worker:
    for root_id in roots:
        mark(root_id, "accepted", selected_worker, "dry-run selected a worker for cargo check --lib", True)

for worker_id, item in workers_by_id.items():
    reason = item.get("final_reason") or ""
    reason_lower = reason.lower()
    codes = set(item.get("reason_codes") or [])
    evidence = reason or ",".join(sorted(codes)) or "worker diagnostic row"
    if "active_project_exclusion" in codes:
        mark("isolated_sync_parent", "active_project_exclusion", worker_id, evidence, False)
        degraded.append("rch_worker_root_canary_active_project_exclusion")
    if "topology.preflight_failed" in codes or "topology" in reason_lower:
        target = "dp_root" if "/dp" in reason_lower else "projects_root"
        if "permission" in reason_lower or "denied" in reason_lower:
            mark(target, "permission_denied", worker_id, evidence, False)
            degraded.append("rch_worker_root_canary_permission_denied")
        elif "missing" in reason_lower or "not found" in reason_lower or "no such" in reason_lower:
            mark(target, "missing_root", worker_id, evidence, False)
            degraded.append("rch_worker_root_canary_missing_root")
        elif "alias_wrong_target" in reason_lower or "workspace" in reason_lower or "/users/" in reason_lower:
            mark(target, "outer_workspace_shadowed", worker_id, evidence, False)
            degraded.append("rch_worker_root_canary_outer_workspace_shadowed")
        else:
            mark(target, "missing_root", worker_id, evidence, False)
            degraded.append("rch_worker_root_canary_missing_root")

degraded = sorted(dict.fromkeys(degraded))
root_values = [roots[key] for key in ("projects_root", "dp_root", "isolated_sync_parent")]

if any(root["status"] in {"timeout"} for root in root_values):
    status = "timeout"
elif any(root["status"] in {"unavailable"} for root in root_values):
    status = "unavailable"
elif selected_worker and not degraded:
    status = "healthy"
else:
    status = "blocked"

# bd-a62vq: A BLOCKED VERDICT MUST NAME A REASON.
#
# `blocked` is the else-branch above, so it is reached whenever no worker was
# selected and no per-worker diagnostic row matched any of the four classified
# shapes (active_project_exclusion, permission_denied, missing_root,
# outer_workspace_shadowed). The most common blocking condition on this fleet
# today -- every candidate worker denied admission -- matches none of them, so
# the payload came back `status: "blocked"` with `degraded_codes: []`.
#
# That is indistinguishable from a HEALTHY canary, which also emits an empty
# list. A consumer switching on `degraded_codes` to decide whether to act
# cannot tell "nothing wrong" from "everything wrong, unnamed", and has to fall
# back to parsing `workers[].final_reason`, which is free prose and not a
# contract. Measured 2026-10-19: status blocked, degraded_codes [],
# repair_actions [], while workers[0].final_reason carried the actual cause
# ("requested cores N exceed total slots 0").
#
# The invariant holds BY CONSTRUCTION rather than by assertion: this block
# always appends exactly one code when the list would otherwise be empty, so
# `status == "blocked" and not degraded` is unreachable below. An assertion
# here would risk suppressing the very JSON a reader needs.
if status == "blocked" and not degraded:
    if not selected_worker:
        degraded.append("rch_worker_root_canary_no_admissible_worker")
    else:
        degraded.append("rch_worker_root_canary_blocked_unclassified")
    degraded = sorted(dict.fromkeys(degraded))

repair_actions = []
if "rch_worker_root_canary_no_admissible_worker" in degraded:
    repair_actions.append({"kind": "operator", "command": "rch diagnose -- cargo check --locked --lib", "summary": "No worker was admissible; rch diagnose prints the per-worker exclusion tally (critical_pressure / insufficient_total_slots / os_gate_excluded) that this canary does not."})
if "rch_worker_root_canary_blocked_unclassified" in degraded:
    repair_actions.append({"kind": "operator", "command": "scripts/rch_verify.sh --worker-root-canary --json", "summary": "A worker WAS selected yet the canary blocked with no classified cause; read workers[].final_reason in this payload and add the missing shape to the classifier."})
if "rch_worker_root_canary_missing_root" in degraded:
    repair_actions.append({"kind": "operator", "command": "rch workers probe --all", "summary": "Confirm worker root inventory before retrying remote proof."})
if "rch_worker_root_canary_outer_workspace_shadowed" in degraded:
    repair_actions.append({"kind": "operator", "command": "rch diagnose --dry-run --json cargo check --lib", "summary": "Inspect alias/root preflight details; do not run local Cargo."})
if "rch_worker_root_canary_active_project_exclusion" in degraded:
    repair_actions.append({"kind": "wait", "command": "rch queue --json", "summary": "Wait for or inspect the active same-project remote build before launching another proof."})
if "rch_worker_root_canary_timeout" in degraded:
    repair_actions.append({"kind": "retry", "command": "scripts/rch_verify.sh --worker-root-canary --json", "summary": "Retry the bounded canary after RCH responds."})

# COMPUTED FROM STATUS, NOT A LITERAL
# (bd-success-shaped-signal-on-failure-l3pa4, a FOURTH instance in this file).
#
# This was `"success": True` unconditionally, while `status` two lines below can
# be "healthy", "blocked", "timeout" or "unavailable" and nothing reassigned
# success afterwards. So a canary that timed out, was blocked by an active
# project exclusion, or found the required root missing still emitted
# success=true beside its own degraded codes -- and a consumer keying on
# `.success`, which is the field whose NAME invites exactly that, read a failed
# probe as a pass.
#
# Same class as instance (2) in this file, whose fix at 923a2a4c8 computed
# success from the exit code rather than asserting it. The literal form is the
# easier half to spot and the harder half to notice in review, because there is
# no wrong question being asked -- there is no question at all.
# SCHEMA ID IS DELIBERATELY NOT `ee.rch.worker_root_canary.v1` (bd-ldypi).
#
# scripts/rch_lane_doctor.sh --worker-canary emits THAT id, and the two shapes
# share 2 keys out of 26: this one is snake_case with `success`/`generated_at`
# (ISO)/`required_roots`, lane_doctor's is camelCase with no `success` at all
# and `generatedAtMs` as an integer. Worse, the one shared payload field,
# `status`, carried two vocabularies -- `missing_root`,
# `outer_workspace_shadowed` and `permission_denied` are TOP-LEVEL statuses in
# lane_doctor and DEGRADED CODES here, beneath a top-level `blocked`. A
# consumer dispatching on the schema id, which is what a schema id is for, got
# one of two incompatible objects with no field telling it which.
#
# lane_doctor owns the original id: the product names its command in a
# constant (src/core/support_bundle.rs:182
# RCH_WORKER_ROOT_CANARY_COMMAND) and emits it to agents as a recommended next
# command, four docs reference it, and it asserts the id against its own output
# twice. Nothing outside this file invokes `--worker-root-canary`, nothing reads
# this payload's `.schema`, and no test or golden pins it -- measured 2026-10-19
# by enumerating every occurrence of the id and its stem across sh/py/rs/yml/
# md/toml/json. So renaming this side is the no-consumer side.
payload = {
    "schema": "ee.rch_verify.worker_root_canary.v1",
    "success": status == "healthy",
    "generated_at": now,
    "status": status,
    "mode": "read_only_no_cargo",
    "project_root": redact(project_root),
    "timeout_ms": timeout_ms,
    "selected_worker": selected_worker,
    "required_roots": root_values,
    "workers": [workers_by_id[key] for key in sorted(workers_by_id)],
    "probes": {
        "status": {key: status_probe[key] for key in ("status", "exit_code", "timed_out", "elapsed_ms", "raw_excerpt")},
        "diagnose": {key: diagnose_probe[key] for key in ("status", "exit_code", "timed_out", "elapsed_ms", "raw_excerpt")},
    },
    "degraded_codes": degraded,
    "repair_actions": repair_actions,
}
print(json.dumps(payload, sort_keys=True, separators=(",", ":")))
PY
}

rch_env_allowlist() {
    local required="CARGO_TARGET_DIR,TMPDIR,CARGO_INCREMENTAL"
    if [ -n "${RCH_ENV_ALLOWLIST:-}" ]; then
        printf '%s,%s' "$required" "$RCH_ENV_ALLOWLIST"
    else
        printf '%s' "$required"
    fi
}

RUN_STARTED_AT="$(now_iso)"

emit_json() {
    # bd-success-shaped-signal-on-failure-l3pa4, instance (2).
    #
    # This first argument used to be emitted as `success` VERBATIM, and thirteen
    # call sites passed `true` beside `exit_code 1` -- every preflight refusal,
    # the build-admission denial, the proof-broker refusals, and the client/
    # daemon version skew. A reader keying on `.success` therefore read a run
    # that never reached remote Cargo as a pass. `status` and `exit_code` were
    # carrying the truth the whole time; `success` was the only field that
    # disagreed, which is what made it dangerous -- it gave a confident wrong
    # answer rather than a missing one.
    #
    # `success` is now COMPUTED here and is not emittable while the operation
    # failed. The argument survives only to answer the one question an exit code
    # cannot: when there is NO exit code, did the caller decline to run, or
    # refuse the request?
    #
    #   exit_code 0        -> verdict passed,    success true
    #   exit_code non-zero -> verdict failed,    success false
    #   exit_code null + caller true  -> verdict abstained, success NULL
    #   exit_code null + caller false -> verdict failed,    success false
    #
    # The null-exit split is the judgement call. A dry run never executed
    # anything, so it has no success verdict -- emitting `true` would be the
    # same defect in the other direction. It abstains, following the rule Lane 2
    # set in closure-lint at c9f49b736: A PASS AND AN ABSTENTION MUST NOT SHARE
    # AN EXIT CODE OR A STATUS WORD. An argument refusal also never executed,
    # but it is a refusal rather than an abstention, and it keeps `false`.
    local caller_disposition="$1"
    local exit_code_json="$2"
    local elapsed_ms="$3"
    local stdout_tail="$4"
    local stderr_tail="$5"
    shift 5

    local success verdict abstention_reason_json
    case "$exit_code_json" in
        0)
            verdict="passed"
            success="true"
            abstention_reason_json="null"
            ;;
        null)
            if [ "$caller_disposition" = "true" ]; then
                verdict="abstained"
                success="null"
                abstention_reason_json='"no_execution_attempted"'
            else
                verdict="failed"
                success="false"
                abstention_reason_json="null"
            fi
            ;;
        *)
            # Any non-zero exit, and any malformed or empty exit code, fails
            # closed. An exit code this function cannot read is not a pass.
            verdict="failed"
            success="false"
            abstention_reason_json="null"
            ;;
    esac
    FRANKEN_STACK_JSON="$(refresh_franken_stack_cargo_lock_json)"
    if [ "$(json_text_field "$FRANKEN_STACK_JSON" cargo_lock_unchanged)" = "False" ]; then
        set -- "$@" "rch_verify_franken_stack_cargo_lock_changed"
    fi
    local degraded_codes_json
    degraded_codes_json="$(json_array "$@")"
    local command_json rch_invocation_json command_text_json remote_env_json stdout_json stderr_json requested_workers_json configured_workers_json daemon_workers_json build_admission_json rch_runtime_json known_blocker_json local_cargo_processes_json proof_broker_json cargo_config_provenance_json franken_stack_json
    command_json="$(json_array "${COMMAND[@]}")"
    rch_invocation_json="$(json_array "${RCH_INVOCATION[@]}")"
    remote_env_json="$(json_array "${ENV_OVERRIDES[@]}")"
    command_text_json="$(json_quote "$(command_string "${ENV_OVERRIDES[@]}" "${COMMAND[@]}")")"
    stdout_json="$(json_quote "$stdout_tail")"
    stderr_json="$(json_quote "$stderr_tail")"
    requested_workers_json="$(csv_json_array "${REQUESTED_WORKERS_CSV:-}")"
    configured_workers_json="$(csv_json_array "${CONFIGURED_WORKERS_CSV:-}")"
    daemon_workers_json="$(csv_json_array "${DAEMON_WORKERS_CSV:-}")"
    build_admission_json="${BUILD_ADMISSION_JSON:-$(json_object_not_run)}"
    local_cargo_processes_json="${LOCAL_CARGO_PROCESSES_JSON:-$(local_cargo_processes_not_run_json)}"
    if [ -n "${RCH_RUNTIME_JSON:-}" ]; then
        rch_runtime_json="$RCH_RUNTIME_JSON"
    else
        rch_runtime_json='{"status":"not_checked","client_path":null,"client_version":null,"client_compat":null,"daemon_version":null,"daemon_compat":null,"daemon_socket_path":null,"message":null}'
    fi
    known_blocker_json="${KNOWN_BLOCKER_JSON:-null}"
    proof_broker_json="${PROOF_BROKER_JSON:-null}"
    local oracle_evidence_json
    oracle_evidence_json="${ORACLE_EVIDENCE_JSON:-null}"
    cargo_config_provenance_json="$CARGO_CONFIG_PROVENANCE_JSON"
    franken_stack_json="$FRANKEN_STACK_JSON"
    local source_state_json
    if [ -n "${SOURCE_STATE_JSON:-}" ]; then
        source_state_json="$SOURCE_STATE_JSON"
    else
        source_state_json='{"verification_attribution":"source_state_not_computed","git_head":null,"git_tree":null,"dirty_status_hash":"sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855","dirty_summary":{"total":0,"tracked":0,"untracked":0,"beads":0,"scratch":0,"secret_risk":0,"ignored":0,"unknown":0},"dirty_paths_sample":[],"remote_source_materialized":false,"source_materialization":"none","source_state_degraded_codes":["rch_verify_source_state_not_computed"]}'
    fi
    local json_payload
    local artifacts_json artifact_args=() artifact_index
    for artifact_index in "${!RCH_ARTIFACT_KINDS[@]}"; do
        artifact_args+=(
            "${RCH_ARTIFACT_KINDS[$artifact_index]}"
            "${RCH_ARTIFACT_PATHS[$artifact_index]}"
            "${RCH_ARTIFACT_ATTEMPTS[$artifact_index]}"
        )
    done
    artifacts_json="$(attempt_artifacts_json "${artifact_args[@]}")"
    json_payload="$(cat <<EOF
{"schema":"ee.rch.verify.v1","success":$success,"verdict":"$verdict","abstention_reason":$abstention_reason_json,"generated_at":"$(now_iso)","command":$command_json,"command_text":$command_text_json,"command_kind":"$COMMAND_KIND","remote_env":$remote_env_json,"remote_required":true,"would_offload":$WOULD_OFFLOAD,"worker_id":$WORKER_ID_JSON,"oracle_evidence":$oracle_evidence_json,"requested_workers":$requested_workers_json,"configured_workers":$configured_workers_json,"daemon_workers":$daemon_workers_json,"remote_project_root":$REMOTE_PROJECT_ROOT_JSON,"remote_target_dir":$REMOTE_TARGET_DIR_JSON,"exit_code":$exit_code_json,"elapsed_ms":$elapsed_ms,"attempt_timeout_ms":$RCH_VERIFY_ATTEMPT_TIMEOUT_MS,"timed_out":$RCH_ATTEMPT_TIMED_OUT,"stdout_bytes":$RCH_STDOUT_BYTES,"stderr_bytes":$RCH_STDERR_BYTES,"stdout_tail":$stdout_json,"stderr_tail":$stderr_json,"artifacts":$artifacts_json,"degraded_codes":$degraded_codes_json,"rch_invocation":$rch_invocation_json,"build_admission":$build_admission_json,"rch_runtime":$rch_runtime_json,"known_blocker":$known_blocker_json,"proof_broker":$proof_broker_json,"local_cargo_processes":$local_cargo_processes_json,"cargo_config_provenance":$cargo_config_provenance_json,"franken_stack":$franken_stack_json,"source_state":$source_state_json}
EOF
)"
    JSON_PAYLOAD="$json_payload" \
    BEAD_ID="$BEAD_ID" \
    LEDGER_PATH="$LEDGER_PATH" \
    EVENT_LOG_PATH="$EVENT_LOG_PATH" \
    INCLUDE_SUMMARY="$INCLUDE_SUMMARY" \
    NO_WRITE="$NO_WRITE" \
    KNOWN_BLOCKER_ENABLED="$KNOWN_BLOCKER_ENABLED" \
    KNOWN_BLOCKER_STORE_PATH="$KNOWN_BLOCKER_STORE" \
    KNOWN_BLOCKER_STORE_EXPLICIT="$KNOWN_BLOCKER_STORE_EXPLICIT" \
    KNOWN_BLOCKER_TTL_SECONDS="$KNOWN_BLOCKER_TTL_SECONDS" \
    KNOWN_BLOCKER_MAX_ENTRIES="$KNOWN_BLOCKER_MAX_ENTRIES" \
    KNOWN_BLOCKER_FAKE_OUTPUT_PRESENT="${RCH_VERIFY_FAKE_OUTPUT:+1}" \
    PROOF_BROKER_LEDGER_PATH="$PROOF_BROKER_LEDGER" \
    RCH_QUEUE_SNAPSHOT_JSON="${RCH_QUEUE_SNAPSHOT_JSON:-null}" \
    REMOTE_TIMEOUT_FINGERPRINT_VALUE="$(remote_timeout_fingerprint)" \
    RUN_STARTED_AT="$RUN_STARTED_AT" \
    python3 - <<'PY'
import datetime as dt
import fcntl
import hashlib
import json
import os
import re
from pathlib import Path

proof = json.loads(os.environ["JSON_PAYLOAD"])
source_state = proof.pop("source_state", {})
for key in (
    "verification_attribution",
    "git_head",
    "git_tree",
    "dirty_status_hash",
    "dirty_summary",
    "dirty_paths_sample",
    "remote_source_materialized",
    "source_materialization",
    "source_state_degraded_codes",
    "requested_treeish",
    "resolved_commit",
    "source_manifest_hash",
    "dependency_manifest_hash",
    "source_bundle_hash",
    "source_manifest_file_count",
    "source_manifest_byte_count",
    "source_manifest_excluded_path_classes",
):
    proof[key] = source_state.get(key)
bead_id = os.environ.get("BEAD_ID", "")
ledger_path = os.environ.get("LEDGER_PATH", "")
event_log_path = os.environ.get("EVENT_LOG_PATH", "")
include_summary = os.environ.get("INCLUDE_SUMMARY") == "1"
no_write = os.environ.get("NO_WRITE") == "1"
started_at = os.environ.get("RUN_STARTED_AT") or proof.get("generated_at")

def redact(text):
    if not text:
        return text
    text = re.sub(r"\x1b\[[0-9;]*m", "", text)
    text = re.sub(r"/Users/[^/\s]+", "/Users/<redacted>", text)
    text = re.sub(r"(?i)(token|secret|password|api[_-]?key)=\S+", r"\1=<redacted>", text)
    return text

def first_error_location(text):
    if not text:
        return (None, None)
    current_diagnostic = None
    for line in text.splitlines():
        stripped = line.lstrip()
        if re.match(r"error(?:\[[^\]]+\])?:", stripped):
            current_diagnostic = "error"
        elif re.match(r"warning(?:\[[^\]]+\])?:", stripped):
            current_diagnostic = "warning"
        match = re.search(r"-->\s+([^:\s][^:]*):(\d+):\d+", line)
        if match and current_diagnostic == "error":
            return (redact(match.group(1)), int(match.group(2)))
    return (None, None)

def error_codes(text):
    if not text:
        return []
    return sorted(set(re.findall(r"\bE\d{4}\b|RCH-E\d{3}\b", text)))

def cargo_path_dependency_version_details(text):
    if not text:
        return None
    requirement = re.search(
        r"failed to select a version for the requirement `([^`=]+?)\s*=\s*\"([^\"]+)\"`",
        text,
    )
    candidates = re.search(
        r"candidate versions found which didn't match:\s*([^\n]+)",
        text,
    )
    location = re.search(r"location searched:\s*([^\n]+)", text)
    if not (requirement and candidates and location):
        return None
    candidate_versions = [
        item.strip()
        for item in candidates.group(1).split(",")
        if item.strip()
    ]
    return {
        "crate": requirement.group(1).strip(),
        "required": requirement.group(2).strip(),
        "candidate_versions": candidate_versions,
        "location_searched": redact(location.group(1).strip()),
    }

def cargo_workspace_inheritance_details(text):
    if not text:
        return None
    dependency = re.search(
        r"failed to load manifest for dependency `([^`]+)`",
        text,
    )
    manifest = re.search(
        r"failed to parse manifest at `([^`]+)`",
        text,
    )
    inherited = re.search(
        r"error inheriting `([^`]+)` from workspace root manifest's `([^`]+)`",
        text,
    )
    missing = re.search(
        r"`(workspace\.package\.[^`]+)` was not defined",
        text,
    )
    if not (inherited and missing):
        return None
    details = {
        "inherited_field": inherited.group(1).strip(),
        "workspace_field": inherited.group(2).strip(),
        "missing_workspace_field": missing.group(1).strip(),
    }
    if dependency:
        details["dependency"] = dependency.group(1).strip()
    if manifest:
        details["manifest_path"] = redact(manifest.group(1).strip())
    return details

def sync_closure_root_counts(text):
    if not text:
        return []
    counts = []
    for line in text.splitlines():
        match = re.search(
            r"Prepared dependency sync manifest for\s+(\d+)\s+roots?\b",
            line,
            flags=re.IGNORECASE,
        )
        if match:
            counts.append({
                "root_count": int(match.group(1)),
                "line": redact(line.strip()),
            })
    return counts

def remote_setup_kill_details(proof, combined_tail):
    def int_value(value, default=0):
        if isinstance(value, bool) or value is None:
            return default
        try:
            return int(value)
        except (TypeError, ValueError):
            return default

    exit_code = int_value(proof.get("exit_code"), None)
    stdout_bytes = int_value(proof.get("stdout_bytes"))
    if exit_code != 241 or stdout_bytes != 0:
        return None

    text = combined_tail or ""
    verifier_output_patterns = (
        r"\bCompiling\b",
        r"\bChecking\b",
        r"\bFinished\b",
        r"\bRunning\b",
        r"\bDoc-tests?\b",
        r"\brunning\s+\d+\s+tests?\b",
        r"\btest result:",
        r"\berror(?:\[[^\]]+\])?:",
        r"\bwarning(?:\[[^\]]+\])?:",
        r"\bcould not compile\b",
        r"\bfailed to compile\b",
    )
    if any(re.search(pattern, text, flags=re.IGNORECASE) for pattern in verifier_output_patterns):
        return None

    elapsed_ms = int_value(proof.get("elapsed_ms"))
    stderr_bytes = int_value(proof.get("stderr_bytes"))
    elapsed_seconds = round(elapsed_ms / 1000, 3)
    return {
        "schema": "ee.rch.remote_setup_kill.v1",
        "signature": "exit_241_no_verifier_stdout",
        "stage": "rch_sync_or_setup",
        "exit_code": exit_code,
        "elapsed_ms": elapsed_ms,
        "elapsed_seconds": elapsed_seconds,
        "stdout_bytes": stdout_bytes,
        "stderr_bytes": stderr_bytes,
        "worker_id": proof.get("worker_id"),
        "message": (
            f"remote killed at {elapsed_seconds:g}s with exit 241 and "
            "0 verifier stdout bytes; RCH ended before Cargo/test output, "
            "likely during rsync or dependency-sync setup"
        ),
        "next_action": (
            "inspect RCH client/worker sync setup, worker disk, and daemon "
            "timeout posture; do not treat this as source verification failure"
        ),
    }

def parse_time(value):
    if not value:
        return None
    text = str(value)
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        parsed = dt.datetime.fromisoformat(text)
    except ValueError:
        return None
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=dt.timezone.utc)
    return parsed.astimezone(dt.timezone.utc)

def format_time(value):
    return value.astimezone(dt.timezone.utc).isoformat(timespec="microseconds").replace("+00:00", "Z")

def csv_fingerprint(values):
    return [str(item) for item in values or []]

def blocker_kind_for(degraded_codes):
    selector_probe = proof.get("selector_admission_probe") if isinstance(proof, dict) else {}
    admission_blocker = (
        selector_probe.get("admission_blocker")
        if isinstance(selector_probe, dict)
        else None
    )
    if (
        isinstance(admission_blocker, dict)
        and admission_blocker.get("kind") == "active_project_exclusion"
    ):
        return "active_project_exclusion"
    if "rch_verify_cargo_workspace_inheritance_blocked" in degraded_codes:
        return "cargo_workspace_inheritance"
    if "rch_verify_cargo_path_dependency_version_blocked" in degraded_codes:
        return "cargo_path_dependency_version"
    if "rch_verify_client_daemon_version_skew" in degraded_codes:
        return "client_daemon_version_skew"
    if "rch_verify_remote_checkout_incomplete" in degraded_codes:
        return "remote_checkout_incomplete"
    if "rch_verify_worker_disk_full" in degraded_codes:
        return "worker_disk_full"
    if "rch_verify_all_workers_preflight_failed" in degraded_codes:
        return "all_workers_preflight_failed"
    if "rch_verify_worker_health_threshold_blocked" in degraded_codes:
        return "worker_health_threshold"
    if "rch_verify_remote_transport_timeout" in degraded_codes:
        return "remote_transport_timeout"
    if "rch_verify_capacity_or_timeout" in degraded_codes:
        return "capacity_or_timeout"
    if "rch_verify_topology_blocked" in degraded_codes:
        return "topology_blocked"
    if "rch_verify_local_fallback_refused" in degraded_codes:
        return "local_fallback_refused"
    return None

def parse_queue_snapshot():
    raw = os.environ.get("RCH_QUEUE_SNAPSHOT_JSON") or "null"
    try:
        snapshot = json.loads(raw)
    except Exception:
        return {}
    if not isinstance(snapshot, dict):
        return {}
    data = snapshot.get("data")
    if isinstance(data, dict):
        return data
    return snapshot

def int_or_none(value):
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, str):
        try:
            return int(value)
        except ValueError:
            return None
    return None

def active_project_build_ids_from_tail(combined_tail):
    ordered_ids = []
    seen = set()
    for pattern in (
        r"\bactive_build(?:_id)?\s*[=:]\s*(\d+)\b",
        r"\bactive build(?: id)?\s*[=:]\s*(\d+)\b",
    ):
        for match in re.finditer(pattern, combined_tail, flags=re.IGNORECASE):
            parsed = int_or_none(match.group(1))
            if parsed is not None and parsed not in seen:
                seen.add(parsed)
                ordered_ids.append(parsed)
    return ordered_ids

def active_project_exclusion_count_from_tail(combined_tail):
    for pattern in (
        r"\bactive_project_exclusion\s*[=:]\s*(\d+)\b",
        r"\bactive project exclusion\s*[=:]\s*(\d+)\b",
    ):
        match = re.search(pattern, combined_tail, flags=re.IGNORECASE)
        if match:
            return int_or_none(match.group(1))
    return None

def active_project_queue_details(combined_tail):
    tail_build_ids = active_project_build_ids_from_tail(combined_tail)
    queue_data = parse_queue_snapshot()
    details = {}
    if tail_build_ids:
        details["active_build_id"] = tail_build_ids[0]
    exclusion_count = active_project_exclusion_count_from_tail(combined_tail)
    if exclusion_count is not None:
        details["active_project_exclusion_count"] = exclusion_count

    global_numeric_fields = {
        "workers_healthy": queue_data.get("workers_healthy") if isinstance(queue_data, dict) else None,
        "workers_total": queue_data.get("workers_total") if isinstance(queue_data, dict) else None,
        "slots_available": queue_data.get("slots_available") if isinstance(queue_data, dict) else None,
        "slots_total": queue_data.get("slots_total") if isinstance(queue_data, dict) else None,
    }
    for key, value in global_numeric_fields.items():
        parsed = int_or_none(value)
        if parsed is not None:
            details[key] = parsed

    active_builds = queue_data.get("active_builds") if isinstance(queue_data, dict) else None
    if not isinstance(active_builds, list) or not active_builds:
        return details

    build = None
    if tail_build_ids:
        tail_build_id_set = set(tail_build_ids)
        build = next(
            (
                item
                for item in active_builds
                if isinstance(item, dict) and int_or_none(item.get("id")) in tail_build_id_set
            ),
            None,
        )
    else:
        build = next((item for item in active_builds if isinstance(item, dict)), None)
    if not isinstance(build, dict):
        return details

    numeric_fields = {
        "active_build_id": build.get("id"),
        "heartbeat_age_secs": build.get("heartbeat_age_secs"),
        "progress_age_secs": build.get("progress_age_secs"),
        "build_age_secs": build.get("detector_build_age_secs"),
        "slots_owned": build.get("detector_slots_owned") if build.get("detector_slots_owned") is not None else build.get("slots"),
    }
    for key, value in numeric_fields.items():
        parsed = int_or_none(value)
        if parsed is not None:
            details[key] = parsed

    command = build.get("command")
    if isinstance(command, str) and command.strip():
        details["active_command_preview"] = redact(command.strip())[:180]
        details["active_command_hash"] = "sha256:" + hashlib.sha256(command.encode("utf-8")).hexdigest()
    worker_id = build.get("worker_id")
    if isinstance(worker_id, str) and worker_id.strip():
        details["worker_id"] = worker_id.strip()

    if build.get("detector_heartbeat_stale") is True:
        worker_posture = "heartbeat_stale"
    elif build.get("detector_progress_stale") is True:
        worker_posture = "progress_stale"
    elif build.get("detector_hook_alive") is False:
        worker_posture = "hook_inactive"
    else:
        worker_posture = "active"
    details["worker_posture"] = worker_posture
    details["retry_after_hint"] = "after_active_build_completes"
    details["next_action"] = "wait_for_active_build_or_contact_owner_before_retry"
    details["owner_escalation"] = "identify_or_contact_active_build_owner_before_cancelling_or_retrying"
    return details

def selector_admission_probe(proof, degraded_codes, combined_tail):
    command_kind = proof.get("command_kind") or ""
    required_runtime = "Rust" if command_kind.startswith("cargo_") else None
    workers_reported = [str(item) for item in proof.get("configured_workers") or []]
    daemon_workers_reported = [str(item) for item in proof.get("daemon_workers") or []]
    selected_worker = proof.get("worker_id")
    lowered_tail = combined_tail.lower()
    known_blocker_active = "rch_verify_known_blocker_active" in degraded_codes
    local_fallback_refused = (
        "rch_verify_local_fallback_refused" in degraded_codes
        or "remote required; refusing local fallback" in combined_tail
    )
    active_project_match = re.search(
        r"(?im)^\s*(?:\x1b\[[0-9;]*m)*\[RCH\].*(?:active_project_exclusion\s*[=:]|active project exclusion(?:\s*[=:]|\s|$)).*$",
        combined_tail,
    )
    active_project_exclusion = (
        proof.get("exit_code") not in (None, 0)
        and not selected_worker
        and active_project_match is not None
    )
    admission_blocker = None
    if active_project_exclusion:
        evidence_line = redact(active_project_match.group(0).strip())[:320]
        admission_blocker = {
            "kind": "active_project_exclusion",
            "retry_guidance": "wait_for_active_build_or_coordinate_with_owner",
            "evidence": evidence_line,
            "retry_after_hint": "after_active_build_completes",
            "next_action": "wait_for_active_build_or_contact_owner_before_retry",
            "owner_escalation": "identify_or_contact_active_build_owner_before_cancelling_or_retrying",
        }
        admission_blocker.update(active_project_queue_details(combined_tail))
    path_warning = None
    for line in combined_tail.splitlines():
        lowered = line.lower()
        if (
            ("normaliz" in lowered or "canonical" in lowered or "alias" in lowered or "project root" in lowered)
            and ("rch" in lowered or "project" in lowered or "path" in lowered)
        ):
            path_warning = redact(line.strip())
            break

    selection_failure_reason = None
    if known_blocker_active or "rch_verify_dry_run" in degraded_codes:
        status = "not_applicable"
    elif required_runtime is None:
        status = "not_applicable"
    elif selected_worker:
        status = "selected"
    else:
        status = "selection_failed"
        if "no workers with rust installed" in lowered_tail:
            selection_failure_reason = "no_workers_with_rust_installed"
        elif "no workers passed health thresholds" in lowered_tail or "no_workers_passed_health" in lowered_tail:
            selection_failure_reason = "no_workers_passed_health"
        elif active_project_exclusion:
            selection_failure_reason = "active_project_exclusion"
        elif "rch_verify_topology_blocked" in degraded_codes or "RCH-E327" in combined_tail:
            selection_failure_reason = "topology_blocked"
        elif "rch_verify_all_workers_preflight_failed" in degraded_codes:
            selection_failure_reason = "all_workers_preflight_failed"
        elif "rch_verify_capacity_or_timeout" in degraded_codes:
            selection_failure_reason = "capacity_or_timeout"
        elif "rch_verify_not_offloaded" in degraded_codes:
            selection_failure_reason = "command_not_offloaded"
        elif "rch_verify_remote_marker_missing" in degraded_codes:
            selection_failure_reason = "remote_marker_missing"
        else:
            selection_failure_reason = "no_worker_selected"

    return {
        "schema": "ee.rch.selector_admission_probe.v1",
        "status": status,
        "required_runtime": required_runtime,
        "workers_reported": workers_reported,
        "daemon_workers_reported": daemon_workers_reported,
        "workers_reported_count": len(workers_reported),
        "daemon_workers_reported_count": len(daemon_workers_reported),
        "selected_worker": selected_worker,
        "selection_failure_reason": selection_failure_reason,
        "workers_vs_selection_contradiction": bool(
            required_runtime
            and not selected_worker
            and (workers_reported or daemon_workers_reported)
            and selection_failure_reason in {
                "no_workers_with_rust_installed",
                "no_workers_passed_health",
                "no_worker_selected",
                "remote_marker_missing",
            }
        ),
        "path_normalization_warning": path_warning,
        "remote_required": proof.get("remote_required") is True,
        "local_fallback_refused": bool(local_fallback_refused),
        "admission_blocker": admission_blocker,
    }

def remediation_guidance_for(blocker_kind):
    # Every kind carries EITHER a live bead OR an explicit unmapped_reason,
    # never both and never neither; scripts/check-rch-remediation-guidance.py
    # enforces that and plants a negative for each half. A cited bead must be
    # live, so when one closes this gate goes red.
    #
    # THAT RATCHET POINTS ONE WAY, and on 2026-10-27 it had run to completion:
    # `mapped` was 0 of 12. The reasons themselves recorded it -- nine of the
    # twelve said some variant of "the historical implementation is closed" or
    # "the former citation concerned ...", i.e. each had once been a bead and
    # had been replaced with prose when that bead closed. That is the cheapest
    # way to turn this gate green and nothing ever pushes the other way, so the
    # table decays from owners toward explanations of why there is no owner.
    # Zero citations IS legal (the checker blesses it with its own arm, and
    # intentional absence is a real answer), which is why nothing caught it.
    #
    # Four kinds have since acquired live owners that name their condition
    # exactly, so they are re-pointed below; the other eight stay unmapped and
    # two of those carry a note saying which tempting bead was declined and
    # why. Re-check this table when a cited bead closes: the repair is to
    # re-point it at the current owner, NOT to replace it with a sentence
    # explaining that the old one is gone.
    mapping = {
        "cargo_workspace_inheritance": {
            "unmapped_reason": "The historical workspace-sync implementation is closed; no current remediation owner is established for this inheritance failure.",
        },
        "cargo_path_dependency_version": {
            "unmapped_reason": "The historical workspace-sync implementation is closed; a current dependency-version mismatch needs its own manifest and pin diagnosis.",
        },
        "client_daemon_version_skew": {
            "unmapped_reason": "The historical 2.0.0-client against 1.0.64-daemon skew is closed; both are 2.1.34 as of 2026-10-15. A NEW skew is a different condition with a different owner, so read the two version strings from rch --version and rchd --version and name the pair before selecting remediation.",
        },
        # RE-POINTED 2026-10-27, not re-worded. The former reason said "the
        # historical dependency-closure implementation is closed; identify the
        # missing remote checkout" -- true when written, and the condition has
        # since acquired a live owner that names it exactly: the closure
        # preflight requires source entrypoints its own transfer layer
        # excludes, which is the RCH-E410 AppleDouble refusal CLAUDE.md
        # documents at length. A reader who follows the bead gets the whole
        # diagnosis, which is more than the one-line reason carried.
        "remote_checkout_incomplete": {
            "bead": "bd-rch-closure-ignores-transfer-rules-ihe6d",
        },
        # Former reason: "The historical fleet ENOSPC incident was resolved;
        # current disk failures need the affected worker and filesystem
        # identified." The successor incident is open and fleet-wide rather
        # than per-worker: rch gc would free ZERO bytes because the ~106 GB is
        # legitimate shared cargo cache plus co-tenants.
        "worker_disk_full": {
            "bead": "bd-fleet-disk-starved-no-verify-host-gafft",
        },
        # DELIBERATELY LEFT UNMAPPED, and the reason below is why. The obvious
        # move is to point this at the same fleet-disk bead as
        # `worker_disk_full`, because the historical incident here WAS disk
        # pressure. That is the mistake this reason already warns against: a
        # general all-worker preflight failure does not identify its cause, so
        # citing a disk bead would send every future reader to look for disk
        # pressure, which is the misattribution class CLAUDE.md records costing
        # a full rebuild (exit 137 blamed on exhaustion when it was a timeout).
        "all_workers_preflight_failed": {
            "unmapped_reason": "The historical all-worker disk-pressure incident was resolved; this general preflight failure does not identify the current cause.",
        },
        # ALSO LEFT UNMAPPED ON PURPOSE. bd-45ydu looks like a match -- a
        # worker reporting healthy at speed 75.5 while delivering ~1/100th of
        # a peer's throughput -- but it is the INVERSE condition: that box
        # passes health admission and then underperforms, whereas this kind is
        # a refusal AT the health threshold. Citing it would point a reader at
        # a throughput investigation for an admission refusal.
        "worker_health_threshold": {
            "unmapped_reason": "The former citation concerned artifact return after Cargo, not worker-health admission; no matching remediation owner is established.",
        },
        # RE-POINTED 2026-10-27. The former reason's advice -- identify the
        # failed transfer phase first -- is preserved in the bead rather than
        # dropped: bd-o7q3t is the multi-worker source-authority lock failure
        # that surfaces as "completion unconfirmed" and SSH timeouts, which is
        # the signature CLAUDE.md assigns to this exact degraded-code pair
        # ("that is bd-o7q3t / bd-s5v42 territory, not your change"). Mapped to
        # o7q3t rather than s5v42 because transport timeouts here are not
        # per-box: s5v42 is one worker failing three ways, o7q3t is the class
        # across workers, and this kind fires on the class.
        "remote_transport_timeout": {
            "bead": "bd-o7q3t",
        },
        "active_project_exclusion": {
            "unmapped_reason": "The former citation shipped blocker reporting, not a repair for exclusion; use the active-build details to coordinate with its owner.",
        },
        # RE-POINTED 2026-10-27. The former reason told the reader to inspect
        # requested slots and admission evidence, which is exactly what
        # bd-qi3qx is about and documents in full: rch enqueues a job no worker
        # can host (-j 16 against a maximum total_slots of 10) and then reports
        # it queued indefinitely rather than naming the arithmetic. That is the
        # reporting defect behind most exit-103 and exit-124 readings on this
        # fleet, so a reader who follows the bead learns to cap -j instead of
        # waiting for capacity that cannot arrive.
        "capacity_or_timeout": {
            "bead": "bd-qi3qx",
        },
        "topology_blocked": {
            "unmapped_reason": "The historical outer-workspace isolation implementation is closed; match the current canonical-root or workspace error before selecting remediation.",
        },
        "local_fallback_refused": {
            "unmapped_reason": "Refusing local fallback preserves remote-only policy; the upstream refusal, not this shared consequence, determines remediation.",
        },
    }
    # The contract checker requires an explicit entry for every emitted kind.
    # An older cache can contain an unknown kind; never invent a bead for it.
    return mapping.get(blocker_kind, {
        "unmapped_reason": "This blocker kind is not recognized by the current verifier; inspect its recorded diagnostics before selecting remediation.",
    })

def attach_remediation_guidance(entry):
    guidance = remediation_guidance_for(entry.get("blocker_kind"))
    entry["remediation_bead"] = guidance.get("bead")
    entry["remediation_bead_status"] = "mapped" if guidance.get("bead") else "unmapped"
    entry["remediation_reason"] = guidance.get("unmapped_reason")
    return entry

def known_blocker_entry(blocker_kind, degraded_codes, command_hash):
    source_state_hash = (
        proof.get("source_bundle_hash")
        or proof.get("source_manifest_hash")
        or proof.get("dirty_status_hash")
    )
    runtime = proof.get("rch_runtime") or {}
    details = proof.get("cargo_workspace_inheritance") or proof.get("cargo_path_dependency_version") or {}
    selector_probe = proof.get("selector_admission_probe") if isinstance(proof, dict) else {}
    admission_blocker = (
        selector_probe.get("admission_blocker")
        if isinstance(selector_probe, dict)
        else None
    )
    active_project_details = {}
    if blocker_kind == "active_project_exclusion" and isinstance(admission_blocker, dict):
        for key in (
            "active_project_exclusion_count",
            "active_build_id",
            "active_command_preview",
            "active_command_hash",
            "worker_id",
            "worker_posture",
            "heartbeat_age_secs",
            "progress_age_secs",
            "build_age_secs",
            "slots_owned",
            "workers_healthy",
            "workers_total",
            "slots_available",
            "slots_total",
            "retry_after_hint",
            "next_action",
            "owner_escalation",
        ):
            value = admission_blocker.get(key)
            if value is not None:
                active_project_details[key] = value
    active_project_fingerprint = {}
    for key in (
        "active_build_id",
        "active_command_hash",
        "worker_id",
        "worker_posture",
    ):
        value = active_project_details.get(key)
        if value is not None:
            active_project_fingerprint[key] = value
    remote_timeout_fingerprint = (
        os.environ.get("REMOTE_TIMEOUT_FINGERPRINT_VALUE")
        or "build:unset,test:unset"
    )
    normalized_argv_hash = "sha256:" + hashlib.sha256(
        json.dumps(proof.get("command") or [], separators=(",", ":")).encode("utf-8")
    ).hexdigest()
    runtime_fingerprint = {
        "client_compat": runtime.get("client_compat"),
        "daemon_compat": runtime.get("daemon_compat"),
        "status": runtime.get("status"),
    }
    fingerprint_inputs = {
        "blocker_kind": blocker_kind,
        "degraded_codes": sorted(
            code
            for code in degraded_codes
            if code != "rch_verify_remote_command_failed"
        ),
        "source_state_hash": source_state_hash,
        "source_manifest_hash": proof.get("source_manifest_hash"),
        "verifier_source_mode": proof.get("verification_attribution"),
        "command_kind": proof.get("command_kind"),
        "command_hash": command_hash,
        "normalized_argv_hash": normalized_argv_hash,
        "requested_workers": csv_fingerprint(proof.get("requested_workers")),
        "configured_workers": csv_fingerprint(proof.get("configured_workers")),
        "remote_timeout_fingerprint": remote_timeout_fingerprint,
        "runtime_fingerprint": runtime_fingerprint,
        "dependency": details.get("dependency") or details.get("crate"),
        "manifest_path": details.get("manifest_path") or details.get("location_searched"),
        "active_project_exclusion": active_project_fingerprint or None,
    }
    fingerprint_payload = json.dumps(fingerprint_inputs, sort_keys=True, separators=(",", ":"))
    now = parse_time(proof.get("generated_at")) or dt.datetime.now(dt.timezone.utc)
    try:
        ttl_seconds = int(os.environ.get("KNOWN_BLOCKER_TTL_SECONDS") or "21600")
    except ValueError:
        ttl_seconds = 21600
    if ttl_seconds < 60:
        ttl_seconds = 60
    guidance = remediation_guidance_for(blocker_kind)
    shared_consequence = bool(
        blocker_kind == "local_fallback_refused"
        or "shared consequence" in str(guidance.get("unmapped_reason") or "").lower()
    )
    combined_tail_text = "\n".join(
        str(proof.get(key) or "") for key in ("stderr_tail", "stdout_tail")
    )
    retryable = bool(
        re.search(
            r"(?i)(?:-\s*retryable\b|will retry on another worker if available)",
            combined_tail_text,
        )
    )
    expires_at = (
        now
        if (retryable or shared_consequence)
        else now + dt.timedelta(seconds=ttl_seconds)
    )
    entry = {
        "schema": "ee.rch.known_blocker.v1",
        "blocker_fingerprint": "sha256:" + hashlib.sha256(fingerprint_payload.encode("utf-8")).hexdigest(),
        "blocker_kind": blocker_kind,
        "degraded_codes": sorted(dict.fromkeys(degraded_codes)),
        "source_state_hash": source_state_hash,
        "source_manifest_hash": proof.get("source_manifest_hash"),
        "verifier_source_mode": proof.get("verification_attribution"),
        "command_kind": proof.get("command_kind"),
        "command_hash": command_hash,
        "normalized_argv_hash": normalized_argv_hash,
        "requested_workers": csv_fingerprint(proof.get("requested_workers")),
        "configured_workers": csv_fingerprint(proof.get("configured_workers")),
        "remote_timeout_fingerprint": remote_timeout_fingerprint,
        "runtime_fingerprint": runtime_fingerprint,
        "dependency": details.get("dependency") or details.get("crate"),
        "manifest_path": details.get("manifest_path") or details.get("location_searched"),
        "first_seen": format_time(now),
        "last_seen": format_time(now),
        "expires_at": format_time(expires_at),
        "retry_after": format_time(expires_at),
        "override_used": False,
        "retryable": retryable,
        "shared_consequence": shared_consequence,
    }
    if active_project_details:
        entry["active_project_exclusion"] = active_project_details
    return attach_remediation_guidance(entry)

def persist_known_blocker(entry):
    if os.environ.get("KNOWN_BLOCKER_ENABLED") != "1":
        return entry
    if os.environ.get("NO_WRITE") == "1":
        entry = dict(entry)
        entry["write_suppressed"] = True
        return entry
    if entry.get("retryable") is True or entry.get("shared_consequence") is True:
        entry = dict(entry)
        entry["write_suppressed"] = True
        entry["non_gating_reason"] = (
            "retryable_upstream_condition"
            if entry.get("retryable") is True
            else "shared_consequence_not_root_cause"
        )
        return entry
    if os.environ.get("KNOWN_BLOCKER_FAKE_OUTPUT_PRESENT") and not os.environ.get("KNOWN_BLOCKER_STORE_EXPLICIT"):
        return entry
    store_path = os.environ.get("KNOWN_BLOCKER_STORE_PATH") or ""
    if not store_path:
        return entry
    path = Path(store_path)
    now = parse_time(entry.get("last_seen")) or dt.datetime.now(dt.timezone.utc)
    try:
        max_entries = int(os.environ.get("KNOWN_BLOCKER_MAX_ENTRIES") or "128")
    except ValueError:
        max_entries = 128
    if max_entries < 1:
        max_entries = 1
    records = []
    if path.exists():
        try:
            for line in path.read_text(encoding="utf-8").splitlines():
                if not line.strip():
                    continue
                try:
                    record = json.loads(line)
                except Exception:
                    continue
                expires_at = parse_time(record.get("expires_at"))
                if expires_at is not None and expires_at > now:
                    records.append(record)
        except OSError:
            return entry
    merged = []
    prior_first_seen = None
    for record in records:
        if record.get("blocker_fingerprint") == entry.get("blocker_fingerprint"):
            prior_first_seen = record.get("first_seen") or prior_first_seen
            continue
        merged.append(record)
    if prior_first_seen:
        entry = dict(entry)
        entry["first_seen"] = prior_first_seen
    merged.append(entry)
    merged.sort(key=lambda item: item.get("last_seen") or item.get("first_seen") or "")
    merged = merged[-max_entries:]
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            "".join(json.dumps(record, sort_keys=True, separators=(",", ":")) + "\n" for record in merged),
            encoding="utf-8",
        )
    except OSError as error:
        entry = dict(entry)
        entry["write_error"] = redact(str(error))
    return entry

def proof_broker_run_id(command_hash, completed_at):
    payload = f"{command_hash}\0{completed_at or ''}"
    return "vrun_" + hashlib.sha256(payload.encode("utf-8")).hexdigest()[:24]

def proof_broker_row_id(fingerprint_id, run_id):
    payload = f"{fingerprint_id or ''}\0{run_id or ''}"
    return "prow_" + hashlib.sha256(payload.encode("utf-8")).hexdigest()[:24]

def persist_proof_broker_ledger(proof, status, command_hash):
    proof_broker = proof.get("proof_broker")
    if not isinstance(proof_broker, dict) or proof_broker.get("dispatchAttempted") is not True:
        return
    ledger_path = os.environ.get("PROOF_BROKER_LEDGER_PATH") or ""
    if not ledger_path:
        return
    fingerprint = proof_broker.get("fingerprint")
    if not isinstance(fingerprint, dict) or not fingerprint.get("fingerprintId"):
        proof_broker["ledgerWrite"] = {
            "status": "skipped",
            "reason": "proof broker admission response did not include a fingerprint",
        }
        return
    exit_code = proof.get("exit_code")
    reusable = exit_code == 0 and status == "remote_pass"
    retryable = status in {"rch_environment_failure", "capacity_or_timeout"}
    if reusable:
        state = "completed"
        admission = {
            "verdict": "reuse_existing",
            "reasonCodes": ["completed_remote_proof"],
            "nextAction": "cite_existing_proof",
        }
    elif retryable:
        state = "rejected"
        admission = {
            "verdict": "dispatch_allowed",
            "reasonCodes": [f"retryable_{status}"],
            "nextAction": "rerun_single_remote_proof",
        }
    else:
        state = "rejected"
        missing_attestation = status == "pass_without_remote_marker"
        reason = "remote_attestation_missing" if missing_attestation else "remote_proof_failed"
        admission = {
            "verdict": "proof_unusable",
            "reasonCodes": [reason],
            "nextAction": (
                "rerun_with_authoritative_remote_attestation"
                if missing_attestation
                else "inspect_failure_before_rerun"
            ),
        }
    run_id = proof_broker_run_id(command_hash, proof.get("generated_at"))
    admission["reuseRunId"] = run_id if reusable else None
    admission["waitOwner"] = None
    row = {
        "schema": "ee.proof_broker.v1",
        "rowId": proof_broker_row_id(fingerprint.get("fingerprintId"), run_id),
        "fingerprint": fingerprint,
        "state": state,
        "admission": admission,
        "runId": run_id,
        "owner": None,
        "createdAt": proof.get("generated_at"),
        "startedAt": started_at,
        "completedAt": proof.get("generated_at"),
        "expiresAt": None,
        "sourceStateValidUntil": None,
        "invalidationReasons": proof.get("source_state_degraded_codes") or [],
        "evidenceRefs": [
            {
                "kind": "rch_verify",
                "id": proof.get("generated_at") or run_id,
                "contentHash": "sha256:" + hashlib.sha256(
                    json.dumps(
                        {
                            "command_hash": command_hash,
                            "status": status,
                            "exit_code": exit_code,
                            "worker_id": proof.get("worker_id"),
                            "completed_at": proof.get("generated_at"),
                        },
                        sort_keys=True,
                        separators=(",", ":"),
                    ).encode("utf-8")
                ).hexdigest(),
                "redacted": True,
            }
        ],
        "rawOutputIncluded": False,
    }
    path = Path(ledger_path)
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        lock_path = path.with_name(path.name + ".lock")
        with lock_path.open("a+", encoding="utf-8") as lock_handle:
            fcntl.flock(lock_handle.fileno(), fcntl.LOCK_EX)
            if path.exists():
                existing = json.loads(path.read_text(encoding="utf-8") or "[]")
            else:
                existing = []
            if not isinstance(existing, list):
                raise ValueError("proof broker ledger root must be a JSON array")
            fingerprint_id = fingerprint.get("fingerprintId")
            fingerprint_shape = {
                key: value for key, value in fingerprint.items() if key != "fingerprintId"
            }
            prior = next((item for item in existing if isinstance(item, dict) and (
                (item.get("fingerprint") or {}).get("fingerprintId") == fingerprint_id
                or {
                    key: value
                    for key, value in (item.get("fingerprint") or {}).items()
                    if key != "fingerprintId"
                } == fingerprint_shape
            )), None)
            if isinstance(prior, dict):
                row["owner"] = prior.get("owner")
                row["createdAt"] = prior.get("createdAt") or row["createdAt"]
            records = [
                item
                for item in existing
                if not (
                    isinstance(item, dict)
                    and (
                        (item.get("fingerprint") or {}).get("fingerprintId") == fingerprint_id
                        or {
                            key: value
                            for key, value in (item.get("fingerprint") or {}).items()
                            if key != "fingerprintId"
                        } == fingerprint_shape
                    )
                )
            ]
            records.append(row)
            temporary = path.with_name(path.name + f".tmp.{os.getpid()}")
            with temporary.open("w", encoding="utf-8") as handle:
                json.dump(records, handle, sort_keys=True, separators=(",", ":"))
                handle.write("\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary, path)
    except OSError as error:
        proof_broker["ledgerWrite"] = {"status": "failed", "message": redact(str(error))}
    except Exception as error:
        proof_broker["ledgerWrite"] = {"status": "failed", "message": redact(str(error))}
    else:
        proof_broker["ledgerWrite"] = {
            "status": "updated",
            "state": row["state"],
            "rowId": row["rowId"],
            "runId": run_id,
            "noWriteScope": "verifier_ledger_only" if no_write else None,
        }

raw_stdout_tail = proof.get("stdout_tail") or ""
raw_stderr_tail = proof.get("stderr_tail") or ""
combined_tail = "\n".join(part for part in [raw_stdout_tail, raw_stderr_tail] if part)
explicit_capacity_match = re.search(
    r"(?im)^\s*(?:\x1b\[[0-9;]*m)*\[RCH\]\s+local\s+\(no admissible workers:[^)]*(?:critical_pressure|insufficient_slots)\s*=.*$",
    combined_tail,
)
explicit_capacity_refusal = bool(
    explicit_capacity_match
    and not re.search(
        r"active_project_exclusion\s*[=:]|active project exclusion(?:\s*[=:]|\s|$)",
        explicit_capacity_match.group(0),
        re.IGNORECASE,
    )
)
proof["stdout_tail"] = redact(raw_stdout_tail)
proof["stderr_tail"] = redact(raw_stderr_tail)
first_error_file, first_error_line = first_error_location(combined_tail)
codes = error_codes(combined_tail)
cargo_workspace_inheritance = cargo_workspace_inheritance_details(combined_tail)
cargo_path_dependency_version = cargo_path_dependency_version_details(combined_tail)
sync_closure_counts = sync_closure_root_counts(combined_tail)
if cargo_workspace_inheritance:
    proof["cargo_workspace_inheritance"] = cargo_workspace_inheritance
if cargo_path_dependency_version:
    proof["cargo_path_dependency_version"] = cargo_path_dependency_version
if sync_closure_counts:
    proof["sync_closure"] = {
        "source": "rch_transcript",
        "last_root_count": sync_closure_counts[-1]["root_count"],
        "root_counts": sync_closure_counts,
    }

exit_code = proof.get("exit_code")
degraded = list(proof.get("degraded_codes") or [])
remote_setup_kill = remote_setup_kill_details(proof, combined_tail)
if remote_setup_kill:
    proof["remote_setup_kill"] = remote_setup_kill
    for code in (
        "rch_verify_remote_command_failed",
        "rch_verify_remote_transport_timeout",
        "rch_verify_capacity_or_timeout",
    ):
        if code not in degraded:
            degraded.append(code)
    proof["degraded_codes"] = degraded
proof_broker = proof.get("proof_broker") if isinstance(proof.get("proof_broker"), dict) else {}
source_state_degraded = list(proof.get("source_state_degraded_codes") or [])
source_state_code_set = set(source_state_degraded)
local_cargo_processes = proof.get("local_cargo_processes") or {}
try:
    local_cargo_process_count = int(local_cargo_processes.get("count") or 0)
except (TypeError, ValueError):
    local_cargo_process_count = 0
detected_local_builds = []
for field in ("detectedLocalBuilds", "processes"):
    rows = local_cargo_processes.get(field)
    if isinstance(rows, list):
        detected_local_builds.extend(item for item in rows if isinstance(item, dict))
known_local_cargo_policy_statuses = {
    "editor_tooling_informational",
    "local_cargo_disallowed",
    "local_cargo_read_only_lock_holder",
    "local_rust_tool_disallowed",
    "unkillable_stale_informational",
}
unknown_local_cargo_policy_statuses = sorted({
    str(item.get("policyStatus") or "")
    for item in detected_local_builds
    if isinstance(item, dict)
    and str(item.get("policyStatus") or "") not in known_local_cargo_policy_statuses
})
if local_cargo_process_count > 0 and "rch_verify_local_cargo_processes_present" not in degraded:
    degraded.append("rch_verify_local_cargo_processes_present")
    proof["degraded_codes"] = degraded
if (
    unknown_local_cargo_policy_statuses
    and "rch_verify_local_cargo_process_policy_unknown" not in degraded
):
    degraded.append("rch_verify_local_cargo_process_policy_unknown")
    proof["degraded_codes"] = degraded

worker_state_code_set = {
    "rch_verify_known_blocker_active",
    "rch_verify_capacity_or_timeout",
    "rch_verify_local_fallback_refused",
    "rch_verify_not_offloaded",
    "rch_verify_remote_checkout_incomplete",
    "rch_verify_remote_marker_missing",
    "rch_verify_retry_after_worker_disk_full",
    "rch_verify_topology_blocked",
    "rch_verify_all_workers_preflight_failed",
    "rch_verify_worker_health_threshold_blocked",
    "rch_verify_remote_transport_timeout",
    "rch_verify_worker_disk_full",
    "rch_verify_worker_filter_ignored",
    "rch_verify_worker_quarantine_ignored",
    "rch_verify_cargo_workspace_inheritance_blocked",
    "rch_verify_cargo_path_dependency_version_blocked",
    "rch_verify_client_daemon_version_skew",
}
worker_state_degraded = [
    code
    for code in degraded
    if code in worker_state_code_set and code not in source_state_code_set
]
proof["selector_admission_probe"] = selector_admission_probe(proof, degraded, combined_tail)
proof_broker_bypassed = "rch_verify_proof_broker_bypassed" in degraded
proof_broker_refusal_codes = set()
if not proof_broker_bypassed:
    proof_broker_refusal_codes = {
        code
        for code in degraded
        if code.startswith("rch_verify_proof_broker_")
        and code not in {
            "rch_verify_proof_broker_reuse_existing",
            "rch_verify_proof_broker_bypassed",
            "rch_verify_proof_broker_source_state_mismatch",
        }
    }

# bd-success-shaped-signal-on-failure-l3pa4. These two branches replace a
# single `if proof.get("success") is not True: status = "refused"`.
#
# That test used to catch ONLY the four argument refusals, because every other
# refusal path emitted success=true. Now that `success` is computed, thirteen
# more paths report false, and leaving the old test first would short-circuit
# all of them to a generic "refused" -- destroying rch_environment_failure,
# source_state_refused, build_admission_refused and the rest. The specific
# classifications below are the diagnostic value of this receipt.
#
# So the split is keyed on `verdict`, and every downstream status is preserved
# exactly: abstentions become dry_run, no-exit-code refusals become refused,
# and a failed run with a real exit code falls through to be classified on its
# degraded codes as before.
if proof.get("verdict") == "abstained":
    status = "dry_run"
elif proof.get("verdict") == "failed" and exit_code is None:
    status = "refused"
elif "rch_verify_known_blocker_active" in degraded:
    status = "known_blocker_refused"
    proof["verification_attribution"] = "not_run_known_blocker"
elif "rch_verify_proof_broker_reuse_existing" in degraded:
    status = "proof_broker_reuse"
    proof["verification_attribution"] = "not_run_proof_broker_reuse"
elif proof_broker_refusal_codes:
    status = "proof_broker_refused"
    proof["verification_attribution"] = "not_run_proof_broker_refused"
elif exit_code is None:
    status = "dry_run"
elif exit_code == 0 and proof.get("worker_id"):
    status = "remote_pass"
elif exit_code == 0:
    status = "pass_without_remote_marker"
elif "rch_verify_committed_tree_unsupported" in degraded:
    status = "committed_tree_unsupported"
elif (
    "rch_verify_build_admission_denied" in degraded
    # Grouped with the denial rather than given its own word: both mean build
    # admission did not permit this run, and both stop it before remote Cargo.
    # Unmapped, this code fell through to `rch_environment_failure`, which named
    # the REMOTE as the cause of a refusal taken locally before dispatch -- the
    # reader would have gone looking at workers for a verdict the wrapper made.
    or "rch_verify_pinned_build_admission_verdict_required" in degraded
):
    status = "build_admission_refused"
elif (
    "rch_verify_dirty_tree_refused" in degraded
    # Grouped with the dirty-tree refusal for the same reason the build-admission
    # pair above is grouped: this is a refusal to materialize the source AT ALL,
    # taken locally before any export exists. Unmapped it fell through to
    # `remote_failure`, which is the misattribution that comment warns about in
    # its worst form -- a reader following CLAUDE.md's "read `status` first" would
    # have read a filesystem misconfiguration on this Mac as a failing test on a
    # worker. It must also stay OUT of `rch_environment_failure`, which this file
    # marks retryable: no worker can satisfy an AppleDouble-bearing closure, so a
    # retry is guaranteed waste.
    or "rch_verify_committed_tree_base_appledouble_shim" in degraded
    or any(code.startswith("rch_verify_franken_stack_") for code in degraded)
):
    status = "source_state_refused"
elif explicit_capacity_refusal and "rch_verify_capacity_or_timeout" in degraded:
    status = "capacity_or_timeout"
elif (
    "rch_verify_topology_blocked" in degraded
    or "rch_verify_cargo_workspace_inheritance_blocked" in degraded
    or "rch_verify_cargo_path_dependency_version_blocked" in degraded
    or "rch_verify_cargo_config_provenance_blocked" in degraded
    or "rch_verify_client_daemon_version_skew" in degraded
    or "rch_verify_local_fallback_refused" in degraded
    or "rch_verify_all_workers_preflight_failed" in degraded
    or "rch_verify_worker_health_threshold_blocked" in degraded
    or "rch_verify_remote_transport_timeout" in degraded
    or "rch_verify_worker_disk_full" in degraded
    or "rch_verify_worker_quarantine_ignored" in degraded
    or "rch_verify_worker_filter_ignored" in degraded
    or "rch_verify_remote_checkout_incomplete" in degraded
):
    status = "rch_environment_failure"
elif "rch_verify_capacity_or_timeout" in degraded:
    status = "capacity_or_timeout"
else:
    status = "remote_failure"

command_text = proof.get("command_text", "")
command_hash = hashlib.sha256(command_text.encode("utf-8")).hexdigest()
proof["status"] = status
proof["command_hash"] = command_hash
proof["started_at"] = started_at
proof["completed_at"] = proof.get("generated_at")
proof["first_error_file"] = first_error_file
proof["first_error_line"] = first_error_line
proof["error_codes"] = codes
proof["worker_state_degraded_codes"] = worker_state_degraded
if bead_id:
    proof["bead_id"] = bead_id
build_admission = proof.get("build_admission") or {}

if proof.get("known_blocker") in (None, "null"):
    proof["known_blocker"] = None
known_blocker = proof.get("known_blocker")
if isinstance(known_blocker, dict):
    # Cached failures retain their evidence and expiry, but guidance uses the
    # current table so an old cache cannot resurrect a retired citation.
    attach_remediation_guidance(known_blocker)
if status == "rch_environment_failure" and not isinstance(known_blocker, dict):
    blocker_kind = blocker_kind_for(degraded)
    if blocker_kind:
        proof["known_blocker"] = persist_known_blocker(
            known_blocker_entry(blocker_kind, degraded, command_hash)
        )
persist_proof_broker_ledger(proof, status, command_hash)

summary_lines = [
    f"RCH verifier `{command_text}` => `{status}`.",
    f"- command_kind: `{proof.get('command_kind')}`",
    f"- verification_attribution: `{proof.get('verification_attribution')}`",
    f"- git_head: `{proof.get('git_head') or 'unknown'}`",
    f"- git_tree: `{proof.get('git_tree') or 'unknown'}`",
    f"- dirty_status_hash: `{proof.get('dirty_status_hash') or 'unknown'}`",
    f"- source_materialization: `{proof.get('source_materialization') or 'unknown'}`",
    f"- remote_source_materialized: `{str(bool(proof.get('remote_source_materialized'))).lower()}`",
    f"- remote_env: `{', '.join(proof.get('remote_env') or []) or 'none'}`",
    f"- remote_required: `{str(proof.get('remote_required')).lower()}`",
    f"- would_offload: `{str(proof.get('would_offload')).lower()}`",
    f"- worker_id: `{proof.get('worker_id') or 'unknown'}`",
    f"- exit_code: `{exit_code if exit_code is not None else 'not_run'}`",
    f"- elapsed_ms: `{proof.get('elapsed_ms')}`",
    f"- command_hash: `{command_hash}`",
]
cargo_config_provenance = proof.get("cargo_config_provenance") or {}
if cargo_config_provenance.get("status") not in (None, "not_computed"):
    summary_lines.append(
        f"- cargo_config_provenance: `{cargo_config_provenance.get('status')}`"
        f" source_attested=`{str(bool(cargo_config_provenance.get('source_attested'))).lower()}`"
        f" command_locked=`{str(bool(cargo_config_provenance.get('command_locked'))).lower()}`"
        f" blocking_sources=`{len(cargo_config_provenance.get('blocking_sources') or [])}`"
        f" provenance_hash=`{cargo_config_provenance.get('provenance_hash') or 'unknown'}`"
    )
franken_stack = proof.get("franken_stack") or {}
if franken_stack.get("status") not in (None, "not_computed", "not_applicable"):
    pinned_bundle_cache = franken_stack.get("bundle_cache") or {}
    summary_lines.append(
        f"- franken_stack: `{franken_stack.get('status')}`"
        f" mode=`{franken_stack.get('mode') or 'unknown'}`"
        f" remote_source_verified=`{str(bool(franken_stack.get('remote_source_verified'))).lower()}`"
        f" repositories=`{len(franken_stack.get('repositories') or [])}`"
        f" manifest_hash=`{franken_stack.get('manifest_hash') or 'unknown'}`"
        f" bundle_cache=`{pinned_bundle_cache.get('status') or 'none'}`"
        f" bundle_content_hash=`{pinned_bundle_cache.get('content_hash') or 'none'}`"
    )
if build_admission.get("status") not in (None, "not_run"):
    admitted = build_admission.get("admitted")
    if isinstance(admitted, bool):
        admitted = str(admitted).lower()
    elif admitted is None:
        admitted = "unknown"
    summary_lines.append(
        f"- build_admission: `{build_admission.get('status')}`"
        f" admitted=`{admitted}`"
    )
if proof_broker:
    summary_lines.append(
        f"- proof_broker: `{proof_broker.get('verdict') or proof_broker.get('status') or 'unknown'}`"
        f" dispatch_attempted=`{str(bool(proof_broker.get('dispatchAttempted'))).lower()}`"
        f" remote_cargo_launched=`{str(bool(proof_broker.get('remoteCargoLaunched'))).lower()}`"
        f" next_action=`{proof_broker.get('nextAction') or 'unknown'}`"
    )
runtime = proof.get("rch_runtime") or {}
if runtime.get("status") not in (None, "not_checked"):
    summary_lines.append(
        f"- rch_runtime: `{runtime.get('status')}`"
        f" client=`{runtime.get('client_version') or 'unknown'}`"
        f" daemon=`{runtime.get('daemon_version') or 'unknown'}`"
    )
remote_setup_kill = proof.get("remote_setup_kill") or {}
if isinstance(remote_setup_kill, dict) and remote_setup_kill.get("signature"):
    summary_lines.append(
        f"- remote_setup_kill: `{remote_setup_kill.get('signature')}`"
        f" stage=`{remote_setup_kill.get('stage') or 'unknown'}`"
        f" elapsed_s=`{remote_setup_kill.get('elapsed_seconds')}`"
        f" stdout_bytes=`{remote_setup_kill.get('stdout_bytes')}`"
        f" stderr_bytes=`{remote_setup_kill.get('stderr_bytes')}`"
        f" next_action=`{remote_setup_kill.get('next_action') or 'unknown'}`"
    )
local_cargo_status = local_cargo_processes.get("status")
if local_cargo_status not in (None, "not_run"):
    local_cargo_lock_count = sum(
        1
        for process in local_cargo_processes.get("processes") or []
        if process.get("packageCacheLockHeld") is True
        or process.get("packageCacheLockState") == "held"
    )
    summary_lines.append(
        f"- local_cargo_processes: `{local_cargo_status}`"
        f" count=`{local_cargo_process_count}`"
        f" package_cache_locks=`{local_cargo_lock_count}`"
    )
for key in ("requested_workers", "configured_workers", "daemon_workers"):
    workers = proof.get(key) or []
    if workers:
        summary_lines.append(f"- {key}: `{', '.join(workers)}`")
selector_probe = proof.get("selector_admission_probe") or {}
if selector_probe.get("status") not in (None, "not_applicable"):
    summary_lines.append(
        f"- selector_admission: `{selector_probe.get('status')}`"
        f" required_runtime=`{selector_probe.get('required_runtime') or 'none'}`"
        f" selected_worker=`{selector_probe.get('selected_worker') or 'none'}`"
        f" failure_reason=`{selector_probe.get('selection_failure_reason') or 'none'}`"
        f" local_fallback_refused=`{str(bool(selector_probe.get('local_fallback_refused'))).lower()}`"
    )
    admission_blocker = selector_probe.get("admission_blocker") or {}
    if isinstance(admission_blocker, dict) and admission_blocker.get("kind"):
        detail_parts = [
            f"retry_guidance=`{admission_blocker.get('retry_guidance') or 'unknown'}`",
        ]
        for field in (
            "active_project_exclusion_count",
            "active_build_id",
            "worker_id",
            "worker_posture",
            "heartbeat_age_secs",
            "progress_age_secs",
            "next_action",
        ):
            value = admission_blocker.get(field)
            if value is not None:
                detail_parts.append(f"{field}=`{value}`")
        summary_lines.append(
            f"- selector_blocker: `{admission_blocker.get('kind')}` "
            + " ".join(detail_parts)
        )
if bead_id:
    summary_lines.insert(1, f"- bead_id: `{bead_id}`")
if first_error_file:
    summary_lines.append(f"- first_error: `{first_error_file}:{first_error_line}`")
if codes:
    summary_lines.append("- error_codes: `" + "`, `".join(codes) + "`")
if degraded:
    summary_lines.append("- degraded_codes: `" + "`, `".join(degraded) + "`")
else:
    summary_lines.append("- degraded_codes: none")
if source_state_degraded:
    summary_lines.append("- source_state_degraded_codes: `" + "`, `".join(source_state_degraded) + "`")
if worker_state_degraded:
    summary_lines.append("- worker_state_degraded_codes: `" + "`, `".join(worker_state_degraded) + "`")
if proof.get("requested_treeish"):
    summary_lines.append(f"- requested_treeish: `{proof.get('requested_treeish')}`")
if proof.get("source_manifest_hash"):
    summary_lines.append(f"- source_manifest_hash: `{proof.get('source_manifest_hash')}`")
if proof.get("dependency_manifest_hash"):
    summary_lines.append(
        f"- dependency_manifest_hash: `{proof.get('dependency_manifest_hash')}`"
    )
if proof.get("source_bundle_hash"):
    summary_lines.append(f"- source_bundle_hash: `{proof.get('source_bundle_hash')}`")
known_blocker = proof.get("known_blocker") or {}
if isinstance(known_blocker, dict) and known_blocker.get("blocker_fingerprint"):
    summary_lines.append(f"- known_blocker: `{known_blocker.get('blocker_fingerprint')}`")
    summary_lines.append(f"- remediation_bead: `{known_blocker.get('remediation_bead') or 'none'}`")
    summary_lines.append(f"- remediation_bead_status: `{known_blocker.get('remediation_bead_status')}`")
    if known_blocker.get("remediation_reason"):
        summary_lines.append(f"- remediation_reason: {known_blocker['remediation_reason']}")
    summary_lines.append(f"- retry_after: `{known_blocker.get('retry_after') or 'unknown'}`")
    summary_lines.append(f"- known_blocker_override_used: `{str(bool(known_blocker.get('override_used'))).lower()}`")
    active_project = known_blocker.get("active_project_exclusion") or {}
    if (
        known_blocker.get("blocker_kind") == "active_project_exclusion"
        and isinstance(active_project, dict)
    ):
        detail_parts = []
        for field in (
            "active_project_exclusion_count",
            "active_build_id",
            "worker_id",
            "worker_posture",
            "progress_age_secs",
            "next_action",
        ):
            value = active_project.get(field)
            if value is not None:
                detail_parts.append(f"{field}=`{value}`")
        summary_lines.append(
            "- known_blocker_selector: `active_project_exclusion`"
            + (" " + " ".join(detail_parts) if detail_parts else "")
        )
summary = "\n".join(summary_lines)

if include_summary:
    proof["summary_markdown"] = summary

if ledger_path:
    proof["ledger_path"] = ledger_path
    if no_write:
        proof.setdefault("degraded_codes", []).append("rch_verify_ledger_write_suppressed")
    else:
        row = {
            "schema": "ee.rch.verify.ledger.v1",
            "verifier_id": proof.get("generated_at"),
            "bead_id": bead_id or None,
            "command": proof.get("command"),
            "command_text": proof.get("command_text"),
            "command_hash": command_hash,
            "command_kind": proof.get("command_kind"),
            "remote_env": proof.get("remote_env") or [],
            "started_at": started_at,
            "completed_at": proof.get("generated_at"),
            "elapsed_ms": proof.get("elapsed_ms"),
            "worker_id": proof.get("worker_id"),
            "remote_project_root": proof.get("remote_project_root"),
            "remote_target_dir": proof.get("remote_target_dir"),
            "rch_location": "explicit_rch_exec",
            "exit_code": proof.get("exit_code"),
            "status": status,
            "first_error_file": first_error_file,
            "first_error_line": first_error_line,
            "stdout_tail": proof.get("stdout_tail"),
            "stderr_tail": proof.get("stderr_tail"),
            "transcript_path": None,
            "degraded_codes": proof.get("degraded_codes") or [],
            "source_state_degraded_codes": proof.get("source_state_degraded_codes") or [],
            "worker_state_degraded_codes": proof.get("worker_state_degraded_codes") or [],
            "cargo_config_provenance": proof.get("cargo_config_provenance"),
            "franken_stack": proof.get("franken_stack"),
            "known_blocker": proof.get("known_blocker"),
            "proof_broker": proof.get("proof_broker"),
            "error_codes": codes,
            "summary_markdown": summary,
        }
        path = Path(ledger_path)
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(row, sort_keys=True, separators=(",", ":")) + "\n")

proof_json = json.dumps(proof, sort_keys=True, separators=(",", ":"))

if event_log_path:
    fake_invocation_count = 0
    fake_invocations_path = os.environ.get("FAKE_RCH_INVOCATIONS", "")
    if fake_invocations_path:
        fake_path = Path(fake_invocations_path)
        if fake_path.exists():
            fake_invocation_count = sum(
                1
                for line in fake_path.read_text(encoding="utf-8").splitlines()
                if "exec --" in line
            )

    def artifact_path(kind):
        for artifact in proof.get("artifacts") or []:
            if artifact.get("kind") == kind:
                return artifact.get("path")
        return None

    event = {
        "schema": "ee.test_event.v1",
        "ts": proof.get("generated_at"),
        "test_id": bead_id or "rch_verify",
        "kind": "command_end",
        "command": "scripts/rch_verify.sh",
        "args": proof.get("command") or [],
        "stdout_hash": "sha256:" + hashlib.sha256(proof_json.encode("utf-8")).hexdigest(),
        "stderr_excerpt": proof.get("stderr_tail") or "",
        "exit_code": int(proof.get("exit_code") or 0),
        "elapsed_ms": proof.get("elapsed_ms") or 0,
        "fields": {
            "bead_id": bead_id or None,
            "status": status,
            "command_hash": command_hash,
            "cwd": redact(os.getcwd()),
            "git_head": proof.get("git_head"),
            "git_tree": proof.get("git_tree"),
            "dirty_status_hash": proof.get("dirty_status_hash"),
            "verification_attribution": proof.get("verification_attribution"),
            "source_materialization": proof.get("source_materialization"),
            "remote_source_materialized": proof.get("remote_source_materialized"),
            "source_state_degraded_codes": proof.get("source_state_degraded_codes") or [],
            "worker_state_degraded_codes": proof.get("worker_state_degraded_codes") or [],
            "build_admission_status": build_admission.get("status"),
            "build_admission_admitted": build_admission.get("admitted"),
            "rch_runtime": proof.get("rch_runtime"),
            "selector_admission_probe": proof.get("selector_admission_probe"),
            "local_cargo_process_status": local_cargo_processes.get("status"),
            "local_cargo_process_count": local_cargo_process_count,
            "fake_rch_invoked": fake_invocation_count > 0,
            "fake_rch_invocation_count": fake_invocation_count,
            "source_manifest_hash": proof.get("source_manifest_hash"),
            "dependency_manifest_hash": proof.get("dependency_manifest_hash"),
            "source_bundle_hash": proof.get("source_bundle_hash"),
            "known_blocker": proof.get("known_blocker"),
            "proof_broker": proof.get("proof_broker"),
            "cargo_config_provenance_status": cargo_config_provenance.get("status"),
            "cargo_config_provenance_hash": cargo_config_provenance.get("provenance_hash"),
            "cargo_config_blocking_source_count": len(
                cargo_config_provenance.get("blocking_sources") or []
            ),
            "franken_stack_status": franken_stack.get("status"),
            "franken_stack_manifest_hash": franken_stack.get("manifest_hash"),
            "franken_stack_remote_source_verified": franken_stack.get(
                "remote_source_verified"
            ),
            "pinned_bundle_cache_status": (
                (franken_stack.get("bundle_cache") or {}).get("status")
            ),
            "pinned_bundle_content_hash": (
                (franken_stack.get("bundle_cache") or {}).get("content_hash")
            ),
            "stdout_artifact_path": artifact_path("stdout"),
            "stderr_artifact_path": artifact_path("stderr"),
            "schema_validation_status": "not_run",
            "deterministic_rerun_hash": (
                proof.get("source_bundle_hash")
                or proof.get("source_manifest_hash")
                or proof.get("dirty_status_hash")
            ),
            "first_failure_diagnosis": status,
        },
    }
    path = Path(event_log_path)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(event, sort_keys=True, separators=(",", ":")) + "\n")

print(proof_json)
PY
}

positive_integer_or_die "RCH_VERIFY_ATTEMPT_TIMEOUT_MS" "$RCH_VERIFY_ATTEMPT_TIMEOUT_MS"
positive_integer_or_die "RCH_VERIFY_PREFLIGHT_TIMEOUT_MS" "$RCH_VERIFY_PREFLIGHT_TIMEOUT_MS"
positive_integer_or_die "RCH_VERIFY_TAIL_BYTES" "$RCH_VERIFY_TAIL_BYTES"
positive_integer_or_die "RCH_VERIFY_DEFAULT_BUILD_TIMEOUT_SEC" "$RCH_VERIFY_DEFAULT_BUILD_TIMEOUT_SEC"
positive_integer_or_die "RCH_VERIFY_DEFAULT_TEST_TIMEOUT_SEC" "$RCH_VERIFY_DEFAULT_TEST_TIMEOUT_SEC"
case "$PROOF_BROKER_ENABLED" in
    0|1) ;;
    *)
        echo "rch_verify: RCH_VERIFY_PROOF_BROKER_ENABLED must be 0 or 1, got: $PROOF_BROKER_ENABLED" >&2
        exit 2
        ;;
esac
if [ -z "$PROOF_BROKER_LEASE_SECONDS" ]; then
    PROOF_BROKER_LEASE_SECONDS=$(((RCH_VERIFY_ATTEMPT_TIMEOUT_MS + 999) / 1000 + 300))
fi
positive_integer_or_die "RCH_VERIFY_PROOF_BROKER_LEASE_SECONDS" "$PROOF_BROKER_LEASE_SECONDS"

if [ "$WORKER_ROOT_CANARY" -eq 1 ]; then
    emit_worker_root_canary_json
    exit 0
fi

COMMAND_KIND="$(classify_command)"
apply_default_remote_timeouts
positive_integer_if_set_or_die "RCH_BUILD_TIMEOUT_SEC" "${RCH_BUILD_TIMEOUT_SEC:-}"
positive_integer_if_set_or_die "RCH_TEST_TIMEOUT_SEC" "${RCH_TEST_TIMEOUT_SEC:-}"
WOULD_OFFLOAD=false
WORKER_ID_JSON=null
ORACLE_EVIDENCE_JSON=null
REMOTE_PROJECT_ROOT="/data/projects/eidetic_engine_cli"
REMOTE_TARGET_DIR="/tmp/ee-rch-verify-target"
REMOTE_PROJECT_ROOT_JSON="$(json_quote "$REMOTE_PROJECT_ROOT")"
REMOTE_TARGET_DIR_JSON="$(json_quote "$REMOTE_TARGET_DIR")"
REQUESTED_WORKERS_CSV="${RCH_WORKERS:-${RCH_WORKER:-}}"
CONFIGURED_WORKERS_CSV=""
DAEMON_WORKERS_CSV=""
BUILD_ADMISSION_JSON="$(json_object_not_run)"
LOCAL_CARGO_PROCESSES_JSON="$(compute_local_cargo_processes_json)"

if contains_forbidden_text "${COMMAND[@]}"; then
    RCH_INVOCATION=()
    emit_json false null 0 "" "refused forbidden command text" "rch_verify_refused_forbidden_command"
    exit 2
fi

if [ "${RCH_VERIFY_PRINT_CRITICAL_MANIFEST:-0}" = "1" ]; then
    critical_checkout_manifest
    exit 0
fi

if [ "$COMMAND_KIND" = "rejected" ]; then
    RCH_INVOCATION=()
    emit_json false null 0 "" "unsupported verification command; pass --allow-raw for an explicitly raw remote command" "rch_verify_refused_unknown_command"
    exit 2
fi

if [ "$COMMITTED_TREE" -eq 1 ] && [ "$REQUIRE_CLEAN_TREE" -eq 1 ]; then
    RCH_INVOCATION=()
    emit_json false null 0 "" "choose either --committed-tree or --require-clean-tree, not both" "rch_verify_refused_conflicting_source_modes"
    exit 2
fi

if [ "$PINNED_FRANKEN_STACK" -eq 1 ]; then
    case "$COMMAND_KIND" in
        cargo_build|cargo_check|cargo_test|cargo_bench|cargo_clippy)
            ;;
        *)
            RCH_INVOCATION=()
            emit_json false null 0 "" \
                "--pinned-franken-stack requires Cargo build, check, test, bench, or clippy" \
                "rch_verify_franken_stack_cargo_required"
            exit 2
            ;;
    esac
    if ! command_uses_locked; then
        FRANKEN_STACK_JSON='{"schema":"ee.rch.franken_stack.v1","status":"blocked","mode":"pinned","applicable":true,"command_locked":false,"remote_source_verified":false,"repositories":[],"blocking_codes":["rch_verify_franken_stack_locked_required"],"degraded_codes":[],"manifest_hash":null,"repair":"Use --pinned-franken-stack only with a Cargo verifier command containing --locked."}'
        RCH_INVOCATION=()
        emit_json true 1 0 \
            "pinned Franken-stack preflight requires Cargo --locked before source materialization" \
            "" \
            "rch_verify_franken_stack_locked_required"
        exit 1
    fi

    # THE PINNED LANE MUST REFUSE ITS OWN ESCAPES, NOT MERELY RECORD THEM.
    # bd-reality-core-convergence-1azkt.5 bullet 2; bd-jui80.
    #
    # Bullet 2 forbids five escapes on this lane. Three (local Cargo, allow-raw,
    # mutable live-source) were already demonstrated refused. The remaining two
    # were demonstrated ADMITTED, and the demonstration is the reason this guard
    # exists rather than a reading of the clause: one pinned run taking BOTH
    # escapes returned status remote_pass / exit_code 0 / success true, with
    # build_admission.status "skipped" and proof_broker.status "bypassed".
    #
    # A PASS IS THE ONE VERDICT THESE ESCAPES MUST NOT BE ABLE TO PRODUCE. Both
    # were already recorded as degraded codes, so this is not a visibility fix --
    # the evidence was complete and nothing refused on it. Degraded codes are
    # read by humans after the fact; a lane whose whole purpose is to be
    # admissible evidence has to fail closed at preflight instead.
    #
    # PLACED AFTER the Cargo-kind and --locked checks on purpose, so a command
    # that is wrong in shape still refuses on shape first and
    # pinned_franken_stack_requires_cargo_locked_before_materialization keeps
    # observing rch_verify_franken_stack_locked_required. Placed BEFORE
    # compute_committed_tree_state_json and materialize_committed_tree, so a
    # refused run touches no export base and costs no bundle.
    if [ "$DRY_RUN" -eq 0 ] && [ "$BUILD_ADMISSION_ENABLED" != "1" ]; then
        RCH_INVOCATION=()
        emit_json false null 0 "" \
            "--pinned-franken-stack refuses skipped build admission; drop --skip-build-admission and RCH_VERIFY_BUILD_ADMISSION=0, or pass --build-admission-ee-bin to run the preflight against an explicit binary" \
            "rch_verify_pinned_build_admission_skip_refused"
        exit 2
    fi

    # Refuse both an UNDECLARED proof-broker bypass and any ad-hoc FREE-TEXT
    # bypass on the pinned lane (bd-jui80).
    #
    # A hermetic contract test in tests/rch_verify_contract.rs cannot run a real
    # broker because the broker writes a ledger and takes reservations, so the
    # single registered token 'hermetic contract test' is admitted for that
    # test suite. Any silent bypass or caller-invented free-text reason (whether
    # via RCH_VERIFY_PROOF_BROKER_ENABLED=0 or --proof-broker-bypass <reason>)
    # is refused before source materialization or remote dispatch.
    if { [ "$PROOF_BROKER_ENABLED" = "0" ] || [ -n "$PROOF_BROKER_BYPASS_REASON" ]; } \
        && [ "$PROOF_BROKER_BYPASS_REASON" != "hermetic contract test" ]; then
        RCH_INVOCATION=()
        emit_json false null 0 "" \
            "--pinned-franken-stack refuses an undeclared or unregistered proof-broker bypass; unset RCH_VERIFY_PROOF_BROKER_ENABLED=0 and drop --proof-broker-bypass (only 'hermetic contract test' is registered for hermetic contract tests)" \
            "rch_verify_pinned_proof_broker_bypass_refused"
        exit 2
    fi
fi

if [ "$COMMITTED_TREE" -eq 1 ]; then
    SOURCE_STATE_JSON="$(compute_committed_tree_state_json)"
else
    SOURCE_STATE_JSON="$(compute_source_state_json)"
fi
INITIAL_SOURCE_STATE_DEGRADED_CODES="$(
    SOURCE_STATE_JSON="$SOURCE_STATE_JSON" python3 - <<'PY'
import json
import os
state = json.loads(os.environ["SOURCE_STATE_JSON"])
for code in state.get("source_state_degraded_codes") or []:
    print(code)
PY
)"
if [ "$COMMITTED_TREE" -eq 1 ]; then
    if [ -n "$INITIAL_SOURCE_STATE_DEGRADED_CODES" ]; then
        RCH_INVOCATION=()
        mapfile -t source_degraded_array <<<"$INITIAL_SOURCE_STATE_DEGRADED_CODES"
        emit_json true 1 0 "committed-tree preflight computed source manifest but cannot safely materialize it for RCH" "" "${source_degraded_array[@]}"
        exit 1
    fi
    assert_committed_tree_base_stores_xattrs
    materialize_committed_tree
    stamp_committed_tree_build_provenance
    # bd-build-admission-external-predicate-rejects-image-5bfb4:
    # Wire the committed-tree export base into BUILD_ADMISSION_ARTIFACT_DESTINATIONS
    # now that `ee diag build-admission` recognizes any mounted non-boot volume
    # under `/Volumes/<mount>` (including APFS sparse images like /Volumes/EERCHExport)
    # as an external placement and enforces `required: true` on explicit
    # `--artifact-destination` entries.
    if [ "$PINNED_FRANKEN_STACK" -eq 1 ] && [ -n "${COMMITTED_TREE_EXPORT_BASE:-}" ]; then
        BUILD_ADMISSION_ARTIFACT_DESTINATIONS+=("$COMMITTED_TREE_EXPORT_BASE")
    fi
fi

FRANKEN_STACK_JSON="$(compute_franken_stack_json)"
FRANKEN_STACK_BLOCKING_CODES="$(franken_stack_blocking_codes)"
if [ "$PINNED_FRANKEN_STACK" -eq 1 ] && [ -z "$FRANKEN_STACK_BLOCKING_CODES" ]; then
    if ! materialize_pinned_franken_stack; then
        FRANKEN_STACK_BLOCKING_CODES="$(franken_stack_blocking_codes)"
    else
        FRANKEN_STACK_BLOCKING_CODES="$(franken_stack_blocking_codes)"
    fi
fi
SOURCE_STATE_JSON="$(merge_franken_stack_source_state_json)"
SOURCE_STATE_DEGRADED_CODES="$(
    SOURCE_STATE_JSON="$SOURCE_STATE_JSON" python3 - <<'PY'
import json
import os
state = json.loads(os.environ["SOURCE_STATE_JSON"])
for code in state.get("source_state_degraded_codes") or []:
    print(code)
PY
)"
if [ -n "$FRANKEN_STACK_BLOCKING_CODES" ]; then
    RCH_INVOCATION=()
    mapfile -t franken_stack_blocking_array <<<"$FRANKEN_STACK_BLOCKING_CODES"
    emit_json true 1 0 \
        "Franken-stack source preflight refused before RCH dispatch" \
        "" \
        "${franken_stack_blocking_array[@]}"
    exit 1
fi
if [ "$REQUIRE_CLEAN_TREE" -eq 1 ] && [ -n "$SOURCE_STATE_DEGRADED_CODES" ]; then
    RCH_INVOCATION=()
    mapfile -t source_degraded_array <<<"$SOURCE_STATE_DEGRADED_CODES"
    emit_json true 1 0 "strict clean-tree preflight refused dirty or remotely unverified source" "" "${source_degraded_array[@]}"
    exit 1
fi

if [ "$COMMAND_KIND" = "raw" ] || [ "$COMMAND_KIND" = "cargo_fmt_check" ]; then
    WOULD_OFFLOAD=false
else
    WOULD_OFFLOAD=true
fi
if [ "${#ENV_OVERRIDES[@]}" -gt 0 ]; then
    # Keep overrides behind the explicit `env` executable. Passing bare
    # NAME=VALUE argv entries makes the worker shell try to execute the first
    # assignment as a command after RCH applies its quoting/timeout wrapper.
    # RCH recognizes this argv prefix and still classifies the nested Cargo
    # command for remote execution.
    RCH_INVOCATION=(
        "$RCH_BIN" "exec" "--" "env"
        "${ENV_OVERRIDES[@]}"
        "${COMMAND[@]}"
    )
else
    RCH_INVOCATION=(
        "$RCH_BIN" "exec" "--"
        "${COMMAND[@]}"
    )
fi

CARGO_CONFIG_PROVENANCE_JSON="$(compute_cargo_config_provenance_json)"
if [ "$(json_text_field "$CARGO_CONFIG_PROVENANCE_JSON" status)" = "blocked" ]; then
    RCH_INVOCATION=()
    emit_json true 1 0 \
        "Cargo config provenance preflight refused source-attested --locked verification before RCH" \
        "" \
        "rch_verify_cargo_config_provenance_blocked"
    exit 1
fi

if [ "$DRY_RUN" -eq 0 ]; then
    RCH_RUNTIME_JSON="$(rch_runtime_json)"
    if [ "${RCH_VERIFY_FAIL_FAST_VERSION_SKEW:-1}" = "1" ]; then
        RCH_RUNTIME_SKEW_CODE="$(rch_runtime_skew_code "$RCH_RUNTIME_JSON")"
        if [ -n "$RCH_RUNTIME_SKEW_CODE" ]; then
            # ANSWER IF WE CAN; REFUSE ONLY IF WE CANNOT (bd-k2fkz).
            #
            # This used to exit 1 unconditionally with elapsed_ms=0. The skew is
            # real and installing a matching daemon is an operator action on
            # shared infrastructure -- not this script's to take. But refusing
            # while a client in the daemon's own compat class sits in the same
            # directory is a tool declining a question it could settle.
            RCH_SKEW_DAEMON_COMPAT="$(json_text_field "$RCH_RUNTIME_JSON" daemon_compat)"
            RCH_SKEW_FALLBACK_CLIENT=""
            if [ "${RCH_VERIFY_SKEW_FALLBACK:-1}" = "1" ]; then
                RCH_SKEW_FALLBACK_CLIENT="$(rch_compatible_client_for_daemon "$RCH_SKEW_DAEMON_COMPAT" || true)"
            fi
            if [ -n "$RCH_SKEW_FALLBACK_CLIENT" ]; then
                # LOUDLY, and in the proof. A verdict produced by a substituted
                # client must never be indistinguishable from one produced by a
                # matched pair: the degraded code travels with the result so a
                # reader can weigh it, and the old client's path is named so the
                # substitution is reproducible rather than mysterious.
                printf '[rch-verify] RCH client/daemon skew: substituting compat-%s client %s for %s\n' \
                    "$RCH_SKEW_DAEMON_COMPAT" "$RCH_SKEW_FALLBACK_CLIENT" "$RCH_BIN" >&2
                RCH_BIN="$RCH_SKEW_FALLBACK_CLIENT"
                # Only the two real constructions above put a binary here, both
                # at element 0; every other assignment clears the array before a
                # refusal.
                if [ "${#RCH_INVOCATION[@]}" -gt 0 ]; then
                    RCH_INVOCATION[0]="$RCH_BIN"
                fi
                # NOT `degraded+=`: that array is rebuilt from scratch at the
                # emit site far below, so appending here would be silently
                # discarded -- the evidence would vanish exactly where it
                # matters. Carry it in its own array and fold it in there.
                skew_fallback_degraded=("rch_verify_client_daemon_skew_fallback_client")
                RCH_RUNTIME_JSON="$(rch_runtime_json)"
            else
                emit_json true 1 0 \
                    "RCH client/daemon version skew and no client in the daemon's compat class (${RCH_SKEW_DAEMON_COMPAT:-unknown}) was found beside ${RCH_BIN}; refusing before remote Cargo" "" \
                    "$RCH_RUNTIME_SKEW_CODE"
                exit 1
            fi
        fi
    fi
fi

BUILD_ADMISSION_JSON="$(compute_build_admission_json)"
BUILD_ADMISSION_STATUS="$(build_admission_status "$BUILD_ADMISSION_JSON")"

CONFIGURED_WORKERS_CSV="$(configured_workers)"
DAEMON_WORKERS_CSV="$(daemon_workers)"
REQUESTED_WORKERS_CSV="${RCH_WORKERS:-${RCH_WORKER:-}}"

if [ "$DRY_RUN" -eq 1 ]; then
    dry_run_degraded=("rch_verify_dry_run")
    if [ "$COMMAND_KIND" = "raw" ]; then
        dry_run_degraded+=("rch_verify_raw_command_may_not_offload")
    fi
    emit_json true null 0 "dry run: explicit rch exec planned" "" "${dry_run_degraded[@]}"
    exit 0
fi

if [ "$BUILD_ADMISSION_STATUS" = "denied" ]; then
    emit_json true 1 0 "build-admission preflight denied RCH execution" "" \
        "rch_verify_build_admission_denied"
    exit 1
fi

# A NON-VERDICT IS NOT AN ADMISSION, AND ON THE PINNED LANE IT MUST NOT PASS.
# bd-reality-core-convergence-1azkt.5 bullet 2.
#
# FOUND BY THE CONTROL FOR THE PREFLIGHT GUARD ABOVE, NOT BY READING THE CLAUSE.
# Running the pinned lane with build admission left ENABLED produced
# status remote_pass / exit_code 0 with build_admission.status "unavailable" --
# no ee binary was found, so the preflight never reached a verdict and the run
# dispatched anyway. Refusing only --skip-build-admission would have closed the
# DECLARED skip and left the SILENT one open, which is the same escape with a
# better-looking proof.
#
# The vocabulary here is passed | denied | skipped | unavailable | not_run, and
# only `passed` carries admitted=true. denied refuses above; skipped refuses at
# preflight; unavailable and not_run are the two that reported nothing and were
# read as permission. admitted is null for all three, so nothing downstream could
# tell "admission allowed this" from "admission never spoke".
#
# Scoped to the pinned lane deliberately: off-lane runs keep degrading rather
# than refusing, because unavailable is the ordinary state on a machine with no
# built ee and making it fatal everywhere would be a policy change this bullet
# does not ask for.
if [ "$PINNED_FRANKEN_STACK" -eq 1 ] && [ "$BUILD_ADMISSION_STATUS" != "passed" ]; then
    emit_json true 1 0 "" \
        "--pinned-franken-stack requires a build-admission verdict; status was '${BUILD_ADMISSION_STATUS}' and only 'passed' may dispatch on this lane" \
        "rch_verify_pinned_build_admission_verdict_required"
    exit 1
fi

skew_fallback_degraded=()
build_admission_degraded=()
case "$BUILD_ADMISSION_STATUS" in
    unavailable)
        build_admission_degraded+=("rch_verify_build_admission_unavailable")
        ;;
    skipped)
        build_admission_degraded+=("rch_verify_build_admission_skipped")
        ;;
esac

proof_broker_degraded=()
if [ -n "$PROOF_BROKER_LEDGER" ]; then
    proof_broker_status=0
    run_proof_broker_admission || proof_broker_status=$?
    proof_broker_verdict="$(proof_broker_json_field verdict)"
    proof_broker_code="$(proof_broker_degraded_code "$proof_broker_verdict")"
    if [ "$proof_broker_status" -ne 0 ] && [ -z "$proof_broker_code" ]; then
        proof_broker_code="rch_verify_proof_broker_unavailable"
    fi
    case "$proof_broker_verdict" in
        dispatch_allowed)
            ;;
        source_state_mismatch)
            # bd-088ci: same reasoning as the reservation gate below — the
            # ledger's proof for this command is bound to an OLDER source
            # fingerprint, which is the normal state on a moving main and the
            # broker's own nextAction is rerun_current_source. Dispatch fresh
            # with the verdict carried as a degraded note. Promote the
            # admission before the atomic reservation so concurrent reruns of
            # the new fingerprint cannot both launch.
            proof_broker_degraded+=("rch_verify_proof_broker_source_state_mismatch")
            PROOF_BROKER_JSON="$(proof_broker_promote_source_mismatch_json)"
            ;;
        reuse_existing)
            RCH_INVOCATION=()
            PROOF_BROKER_JSON="$(proof_broker_mark_json false "$PROOF_BROKER_BYPASS_REASON")"
            emit_json true 0 0 "proof broker admission reused existing proof; remote Cargo not launched" "" \
                "${build_admission_degraded[@]}" \
                "rch_verify_proof_broker_reuse_existing"
            exit 0
            ;;
        *)
            if [ -n "$PROOF_BROKER_BYPASS_REASON" ]; then
                proof_broker_degraded+=("rch_verify_proof_broker_bypassed")
                if [ -n "$proof_broker_code" ]; then
                    proof_broker_degraded+=("$proof_broker_code")
                fi
                PROOF_BROKER_JSON="$(proof_broker_mark_json false "$PROOF_BROKER_BYPASS_REASON")"
            else
                RCH_INVOCATION=()
                if [ -z "$proof_broker_code" ]; then
                    proof_broker_code="rch_verify_proof_broker_unavailable"
                fi
                PROOF_BROKER_JSON="$(proof_broker_mark_json false "")"
                emit_json true 1 0 "proof broker admission refused RCH dispatch; remote Cargo not launched" "" \
                    "${build_admission_degraded[@]}" \
                    "$proof_broker_code"
                exit 1
            fi
            ;;
    esac
fi

# A BYPASS RECORDED AS AN ABSENCE IS NOT RECORDED (bd-jui80).
#
# RCH_VERIFY_PROOF_BROKER_ENABLED=0 makes :295 skip assigning the default
# ledger, so the block above -- guarded on `[ -n "$PROOF_BROKER_LEDGER" ]` --
# never executes and PROOF_BROKER_JSON keeps its :121 default of "null".
# Validation at :6858 accepts 0 explicitly, so this is a supported, silent
# bypass.
#
# The problem is not only that it is permitted; it is that NULL ALREADY MEANS
# THREE THINGS. proof_broker is also null under --dry-run, and on any lane that
# never had a broker at all. One value cannot express three states, and this is
# the artifact whose entire job is to be evidence: "deliberately bypassed" and
# "not applicable here" were indistinguishable to every reader of the proof.
#
# Demonstrated with two real pinned runs, identical command, one variable
# changed: broker on -> {status: checked, verdict: dispatch_allowed} and it
# REFUSED that dispatch with proof_broker_source_state_mismatch; broker off ->
# null and no code of any kind.
#
# THIS MAKES THE BYPASS VISIBLE, NOT IMPOSSIBLE. Refusing it outright is the
# clause's plain reading and it is NOT done here, deliberately: every pinned-lane
# contract test in tests/rch_verify_contract.rs runs through a helper (:48) that
# sets this variable to 0, because a real broker writes a ledger and takes
# reservations and a hermetic test must not. That caller is a requirement, not a
# bug, so making it fatal would break the suite that proves this lane works.
# Separating "bypassed for a declared test reason" from "bypassed in production"
# is a design decision recorded on bd-jui80 rather than taken here.
if [ -z "$PROOF_BROKER_LEDGER" ] && [ "$PROOF_BROKER_ENABLED" = "0" ]; then
    # A DECLARED BYPASS AND AN UNDECLARED ONE MUST NOT BE BYTE-IDENTICAL (bd-jui80).
    #
    # This branch used to emit a fixed literal whose `reason` was always
    # "RCH_VERIFY_PROOF_BROKER_ENABLED=0" -- the MECHANISM that took the bypass,
    # never the caller's stated WHY. `--proof-broker-bypass <reason>` has existed
    # at :273 and PROOF_BROKER_BYPASS_REASON is plumbed into
    # proof_broker_mark_json, but THIS path never consulted it, so a hermetic
    # contract test that declared its reason produced evidence identical to an
    # undeclared production bypass. A field whose value never varies carries no
    # information: the positive record existed but could not distinguish the two
    # states it was added to separate.
    #
    # Built with python rather than interpolated into a JSON literal, because the
    # reason is caller-supplied and a quote or backslash would otherwise emit
    # malformed JSON onto the proof artifact.
    PROOF_BROKER_JSON="$(
        PROOF_BROKER_BYPASS_REASON_VALUE="$PROOF_BROKER_BYPASS_REASON" python3 - <<'PY'
import json
import os

declared = os.environ.get("PROOF_BROKER_BYPASS_REASON_VALUE") or None
print(
    json.dumps(
        {
            "status": "bypassed",
            "enabled": False,
            "verdict": None,
            "reason": "RCH_VERIFY_PROOF_BROKER_ENABLED=0",
            "declared": declared is not None,
            "bypassReason": declared,
            "admissionSurface": None,
        },
        sort_keys=True,
        separators=(",", ":"),
    )
)
PY
    )"
    proof_broker_degraded+=("rch_verify_proof_broker_bypassed")
    if [ -z "$PROOF_BROKER_BYPASS_REASON" ]; then
        # THE CODE, not only the field, because gates refuse on codes. This is
        # the precondition for ever refusing an UNDECLARED bypass on the pinned
        # lane: until the undeclared case is distinguishable there is nothing to
        # refuse on, which is why bd-jui80's other half could not be taken.
        #
        # Safe to add beside the existing code: :6486 classifies
        # rch_verify_proof_broker_* codes as REFUSALS only when
        # rch_verify_proof_broker_bypassed is ABSENT, and this is emitted only
        # when it is present. The existing code is unchanged because two contract
        # tests key on it (rch_verify_contract.rs:4262, :5351).
        proof_broker_degraded+=("rch_verify_proof_broker_bypassed_undeclared")
    fi
fi

if [ "$KNOWN_BLOCKER_ENABLED" = "1" ]; then
    KNOWN_BLOCKER_JSON="$(known_blocker_lookup_json "$SOURCE_STATE_JSON")"
    if [ "$KNOWN_BLOCKER_JSON" != "null" ]; then
        if [ "$KNOWN_BLOCKER_OVERRIDE" -eq 1 ]; then
            KNOWN_BLOCKER_JSON="$(known_blocker_override_json "$KNOWN_BLOCKER_JSON")"
        else
            RCH_INVOCATION=()
            emit_json true 1 0 "known RCH blocker matched; refusing before remote Cargo" "" \
                "rch_verify_known_blocker_active"
            exit 1
        fi
    fi
fi

if [ "${RCH_VERIFY_FAIL_FAST_STALE_WORKER:-1}" = "1" ]; then
    allowed_workers_csv="${REQUESTED_WORKERS_CSV:-$CONFIGURED_WORKERS_CSV}"
    allowed_workers_note="configured"
    recent_failure_max_ms="${RCH_VERIFY_RECENT_FAILURE_MAX_MS:-10000}"
    if [ -n "$REQUESTED_WORKERS_CSV" ]; then
        allowed_workers_note="requested"
        recent_failure_max_ms="${RCH_VERIFY_REQUESTED_RECENT_FAILURE_MAX_MS:-120000}"
    fi
    stale_disk_full_workers="$(stale_disk_full_daemon_workers "$allowed_workers_csv" "$DAEMON_WORKERS_CSV" "${RCH_VERIFY_DISK_FULL_WORKERS:-}")"
    stale_recent_failed_workers="$(recent_failed_effective_candidate_workers "$allowed_workers_csv" "$DAEMON_WORKERS_CSV" "$recent_failure_max_ms")"
    if [ -n "$stale_disk_full_workers" ]; then
        first_stale_worker="${stale_disk_full_workers%%,*}"
        WORKER_ID_JSON="$(json_quote "$first_stale_worker")"
        preflight_note="[RCH_VERIFY] stale daemon worker(s) excluded from $allowed_workers_note workers and recently disk-full: $stale_disk_full_workers"
        emit_json true 1 0 "$preflight_note" "" \
            "${build_admission_degraded[@]}" \
            "rch_verify_remote_command_failed" \
            "rch_verify_worker_disk_full" \
            "rch_verify_worker_filter_ignored"
        exit 1
    elif [ -n "$stale_recent_failed_workers" ]; then
        first_stale_worker="${stale_recent_failed_workers%%,*}"
        WORKER_ID_JSON="$(json_quote "$first_stale_worker")"
        preflight_note="[RCH_VERIFY] every effective $allowed_workers_note worker recently failed fast: $stale_recent_failed_workers"
        emit_json true 1 0 "$preflight_note" "" \
            "${build_admission_degraded[@]}" \
            "rch_verify_remote_command_failed" \
            "rch_verify_worker_filter_ignored"
        exit 1
    fi
fi

if [ -n "$PROOF_BROKER_LEDGER" ]; then
    if [ "$(proof_broker_json_field verdict)" = "dispatch_allowed" ]; then
        PROOF_BROKER_JSON="$(reserve_proof_broker_inflight)"
    fi
    proof_broker_verdict="$(proof_broker_json_field verdict)"
    case "$proof_broker_verdict" in
        dispatch_allowed)
            PROOF_BROKER_JSON="$(proof_broker_mark_json true "$PROOF_BROKER_BYPASS_REASON")"
            ;;
        source_state_mismatch)
            # bd-088ci: this verdict means "the ledger's proof for this
            # command is bound to an OLDER source fingerprint" — exactly the
            # normal state on a moving main, and the broker's own nextAction
            # is rerun_current_source. Refusing here made every retry after
            # a source change self-block. Dispatch fresh, carrying the
            # verdict as a degraded note for honesty.
            proof_broker_degraded+=("rch_verify_proof_broker_source_state_mismatch")
            PROOF_BROKER_JSON="$(proof_broker_mark_json true "$PROOF_BROKER_BYPASS_REASON")"
            ;;
        reuse_existing)
            RCH_INVOCATION=()
            PROOF_BROKER_JSON="$(proof_broker_mark_json false "$PROOF_BROKER_BYPASS_REASON")"
            emit_json true 0 0 "atomic proof-broker reservation found a completed proof; remote Cargo not launched" "" \
                "${build_admission_degraded[@]}" \
                "rch_verify_proof_broker_reuse_existing"
            exit 0
            ;;
        *)
            proof_broker_code="$(proof_broker_degraded_code "$proof_broker_verdict")"
            if [ -n "$PROOF_BROKER_BYPASS_REASON" ]; then
                proof_broker_degraded+=("rch_verify_proof_broker_bypassed")
                if [ -n "$proof_broker_code" ]; then
                    proof_broker_degraded+=("$proof_broker_code")
                fi
                PROOF_BROKER_JSON="$(proof_broker_mark_json true "$PROOF_BROKER_BYPASS_REASON")"
            else
                RCH_INVOCATION=()
                if [ -z "$proof_broker_code" ]; then
                    proof_broker_code="rch_verify_proof_broker_unavailable"
                fi
                PROOF_BROKER_JSON="$(proof_broker_mark_json false "")"
                emit_json true 1 0 "atomic proof-broker reservation refused duplicate RCH dispatch; remote Cargo not launched" "" \
                    "${build_admission_degraded[@]}" \
                    "$proof_broker_code"
                exit 1
            fi
            ;;
    esac
fi

start_ms="$(now_ms)"
primary_has_artifacts=0
if [ -z "${RCH_VERIFY_FAKE_OUTPUT:-}" ]; then
    prepare_attempt_artifacts "primary"
    primary_has_artifacts=1
fi
combined_output=""
exit_code=127
set +e
combined_output="$(run_rch_invocation_once)"
exit_code=$?
set -e
end_ms="$(now_ms)"
elapsed_ms=$((end_ms - start_ms))
if [ -n "${RCH_VERIFY_FAKE_ELAPSED_MS:-}" ]; then
    elapsed_ms="${RCH_VERIFY_FAKE_ELAPSED_MS}"
fi
if [ "$primary_has_artifacts" -eq 1 ]; then
    if [ -s "$RCH_ATTEMPT_META_FILE" ]; then
        attempt_timed_out="$(json_file_field "$RCH_ATTEMPT_META_FILE" timed_out)"
        if [ "$attempt_timed_out" = "true" ]; then
            RCH_ATTEMPT_TIMED_OUT=true
        fi
        RCH_STDOUT_BYTES=$((RCH_STDOUT_BYTES + $(json_file_field "$RCH_ATTEMPT_META_FILE" stdout_bytes)))
        RCH_STDERR_BYTES=$((RCH_STDERR_BYTES + $(json_file_field "$RCH_ATTEMPT_META_FILE" stderr_bytes)))
    else
        RCH_STDOUT_BYTES=$((RCH_STDOUT_BYTES + $(file_bytes "$RCH_ATTEMPT_STDOUT_FILE")))
        RCH_STDERR_BYTES=$((RCH_STDERR_BYTES + $(file_bytes "$RCH_ATTEMPT_STDERR_FILE")))
    fi
    record_attempt_artifacts "primary"
fi

if worker_id="$(deadline_worker_id "$exit_code" "$combined_output")"; then
    RCH_ATTEMPT_TIMED_OUT=true
else
    worker_id="$(printf '%s' "$combined_output" | extract_worker_id)"
fi
planner_worker_id="$(printf '%s' "$combined_output" | extract_dependency_planner_worker_id)"
disk_full_worker=""
retried_after_disk_full=0
retry_worker=""
worker_filter_ignored=0
if [ "$exit_code" -ne 0 ] \
    && [ "$RCH_ATTEMPT_TIMED_OUT" = false ] \
    && printf '%s' "$combined_output" | is_worker_disk_full_output \
    && [ -n "$worker_id" ] \
    && [ "${RCH_VERIFY_DISABLE_DISK_FULL_RETRY:-0}" != "1" ]; then
    disk_full_worker="$worker_id"
    alternate_workers="$(healthy_alternate_workers "$disk_full_worker" "${REQUESTED_WORKERS_CSV:-$CONFIGURED_WORKERS_CSV}")"
    if [ -n "$alternate_workers" ]; then
        retried_after_disk_full=1
        retry_note="[RCH_VERIFY] worker $disk_full_worker hit disk-full transfer failure; retrying once with RCH_WORKERS=$alternate_workers"
        start_retry_ms="$(now_ms)"
        retry_has_artifacts=0
        retry_output=""
        retry_exit_code=127
        if [ -z "${RCH_VERIFY_FAKE_RETRY_OUTPUT:-}" ]; then
            prepare_attempt_artifacts "retry"
            retry_has_artifacts=1
        fi
        set +e
        retry_output="$(run_rch_invocation_retry "$alternate_workers")"
        retry_exit_code=$?
        set -e
        end_retry_ms="$(now_ms)"
        elapsed_ms=$((elapsed_ms + end_retry_ms - start_retry_ms))
        if [ "$retry_has_artifacts" -eq 1 ]; then
            if [ -s "$RCH_ATTEMPT_META_FILE" ]; then
                attempt_timed_out="$(json_file_field "$RCH_ATTEMPT_META_FILE" timed_out)"
                if [ "$attempt_timed_out" = "true" ]; then
                    RCH_ATTEMPT_TIMED_OUT=true
                fi
                RCH_STDOUT_BYTES=$((RCH_STDOUT_BYTES + $(json_file_field "$RCH_ATTEMPT_META_FILE" stdout_bytes)))
                RCH_STDERR_BYTES=$((RCH_STDERR_BYTES + $(json_file_field "$RCH_ATTEMPT_META_FILE" stderr_bytes)))
            else
                RCH_STDOUT_BYTES=$((RCH_STDOUT_BYTES + $(file_bytes "$RCH_ATTEMPT_STDOUT_FILE")))
                RCH_STDERR_BYTES=$((RCH_STDERR_BYTES + $(file_bytes "$RCH_ATTEMPT_STDERR_FILE")))
            fi
            record_attempt_artifacts "retry"
        fi
        combined_output="${combined_output}
${retry_note}
${retry_output}"
        exit_code="$retry_exit_code"
        if retry_worker="$(deadline_worker_id "$retry_exit_code" "$retry_output")"; then
            RCH_ATTEMPT_TIMED_OUT=true
        else
            retry_worker="$(printf '%s' "$retry_output" | extract_worker_id)"
        fi
        if [ -n "$retry_worker" ]; then
            worker_id="$retry_worker"
        fi
    fi
fi
if [ -n "$worker_id" ]; then
    WORKER_ID_JSON="$(json_quote "$worker_id")"
    allowed_workers_csv="${REQUESTED_WORKERS_CSV:-$CONFIGURED_WORKERS_CSV}"
    if [ -n "$allowed_workers_csv" ] && ! csv_contains "$allowed_workers_csv" "$worker_id"; then
        worker_filter_ignored=1
    fi
fi
# Computed AFTER the disk-full retry has had its say, so the binding names the
# worker that actually produced the capsule rather than the one that failed.
ORACLE_EVIDENCE_JSON="$(oracle_evidence_json "$combined_output" "$worker_id")"
if [ -n "$PROOF_BROKER_LEDGER" ] && [ "$(proof_broker_json_field dispatchAttempted)" = "true" ]; then
    proof_broker_remote_launched=false
    if [ -n "$worker_id" ]; then
        proof_broker_remote_launched=true
    fi
    PROOF_BROKER_JSON="$(proof_broker_remote_result_json "$proof_broker_remote_launched")"
fi
if [ -n "$planner_worker_id" ]; then
    allowed_workers_csv="${REQUESTED_WORKERS_CSV:-$CONFIGURED_WORKERS_CSV}"
    if [ -n "$allowed_workers_csv" ] && ! csv_contains "$allowed_workers_csv" "$planner_worker_id"; then
        worker_filter_ignored=1
    fi
fi

remote_checkout_missing_paths="$(remote_checkout_missing_tracked_paths "$combined_output")"
if [ -n "$remote_checkout_missing_paths" ]; then
    combined_output="${combined_output}
[RCH_VERIFY] remote checkout missing tracked files: $remote_checkout_missing_paths"
fi

if [ "${#RCH_ARTIFACT_KINDS[@]}" -gt 0 ]; then
    stdout_tail="$(artifact_tail stdout)"
    stderr_tail="$(artifact_tail stderr)"
else
    stdout_tail="$(printf '%s' "$combined_output" | tail_text)"
    stderr_tail=""
fi
degraded=("${build_admission_degraded[@]}" "${proof_broker_degraded[@]}" "${skew_fallback_degraded[@]}")
explicit_capacity_refusal=0
if [ "$exit_code" -ne 0 ]; then
    degraded+=("rch_verify_remote_command_failed")
fi
if [ "$RCH_ATTEMPT_TIMED_OUT" = true ]; then
    degraded+=("rch_verify_capacity_or_timeout")
fi
if [ -n "$disk_full_worker" ] || printf '%s' "$combined_output" | is_worker_disk_full_output; then
    degraded+=("rch_verify_worker_disk_full")
fi
if printf '%s' "$combined_output" | is_cargo_workspace_inheritance_output; then
    degraded+=("rch_verify_cargo_workspace_inheritance_blocked")
fi
if printf '%s' "$combined_output" | is_cargo_path_dependency_version_output; then
    degraded+=("rch_verify_cargo_path_dependency_version_blocked")
fi
if [ "$retried_after_disk_full" -eq 1 ]; then
    degraded+=("rch_verify_retry_after_worker_disk_full")
fi
if [ -n "$disk_full_worker" ] && [ "${retry_worker:-}" = "$disk_full_worker" ]; then
    degraded+=("rch_verify_worker_quarantine_ignored")
fi
if [ "$worker_filter_ignored" -eq 1 ]; then
    degraded+=("rch_verify_worker_filter_ignored")
fi
if [ -n "$remote_checkout_missing_paths" ]; then
    degraded+=("rch_verify_remote_checkout_incomplete")
fi
if [ "$COMMAND_KIND" = "raw" ]; then
    degraded+=("rch_verify_raw_command_may_not_offload")
fi
if printf '%s' "$combined_output" | grep -q "RCH-E327"; then
    degraded+=("rch_verify_topology_blocked")
fi
if printf '%s' "$combined_output" | grep -q "remote required; refusing local fallback"; then
    degraded+=("rch_verify_local_fallback_refused")
fi
if printf '%s' "$combined_output" | is_all_workers_preflight_failed_output; then
    degraded+=("rch_verify_all_workers_preflight_failed")
fi
if printf '%s' "$combined_output" | is_no_workers_passed_health_output; then
    degraded+=("rch_verify_worker_health_threshold_blocked")
fi
if [ "$exit_code" -ne 0 ] && [ -z "$worker_id" ] &&
    printf '%s' "$combined_output" | is_active_project_exclusion_output; then
    degraded+=("rch_verify_capacity_or_timeout")
    RCH_QUEUE_SNAPSHOT_JSON="$(rch_queue_snapshot_json)"
fi
if [ "$exit_code" -ne 0 ] && [ -z "$worker_id" ] &&
    printf '%s' "$combined_output" | is_explicit_capacity_admission_output; then
    if ! printf '%s' "$combined_output" | is_active_project_exclusion_output; then
        degraded+=("rch_verify_capacity_or_timeout")
        explicit_capacity_refusal=1
    fi
fi
# RCH-E330 names its worker, so the worker_id-gated rules above never see it, and
# it fell through to `remote_failure`. The proof-broker ledger records that status
# as proof_unusable / inspect_failure_before_rerun with no expiry, and the pinned
# lane refuses every bypass. One transient refusal therefore blocked the identical
# rerun on that worker for good (measured 2026-11-26: an E330 at admission, growth 0
# bytes, then proof_broker_refused on the rerun). As capacity_or_timeout it is
# recorded as retryable.
if [ "$exit_code" -ne 0 ] && printf '%s' "$combined_output" | is_remote_disk_budget_refusal_output; then
    degraded+=("rch_verify_capacity_or_timeout")
    explicit_capacity_refusal=1
fi
if printf '%s' "$combined_output" | is_client_daemon_unknown_variant_output; then
    degraded+=("rch_verify_client_daemon_version_skew")
fi
if printf '%s' "$combined_output" | is_remote_transport_timeout_output; then
    degraded+=("rch_verify_remote_transport_timeout")
fi
if [ "$exit_code" -ne 0 ] && [ -z "$worker_id" ] && printf '%s' "$combined_output" | grep -Eiq "timed out|timeout|capacity|busy|no workers|workers_healthy: 0|all_workers_offline"; then
    degraded+=("rch_verify_capacity_or_timeout")
fi
if printf '%s' "$combined_output" | grep -q "non-compilation command"; then
    degraded+=("rch_verify_not_offloaded")
elif [ "$WOULD_OFFLOAD" = true ] && [ -z "$worker_id" ] && [ "$explicit_capacity_refusal" -eq 0 ]; then
    degraded+=("rch_verify_remote_marker_missing")
fi

emit_json true "$exit_code" "$elapsed_ms" "$stdout_tail" "$stderr_tail" "${degraded[@]}"
exit "$exit_code"
