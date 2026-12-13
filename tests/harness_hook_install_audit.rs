//! bd-i0iiw.3 - read-only harness hook install-audit coverage.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
#[cfg(unix)]
use std::io::Write;
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Output, Stdio};

use ee::hooks::{
    HARNESS_HOOK_INSTALL_SCHEMA_V2, HarnessHookCounts, HarnessHookInstallOptions,
    HarnessHookTarget, generate_harness_hook_install,
};
use serde_json::{Value, json};
use tempfile::TempDir;

type TestResult = Result<(), String>;

#[cfg(unix)]
#[test]
fn workspace_authority_is_rechecked_on_first_use_and_after_revocation() -> TestResult {
    let root = TempDir::new().map_err(|error| error.to_string())?;
    let output = Command::new("bash")
        .env_clear()
        .env("PATH", std::env::var_os("PATH").ok_or("missing PATH")?)
        .env("EE_BIN", env!("CARGO_BIN_EXE_ee"))
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/e2e_recall_hooks.sh"))
        .arg("--workspace-authority")
        .arg(root.path())
        .output()
        .map_err(|error| error.to_string())?;
    let report = successful(output)?;
    assert_eq!(report["suite"], "workspace_authority");
    let events = report["events"].as_array().ok_or("missing CLI events")?;
    for turn in ["first", "grant", "revoked"] {
        for surface in [
            "source",
            "search",
            "pack",
            "resume",
            "preflight",
            "SessionStart",
            "PreToolUse",
        ] {
            let step = format!("{turn}.{surface}");
            let count = events.iter().filter(|row| row["step"] == step).count();
            assert_eq!(count, 1, "missing or repeated workspace check {step}");
        }
    }
    assert_eq!(events.len(), 29);
    println!("{report}");
    Ok(())
}

