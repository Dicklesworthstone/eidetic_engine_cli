#!/usr/bin/env bash
# bd-u875s.5 — code-anchored recall + harness hook E2E (real binary).
#
# Scenario:
#   * scratch workspace with a real git repository and real ee database
#   * anchored memories for rule/failure/decision surfaces
#   * `ee recall --path` and `ee recall --diff` find the ranked anchors
#   * `ee hook claude-code --install` merges managed hooks into settings JSON
#   * generated PreToolUse command emits additionalContext from `ee recall`
#   * generated PostToolUseFailure command journals one failed Bash call
#
# NOTE: no `set -e`; the shared harness accumulates failures and emits a
# structured ee.test_event.v1 log plus summary.
set -uo pipefail

# The mounted hook suite supplies a fresh, empty directory and its own binary.
# Do not source the shared harness or inherit the caller's EE configuration.
if [[ "${1:-}" == --workspace-authority ]]; then
    exec python3 -I -B - "${EE_BIN:?}" "${2:?empty fixture directory required}" <<'PY'
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time

binary, root = (Path(arg).resolve(strict=True) for arg in sys.argv[1:])
if any(root.iterdir()):
    raise SystemExit("workspace authority requires an empty fixture")
workspace, other, store = (root / name for name in ("first", "other", "personal"))
for directory in (workspace, other, store, root / "home"):
    directory.mkdir()
base = {"HOME": str(root / "home"), "PATH": os.environ["PATH"], "NO_COLOR": "1",
        "EE_EMBED_DOWNLOAD": "off", "EE_EMBED_MODEL_DIR": str(root / "models"),
        "EE_FS_BOUNDARY": str(root), "EE_AMBIENT_CONTEXT": "true"}
for key in ("CONFIG", "DATA", "CACHE", "STATE"):
    base[f"XDG_{key}_HOME"] = str(root / "xdg" / key.lower())
grant = {"EE_DATABASE_PATH": str(store / "ee.db"), "EE_INDEX_DIR": str(store / "index")}
private, local = "azuriteledger", "jasperledger"
events = []

def require(condition, label):
    if not condition:
        raise SystemExit("workspace authority assertion failed at " + label)

def digest(path):
    checksum = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            checksum.update(block)
    return checksum.hexdigest()

def snapshot():
    return {p.relative_to(store): digest(p) for p in store.rglob("*") if p.is_file()}

def run(label, ws, env, args, *, event=None, refused=False):
    argv = (["sh", "-c", args] if event is not None else
            [str(binary), "--workspace", str(ws), "--json", *args])
    start = time.monotonic()
    try:
        out = subprocess.run(argv, cwd=ws, env={**base, **env}, timeout=60,
                             input=json.dumps(event).encode() if event else b"", capture_output=True)
    except subprocess.TimeoutExpired:
        raise SystemExit("workspace authority timeout at " + label) from None
    elapsed = int(1000 * (time.monotonic() - start))
    forbidden = [local] if ws == workspace else [private]
    if ws == workspace and not env:
        forbidden.append(private)
    require(all(word.encode() not in out.stdout + out.stderr for word in forbidden), label + ".isolation")
    body = json.loads(out.stdout) if out.stdout.strip() else {}
    code = body.get("error", {}).get("code")
    if refused:
        require(out.returncode == 10 and body.get("schema") == "ee.error.v2"
                and code == "workspace_store_missing",
                label + ".refused")
    else:
        require(out.returncode == 0, label + ".exit")
        if event is None and args[0] != "preflight":
            require(body.get("success") is True, label + ".success")
    events.append({"step": label, "exit": out.returncode, "ms": elapsed, "code": code,
                   "source": body.get("data", {}).get("sourceLayer") if args[0] == "config" else None,
                   "degraded": [r["code"] for r in body.get("degraded", [])],
                   "outputSha256": hashlib.sha256(out.stdout).hexdigest()})
    return body

def seed(ws, env, marker):
    run(marker + ".init", ws, env, ["init"])
    result = run(marker + ".remember", ws, env, [
        "remember", marker + " release guidance anchor:path:src/lib.rs",
        "--level", "episodic", "--kind", "failure"])
    return result["data"]["memoryId"]