#[cfg(unix)]
fn isolated_command(program: &str, root: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(root)
        .env("EE_EMBED_DOWNLOAD", "off")
        .env("EE_EMBED_MODEL_DIR", root.join("no-model"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("EE_AMBIENT_CONTEXT", "true")
        .env("EE_AMBIENT_CONTEXT_VERBOSITY", "standard")
        .env("EE_AMBIENT_CONTEXT_STATE_DIR", root.join(".ee/hook-state"))
        .env("RUST_LOG", "off");
    command
}

#[cfg(unix)]
fn successful(output: Output) -> Result<Value, String> {
    if !output.status.success() {
        return Err(format!(
            "command failed: {:?}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    serde_json::from_slice(&output.stdout).map_err(|error| {
        format!(
            "invalid JSON: {error}: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

#[cfg(unix)]
fn hook_argv_probe_binary(root: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;

    let binary = root.join("ee-hook-argv-probe");
    fs::write(
        &binary,
        r#"#!/usr/bin/env python3
import json, pathlib, sys
with pathlib.Path("hook-argv.jsonl").open("a", encoding="utf-8") as stream:
    stream.write(json.dumps(sys.argv) + "\n")
print(json.dumps({"success": True, "degraded": [], "data": {"ambientContext": {"text": "Preserve release evidence.", "omittedBlocks": 0}, "suggestions": []}}))
"#,
    )
    .map_err(|error| error.to_string())?;
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
        .map_err(|error| error.to_string())?;
    Ok(binary)
}

#[cfg(unix)]
fn run_generated_hook(root: &Path, command: &str, event: &[u8]) -> Result<Output, String> {
    let mut child = isolated_command("sh", root)
        .args(["-c", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    if let Err(error) = child
        .stdin
        .take()
        .ok_or("missing hook stdin")?
        .write_all(event)
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(error.to_string());
    }
    child.wait_with_output().map_err(|error| error.to_string())
}

#[cfg(unix)]
#[test]
fn generated_session_hook_keeps_tasks_literal_through_the_cli_parser() -> TestResult {
    use clap::Parser as _;

    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let root = temp.path();
        let binary = hook_argv_probe_binary(root)?;
        let mut opts = options(target, &root.join("settings.json"), false, false);
        opts.ee_binary_path = Some(binary);
        let report = generate_harness_hook_install(&opts).map_err(|error| error.message())?;
        let snippet = report
            .snippets
            .iter()
            .find(|snippet| snippet.event == "SessionStart")
            .ok_or("SessionStart snippet missing")?;
        for (index, task) in [
            "--help",
            "--database=other.db",
            "--max-tokens=1",
            "--workspace=other",
            "--",
            "- prepare release",
            "Release 'quoted' files\n$(touch hook-task-sentinel)",
        ]
        .into_iter()
        .enumerate()
        {
            let event = json!({
                "cwd": root,
                "session_id": format!("literal-task-{index}"),
                "task": task,
                "hook_event_name": "SessionStart"
            });
            let output = run_generated_hook(root, &snippet.command, event.to_string().as_bytes())?;
            assert!(output.stderr.is_empty());
            let response = successful(output)?;
            assert!(
                response["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .is_some_and(|text| text.contains("Preserve release evidence."))
            );
            let calls = fs::read_to_string(root.join("hook-argv.jsonl"))
                .map_err(|error| error.to_string())?;
            assert_eq!(calls.lines().count(), index + 1);
            let argv: Vec<String> =
                serde_json::from_str(calls.lines().last().ok_or("hook argv missing")?)
                    .map_err(|error| error.to_string())?;
            // Parse what the generated Python actually passed, using the real
            // CLI contract. A successful fixture response alone cannot detect
            // tasks that Clap would interpret as flags or built-in help.
            let parsed = ee::cli::Cli::try_parse_from(argv).map_err(|error| error.to_string())?;
            assert_eq!(parsed.workspace.as_deref(), Some(Path::new(".")));
            let Some(ee::cli::Command::Orient(orient)) = parsed.command else {
                return Err("session hook did not invoke orient".to_owned());
            };
            assert_eq!(orient.task, task);
            assert_eq!(orient.database, None);
            assert_eq!(orient.max_tokens, 1072);
            assert_eq!(orient.candidate_pool, Some(20));
            assert!(orient.fast && orient.include_primer && orient.use_daemon);
        }
        assert!(!root.join("hook-task-sentinel").exists());
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn generated_hooks_ignore_invalid_events_without_invoking_ee_or_recording_state() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let root = temp.path();
        let binary = hook_argv_probe_binary(root)?;
        let mut opts = options(target, &root.join("settings.json"), false, false);
        opts.ee_binary_path = Some(binary);
        let report = generate_harness_hook_install(&opts).map_err(|error| error.message())?;
        assert_eq!(report.snippets.len(), 4);
        for snippet in &report.snippets {
            for event in ["", "{", "null", "42", "true", "[]", "\"unexpected\""] {
                let output = run_generated_hook(root, &snippet.command, event.as_bytes())?;
                assert!(output.status.success(), "{}: {event:?}", snippet.event);
                assert!(output.stdout.is_empty(), "{}: {event:?}", snippet.event);
                assert!(output.stderr.is_empty(), "{}: {event:?}", snippet.event);
                assert!(
                    !root.join("hook-argv.jsonl").exists(),
                    "{} invoked EE for invalid input {event:?}",
                    snippet.event
                );
                assert!(
                    !root.join(".ee").exists(),
                    "{} wrote hook state for invalid input {event:?}",
                    snippet.event
                );
            }
        }
        // Positive controls prove both session wrappers can invoke the same
        // executable from this launcher when a valid event is supplied.
        for (index, id) in [
            "ee-ambient-session-orient",
            "ee-ambient-session-capture-suggest",
        ]
        .into_iter()
        .enumerate()
        {
            let snippet = report
                .snippets
                .iter()
                .find(|snippet| snippet.id == id)
                .ok_or("session snippet missing")?;
            let event = json!({
                "cwd": root, "session_id": id, "hook_event_name": snippet.event
            });
            let output = run_generated_hook(root, &snippet.command, event.to_string().as_bytes())?;
            assert!(output.status.success());
            assert!(output.stderr.is_empty());
            let calls = fs::read_to_string(root.join("hook-argv.jsonl"))
                .map_err(|error| error.to_string())?;
            assert_eq!(calls.lines().count(), index + 1);
        }
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn workspace_daemon_serves_real_hook_reads_and_falls_back_without_crossing_stores() -> TestResult {
    // isolated_command isolates "HOME" and "XDG_DATA_HOME".
    let temp = TempDir::new().map_err(|error| error.to_string())?;
    let root = temp.path();
    let binary = env!("CARGO_BIN_EXE_ee");
    let other = root.join("other");
    fs::create_dir_all(&other).map_err(|error| error.to_string())?;
    for (workspace, content) in [
        (root, "Release alpha checksums. anchor:path:src/release.rs"),
        (
            other.as_path(),
            "Release beta signatures. anchor:path:src/release.rs",
        ),
    ] {
        successful(
            isolated_command(binary, workspace)
                .args(["init", "--workspace", ".", "--json"])
                .output()
                .map_err(|error| error.to_string())?,
        )?;
        successful(
            isolated_command(binary, workspace)
                .args([
                    "remember",
                    content,
                    "--level",
                    "procedural",
                    "--kind",
                    "rule",
                    "--json",
                ])
                .output()
                .map_err(|error| error.to_string())?,
        )?;
    }
    let orient = [
        "orient",
        "release",
        "--fast",
        "--include-primer",
        "--format",
        "hook",
        "--fields",
        "command,ambientContext",
        "--max-tokens",
        "1072",
        "--use-daemon",
    ];
    let recall = [
        "recall",
        "--path",
        "src/release.rs",
        "--budget-tokens",
        "400",
        "--format",
        "hook",
        "--fields",
        "command,ambientContext",
        "--use-daemon",
    ];
    let read = |workspace: &Path, args: &[&str], socket: Option<&Path>| -> Result<Value, String> {
        let mut command = isolated_command(binary, workspace);
        command.args(args);
        if let Some(socket) = socket {
            command.arg("--daemon-socket").arg(socket);
        }
        successful(command.output().map_err(|error| error.to_string())?)
    };
    let has_fallback = |response: &Value| {
        response["degraded"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["code"] == "daemon_memory_read_fallback")
        })
    };
    // A SHORT, DEFINITELY-ABSENT socket path, not one under `root`.
    //
    // `root` is a tempdir, and on an RCH worker `root.join("missing.sock")` measured about 101
    // bytes against a usable `sun_path` of 107 on Linux -- six bytes of headroom that nothing
    // asserted. That matters because `daemon_memory_read_fallback` is emitted for ANY unusable
    // socket: absent, too long for `sun_path`, or under an unreadable parent. So if the path
    // had ever crossed the limit this assertion would still have passed, while testing the
    // length limit instead of the missing daemon it names
    // (bd-env-satisfied-failure-assertions-0y1e9).
    //
    // Under /tmp the path is ~30 bytes, so absence is the only reason the connect can fail.
    // The pid keeps it unique per run; nothing ever creates it.
    let missing_socket =
        PathBuf::from("/tmp").join(format!("eeha-{}-missing.sock", std::process::id()));
    let missing = read(root, &orient, Some(&missing_socket))?;
    assert!(
        !missing_socket.exists(),
        "the fixture's socket must be ABSENT, or this arm proves nothing: {}",
        missing_socket.display()
    );
    assert!(
        has_fallback(&missing),
        "missing daemon must be observable: {missing}"
    );
    assert!(
        missing["data"]["ambientContext"]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("alpha checksums")
    );
    successful(
        isolated_command(binary, root)
            .env("EE_DAEMON_WARM", "off")
            .args(["daemon", "start", "--json"])
            .output()
            .map_err(|error| error.to_string())?,
    )?;
    let checks = std::panic::catch_unwind(|| -> TestResult {
        for args in [&orient[..], &recall[..]] {
            let warm = read(root, args, None)?;
            assert!(
                !has_fallback(&warm),
                "same-workspace read must be SERVED BY THE DAEMON, not by the \
                 in-process fallback. The predicate here is the absence of \
                 `daemon_memory_read_fallback` from degraded[] -- it is NOT \
                 whether the call succeeded, and the envelope below will \
                 normally carry success:true either way, because falling back \
                 still answers the question. Read degraded[] first: a \
                 `Daemon attempt deadline exceeded` message means the daemon \
                 did not answer in time rather than that it answered wrongly, \
                 which is a timing condition and is graded differently from a \
                 store-crossing bug. Saying \"must execute successfully\" here \
                 sent one reader looking for an execution failure that had not \
                 happened: {warm}"
            );
            let text = warm["data"]["ambientContext"]["text"]
                .as_str()
                .ok_or("ambient text missing")?;
            assert!(
                text.contains("alpha checksums"),
                "real memory missing: {warm}"
            );
            assert!(!text.contains("beta signatures"));
            let mismatch = read(
                &other,
                args,
                Some(&ee::daemon::workspace_daemon_socket_path(root)),
            )?;
            assert!(
                has_fallback(&mismatch),
                "wrong-workspace daemon must be refused: {mismatch}"
            );
            let text = mismatch["data"]["ambientContext"]["text"]
                .as_str()
                .ok_or("fallback text missing")?;
            assert!(
                text.contains("beta signatures"),
                "fallback must read the requested workspace: {mismatch}"
            );
            assert!(!text.contains("alpha checksums"));
        }
        // Exercise both actual generated memory-read snippets against the daemon.
        let mut install = options(
            HarnessHookTarget::Codex,
            &root.join("managed-hooks.json"),
            false,
            false,
        );
        install.ee_binary_path = Some(PathBuf::from(binary));
        let report = generate_harness_hook_install(&install).map_err(|error| error.message())?;
        for (event_name, surface, tool_input) in [
            (
                "SessionStart",
                "session_start_orient",
                serde_json::json!({}),
            ),
            (
                "PreToolUse",
                "pre_edit_recall",
                serde_json::json!({"file_path": root.join("src/release.rs")}),
            ),
        ] {
            let snippet = report
                .snippets
                .iter()
                .find(|snippet| snippet.event == event_name)
                .ok_or("memory-read snippet missing")?;
            let mut child = isolated_command("sh", root)
                .args(["-c", &snippet.command])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| error.to_string())?;
            child.stdin.take().ok_or("hook stdin missing")?.write_all(serde_json::json!({"cwd": root, "session_id": "daemon", "task": "release", "hook_event_name": event_name, "tool_name": "Edit", "tool_input": tool_input}).to_string().as_bytes()).map_err(|error| error.to_string())?;
            let hook = successful(
                child
                    .wait_with_output()
                    .map_err(|error| error.to_string())?,
            )?;
            assert!(
                hook["hookSpecificOutput"]["additionalContext"]
                    .as_str()
                    .unwrap_or_default()
                    .contains("alpha checksums")
            );
            let state: Value = serde_json::from_slice(
                &fs::read(root.join(format!(".ee/hook-state/{surface}.last.json")))
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            assert_eq!(state["outcome"], "emitted");
            assert!(
                !state["degradedCodes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|code| code == "daemon_memory_read_fallback")
            );
        }
        Ok(())
    });
    let stopped = successful(
        isolated_command(binary, root)
            .args(["daemon", "stop", "--json"])
            .output()
            .map_err(|error| error.to_string())?,
    );
    stopped?;
    match checks {
        Ok(result) => result,
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

#[cfg(unix)]
#[test]
fn generated_session_hook_delivers_context_and_records_runtime_outcomes() -> TestResult {
    // isolated_command isolates "HOME" and "XDG_DATA_HOME".
    let temp = TempDir::new().map_err(|error| error.to_string())?;
    let root = temp.path();
    let binary = env!("CARGO_BIN_EXE_ee");
    successful(
        isolated_command(binary, root)
            .args(["init", "--workspace", ".", "--json"])
            .output()
            .map_err(|error| error.to_string())?,
    )?;
    for content in [
        "Verify release checksums before publishing.",
        "Run release tests on the target host.",
        "Keep release artifacts reproducible.",
    ] {
        successful(
            isolated_command(binary, root)
                .args([
                    "remember",
                    content,
                    "--workspace",
                    ".",
                    "--level",
                    "procedural",
                    "--kind",
                    "rule",
                    "--source",
                    "file://release-notes.md",
                    "--json",
                ])
                .output()
                .map_err(|error| error.to_string())?,
        )?;
    }
    let settings = root.join("hooks.json");
    let mut install = options(HarnessHookTarget::Codex, &settings, true, false);
    install.ee_binary_path = Some(PathBuf::from(binary));
    let report = generate_harness_hook_install(&install).map_err(|error| error.message())?;
    let snippet = report
        .snippets
        .iter()
        .find(|snippet| snippet.event == "SessionStart")
        .ok_or("SessionStart snippet missing")?;
    let invoke = |command: &str, session: &str, task: &str| -> Result<Output, String> {
        let mut child = isolated_command("sh", root)
            .args(["-c", command])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())?;
        let event = serde_json::json!({"cwd": root, "session_id": session, "task": task, "hook_event_name": "SessionStart"});
        child
            .stdin
            .take()
            .ok_or("missing stdin")?
            .write_all(event.to_string().as_bytes())
            .map_err(|error| error.to_string())?;
        child.wait_with_output().map_err(|error| error.to_string())
    };
    // THE HOOK IS FAIL-OPEN, so "emitted nothing" is three different states
    // wearing one appearance: a dedup hit, an internal error, and a missing ee
    // binary all exit 0 with empty stdout -- this test asserts the last two of
    // those further down. Handed that to `successful`, the whole diagnosis is
    // `invalid JSON: EOF while parsing a value at line 1 column 0: `, which is
    // what a 2026-10-23 dispatch actually returned and which names none of the
    // three. The outcome IS recorded, in the state file this test already reads
    // below, so read it here instead of reporting the emptiness.
    let first = invoke(&snippet.command, "first", "prepare release")?;
    if first.stdout.is_empty() {
        let recorded = root.join(".ee/hook-state/session_start_orient.last.json");
        return Err(format!(
            "the SessionStart hook emitted nothing on its FIRST invocation, so \
             there is no context to check. Exit {:?} with empty stdout is also \
             what a dedup hit and an internal error look like here, so read the \
             recorded outcome rather than this emptiness.\nstate {}: {}\nstderr: {}",
            first.status.code(),
            recorded.display(),
            fs::read_to_string(&recorded).unwrap_or_else(|error| format!("<unreadable: {error}>")),
            String::from_utf8_lossy(&first.stderr)
        ));
    }
    let response = successful(first)?;
    let context = response["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .ok_or("hook must inject context")?;
    assert!(
        context.contains("Verify release checksums"),
        "actual stored rule must reach the hook: {context}"
    );
    assert!(
        context.contains("file://release-notes.md"),
        "context must preserve original source provenance"
    );
    assert!(
        !context.contains("output_budget_unsatisfiable"),
        "hook must not inject a withheld-payload diagnostic"
    );
    assert!(
        ee::pack::estimate_tokens_default(context) <= 1200,
        "full injected context, including header, must fit the installed budget"
    );
    let state_path = root.join(".ee/hook-state/session_start_orient.last.json");
    let state: Value =
        serde_json::from_slice(&fs::read(&state_path).map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
    assert_eq!(state["outcome"], "emitted");
    assert_eq!(state["emittedBytes"], context.len());
    let duplicate = invoke(&snippet.command, "first", "prepare release")?;
    assert!(duplicate.status.success());
    assert!(
        duplicate.stdout.is_empty(),
        "same-session context must be deduplicated"
    );

    let literal = successful(invoke(
        &snippet.command,
        "leading-hyphen-task",
        "- prepare release",
    )?)?;
    assert!(
        literal["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .is_some_and(|text| text.contains("Verify release checksums")),
        "a leading-hyphen task must still retrieve real stored context: {literal}"
    );

    // A real exec failure must remain fail-open but be visible even though
    // the installed settings still contain the fresh, working snippet.
    let mut broken = install.clone();
    broken.install = false;
    broken.ee_binary_path = Some(root.join("missing-ee"));
    let broken_report = generate_harness_hook_install(&broken).map_err(|error| error.message())?;
    let broken_command = &broken_report
        .snippets
        .iter()
        .find(|snippet| snippet.event == "SessionStart")
        .ok_or("broken test snippet missing")?
        .command;
    let failed = invoke(broken_command, "second", "prepare release")?;
    assert!(
        failed.status.success(),
        "hook failures must leave the harness running"
    );
    assert!(failed.stdout.is_empty());
    let audit = successful(
        isolated_command(binary, root)
            .args(["hook", "status", "--settings-path"])
            .arg(&settings)
            .args(["--ee-binary", binary, "--json"])
            .output()
            .map_err(|error| error.to_string())?,
    )?;
    assert_eq!(audit["data"]["installAudit"]["status"], "fresh");
    assert!(
        audit["data"]["installAudit"]["findings"]
            .as_array()
            .ok_or("missing findings")?
            .iter()
            .any(|finding| finding["code"] == "hook_invocation_failed")
    );
    assert_eq!(
        audit["data"]["lastInvocations"][0]["outcome"],
        "command_error"
    );
    Ok(())
}

fn options(
    target: HarnessHookTarget,
    settings_path: &Path,
    install: bool,
    undo: bool,
) -> HarnessHookInstallOptions {
    HarnessHookInstallOptions {
        target,
        workspace: settings_path
            .parent()
            .unwrap_or_else(|| Path::new("/tmp"))
            .to_path_buf(),
        settings_path: Some(settings_path.to_path_buf()),
        install,
        undo,
        ee_binary_path: Some(PathBuf::from("/usr/local/bin/ee")),
    }
}

#[cfg(unix)]
#[test]
fn generated_ambient_hooks_preserve_context_and_converge_after_contention() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let root = temp.path();
        let mut opts = options(target, &root.join("settings.json"), false, false);
        opts.ee_binary_path = Some(root.join("ee"));
        let report = generate_harness_hook_install(&opts).map_err(|error| error.message())?;
        let ambient: Vec<_> = report
            .snippets
            .iter()
            .filter(|snippet| snippet.id.starts_with("ee-ambient-"))
            .collect();
        assert_eq!(ambient.len(), 3);
        let commands: Vec<_> = ambient.iter().map(|snippet| &snippet.command).collect();
        let events: Vec<_> = ambient.iter().map(|snippet| &snippet.event).collect();
        let event = json!({"cwd": root, "commands": commands, "events": events});
        // The fixture only supplies an EE response. Every child executes the
        // complete generated shell/Python wrapper and its real state helper.
        let probe = r####"import concurrent.futures, glob, json, os, subprocess, sys, time
data = json.load(sys.stdin)
root = data["cwd"]
barrier = os.path.join(root, "barrier")
os.makedirs(barrier)
stub = os.path.join(root, "ee")
with open(stub, "w", encoding="utf-8") as f:
    f.write('''#!/usr/bin/env python3
import json, os, time
root = os.environ["HOOK_TEST_BARRIER"]
with open(os.path.join(root, str(os.getpid())), "w") as f:
    f.write("ready")
deadline = time.monotonic() + 10
while not os.path.exists(os.path.join(root, "release")):
    if time.monotonic() >= deadline:
        raise RuntimeError("test barrier timed out")
    time.sleep(0.005)
print(json.dumps({"success": True, "degraded": [], "data": {"ambientContext": {"text": "Verify release checksums. provenance=file://release.md", "omittedBlocks": 0}, "suggestions": [{"proposedFields": {"content": "Verify release checksums.", "kind": "rule"}, "confidence": 0.8, "acceptCommand": "ee capture accept candidate", "rejectCommand": "ee capture reject candidate"}]}}))
''')
os.chmod(stub, 0o700)
env = dict(os.environ, HOOK_TEST_BARRIER=barrier)
events = data["events"]
def invoke(index):
    event = {"cwd": root, "session_id": "concurrent-session", "hook_event_name": events[index % 3], "tool_input": {"file_path": "src/lib.rs"}}
    result = subprocess.run(["/bin/sh", "-c", data["commands"][index % 3]], input=json.dumps(event), text=True, capture_output=True, env=env, timeout=15)
    assert result.returncode == 0, (result.returncode, result.stdout, result.stderr)
    assert not result.stderr, result.stderr
    return (index % 3, result.stdout)
with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
    pending = [pool.submit(invoke, index) for index in range(6)]
    deadline = time.monotonic() + 8
    while len(os.listdir(barrier)) != 6 and time.monotonic() < deadline:
        time.sleep(0.005)
    ready = os.listdir(barrier)
    with open(os.path.join(barrier, "release"), "w") as f:
        f.write("go")
    results = [item.result() for item in pending]
assert len(ready) == 6, ("EE fixture processes did not start before barrier deadline", ready, results)
for index in range(3):
    emitted = [text for surface, text in results if surface == index and text]
    # A timed-out lock intentionally admits context. Scheduler delay can
    # therefore produce two valid emissions; it must never lose the context.
    assert 1 <= len(emitted) <= 2, (events[index], results)
    for text in emitted:
        payload = json.loads(text)["hookSpecificOutput"]
        assert payload["hookEventName"] == events[index], payload
        assert "Verify release checksums." in payload["additionalContext"], payload
state = os.environ["EE_AMBIENT_CONTEXT_STATE_DIR"]
with open(os.path.join(state, "ambient_context_seen.json"), encoding="utf-8") as f:
    concurrent_seen = json.load(f)
assert isinstance(concurrent_seen, dict) and 1 <= len(concurrent_seen) <= 3, concurrent_seen
# Once contention ends, each surface converges to one retained key. A
# fail-open race must not leave corrupt JSON or permanently disable dedup.
for index in range(3):
    _, first = invoke(index)
    if first:
        payload = json.loads(first)["hookSpecificOutput"]
        assert payload["hookEventName"] == events[index], payload
        assert "Verify release checksums." in payload["additionalContext"], payload
    _, repeated = invoke(index)
    assert not repeated, (events[index], "uncontended repetition must be suppressed", repeated)
with open(os.path.join(state, "ambient_context_seen.json"), encoding="utf-8") as f:
    seen = json.load(f)
assert len(seen) == 3, seen
assert {key.split(":", 1)[0] for key in seen} == {"pre_edit_recall", "session_start_orient", "session_end_capture_suggest"}, seen
for path in glob.glob(os.path.join(state, "*.last.json")):
    with open(path, encoding="utf-8") as f:
        assert json.load(f)["outcome"] in ("emitted", "duplicate")
assert not glob.glob(os.path.join(state, ".ee-hook-*.tmp"))
"####;
        let mut child = isolated_command("python3", root)
            .args(["-c", probe])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())?;
        child
            .stdin
            .take()
            .ok_or("missing concurrency probe stdin")?
            .write_all(event.to_string().as_bytes())
            .map_err(|error| error.to_string())?;
        let output = child
            .wait_with_output()
            .map_err(|error| error.to_string())?;
        assert!(
            output.status.success(),
            "{target:?} concurrent hook probe failed: {} code={:?}\nstdout: {}\nstderr: {}",
            output.status,
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }
    Ok(())
}

fn audit_status(target: HarnessHookTarget, settings_path: &Path) -> Result<String, String> {
    let report = generate_harness_hook_install(&options(target, settings_path, false, false))
        .map_err(|error| error.message())?;
    Ok(report.install_audit.status)
}

fn settings_sidecar(settings_path: &Path, suffix: &str) -> PathBuf {
    let mut name = settings_path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[test]
fn reinstall_undo_restores_latest_user_settings_and_preserves_older_backups() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let path = temp.path().join("settings.json");
        let original = b"{\"theme\":\"dark\",\"hooks\":{}}\n";
        fs::write(&path, original).map_err(|error| error.to_string())?;
        generate_harness_hook_install(&options(target, &path, true, false))
            .map_err(|error| error.message())?;

        let mut edited: Value =
            serde_json::from_slice(&fs::read(&path).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        edited["theme"] = json!("light");
        edited["userSettingAddedLater"] = json!({"enabled": true});
        edited["hooks"]["UserPromptSubmit"] = json!([{
            "hooks": [{"type": "command", "command": "echo keep-my-hook"}]
        }]);
        let before_upgrade =
            serde_json::to_string_pretty(&edited).map_err(|error| error.to_string())? + "\n";
        fs::write(&path, &before_upgrade).map_err(|error| error.to_string())?;
        let mut upgrade = options(target, &path, true, false);
        upgrade.ee_binary_path = Some(PathBuf::from("/opt/updated/ee"));
        let changed = generate_harness_hook_install(&upgrade).map_err(|error| error.message())?;
        assert_eq!(changed.written_paths.len(), 1);
        let backup = settings_sidecar(&path, ".ee-backup");
        let receipt = settings_sidecar(&path, ".ee-backup.receipt.json");
        let backup_bytes = fs::read(&backup).map_err(|error| error.to_string())?;
        let receipt_bytes = fs::read(&receipt).map_err(|error| error.to_string())?;
        assert_eq!(backup_bytes, before_upgrade.as_bytes());
        for bytes in [original.as_slice(), before_upgrade.as_bytes()] {
            let archive =
                settings_sidecar(&path, &format!(".ee-backup.sha256-{}", sha256_hex(bytes)));
            assert_eq!(fs::read(archive).map_err(|error| error.to_string())?, bytes);
        }

        let repeated = generate_harness_hook_install(&upgrade).map_err(|error| error.message())?;
        assert!(repeated.written_paths.is_empty());
        assert_eq!(
            fs::read(&backup).map_err(|error| error.to_string())?,
            backup_bytes
        );
        assert_eq!(
            fs::read(&receipt).map_err(|error| error.to_string())?,
            receipt_bytes
        );
        let undo = options(target, &path, false, true);
        assert_eq!(
            generate_harness_hook_install(&undo)
                .map_err(|error| error.message())?
                .written_paths
                .len(),
            1
        );
        assert_eq!(
            fs::read(&path).map_err(|error| error.to_string())?,
            before_upgrade.as_bytes()
        );
        assert!(
            generate_harness_hook_install(&undo)
                .map_err(|error| error.message())?
                .written_paths
                .is_empty()
        );
        assert_eq!(
            fs::read(&receipt).map_err(|error| error.to_string())?,
            receipt_bytes
        );
    }
    Ok(())
}

#[test]
fn undo_refuses_later_user_edits_and_tampered_recovery_data() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        for changed_file in ["settings", "backup", "receipt"] {
            let temp = TempDir::new().map_err(|error| error.to_string())?;
            let path = temp.path().join("settings.json");
            fs::write(&path, "{\"original\":true}\n").map_err(|error| error.to_string())?;
            generate_harness_hook_install(&options(target, &path, true, false))
                .map_err(|error| error.message())?;
            let backup = settings_sidecar(&path, ".ee-backup");
            let receipt = settings_sidecar(&path, ".ee-backup.receipt.json");
            let changed_path = match changed_file {
                "settings" => &path,
                "backup" => &backup,
                _ => &receipt,
            };
            fs::write(changed_path, "{\"laterUserChange\":true}\n")
                .map_err(|error| error.to_string())?;
            let before = [&path, &backup, &receipt].map(fs::read);
            let error = generate_harness_hook_install(&options(target, &path, false, true))
                .expect_err("undo must reject changed data");
            assert!(
                error.message().contains(if changed_file == "settings" {
                    "changed since installation"
                } else {
                    "undo receipt"
                }),
                "{}",
                error.message()
            );
            for (path, expected) in [&path, &backup, &receipt].into_iter().zip(before) {
                assert_eq!(
                    fs::read(path).map_err(|error| error.to_string())?,
                    expected.map_err(|error| error.to_string())?
                );
            }
        }
    }
    Ok(())
}

#[test]
fn undo_of_initial_install_leaves_empty_json_and_repeats_without_writes() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let path = temp.path().join("new-directory/settings.json");
        generate_harness_hook_install(&options(target, &path, true, false))
            .map_err(|error| error.message())?;
        let receipt: Value = serde_json::from_slice(
            &fs::read(settings_sidecar(&path, ".ee-backup.receipt.json"))
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(receipt["original_file_existed"], false);
        let undo = options(target, &path, false, true);
        assert_eq!(
            generate_harness_hook_install(&undo)
                .map_err(|error| error.message())?
                .written_paths
                .len(),
            1
        );
        assert_eq!(fs::read(&path).map_err(|error| error.to_string())?, b"{}\n");
        assert!(
            generate_harness_hook_install(&undo)
                .map_err(|error| error.message())?
                .written_paths
                .is_empty()
        );
    }
    Ok(())
}

#[test]
fn legacy_backup_requires_manual_merge_and_survives_a_verified_upgrade() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let path = temp.path().join("settings.json");
        let backup = settings_sidecar(&path, ".ee-backup");
        let current = b"{\"newerUserSetting\":true}\n";
        let historical = b"{\"firstBackup\":true}\n";
        fs::write(&path, current).map_err(|error| error.to_string())?;
        fs::write(&backup, historical).map_err(|error| error.to_string())?;
        let error = generate_harness_hook_install(&options(target, &path, false, true))
            .expect_err("receipt-free legacy undo cannot authorize overwriting later settings");
        assert!(error.message().contains("no undo receipt"));
        assert_eq!(fs::read(&path).map_err(|error| error.to_string())?, current);
        assert_eq!(
            fs::read(&backup).map_err(|error| error.to_string())?,
            historical
        );
        generate_harness_hook_install(&options(target, &path, true, false))
            .map_err(|error| error.message())?;
        let archive = settings_sidecar(
            &path,
            &format!(".ee-backup.sha256-{}", sha256_hex(historical)),
        );
        assert_eq!(
            fs::read(archive).map_err(|error| error.to_string())?,
            historical
        );
        generate_harness_hook_install(&options(target, &path, false, true))
            .map_err(|error| error.message())?;
        assert_eq!(fs::read(&path).map_err(|error| error.to_string())?, current);
    }
    Ok(())
}

#[test]
fn install_audit_reports_missing_fresh_and_docs() -> TestResult {
    let temp = TempDir::new().map_err(|error| error.to_string())?;
    let settings_path = temp.path().join("codex-hooks.json");

    let missing = generate_harness_hook_install(&options(
        HarnessHookTarget::Codex,
        &settings_path,
        false,
        false,
    ))
    .map_err(|error| error.message())?;
    if missing.install_audit.status != "missing_hook" {
        return Err(format!(
            "missing config should report missing_hook, got {}",
            missing.install_audit.status
        ));
    }
    if missing.install_audit.hook_missing_count == 0 {
        return Err("missing audit should count missing installable hooks".to_owned());
    }
    assert_eq!(missing.schema, HARNESS_HOOK_INSTALL_SCHEMA_V2);
    assert_eq!(missing.install_audit.duplicate_event_count, Some(0));
    assert_eq!(missing.install_audit.duplicate_hook_count, Some(0));
    assert!(
        missing
            .install_audit
            .findings
            .iter()
            .filter(|finding| finding.code == "missing_hook")
            .all(|finding| finding.hook_counts == Some(HarnessHookCounts::default()))
    );
    if !missing.written_paths.is_empty() || settings_path.exists() {
        return Err("read-only audit must not write a missing settings file".to_owned());
    }
    for doc_id in ["recall_hooks", "primer_hooks", "journal_hooks"] {
        if !missing
            .install_audit
            .docs
            .iter()
            .any(|doc| doc.id == doc_id)
        {
            return Err(format!("missing audit doc link {doc_id}"));
        }
    }
    if !missing
        .install_audit
        .repair_plan
        .iter()
        .any(|repair| repair.action == "install_or_refresh_hooks" && repair.mutates_state)
    {
        return Err("missing audit should emit explicit install repair plan".to_owned());
    }

    generate_harness_hook_install(&options(
        HarnessHookTarget::Codex,
        &settings_path,
        true,
        false,
    ))
    .map_err(|error| error.message())?;
    let fresh = generate_harness_hook_install(&options(
        HarnessHookTarget::Codex,
        &settings_path,
        false,
        false,
    ))
    .map_err(|error| error.message())?;
    if fresh.install_audit.status != "fresh" {
        return Err(format!(
            "installed hooks should report fresh, got {}",
            fresh.install_audit.status
        ));
    }
    if fresh.install_audit.hook_fresh_count == 0 || fresh.install_audit.hook_stale_count != 0 {
        return Err("fresh audit should count fresh hooks and no stale hooks".to_owned());
    }
    if !fresh.install_audit.repair_plan.is_empty() {
        return Err("fresh audit should not emit repair actions".to_owned());
    }
    assert_eq!(fresh.install_audit.duplicate_event_count, Some(0));
    assert_eq!(fresh.install_audit.duplicate_hook_count, Some(0));
    for finding in &fresh.install_audit.findings {
        if finding.code == "hook_present_fresh" {
            assert_eq!(
                finding.hook_counts,
                Some(HarnessHookCounts {
                    managed_count: 1,
                    legacy_unmanaged_count: 0,
                    ee_hook_count: 1,
                    duplicate_count: 0,
                })
            );
        }
    }

    Ok(())
}

#[test]
fn install_audit_reclaims_exact_commands_without_metadata() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings_path = temp.path().join("settings.json");
        let install = options(target, &settings_path, true, false);
        let initial = generate_harness_hook_install(&install).map_err(|error| error.message())?;
        let mut document: Value =
            serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
        for groups in document["hooks"].as_object_mut().unwrap().values_mut() {
            for group in groups.as_array_mut().unwrap() {
                group.as_object_mut().unwrap().remove("eeManaged");
            }
        }
        fs::write(
            &settings_path,
            serde_json::to_vec_pretty(&document).unwrap(),
        )
        .unwrap();

        let repaired = generate_harness_hook_install(&install).map_err(|error| error.message())?;
        assert_eq!(repaired.install_audit.status, "fresh");
        assert_eq!(repaired.install_audit.hook_fresh_count, 4);
        let repaired_bytes = fs::read(&settings_path).unwrap();
        let repaired_document: Value = serde_json::from_slice(&repaired_bytes).unwrap();
        for snippet in &initial.snippets {
            let groups = repaired_document["hooks"][&snippet.event]
                .as_array()
                .unwrap();
            assert_eq!(
                groups.len(),
                1,
                "metadata loss must not append another group"
            );
            assert_eq!(groups[0]["eeManaged"], initial.markers.entry_marker);
            let hooks = groups[0]["hooks"].as_array().unwrap();
            assert_eq!(hooks.len(), 1);
            assert_eq!(hooks[0]["type"], "command");
            assert_eq!(hooks[0]["command"], snippet.command);
        }
        let repeated = generate_harness_hook_install(&install).map_err(|error| error.message())?;
        assert!(repeated.written_paths.is_empty());
        assert_eq!(fs::read(&settings_path).unwrap(), repaired_bytes);
    }
    Ok(())
}

#[test]
fn install_audit_detects_and_repairs_duplicate_commands_per_event() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        for (same_group, strip_first_marker, strip_duplicate_marker, managed_count) in [
            (false, false, false, 2),
            (false, false, true, 1),
            (false, true, true, 0),
            (true, false, false, 2),
            (true, true, true, 0),
        ] {
            let temp = TempDir::new().map_err(|error| error.to_string())?;
            let settings_path = temp.path().join("settings.json");
            let install = options(target, &settings_path, true, false);
            generate_harness_hook_install(&install).map_err(|error| error.message())?;
            let mut document: Value =
                serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
            for groups in document["hooks"].as_object_mut().unwrap().values_mut() {
                let groups = groups.as_array_mut().unwrap();
                let mut duplicate = groups[0].clone();
                if strip_duplicate_marker {
                    duplicate.as_object_mut().unwrap().remove("eeManaged");
                }
                if strip_first_marker {
                    groups[0].as_object_mut().unwrap().remove("eeManaged");
                }
                if same_group {
                    groups[0]["hooks"]
                        .as_array_mut()
                        .unwrap()
                        .push(duplicate["hooks"][0].clone());
                } else {
                    groups.push(duplicate);
                }
            }
            let duplicated_bytes = serde_json::to_vec_pretty(&document).unwrap();
            fs::write(&settings_path, &duplicated_bytes).unwrap();
            let audit =
                generate_harness_hook_install(&options(target, &settings_path, false, false))
                    .map_err(|error| error.message())?;
            assert!(audit.read_only);
            assert_eq!(fs::read(&settings_path).unwrap(), duplicated_bytes);
            assert_eq!(audit.install_audit.status, "stale_hook");
            assert_eq!(audit.install_audit.hook_fresh_count, 0);
            assert_eq!(audit.install_audit.hook_stale_count, 4);
            assert_eq!(audit.install_audit.hook_missing_count, 0);
            let duplicates: Vec<_> = audit
                .install_audit
                .findings
                .iter()
                .filter(|finding| finding.code == "duplicate_hook")
                .collect();
            assert_eq!(duplicates.len(), 4, "each duplicate event needs a finding");
            assert_eq!(audit.install_audit.duplicate_event_count, Some(4));
            assert_eq!(audit.install_audit.duplicate_hook_count, Some(4));
            for finding in &duplicates {
                assert_eq!(
                    finding.hook_counts,
                    Some(HarnessHookCounts {
                        managed_count,
                        legacy_unmanaged_count: 2 - managed_count,
                        ee_hook_count: 2,
                        duplicate_count: 1,
                    })
                );
            }
            let serialized = serde_json::to_value(&audit).map_err(|error| error.to_string())?;
            assert_eq!(serialized["schema"], HARNESS_HOOK_INSTALL_SCHEMA_V2);
            assert_eq!(serialized["installAudit"]["duplicateEventCount"], 4);
            assert_eq!(serialized["installAudit"]["duplicateHookCount"], 4);
            for finding in serialized["installAudit"]["findings"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|finding| finding["code"] == "duplicate_hook")
            {
                assert_eq!(
                    finding["hookCounts"],
                    json!({
                        "managedCount": managed_count,
                        "legacyUnmanagedCount": 2 - managed_count,
                        "eeHookCount": 2,
                        "duplicateCount": 1
                    })
                );
            }
            assert!(!audit.install_audit.repair_plan.is_empty());

            let repaired =
                generate_harness_hook_install(&install).map_err(|error| error.message())?;
            assert_eq!(repaired.install_audit.status, "fresh");
            assert_eq!(repaired.install_audit.duplicate_event_count, Some(0));
            assert_eq!(repaired.install_audit.duplicate_hook_count, Some(0));
            let repaired_bytes = fs::read(&settings_path).unwrap();
            let repaired_document: Value = serde_json::from_slice(&repaired_bytes).unwrap();
            for snippet in &repaired.snippets {
                let groups = repaired_document["hooks"][&snippet.event]
                    .as_array()
                    .unwrap();
                assert_eq!(groups.len(), 1);
                assert_eq!(groups[0]["hooks"].as_array().unwrap().len(), 1);
                assert_eq!(groups[0]["hooks"][0]["command"], snippet.command);
            }
            let repeated =
                generate_harness_hook_install(&install).map_err(|error| error.message())?;
            assert!(repeated.written_paths.is_empty());
            assert_eq!(fs::read(&settings_path).unwrap(), repaired_bytes);
            let undone =
                generate_harness_hook_install(&options(target, &settings_path, false, true))
                    .map_err(|error| error.message())?;
            assert_eq!(fs::read(&settings_path).unwrap(), duplicated_bytes);
            assert_eq!(undone.install_audit.duplicate_event_count, Some(4));
            assert_eq!(undone.install_audit.duplicate_hook_count, Some(4));
        }
    }
    Ok(())
}

#[test]
fn install_audit_preserves_mixed_groups_and_near_matching_user_hooks() -> TestResult {
    for (marked_group, singleton_user_hook) in [(false, false), (true, false), (true, true)] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings_path = temp.path().join("settings.json");
        let install = options(HarnessHookTarget::ClaudeCode, &settings_path, true, false);
        let generated = generate_harness_hook_install(&options(
            HarnessHookTarget::ClaudeCode,
            &settings_path,
            false,
            false,
        ))
        .map_err(|error| error.message())?;
        let snippet = generated
            .snippets
            .iter()
            .find(|snippet| snippet.event == "SessionStart")
            .unwrap();
        let mut user_hooks = serde_json::json!([
            {"type": "command", "command": format!("{} # user extension", snippet.command), "timeout": 77},
            {"type": "command", "command": format!("echo {}", generated.markers.entry_marker)},
            {"type": "prompt", "command": snippet.command, "prompt": "Preserve this prompt", "timeout": 73}
        ]);
        if singleton_user_hook {
            user_hooks.as_array_mut().unwrap().truncate(1);
        }
        let user_group = serde_json::json!({
            "matcher": "compact", "timeout": 42, "description": "user group settings",
            "hooks": user_hooks
        });
        let mut mixed_group = user_group.clone();
        mixed_group["hooks"].as_array_mut().unwrap().insert(
            1,
            serde_json::json!({
                "type": "command", "command": snippet.command, "timeout": snippet.timeout_seconds
            }),
        );
        if marked_group {
            mixed_group["eeManaged"] = generated.markers.entry_marker.clone().into();
        }
        let other_group = serde_json::json!({
            "eeManaged": format!("{}-user", generated.markers.entry_marker),
            "hooks": [{"type": "command", "command": "echo unrelated", "timeout": 91}],
            "description": generated.markers.entry_marker
        });
        let unrelated_setting = serde_json::json!({"theme": "user-choice"});
        let document = serde_json::json!({
            "userSettings": unrelated_setting,
            "hooks": {"SessionStart": [mixed_group, other_group]}
        });
        fs::write(
            &settings_path,
            serde_json::to_vec_pretty(&document).unwrap(),
        )
        .unwrap();
        let repaired = generate_harness_hook_install(&install).map_err(|error| error.message())?;
        assert_eq!(repaired.install_audit.status, "fresh");
        let repaired_bytes = fs::read(&settings_path).unwrap();
        let repaired_document: Value = serde_json::from_slice(&repaired_bytes).unwrap();
        assert_eq!(repaired_document["userSettings"], unrelated_setting);
        let groups = repaired_document["hooks"]["SessionStart"]
            .as_array()
            .unwrap();
        assert_eq!(groups.len(), 3);
        assert_eq!(
            groups[0], user_group,
            "preserve every unrelated hook and group setting"
        );
        assert_eq!(
            groups[1], other_group,
            "marker substrings are not ownership"
        );
        assert_eq!(groups[2]["hooks"].as_array().unwrap().len(), 1);
        assert_eq!(groups[2]["hooks"][0]["command"], snippet.command);
        let repeated = generate_harness_hook_install(&install).map_err(|error| error.message())?;
        assert!(repeated.written_paths.is_empty());
        assert_eq!(fs::read(&settings_path).unwrap(), repaired_bytes);
    }
    Ok(())
}

#[test]
fn install_audit_preserves_explicit_user_ownership_of_copied_ee_commands() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings_path = temp.path().join("settings.json");
        let generated =
            generate_harness_hook_install(&options(target, &settings_path, false, false))
                .map_err(|error| error.message())?;
        let snippet = generated
            .snippets
            .iter()
            .find(|snippet| snippet.event == "SessionStart")
            .ok_or("missing SessionStart snippet")?;
        let user_group = serde_json::json!({
            "eeManaged": "user-owned",
            "matcher": "compact",
            "hooks": [{"type": "command", "command": snippet.command, "timeout": 77}]
        });
        let user_hook = serde_json::json!({
            "eeManaged": false,
            "type": "command",
            "command": snippet.command,
            "timeout": 91
        });
        let mixed_group = serde_json::json!({
            "eeManaged": generated.markers.entry_marker,
            "matcher": "compact",
            "hooks": [
                user_hook,
                {"type": "command", "command": snippet.command, "timeout": snippet.timeout_seconds}
            ]
        });
        let original = serde_json::to_vec_pretty(&serde_json::json!({
            "hooks": {"SessionStart": [user_group, mixed_group]}
        }))
        .map_err(|error| error.to_string())?;
        fs::write(&settings_path, &original).map_err(|error| error.to_string())?;

        let before = generate_harness_hook_install(&options(target, &settings_path, false, false))
            .map_err(|error| error.message())?;
        assert_eq!(fs::read(&settings_path).unwrap(), original);
        assert!(
            before
                .install_audit
                .findings
                .iter()
                .all(|finding| finding.code != "duplicate_hook"),
            "user-owned copies must not be counted as managed duplicates"
        );
        let counts = before
            .install_audit
            .findings
            .iter()
            .find(|finding| finding.event.as_deref() == Some("SessionStart"))
            .and_then(|finding| finding.hook_counts)
            .ok_or("SessionStart counts missing")?;
        assert_eq!(
            counts,
            HarnessHookCounts {
                managed_count: 1,
                legacy_unmanaged_count: 0,
                ee_hook_count: 1,
                duplicate_count: 0,
            }
        );
        assert_eq!(before.install_audit.duplicate_event_count, Some(0));
        assert_eq!(before.install_audit.duplicate_hook_count, Some(0));

        let install = options(target, &settings_path, true, false);
        let installed = generate_harness_hook_install(&install).map_err(|error| error.message())?;
        assert_eq!(installed.install_audit.status, "fresh");
        assert_eq!(installed.install_audit.hook_fresh_count, 4);
        let installed_bytes = fs::read(&settings_path).map_err(|error| error.to_string())?;
        let document: Value =
            serde_json::from_slice(&installed_bytes).map_err(|error| error.to_string())?;
        let groups = document["hooks"]["SessionStart"]
            .as_array()
            .ok_or("missing installed SessionStart groups")?;
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0], user_group);
        assert_eq!(
            groups[1],
            serde_json::json!({"matcher": "compact", "hooks": [user_hook]})
        );
        assert_eq!(groups[2]["eeManaged"], generated.markers.entry_marker);
        assert_eq!(groups[2]["hooks"][0]["command"], snippet.command);

        let repeated = generate_harness_hook_install(&install).map_err(|error| error.message())?;
        assert!(repeated.written_paths.is_empty());
        assert_eq!(fs::read(&settings_path).unwrap(), installed_bytes);

        generate_harness_hook_install(&options(target, &settings_path, false, true))
            .map_err(|error| error.message())?;
        let restored = fs::read(&settings_path).map_err(|error| error.to_string())?;
        assert_eq!(sha256_hex(&restored), sha256_hex(&original));
        assert_eq!(restored, original);
    }
    Ok(())
}

#[test]
fn install_audit_distinguishes_empty_counts_from_unavailable_settings() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings_path = temp.path().join("settings.json");
        for contents in [
            b"{invalid".as_slice(),
            b"[]".as_slice(),
            br#"{"hooks":[]}"#.as_slice(),
            br#"{"hooks":{"PreToolUse":{}}}"#.as_slice(),
            br#"{"hooks":{"PreToolUse":[null]}}"#.as_slice(),
            br#"{"hooks":{"PreToolUse":[{}]}}"#.as_slice(),
            br#"{"hooks":{"PreToolUse":[{"hooks":null}]}}"#.as_slice(),
            br#"{"hooks":{"PreToolUse":[{"hooks":"bad"}]}}"#.as_slice(),
            br#"{"hooks":{"PreToolUse":[{"hooks":[42]}]}}"#.as_slice(),
            br#"{"hooks":{"PreToolUse":[{"hooks":[{}]}]}}"#.as_slice(),
            br#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command"}]}]}}"#.as_slice(),
            br#"{"hooks":{"PostToolUse":[{"hooks":null}]}}"#.as_slice(),
            b"\xff".as_slice(),
        ] {
            fs::write(&settings_path, contents).map_err(|error| error.to_string())?;
            let report =
                generate_harness_hook_install(&options(target, &settings_path, false, false))
                    .map_err(|error| error.message())?;
            assert_eq!(report.install_audit.duplicate_event_count, None);
            assert_eq!(report.install_audit.duplicate_hook_count, None);
            assert!(
                report
                    .install_audit
                    .findings
                    .iter()
                    .all(|finding| finding.hook_counts.is_none())
            );
            let json = serde_json::to_value(&report).map_err(|error| error.to_string())?;
            assert!(json["installAudit"]["duplicateEventCount"].is_null());
            assert!(json["installAudit"]["duplicateHookCount"].is_null());
            assert_eq!(fs::read(&settings_path).unwrap(), contents);
        }

        for contents in [
            r#"{}"#,
            r#"{"hooks":{}}"#,
            r#"{"hooks":{"PreToolUse":[]}}"#,
            r#"{"hooks":{"PreToolUse":[{"hooks":[]}]}}"#,
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"prompt","prompt":"Preserve custom review hook"}]}]}}"#,
        ] {
            fs::write(&settings_path, contents).map_err(|error| error.to_string())?;
            let report =
                generate_harness_hook_install(&options(target, &settings_path, false, false))
                    .map_err(|error| error.message())?;
            assert_eq!(report.install_audit.duplicate_event_count, Some(0));
            assert_eq!(report.install_audit.duplicate_hook_count, Some(0));
            let events: Vec<_> = report
                .install_audit
                .findings
                .iter()
                .filter(|finding| finding.code == "missing_hook")
                .collect();
            assert_eq!(events.len(), 4);
            assert!(
                events
                    .iter()
                    .all(|finding| finding.hook_counts == Some(HarnessHookCounts::default()))
            );
            assert_eq!(fs::read_to_string(&settings_path).unwrap(), contents);
        }

        let directory = temp.path().join("settings-directory");
        fs::create_dir(&directory).map_err(|error| error.to_string())?;
        let unreadable = generate_harness_hook_install(&options(target, &directory, false, false))
            .map_err(|error| error.message())?;
        assert_eq!(unreadable.install_audit.duplicate_event_count, None);
        assert_eq!(unreadable.install_audit.duplicate_hook_count, None);
        assert!(directory.is_dir());

        let unsupported = generate_harness_hook_install(&options(
            HarnessHookTarget::Gemini,
            &settings_path,
            false,
            false,
        ))
        .map_err(|error| error.message())?;
        assert_eq!(unsupported.install_audit.duplicate_event_count, None);
        assert_eq!(unsupported.install_audit.duplicate_hook_count, None);
    }
    Ok(())
}