def recall(label, ws, env, memory, marker):
    hits = run(label + ".search", ws, env, ["search", "release"])["data"]["results"]
    items = run(label + ".pack", ws, env, ["pack", "release", "--read-only"])["data"]["pack"]["items"]
    resume = run(label + ".resume", ws, env, ["resume"])["data"]["report"]
    for rows in (hits, items):
        require(any(r.get("memoryId") == memory and marker in r["content"] for r in rows), label)
    require(marker in json.dumps(resume["sessions"]), label + ".resume")
    return [len(hits), len(items), resume["episodicTotal"]]

def hooks(label, env):
    for name, command in commands.items():
        event = {"cwd": str(workspace), "session_id": label, "hook_event_name": name,
                 "task": "release", "tool_name": "Edit", "tool_input": {"file_path": "src/lib.rs"}}
        result = run(label + "." + name, workspace, env, command, event=event)
        if env:
            text = result["hookSpecificOutput"]["additionalContext"]
            require(bool(text.strip()) and (name != "PreToolUse" or private in text), label + "." + name)

def untrusted(label):
    before = snapshot()
    source = run(label + ".source", workspace, {}, ["config", "explain", "storage.database_path"])
    require(source["data"]["sourceLayer"] == "default", label + ".source")
    for args in (["search", "release"], ["pack", "release", "--read-only"]):
        run(label + "." + args[0], workspace, {}, args, refused=True)
    report = run(label + ".resume", workspace, {}, ["resume"])["data"]["report"]
    require(report["episodicTotal"] == 0, label + ".resume")
    guard = run(label + ".preflight", workspace, {}, ["preflight", "check", "--cmd", "pwd"])
    require(guard["schema"] == "ee.preflight.guard.v1" and guard["exitCode"] == 0
            and any(row["code"] == "no_risk_memories" for row in guard["degraded"]), label + ".advisory")
    hooks(label, {})
    require(snapshot() == before, label + ".store")

own = seed(workspace, grant, private)
independent = seed(other, {}, local)
require((store / "ee.db").is_file() and not (workspace / ".ee/ee.db").exists(), "external seed")
plan = run("plan", workspace, grant, ["hook", "claude-code", "--ee-binary", str(binary),
                                      "--settings-path", str(workspace / "settings.json")])
commands = {s["event"]: s["command"] for s in plan["data"]["harnessInstall"]["snippets"]
            if s["event"] in ("SessionStart", "PreToolUse")}
require(set(commands) == {"SessionStart", "PreToolUse"}, "hook coverage")
config = workspace / ".ee/config.toml"
config.parent.mkdir(exist_ok=True)
with config.open("x") as stream:
    stream.write("[storage]\ndatabase_path = " + json.dumps(grant["EE_DATABASE_PATH"]) + "\n")
original = digest(config)
untrusted("first")
source = run("grant.source", workspace, grant, ["config", "explain", "storage.database_path"])
require(source["data"]["sourceLayer"] == "environment", "grant.source")
counts = recall("grant", workspace, grant, own, private)
guard = run("grant.preflight", workspace, grant, ["preflight", "check", "--cmd", "pwd"])
require(guard["exitCode"] == 0 and not guard["degraded"], "grant.advisory")
hooks("grant", grant)
untrusted("revoked")
other_counts = recall("other", other, {}, independent, local)
require(digest(config) == original and not (workspace / ".ee/ee.db").exists(), "no implicit writes")
require(all(private.encode() not in path.read_bytes() for path in other.rglob("*") if path.is_file()),
        "independent derived files")
print(json.dumps({"schema": "ee.test_event.v1", "suite": "workspace_authority",
                  "binarySha256": digest(binary), "events": events, "trusted": counts,
                  "independent": other_counts, "protectedFiles": len(snapshot())}))
PY
fi

E2E_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [ -z "${EE_BIN:-}" ] && [ -n "${EE_BINARY:-}" ]; then
    export EE_BIN="$EE_BINARY"
fi
# shellcheck source=scripts/e2e_lib.sh
# shellcheck disable=SC1091
source "$E2E_DIR/e2e_lib.sh"

harness_init "recall_hooks"

if ! command -v jq >/dev/null 2>&1; then
    echo "recall_hooks: jq is required" >&2
    exit 3
fi

ee_json() { "$EE_BIN" "$@" 2>/dev/null || true; }
now_ms() { python3 -c 'import time; print(int(time.time()*1000))'; }