#[test]
fn install_audit_rejects_malformed_settings_without_rewriting_them() -> TestResult {
    for (contents, message) in [
        ("{invalid", "not valid JSON"),
        ("[]", "must be a JSON object"),
        (r#"{"hooks":[]}"#, "`hooks` must be an object"),
        (
            r#"{"hooks":{"PostToolUse":{}}}"#,
            "`PostToolUse` must be an array",
        ),
        (
            r#"{"hooks":{"PostToolUse":[{"hooks":null}]}}"#,
            "`PostToolUse` must be an array",
        ),
    ] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings_path = temp.path().join("settings.json");
        fs::write(&settings_path, contents).unwrap();
        let error = generate_harness_hook_install(&options(
            HarnessHookTarget::ClaudeCode,
            &settings_path,
            true,
            false,
        ))
        .unwrap_err();
        assert_eq!(error.code(), "configuration");
        assert!(error.message().contains(message), "{}", error.message());
        assert_eq!(fs::read_to_string(&settings_path).unwrap(), contents);
    }
    Ok(())
}

#[test]
fn journal_event_matches_the_harness_audit_and_install_schema() -> TestResult {
    let contract = include_str!("../docs/schemas/ee.hook.harness_install.v2.json");
    let schema: Value = serde_json::from_str(contract).map_err(|error| error.to_string())?;
    let events = schema
        .pointer("/properties/snippets/items/properties/event/enum")
        .and_then(Value::as_array)
        .ok_or("missing snippet event enum")?;
    let temp = TempDir::new().map_err(|error| error.to_string())?;
    let path = temp.path().join("settings.json");
    for (target, event) in [
        (HarnessHookTarget::ClaudeCode, "PostToolUseFailure"),
        (HarnessHookTarget::Codex, "PostToolUse"),
    ] {
        let report = generate_harness_hook_install(&options(target, &path, false, false))
            .map_err(|error| error.message())?;
        let journal = report
            .snippets
            .iter()
            .find(|snippet| snippet.id == "ee-journal-bash-failure")
            .ok_or("missing Bash journal snippet")?;
        assert_eq!(journal.event, event);
        assert_eq!(journal.matcher.as_deref(), Some("Bash"));
        assert!(events.contains(&json!(event)), "schema rejects {event}");
        let doc = report
            .install_audit
            .docs
            .iter()
            .find(|doc| doc.id == "journal_hooks")
            .ok_or("missing journal audit help")?;
        assert_eq!(doc.hook_surface, format!("{event} journal"));
    }
    Ok(())
}

#[test]
fn install_audit_counts_both_claude_journal_events_and_repairs_only_owned_hooks() -> TestResult {
    let target = HarnessHookTarget::ClaudeCode;
    let temp = TempDir::new().map_err(|error| error.to_string())?;
    let baseline = temp.path().join("baseline.json");
    generate_harness_hook_install(&options(target, &baseline, true, false))
        .map_err(|error| error.message())?;
    let read = |path: &Path| fs::read(path).map_err(|error| error.to_string());
    let fresh: Value = serde_json::from_slice(&read(&baseline)?).map_err(|e| e.to_string())?;
    let current = "PostToolUseFailure";
    let legacy = "PostToolUse";
    let owned = &fresh["hooks"][current][0];
    assert!(owned["hooks"][0]["command"].is_string());
    let user = serde_json::json!({
        "matcher": "Bash", "hooks": [{"type": "command", "command": "echo keep-me"}]
    });
    for (name, current_groups, duplicates) in [
        ("absent", None, 0),
        ("empty", Some(serde_json::json!([])), 0),
        ("custom", Some(serde_json::json!([user])), 0),
        ("both", Some(serde_json::json!([owned])), 1),
    ] {
        let settings = temp.path().join(format!("{name}.json"));
        let mut document = fresh.clone();
        let hooks = document["hooks"].as_object_mut().ok_or("missing hooks")?;
        hooks.insert(legacy.to_owned(), serde_json::json!([owned, user]));
        if let Some(groups) = current_groups {
            hooks.insert(current.to_owned(), groups);
        } else {
            hooks.remove(current);
        }
        let original = serde_json::to_vec(&document).map_err(|e| e.to_string())?;
        fs::write(&settings, &original).map_err(|e| e.to_string())?;
        let report = generate_harness_hook_install(&options(target, &settings, false, false))
            .map_err(|error| error.message())?;
        assert_eq!(read(&settings)?, original, "{name}");
        assert_eq!(report.install_audit.status, "stale_hook", "{name}");
        assert_eq!(report.install_audit.duplicate_hook_count, Some(duplicates));
        assert!(report.install_audit.findings.iter().any(|finding| {
            finding.event.as_deref() == Some(current) && finding.message.contains("on PostToolUse.")
        }));
        let installed = generate_harness_hook_install(&options(target, &settings, true, false))
            .map_err(|error| error.message())?;
        assert_eq!(installed.install_audit.status, "fresh", "{name}");
        let repaired: Value =
            serde_json::from_slice(&read(&settings)?).map_err(|e| e.to_string())?;
        assert_eq!(repaired["hooks"][legacy], serde_json::json!([user]));
        let expected = if name == "custom" {
            serde_json::json!([user, owned])
        } else {
            serde_json::json!([owned])
        };
        assert_eq!(repaired["hooks"][current], expected, "{name}");
    }
    Ok(())
}