run_json_hook() {
    local label="$1" command="$2" payload="$3" stdout_path="$4" stderr_path="$5"
    local start rc elapsed
    start="$(now_ms)"
    printf '%s' "$payload" | bash -lc "$command" >"$stdout_path" 2>"$stderr_path"
    rc=$?
    elapsed=$(( $(now_ms) - start ))
    log_event "recall_hooks_step" step "$label" command "$label hook command" exit_code "$rc" elapsed_ms "$elapsed" \
        assertion "hook command completed"
    return "$rc"
}

with_temp_workspace WS

step "initialize scratch git workspace and ee database"
mkdir -p "$WS/src/db" "$WS/src/graph" "$WS/.claude"
printf '%s\n' 'pub struct DbConnection;' 'pub fn open_db() {}' >"$WS/src/db/mod.rs"
printf '%s\n' 'pub fn refresh_graph_snapshot() {}' >"$WS/src/graph/mod.rs"
git -C "$WS" init -b main >/dev/null 2>&1
git_init_rc=$?
assert_eq "$git_init_rc" "0" "scratch git repo initializes on main"
git -C "$WS" config user.email "recall-hooks@example.invalid" >/dev/null 2>&1
git -C "$WS" config user.name "Recall Hooks E2E" >/dev/null 2>&1
git -C "$WS" add src/db/mod.rs src/graph/mod.rs >/dev/null 2>&1
git -C "$WS" commit -m "seed recall hook fixture" >/dev/null 2>&1
git_commit_rc=$?
assert_eq "$git_commit_rc" "0" "scratch git seed commit succeeds"
init_out="$(ee_json init --workspace "$WS" --json)"
assert_jq "$init_out" '.success == true' "ee init succeeds"
log_event "recall_hooks_step" step init command "ee init" exit_code 0 elapsed_ms 0 \
    assertion "workspace initialized"

step "remember anchored memories"
rule_out="$(ee_json remember \
    "Always route storage-layer edits through RCH proof. anchor:path:src/db/mod.rs" \
    --workspace "$WS" --level procedural --kind rule --json)"
failure_out="$(ee_json remember \
    "A failed DB migration surfaced as linker pressure. anchor:path:src/db/mod.rs anchor:symbol:DbConnection" \
    --workspace "$WS" --level episodic --kind failure --json)"
decision_out="$(ee_json remember \
    "Graph snapshots own centrality derivation decisions. anchor:path:src/graph/mod.rs" \
    --workspace "$WS" --level semantic --kind decision --json)"
assert_jq "$rule_out" '.success == true' "anchored rule remembered"
assert_jq "$failure_out" '.success == true' "anchored failure remembered"
assert_jq "$decision_out" '.success == true' "anchored decision remembered"
log_event "recall_hooks_step" step remember command "ee remember x3" exit_code 0 elapsed_ms 0 \
    assertion "three anchored memories stored"

step "recall by path ranks storage anchors and excludes graph-only decision"
path_recall="$(ee_json recall --path "src/db/mod.rs" --workspace "$WS" --json)"
assert_jq "$path_recall" '.success == true' "recall --path succeeds"
assert_jq "$path_recall" '(.data.recall.items | length) >= 2' "recall --path returns DB anchors"
assert_jq "$path_recall" 'any(.data.recall.items[]; .contentPreview | contains("storage-layer"))' \
    "recall --path includes storage rule"
assert_jq "$path_recall" 'any(.data.recall.items[]; .contentPreview | contains("linker pressure"))' \
    "recall --path includes failure"
assert_jq "$path_recall" 'all(.data.recall.items[]; (.anchor.path // "") != "src/graph/mod.rs")' \
    "recall --path excludes graph-only memory"
log_event "recall_hooks_step" step recall_path command "ee recall --path" exit_code 0 elapsed_ms 0 \
    assertion "path selector ranked expected anchors"

step "recall by git diff resolves changed source paths"
printf '%s\n' 'pub fn changed_for_recall_hooks() {}' >>"$WS/src/db/mod.rs"
diff_recall="$(ee_json recall --diff HEAD --workspace "$WS" --json)"
assert_jq "$diff_recall" '.success == true' "recall --diff succeeds"
assert_jq "$diff_recall" 'any(.data.recall.items[]; .anchor.path == "src/db/mod.rs")' \
    "recall --diff finds changed DB path"