#[test]
fn install_audit_reports_stale_managed_hooks() -> TestResult {
    let temp = TempDir::new().map_err(|error| error.to_string())?;
    let settings_path = temp.path().join("claude-settings.json");
    generate_harness_hook_install(&options(
        HarnessHookTarget::ClaudeCode,
        &settings_path,
        true,
        false,
    ))
    .map_err(|error| error.message())?;

    let mut document: Value =
        serde_json::from_slice(&fs::read(&settings_path).map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
    document["hooks"]["PreToolUse"][0]["hooks"][0]["command"] =
        Value::String("python3 -c 'print(\"stale\")'".to_owned());
    fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&document).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;

    let report = generate_harness_hook_install(&options(
        HarnessHookTarget::ClaudeCode,
        &settings_path,
        false,
        false,
    ))
    .map_err(|error| error.message())?;
    if report.install_audit.status != "stale_hook" {
        return Err(format!(
            "modified managed hook should report stale_hook, got {}",
            report.install_audit.status
        ));
    }
    if !report
        .install_audit
        .findings
        .iter()
        .any(|finding| finding.code == "stale_hook")
    {
        return Err("stale audit should include a stale_hook finding".to_owned());
    }
    if !report
        .install_audit
        .repair_plan
        .iter()
        .any(|repair| repair.action == "install_or_refresh_hooks")
    {
        return Err("stale audit should include refresh repair action".to_owned());
    }
    Ok(())
}

#[test]
fn install_audit_reports_unsupported_and_unwritable_config() -> TestResult {
    let temp = TempDir::new().map_err(|error| error.to_string())?;
    let gemini_path = temp.path().join("gemini-settings.json");
    if audit_status(HarnessHookTarget::Gemini, &gemini_path)? != "unsupported_harness_version" {
        return Err("Gemini should report unsupported_harness_version".to_owned());
    }

    let readonly_path = temp.path().join("readonly-codex-hooks.json");
    fs::write(&readonly_path, "{}\n").map_err(|error| error.to_string())?;
    let mut permissions = fs::metadata(&readonly_path)
        .map_err(|error| error.to_string())?
        .permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&readonly_path, permissions).map_err(|error| error.to_string())?;

    let status = audit_status(HarnessHookTarget::Codex, &readonly_path)?;
    let mut permissions = fs::metadata(&readonly_path)
        .map_err(|error| error.to_string())?
        .permissions();
    // Test cleanup: restore writability so the tempdir can be removed; the
    // broad-permission caveat of set_readonly(false) is irrelevant here.
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&readonly_path, permissions).map_err(|error| error.to_string())?;

    if status != "config_not_writable" {
        return Err(format!(
            "read-only settings file should report config_not_writable, got {status}"
        ));
    }
    Ok(())
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn released_hook_wrappers() -> Value {
    serde_json::from_str(include_str!("fixtures/released_ee_hook_wrappers.json"))
        .expect("released hook fixture must be valid JSON")
}

fn released_hook_command(script: &str, ee_binary: &str) -> String {
    let script = script.replace('\'', "'\\''");
    let ee_binary = ee_binary.replace('\'', "'\\''");
    format!("python3 -c '{script}' '{ee_binary}'")
}

fn legacy_pre_015_hook_command(event: &str, legacy_ee_bin: &str) -> String {
    let source_function = match event {
        "PreToolUse" => "pre_edit_python",
        "PostToolUse" => "post_bash_failure_python",
        "SessionStart" => "session_start_python",
        "Stop" | "SessionEnd" => "session_end_capture_python",
        other => panic!("unexpected legacy hook event {other}"),
    };
    let fixture = released_hook_wrappers();
    let wrapper = fixture["wrappers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|wrapper| {
            wrapper["sourceFunction"] == source_function
                && wrapper["sourceRefs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|reference| reference == "v0.14.4")
        })
        .expect("fixture must contain the complete v0.14.4 wrapper");
    released_hook_command(wrapper["script"].as_str().unwrap(), legacy_ee_bin)
}

#[test]
fn install_reclaims_released_wrappers_without_claiming_user_python() -> TestResult {
    let fixture = released_hook_wrappers();
    let wrappers = fixture["wrappers"].as_array().unwrap();
    assert_eq!(
        wrappers.len(),
        20,
        "exercise every published or prior-main body"
    );
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        for (index, wrapper) in wrappers.iter().enumerate() {
            let settings_path = temp.path().join(format!("release-{index}.json"));
            let opts = options(target, &settings_path, true, false);
            let preview =
                generate_harness_hook_install(&options(target, &settings_path, false, false))
                    .map_err(|error| error.message())?;
            let snippet = preview
                .snippets
                .iter()
                .find(|snippet| wrapper["snippetId"] == snippet.id)
                .ok_or("released wrapper must map to a current hook")?;
            let script = wrapper["script"].as_str().unwrap();
            let legacy = released_hook_command(script, "/opt/EE's old install/ee");
            let custom_commands = [
                // Marker substrings remain, but user code inside the Python
                // body must never be retired as a known released hook.
                released_hook_command(
                    &format!("{script}\nsubprocess.run([\"/opt/user-audit\"])\n"),
                    "/opt/ee/bin/ee",
                ),
                released_hook_command(
                    &script.replacen(
                        "ee = sys.argv[1]",
                        "ee = sys.argv[1]\nee = \"/opt/custom-memory\"",
                        1,
                    ),
                    "/opt/ee/bin/ee",
                ),
                released_hook_command(
                    &format!("historical_example = '''{script}'''\nprint(\"user hook\")\n"),
                    "/opt/ee/bin/ee",
                ),
                released_hook_command(script, "/opt/user-hook-runner"),
                format!("{legacy} --custom-option"),
                format!("{legacy}; printf user-hook"),
            ];
            let mut user_hooks: Vec<Value> = custom_commands
                .iter()
                .map(|command| {
                    serde_json::json!({"type": "command", "command": command, "timeout": 77})
                })
                .collect();
            user_hooks.push(serde_json::json!({
                "type": "command", "command": legacy,
                "eeManaged": "user-owned", "timeout": 91
            }));
            let expected_user_group = serde_json::json!({
                "matcher": snippet.matcher,
                "userSetting": "retain me",
                "hooks": user_hooks
            });
            let mut mixed_group = expected_user_group.clone();
            for _ in 0..2 {
                mixed_group["hooks"]
                    .as_array_mut()
                    .unwrap()
                    .push(serde_json::json!({
                        "type": "command", "command": legacy, "timeout": 10
                    }));
            }
            // Reproduce mixed, unmarked Bash groups on the event where
            // v0.20.0 and older releases installed them.
            let event = match snippet.event.as_str() {
                "PostToolUseFailure" => "PostToolUse",
                event => event,
            };
            let original = serde_json::to_vec_pretty(&serde_json::json!({
                "hooks": {event: [mixed_group]}
            }))
            .map_err(|error| error.to_string())?;
            fs::write(&settings_path, &original).map_err(|error| error.to_string())?;

            let audit =
                generate_harness_hook_install(&options(target, &settings_path, false, false))
                    .map_err(|error| error.message())?;
            let finding = audit
                .install_audit
                .findings
                .iter()
                .find(|finding| finding.event.as_deref() == Some(snippet.event.as_str()))
                .ok_or("released hook audit finding")?;
            assert_eq!(finding.code, "duplicate_hook");
            assert!(finding.message.starts_with("2 ee-managed"), "{finding:?}");
            assert_eq!(fs::read(&settings_path).unwrap(), original);

            let installed =
                generate_harness_hook_install(&opts).map_err(|error| error.message())?;
            assert_eq!(installed.install_audit.status, "fresh");
            let installed_bytes = fs::read(&settings_path).map_err(|error| error.to_string())?;
            let installed_doc: Value =
                serde_json::from_slice(&installed_bytes).map_err(|error| error.to_string())?;
            let groups = installed_doc["hooks"][&snippet.event].as_array().unwrap();
            if event == snippet.event.as_str() {
                assert_eq!(groups.len(), 2, "{target:?} {}", wrapper["sourceRefs"]);
                assert_eq!(groups[0], expected_user_group, "custom Python must survive");
            } else {
                assert_eq!(installed_doc["hooks"][event], json!([expected_user_group]));
                assert_eq!(groups.len(), 1, "only the EE hook should move");
            }
            assert_eq!(
                groups.last().unwrap()["hooks"][0]["command"],
                snippet.command
            );
            let repeated = generate_harness_hook_install(&opts).map_err(|error| error.message())?;
            assert!(repeated.written_paths.is_empty());
            assert_eq!(fs::read(&settings_path).unwrap(), installed_bytes);

            generate_harness_hook_install(&options(target, &settings_path, false, true))
                .map_err(|error| error.message())?;
            assert_eq!(fs::read(&settings_path).unwrap(), original);
        }
    }
    Ok(())
}

#[test]
fn install_recognizes_current_bodies_at_old_paths_but_preserves_edits() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings_path = temp.path().join("settings.json");
        let preview = generate_harness_hook_install(&options(target, &settings_path, false, false))
            .map_err(|error| error.message())?;
        let mut events = serde_json::Map::new();
        let mut custom_commands = Vec::new();
        for snippet in &preview.snippets {
            let legacy = snippet
                .command
                .replace("'/usr/local/bin/ee'", "'/opt/older/ee'");
            assert_ne!(legacy, snippet.command);
            let custom = legacy.replacen(
                "ee = sys.argv[1]",
                "ee = sys.argv[1]\nsubprocess.run([\"/opt/user-audit\"])",
                1,
            );
            assert_ne!(custom, legacy);
            events.insert(
                snippet.event.clone(),
                serde_json::json!([{
                    "hooks": [
                        {"type": "command", "command": legacy},
                        {"type": "command", "command": custom}
                    ]
                }]),
            );
            custom_commands.push((snippet.event.clone(), custom));
        }
        fs::write(
            &settings_path,
            serde_json::to_vec(&serde_json::json!({"hooks": events})).unwrap(),
        )
        .map_err(|error| error.to_string())?;
        let installed =
            generate_harness_hook_install(&options(target, &settings_path, true, false))
                .map_err(|error| error.message())?;
        assert_eq!(installed.install_audit.status, "fresh");
        let document: Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
        for (event, custom) in custom_commands {
            let groups = document["hooks"][&event].as_array().unwrap();
            assert_eq!(groups.len(), 2);
            assert_eq!(groups[0]["hooks"].as_array().unwrap().len(), 1);
            assert_eq!(groups[0]["hooks"][0]["command"], custom);
        }
    }
    Ok(())
}

#[test]
fn install_audit_deduplicates_pre_015_legacy_unmanaged_ee_hooks_across_targets() -> TestResult {
    for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
        let journal_event = if target == HarnessHookTarget::ClaudeCode {
            "PostToolUseFailure"
        } else {
            "PostToolUse"
        };
        let capture_event = match target {
            HarnessHookTarget::ClaudeCode => "Stop",
            HarnessHookTarget::Codex => "SessionEnd",
            HarnessHookTarget::Gemini => unreachable!(),
        };
        let pre_edit_matcher = match target {
            HarnessHookTarget::ClaudeCode => "Edit|Write|MultiEdit|NotebookEdit",
            HarnessHookTarget::Codex => "Edit|Write|apply_patch",
            HarnessHookTarget::Gemini => unreachable!(),
        };
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings_path = temp.path().join("settings.json");

        let legacy_pre_edit = legacy_pre_015_hook_command("PreToolUse", "/opt/ee-0.14.4/bin/ee");
        let legacy_post_bash = legacy_pre_015_hook_command("PostToolUse", "/opt/ee-0.14.4/bin/ee");
        let legacy_session_start =
            legacy_pre_015_hook_command("SessionStart", "/opt/ee-0.14.4/bin/ee");
        let legacy_capture = legacy_pre_015_hook_command(capture_event, "/opt/ee-0.14.4/bin/ee");

        let user_extension = serde_json::json!({
            "type": "command",
            "command": format!("{legacy_session_start} # user extension"),
            "timeout": 77
        });
        let user_echo = serde_json::json!({
            "type": "command",
            "command": "echo ee-managed-harness-hook:bd-u875s.4"
        });
        let user_prompt = serde_json::json!({
            "type": "prompt",
            "command": legacy_session_start.clone(),
            "prompt": "Preserve this prompt",
            "timeout": 73
        });
        let custom_marker_group = serde_json::json!({
            "eeManaged": "ee-managed-harness-hook:bd-u875s.4-user",
            "hooks": [{"type": "command", "command": "echo user-custom", "timeout": 91}]
        });

        // PreToolUse has 2 legacy unmanaged EE hooks (duplicate_hook),
        // PostToolUse has 1 legacy unmanaged EE hook (stale_hook),
        // SessionStart has 1 legacy unmanaged EE hook mixed with user hooks (stale_hook),
        // Stop/SessionEnd has 3 legacy unmanaged EE hooks in the same group (duplicate_hook).
        let legacy_document = serde_json::json!({
            "userSettings": {"theme": "user-choice"},
            "hooks": {
                "PreToolUse": [
                    {
                        "matcher": pre_edit_matcher,
                        "hooks": [{"type": "command", "command": legacy_pre_edit.clone(), "timeout": 10}]
                    },
                    {
                        "matcher": pre_edit_matcher,
                        "hooks": [{"type": "command", "command": legacy_pre_edit, "timeout": 10}]
                    }
                ],
                "PostToolUse": [
                    {
                        "matcher": "Bash",
                        "hooks": [{"type": "command", "command": legacy_post_bash, "timeout": 10}]
                    }
                ],
                "SessionStart": [
                    {
                        "matcher": "compact",
                        "hooks": [user_extension.clone(), {"type": "command", "command": legacy_session_start, "timeout": 10}, user_echo.clone(), user_prompt.clone()]
                    },
                    custom_marker_group.clone()
                ],
                capture_event: [
                    {
                        "hooks": [
                            {"type": "command", "command": legacy_capture.clone(), "timeout": 10},
                            {"type": "command", "command": legacy_capture.clone(), "timeout": 10},
                            {"type": "command", "command": legacy_capture, "timeout": 10}
                        ]
                    }
                ]
            }
        });
        let pre_install_bytes =
            serde_json::to_vec_pretty(&legacy_document).map_err(|error| error.to_string())?;
        let pre_install_sha256 = sha256_hex(&pre_install_bytes);
        fs::write(&settings_path, &pre_install_bytes).map_err(|error| error.to_string())?;

        // 1. Read-only audit detects both duplicate_hook and stale_hook on legacy unmanaged hooks.
        let audit = generate_harness_hook_install(&options(target, &settings_path, false, false))
            .map_err(|error| error.message())?;
        assert!(audit.read_only);
        assert_eq!(audit.install_audit.status, "stale_hook");
        assert_eq!(audit.install_audit.hook_fresh_count, 0);
        assert_eq!(audit.install_audit.hook_stale_count, 4);
        let duplicate_events: Vec<&str> = audit
            .install_audit
            .findings
            .iter()
            .filter(|finding| finding.code == "duplicate_hook")
            .filter_map(|finding| finding.event.as_deref())
            .collect();
        assert_eq!(duplicate_events, vec!["PreToolUse", capture_event]);
        assert_eq!(audit.install_audit.duplicate_event_count, Some(2));
        assert_eq!(audit.install_audit.duplicate_hook_count, Some(3));
        for (event, ee_hook_count) in [
            ("PreToolUse", 2),
            (journal_event, 1),
            ("SessionStart", 1),
            (capture_event, 3),
        ] {
            let finding = audit
                .install_audit
                .findings
                .iter()
                .find(|finding| finding.event.as_deref() == Some(event))
                .ok_or("expected legacy event finding")?;
            assert_eq!(
                finding.hook_counts,
                Some(HarnessHookCounts {
                    managed_count: 0,
                    legacy_unmanaged_count: ee_hook_count,
                    ee_hook_count,
                    duplicate_count: ee_hook_count - 1,
                })
            );
        }
        let stale_events: Vec<&str> = audit
            .install_audit
            .findings
            .iter()
            .filter(|finding| finding.code == "stale_hook")
            .filter_map(|finding| finding.event.as_deref())
            .collect();
        assert_eq!(stale_events, vec![journal_event, "SessionStart"]);
        assert_eq!(
            sha256_hex(&fs::read(&settings_path).map_err(|e| e.to_string())?),
            pre_install_sha256,
            "read-only audit must not mutate settings"
        );

        // 2. --install deduplicates legacy unmanaged EE hooks while preserving user hooks untouched.
        let install_opts = options(target, &settings_path, true, false);
        let installed =
            generate_harness_hook_install(&install_opts).map_err(|error| error.message())?;
        assert_eq!(installed.install_audit.status, "fresh");
        assert_eq!(installed.install_audit.hook_fresh_count, 4);
        assert_eq!(installed.install_audit.hook_stale_count, 0);
        let installed_bytes = fs::read(&settings_path).map_err(|error| error.to_string())?;
        let installed_doc: Value =
            serde_json::from_slice(&installed_bytes).map_err(|error| error.to_string())?;
        for snippet in &installed.snippets {
            let groups = installed_doc["hooks"][&snippet.event].as_array().unwrap();
            if snippet.event == "SessionStart" {
                assert_eq!(groups.len(), 3);
                assert_eq!(
                    groups[0]["hooks"],
                    serde_json::json!([user_extension, user_echo, user_prompt])
                );
                assert_eq!(groups[1], custom_marker_group);
                assert_eq!(groups[2]["hooks"].as_array().unwrap().len(), 1);
                assert_eq!(groups[2]["hooks"][0]["command"], snippet.command);
            } else {
                assert_eq!(
                    groups.len(),
                    1,
                    "event {} must deduplicate to 1 group",
                    snippet.event
                );
                assert_eq!(groups[0]["hooks"].as_array().unwrap().len(), 1);
                assert_eq!(groups[0]["hooks"][0]["command"], snippet.command);
            }
        }

        // 3. Double --install is idempotent and byte-identical.
        let repeated =
            generate_harness_hook_install(&install_opts).map_err(|error| error.message())?;
        assert!(repeated.written_paths.is_empty());
        assert_eq!(
            fs::read(&settings_path).map_err(|e| e.to_string())?,
            installed_bytes
        );

        // 4. --undo restores the exact pre-install SHA-256 bytes.
        let undo_report =
            generate_harness_hook_install(&options(target, &settings_path, false, true))
                .map_err(|error| error.message())?;
        assert_eq!(undo_report.written_paths.len(), 1);
        let restored_bytes = fs::read(&settings_path).map_err(|error| error.to_string())?;
        assert_eq!(
            sha256_hex(&restored_bytes),
            pre_install_sha256,
            "undo must restore exact pre-install SHA-256 bytes for {}",
            target.as_str()
        );
    }
    Ok(())
}