log_event "recall_hooks_step" step recall_diff command "ee recall --diff HEAD" exit_code 0 elapsed_ms 0 \
    assertion "diff selector maps to changed path"

step "install Claude Code hooks into fixture settings JSON"
HOOK_SETTINGS="$WS/.claude/settings.json"
printf '%s\n' '{"hooks":{"PreToolUse":[{"matcher":"Read","hooks":[{"type":"command","command":"echo external"}]}]}}' >"$HOOK_SETTINGS"
install_out="$(ee_json hook claude-code --settings-path "$HOOK_SETTINGS" --ee-binary "$EE_BIN" --install --workspace "$WS" --json)"
assert_jq "$install_out" '.success == true' "hook install succeeds"
assert_jq "$install_out" '.data.harnessInstall.schema == "ee.hook.harness_install.v2"' \
    "hook install report schema"
assert_jq "$install_out" '.data.harnessInstall.mode == "install"' "hook install mode"
assert_jq "$install_out" '.data.harnessInstall.writtenPaths | length == 1' \
    "hook install records written settings path"
assert_jq "$(cat "$HOOK_SETTINGS")" '.hooks.PreToolUse | length == 2' \
    "hook install preserves external PreToolUse entry"
assert_jq "$(cat "$HOOK_SETTINGS")" 'any(.hooks.PreToolUse[]; .eeManaged == "ee-managed-harness-hook:bd-u875s.4")' \
    "hook install writes managed PreToolUse entry"
assert_jq "$(cat "$HOOK_SETTINGS")" '(.hooks.PostToolUse // []) | length == 0' \
    "successful Claude Bash calls do not launch a journal hook"
assert_jq "$(cat "$HOOK_SETTINGS")" '.hooks.PostToolUseFailure |
    length == 1 and .[0].matcher == "Bash" and
    .[0].eeManaged == "ee-managed-harness-hook:bd-u875s.4" and (.[0].hooks | length) == 1' \
    "hook install writes one managed Bash failure command"
assert_jq "$install_out" 'any(.data.harnessInstall.snippets[]?; .id == "ee-ambient-session-capture-suggest" and .event == "Stop" and (.command | contains("capture") and contains("suggest") and contains("--from-recent")))' \
    "hook install JSON exposes session-end capture suggest hook"
log_event "recall_hooks_step" step hook_install command "ee hook claude-code --install" exit_code 0 elapsed_ms 0 \
    assertion "settings JSON merged"
log_event "recall_hooks_step" step hook_install_capture command "ee hook claude-code --install" exit_code 0 elapsed_ms 0 \
    assertion "session-end capture suggest hook advertised in JSON"

pre_cmd="$(jq -r '.hooks.PreToolUse[] | select((.eeManaged // "") | contains("bd-u875s.4")) | .hooks[0].command' "$HOOK_SETTINGS" | head -n 1)"
post_cmd="$(jq -r '.hooks.PostToolUseFailure[0].hooks[0].command // empty' "$HOOK_SETTINGS")"
assert_eq "$([ -n "$pre_cmd" ] && echo present || echo missing)" "present" \
    "managed PreToolUse command extracted"
assert_eq "$([ -n "$post_cmd" ] && echo present || echo missing)" "present" \
    "managed PostToolUseFailure command extracted"

step "simulate Claude Code PreToolUse edit payload"
pre_payload="$(jq -nc --arg cwd "$WS" '{hook_event_name:"PreToolUse",tool_name:"Edit",cwd:$cwd,tool_input:{file_path:"src/db/mod.rs"}}')"
pre_stdout="$LOG_DIR/pre_tool_use.stdout.json"
pre_stderr="$LOG_DIR/pre_tool_use.stderr.txt"
run_json_hook "pre_tool_use" "$pre_cmd" "$pre_payload" "$pre_stdout" "$pre_stderr"
pre_rc=$?
pre_out="$(cat "$pre_stdout")"
assert_eq "$pre_rc" "0" "PreToolUse hook exits zero"
assert_jq "$pre_out" '.hookSpecificOutput.hookEventName == "PreToolUse"' \
    "PreToolUse hook emits Claude hookSpecificOutput"
assert_jq "$pre_out" '.hookSpecificOutput.additionalContext | contains("storage-layer")' \
    "PreToolUse hook injects recall markdown"
assert_jq "$pre_out" '.hookSpecificOutput.additionalContext | contains("linker pressure")' \
    "PreToolUse hook includes failure memory"