/// The GH #41 cycle through the built binary rather than the library:
/// legacy duplicates, then `ee hook status` reports them, then `ee hook
/// claude-code --install` migrates them, then status is clean, then a repeat
/// install writes nothing, then `--undo` restores the exact pre-install
/// bytes. HOME, XDG and the settings file are isolated, and each step
/// appends an ee.test_event.v1 line to a log kept under CARGO_TARGET_TMPDIR.
#[cfg(unix)]
#[test]
fn hook_cli_cycle_migrates_legacy_duplicates_and_undo_restores_the_bytes() -> TestResult {
    use std::fs::OpenOptions;

    let binary = env!("CARGO_BIN_EXE_ee");
    let temp = TempDir::new().map_err(|error| error.to_string())?;
    let root = temp.path();
    let home = root.join("home");
    let settings = home.join(".claude").join("settings.json");
    fs::create_dir_all(settings.parent().ok_or("settings path has no parent")?)
        .map_err(|error| error.to_string())?;
    let settings_arg = settings.to_str().ok_or("settings path is not UTF-8")?;

    let log_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("harness_hook_cli_cycle");
    fs::create_dir_all(&log_dir).map_err(|error| error.to_string())?;
    let log_path = log_dir.join(format!("{}.jsonl", std::process::id()));
    let log = |phase: &str, payload: Value| -> TestResult {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|error| format!("open {}: {error}", log_path.display()))?;
        let entry = json!({
            "schema": "ee.test_event.v1",
            "suite": "harness_hook_install_audit",
            "test": "hook_cli_cycle_migrates_legacy_duplicates_and_undo_restores_the_bytes",
            "phase": phase,
            "payload": payload,
        });
        writeln!(file, "{entry}").map_err(|error| format!("write {}: {error}", log_path.display()))
    };
    let ee = |args: &[&str]| -> Result<Value, String> {
        successful(
            isolated_command(binary, root)
                .env("HOME", &home)
                .args(args)
                .output()
                .map_err(|error| error.to_string())?,
        )
    };
    let status_args: &[&str] = &[
        "hook",
        "status",
        "--harness",
        "claude-code",
        "--settings-path",
        settings_arg,
        "--ee-binary",
        binary,
        "--json",
    ];
    let install_args: &[&str] = &[
        "hook",
        "claude-code",
        "--install",
        "--settings-path",
        settings_arg,
        "--ee-binary",
        binary,
        "--json",
    ];
    let undo_args: &[&str] = &[
        "hook",
        "claude-code",
        "--undo",
        "--settings-path",
        settings_arg,
        "--ee-binary",
        binary,
        "--json",
    ];

    // Two pre-0.15.0 PreToolUse hooks without eeManaged, one beside a user
    // hook in the same group, and one legacy Stop hook. Two events are absent.
    let legacy_ee = "/opt/ee-0.14.4/bin/ee";
    let legacy_pre_edit = legacy_pre_015_hook_command("PreToolUse", legacy_ee);
    let legacy_capture = legacy_pre_015_hook_command("Stop", legacy_ee);
    let user_command = "echo user-pre-edit-check";
    let matcher = "Edit|Write|MultiEdit|NotebookEdit";
    let legacy_document = json!({
        "userSettings": {"theme": "user-choice"},
        "hooks": {
            "PreToolUse": [
                {
                    "matcher": matcher,
                    "hooks": [
                        {"type": "command", "command": legacy_pre_edit.clone(), "timeout": 10},
                        {"type": "command", "command": user_command, "timeout": 5}
                    ]
                },
                {
                    "matcher": matcher,
                    "hooks": [{"type": "command", "command": legacy_pre_edit, "timeout": 10}]
                }
            ],
            "Stop": [
                {"hooks": [{"type": "command", "command": legacy_capture, "timeout": 10}]}
            ]
        }
    });
    let pre_install_bytes =
        serde_json::to_vec_pretty(&legacy_document).map_err(|error| error.to_string())?;
    let pre_install_sha256 = sha256_hex(&pre_install_bytes);
    fs::write(&settings, &pre_install_bytes).map_err(|error| error.to_string())?;
    log(
        "arrange",
        json!({"settings": settings_arg, "home": home.display().to_string(), "sha256": pre_install_sha256}),
    )?;

    // 1. status reports the PreToolUse duplicate, with the repair, and writes nothing.
    let before = ee(status_args)?;
    let audit = &before["data"]["installAudit"];
    assert_eq!(audit["duplicateEventCount"], 1, "{before:#}");
    assert_eq!(audit["duplicateHookCount"], 1, "{before:#}");
    let duplicate = audit["findings"]
        .as_array()
        .ok_or("status findings must be an array")?
        .iter()
        .find(|finding| finding["code"] == "duplicate_hook")
        .ok_or_else(|| format!("status must report duplicate_hook: {before:#}"))?;
    assert_eq!(duplicate["event"], "PreToolUse");
    assert_eq!(
        duplicate["hookCounts"],
        json!({
            "managedCount": 0,
            "legacyUnmanagedCount": 2,
            "eeHookCount": 2,
            "duplicateCount": 1
        })
    );
    let degraded = before["degraded"]
        .as_array()
        .ok_or("status degraded must be an array")?;
    let degraded_duplicate = degraded
        .iter()
        .find(|entry| entry["code"] == "duplicate_hook")
        .ok_or_else(|| format!("degraded[] must carry duplicate_hook: {before:#}"))?;
    assert_eq!(
        degraded_duplicate["repairCommand"],
        "ee hook claude-code --install --workspace . --json"
    );
    assert_eq!(
        sha256_hex(&fs::read(&settings).map_err(|error| error.to_string())?),
        pre_install_sha256,
        "status must not write the settings file"
    );
    log(
        "status_before",
        json!({"duplicateEventCount": audit["duplicateEventCount"], "duplicateHookCount": audit["duplicateHookCount"], "findingCodes": audit["findings"].as_array().map(|findings| findings.iter().map(|finding| finding["code"].clone()).collect::<Vec<_>>())}),
    )?;

    // 2. install migrates the legacy hooks and keeps the user's hook and settings.
    let installed = ee(install_args)?;
    let installed_audit = &installed["data"]["harnessInstall"]["installAudit"];
    assert_eq!(installed_audit["status"], "fresh", "{installed:#}");
    assert_eq!(installed_audit["duplicateHookCount"], 0, "{installed:#}");
    let installed_bytes = fs::read(&settings).map_err(|error| error.to_string())?;
    let installed_text = String::from_utf8_lossy(&installed_bytes);
    assert_eq!(
        installed_text.matches(user_command).count(),
        1,
        "the user's hook must survive exactly once: {installed_text}"
    );
    assert!(
        !installed_text.contains(legacy_ee),
        "no legacy hook may survive the migration: {installed_text}"
    );
    let installed_document: Value =
        serde_json::from_slice(&installed_bytes).map_err(|error| error.to_string())?;
    assert_eq!(installed_document["userSettings"]["theme"], "user-choice");
    log(
        "install",
        json!({"status": installed_audit["status"], "writtenPaths": installed["data"]["harnessInstall"]["writtenPaths"]}),
    )?;

    // 3. status is clean afterwards.
    let after = ee(status_args)?;
    let after_audit = &after["data"]["installAudit"];
    assert_eq!(after_audit["status"], "fresh", "{after:#}");
    assert_eq!(after_audit["duplicateEventCount"], 0, "{after:#}");
    assert_eq!(after_audit["duplicateHookCount"], 0, "{after:#}");
    assert!(
        after["degraded"]
            .as_array()
            .ok_or("status degraded must be an array")?
            .iter()
            .all(|entry| entry["code"] != "duplicate_hook"),
        "{after:#}"
    );
    log(
        "status_after",
        json!({"status": after_audit["status"], "duplicateHookCount": after_audit["duplicateHookCount"]}),
    )?;

    // 4. a repeat install writes nothing and leaves the bytes alone.
    let repeated = ee(install_args)?;
    assert_eq!(
        repeated["data"]["harnessInstall"]["writtenPaths"],
        json!([]),
        "{repeated:#}"
    );
    assert_eq!(
        fs::read(&settings).map_err(|error| error.to_string())?,
        installed_bytes
    );
    log(
        "reinstall",
        json!({"writtenPaths": repeated["data"]["harnessInstall"]["writtenPaths"]}),
    )?;

    // 5. undo restores the exact pre-install bytes.
    let undone = ee(undo_args)?;
    let restored_sha256 = sha256_hex(&fs::read(&settings).map_err(|error| error.to_string())?);
    log(
        "undo",
        json!({"sha256": restored_sha256, "matchesPreInstall": restored_sha256 == pre_install_sha256}),
    )?;
    assert_eq!(
        restored_sha256,
        pre_install_sha256,
        "undo must restore the pre-install bytes: {undone:#}\nlog: {}",
        log_path.display()
    );
    Ok(())
}