# Claude Code 2.1.346 sends no tool_response for failed Bash commands (#98).
step "simulate Claude Code PostToolUseFailure Bash payload"
post_payload="$(jq -nc --arg cwd "$WS" '{
    hook_event_name:"PostToolUseFailure",
    tool_name:"Bash",
    session_id:"recall-hooks-98",
    cwd:$cwd,
    tool_input:{command:"ls not-here-dir"},
    error:"Exit code 2\nls: not-here-dir: No such file or directory"
}')"
post_stdout="$LOG_DIR/post_tool_use_failure.stdout.txt"
post_stderr="$LOG_DIR/post_tool_use_failure.stderr.txt"
run_json_hook "post_tool_use_failure" "$post_cmd" "$post_payload" "$post_stdout" "$post_stderr"
post_rc=$?
assert_eq "$post_rc" "0" "PostToolUseFailure hook exits zero"
assert_eq "$(cat "$post_stdout" "$post_stderr")" "" "failure hook stays silent"
journal_out="$(ee_json journal list --workspace "$WS" --session recall-hooks-98 --json)"
assert_jq "$journal_out" '.success == true and (.data.entries | length) == 1' \
    "one failed Bash call stores exactly one session entry"
assert_jq "$journal_out" '.data.entries[0] |
    .source == "hook" and .kind == "command_failure" and .sessionKey == "recall-hooks-98" and
    .structured.cmd == "ls not-here-dir" and .structured.exitCode == 2 and
    .structured.stderrTail == "ls: not-here-dir: No such file or directory"' \
    "journal records the command, exit code and diagnostic without the exit header"
log_event "recall_hooks_step" step post_tool_use_failure command "generated PostToolUseFailure command" exit_code "$post_rc" elapsed_ms 0 \
    assertion "journal capture recorded"

step "capture a Claude shell startup failure without an exit status"
startup_payload="$(jq -nc --arg cwd "$WS" '{
    hook_event_name:"PostToolUseFailure",
    tool_name:"Bash",
    session_id:"recall-hooks-startup",
    cwd:$cwd,
    tool_input:{command:"npm test"},
    error:"spawn /bin/bash ENOENT",
    is_interrupt:false
}')"
startup_stdout="$LOG_DIR/shell_startup_failure.stdout.txt"
startup_stderr="$LOG_DIR/shell_startup_failure.stderr.txt"
run_json_hook "shell_startup_failure" "$post_cmd" "$startup_payload" "$startup_stdout" "$startup_stderr"
startup_rc=$?
assert_eq "$startup_rc" "0" "shell startup failure hook exits zero"
assert_eq "$(cat "$startup_stdout" "$startup_stderr")" "" "startup failure hook stays silent"
journal_out="$(ee_json journal list --workspace "$WS" --session recall-hooks-startup --json)"
assert_jq "$journal_out" '.success == true and (.data.entries | length) == 1' \
    "one shell startup failure stores exactly one session entry"
assert_jq "$journal_out" '.data.entries[0] |
    .source == "hook" and .kind == "command_failure" and .sessionKey == "recall-hooks-startup" and
    .body == "Harness observed a Bash command failure." and
    .structured.cmd == "npm test" and (.structured | has("exitCode")) and
    .structured.exitCode == null and .structured.stderrTail == "spawn /bin/bash ENOENT"' \
    "startup diagnostic is retained without a fabricated exit status"

step "ignore an interrupted Claude failure event"
interrupt_payload="$(jq -c '.is_interrupt = true' <<<"$startup_payload")"
interrupt_stdout="$LOG_DIR/interrupted_failure.stdout.txt"
interrupt_stderr="$LOG_DIR/interrupted_failure.stderr.txt"
run_json_hook "interrupted_failure" "$post_cmd" "$interrupt_payload" "$interrupt_stdout" "$interrupt_stderr"
interrupt_rc=$?
assert_eq "$interrupt_rc" "0" "interrupted failure hook exits zero"
assert_eq "$(cat "$interrupt_stdout" "$interrupt_stderr")" "" "interrupted failure hook stays silent"
journal_out="$(ee_json journal list --workspace "$WS" --session recall-hooks-startup --json)"
assert_jq "$journal_out" '.success == true and (.data.entries | length) == 1' \
    "an interrupted failure event does not add a command failure"

harness_summary
