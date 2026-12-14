//! Lifecycle-honesty coverage for `ee daemon start` (bd-37o8k).
//!
//! The detached `ee daemon start` path used to emit `success:true` to
//! stdout while `std::mem::forget(handle)` + parent-process exit killed
//! the in-process accept thread, leaving an orphan socket file that
//! refused every connection. A multi-agent harness that branched on
//! `success == true` and then `connect(2)`'d to the printed socket path
//! got ECONNREFUSED — a tier-1 surface lie.
//!
//! The fix spawns the listener as a true detached child process and
//! polls the socket for connectability before emitting success. These
//! tests pin the corrected contract end-to-end against the real `ee`
//! binary:
//!
//! - `daemon_start_detached_socket_is_connectable_before_success`:
//!   after `ee daemon start` returns `success:true`, a UDS connect to
//!   the printed `socketPath` succeeds. This is the inverse of the bug.
//! - `daemon_start_emits_daemon_start_failed_on_unbindable_socket`:
//!   when the child can never bind (parent dir is a regular file), the
//!   envelope is `success:false` carrying the `daemon_start_failed`
//!   degraded code instead of a lie.
//! - `daemon_start_reports_daemon_already_running_when_socket_is_live`:
//!   a repeated detached start against a live daemon refuses with an
//!   `ee.error.v2` / `daemon_already_running` envelope instead of
//!   replacing the first daemon's socket path.
//!
//! Cfg-gated to Unix because `ee daemon start` is Unix-only.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

type TestResult = Result<(), String>;

/// Build a daemon socket path that is short enough to publish and whose parent is secure.
///
/// The caller's tempdir cannot be used on an RCH worker (bd-pichh). It sits under
/// `/data/rch/eidetic_engine_cli/paired-<32 hex>/.rch-tmp/`, and both refusals there were
/// measured, not guessed:
///
///   - "Refusing to publish daemon socket under insecure parent …: parent mode 0o775"
///     — 4 of the 5 socket tests in this file failed this way, every time.
///   - "path must be shorter than SUN_LEN" — the same root produced 133-byte paths in a
///     sibling test file.
///
/// `/tmp` is mode 1777 on both hosts, so the sticky bit satisfies the ancestor check, and
/// it is short. The directory is then tightened to 0o700 so it passes on its own merits.
///
/// The budget is NOT `sun_path`. `start_server` publishes atomically: it binds a TEMP path
/// first, `socket_path` plus `format!(".tmp.{}", uuid.simple())` = 5 + 32 = 37 bytes
/// (`src/daemon/server.rs:970`), then renames. A check against the final path alone passed
/// a 72-byte path that was then refused at 109, so the suffix is accounted for here and the
/// error reports the measured length.
fn secure_socket_path(file_name: &str) -> Result<PathBuf, String> {
    // Short on purpose: a nanosecond stamp would eat a fifth of the usable budget.
    static NEXT_SOCKET_DIR: AtomicUsize = AtomicUsize::new(0);
    let dir = Path::new("/tmp").join(format!(
        "eedl-{}-{}",
        std::process::id(),
        NEXT_SOCKET_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).map_err(|error| format!("fixture: create socket dir: {error}"))?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
        .map_err(|error| format!("fixture: secure socket dir: {error}"))?;
    let path = dir.join(file_name);
    const PUBLISH_SUFFIX_BYTES: usize = 37;
    // `sun_path` is 108 bytes on Linux and 104 on macOS. The SMALLER value is used
    // deliberately so this guard refuses a few bytes early on the Linux fleet and never
    // wrongly admits a path on either platform. Do not "correct" this to 108.
    const SUN_PATH_BUDGET: usize = 104;
    let length = path.as_os_str().len();
    if length + PUBLISH_SUFFIX_BYTES >= SUN_PATH_BUDGET {
        return Err(format!(
            "fixture: socket path is {length} bytes and start_server appends \
             {PUBLISH_SUFFIX_BYTES} for atomic publication, exceeding sun_path \
             ({SUN_PATH_BUDGET}): {}",
            path.display()
        ));
    }
    Ok(path)
}

fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

/// Run `ee daemon start` (detached) against the given socket path and
/// return the parsed `ee.response.v2` envelope. The parent CLI process
/// returns after its readiness probe resolves, so this blocks only for
/// as long as the probe takes (or its 5s deadline on failure).
fn isolated_root_for_socket(socket_path: &Path) -> PathBuf {
    let stem = socket_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("daemon");
    let base_dir = socket_path
        .ancestors()
        .skip(1)
        .find(|ancestor| ancestor.is_dir())
        .unwrap_or_else(|| Path::new("/tmp"));
    base_dir.join(format!(".ee-isolated-{stem}"))
}

/// `ee daemon start` resolves a workspace even with `--socket`, and the
/// detached child is re-run as `ee --workspace <that root> daemon start ...`.
/// Each spawn here runs from the isolated root beside the socket, under
/// `/tmp`, so that root is the workspace instead of the checkout cargo runs
/// in (bd-uuaa3). The root outlives each call, which a per-call temp dir
/// would not: a detached daemon keeps its cwd until the test stops it.
fn daemon_command(socket_path: &Path) -> Result<std::process::Command, String> {
    let root = isolated_root_for_socket(socket_path);
    let mut command = crate::isolated_ee::isolated_ee_command(&root)?;
    command.current_dir(&root);
    Ok(command)
}

fn run_daemon_start(socket_path: &Path) -> Result<Value, String> {
    let output = daemon_command(socket_path)?
        .args(["daemon", "start", "--json", "--socket"])
        .arg(socket_path)
        .env("NO_COLOR", "1")
        .env("RUST_LOG", "warn")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("failed to run `ee daemon start`: {error}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find(|line| line.trim_start().starts_with('{'))
        .ok_or_else(|| {
            format!(
                "no JSON envelope on stdout; stdout={stdout:?} stderr={:?}",
                String::from_utf8_lossy(&output.stderr)
            )
        })?;
    serde_json::from_str(line)
        .map_err(|error| format!("envelope is not valid JSON: {error}; line={line:?}"))
}

fn run_daemon_stop(socket_path: &Path) -> Result<Value, String> {
    let output = daemon_command(socket_path)?
        .args(["daemon", "stop", "--json", "--socket"])
        .arg(socket_path)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("failed to run `ee daemon stop`: {error}"))?;

    ensure(
        output.status.success(),
        format!(
            "daemon stop exited with {}; stdout={:?}; stderr={:?}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find(|line| line.trim_start().starts_with('{'))
        .ok_or_else(|| {
            format!(
                "no JSON envelope on stdout; stdout={stdout:?} stderr={:?}",
                String::from_utf8_lossy(&output.stderr)
            )
        })?;
    serde_json::from_str(line)
        .map_err(|error| format!("envelope is not valid JSON: {error}; line={line:?}"))
}

fn daemon_pids_for_socket_path(socket_path: &Path) -> Result<Vec<u32>, String> {
    let executable = Path::new(env!(concat!("CARGO_BIN_", "EXE_ee")))
        .canonicalize()
        .map_err(|error| format!("resolve test CLI executable: {error}"))?;
    let output = Command::new("ps")
        .args(["-ww", "-eo", "pid=,command="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("failed to invoke ps: {error}"))?;
    ensure(
        output.status.success(),
        format!(
            "ps exited with {}; stderr={:?}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;

    let current_pid = std::process::id();
    let mut pids = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((pid_field, command)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        if !is_owned_detached_daemon_command(command.trim_start(), &executable, socket_path) {
            continue;
        }
        let pid = pid_field
            .parse::<u32>()
            .map_err(|error| format!("failed to parse ps pid {pid_field:?}: {error}"))?;
        if pid != current_pid {
            pids.push(pid);
        }
    }
    pids.sort_unstable();
    pids.dedup();
    Ok(pids)
}

fn is_owned_detached_daemon_command(command: &str, executable: &Path, socket_path: &Path) -> bool {
    command
        .strip_prefix(executable.to_string_lossy().as_ref())
        .and_then(|arguments| arguments.strip_prefix(" --workspace "))
        .is_some_and(|arguments| {
            arguments.ends_with(&format!(
                " daemon start --foreground --detached-session-child --socket {}",
                socket_path.display()
            ))
        })
}

fn wait_for_detached_daemon_pid(socket_path: &Path, timeout: Duration) -> Result<u32, String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let pids = daemon_pids_for_socket_path(socket_path)?;
        if !pids.is_empty() {
            ensure(
                pids.len() == 1,
                format!("expected one owned daemon, found {pids:?}"),
            )?;
            return Ok(pids[0]);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(format!(
        "no detached daemon process containing {} appeared within {}ms",
        socket_path.display(),
        timeout.as_millis()
    ))
}

fn wait_for_no_daemon_pids(socket_path: &Path, timeout: Duration) -> TestResult {
    let deadline = Instant::now() + timeout;
    let mut last_pids = Vec::new();
    while Instant::now() < deadline {
        last_pids = daemon_pids_for_socket_path(socket_path)?;
        if last_pids.is_empty() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(format!(
        "detached daemon processes {last_pids:?} still matched {} after {}ms",
        socket_path.display(),
        timeout.as_millis()
    ))
}

fn wait_for_child_exit(child: &mut Child, timeout: Duration) -> Result<ExitStatus, String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(error) => return Err(format!("wait for child exit: {error}")),
        }
    }
    Err(format!(
        "child process {} did not exit within {}ms",
        child.id(),
        timeout.as_millis()
    ))
}

fn terminate_process(pid: u32, signal: &str) -> Result<(), String> {
    let output = Command::new("kill")
        .arg(signal)
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|error| format!("failed to invoke kill {signal} {pid}: {error}"))?;
    ensure(
        output.status.success(),
        format!(
            "kill {signal} {pid} exited with {}; stdout={:?}; stderr={:?}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// Stop only the detached child belonging to this test's executable and
/// complete socket argument. Cleanup is part of the test result, not a hint.
fn teardown_daemon(socket_path: &Path) -> TestResult {
    let graceful = (|| {
        if !daemon_pids_for_socket_path(socket_path)?.is_empty() {
            let stopped = run_daemon_stop(socket_path)?;
            ensure(
                stopped.pointer("/success").and_then(Value::as_bool) == Some(true),
                format!("owned daemon cleanup must report success:true; got {stopped}"),
            )?;
        }
        wait_for_no_daemon_pids(socket_path, Duration::from_secs(5))?;
        ensure(
            !socket_path.exists(),
            "daemon cleanup must remove its own socket",
        )
    })();
    if graceful.is_err() {
        // Emergency cleanup cannot turn a failed graceful shutdown into a
        // passing test. Re-identify exact owned PIDs before signaling them.
        let emergency = (|| {
            for pid in daemon_pids_for_socket_path(socket_path)? {
                terminate_process(pid, "-KILL")?;
            }
            wait_for_no_daemon_pids(socket_path, Duration::from_secs(5))
        })();
        return combine_test_results(graceful, emergency);
    }
    graceful
}

fn combine_test_results(result: TestResult, cleanup: TestResult) -> TestResult {
    match (result, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Err(error), Err(cleanup)) => {
            Err(format!("{error}; additionally cleanup failed: {cleanup}"))
        }
    }
}

#[test]
fn daemon_start_foreground_sigterm_shuts_down_and_unlinks_socket() -> TestResult {
    let socket_path = secure_socket_path("ee-daemon-foreground-sigterm.sock")?;
    let mut child = daemon_command(&socket_path)?
        .args(["daemon", "start", "--foreground", "--socket"])
        .arg(&socket_path)
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("spawn foreground daemon: {error}"))?;

    let result: TestResult = (|| {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "foreground daemon stdout was not piped".to_owned())?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|error| format!("read startup envelope: {error}"))?;
        // An empty line means the child died before printing its envelope, and
        // the reason is on ITS stderr -- which this path used to discard,
        // leaving `line=""` as the entire diagnostic. stderr is already piped
        // at spawn, so drain it on the error path and report it.
        let envelope: Value = match serde_json::from_str::<Value>(line.trim()) {
            Ok(value) => value,
            Err(error) => {
                let mut child_stderr = String::new();
                if let Some(handle) = child.stderr.as_mut() {
                    let _ = handle.read_to_string(&mut child_stderr);
                }
                return Err(format!(
                    "startup envelope is not valid JSON: {error}; line={line:?}; daemon stderr={child_stderr:?}"
                ));
            }
        };
        ensure(
            envelope.pointer("/success").and_then(Value::as_bool) == Some(true),
            format!("foreground start must report success:true; got {envelope}"),
        )?;
        ensure(
            envelope
                .pointer("/data/foreground")
                .and_then(Value::as_bool)
                == Some(true),
            format!("foreground start data.foreground must be true; got {envelope}"),
        )?;
        ensure(
            UnixStream::connect(&socket_path).is_ok(),
            "foreground daemon socket must be connectable before SIGTERM",
        )?;

        terminate_process(child.id(), "-TERM")?;
        let status = wait_for_child_exit(&mut child, Duration::from_secs(5))?;
        ensure(
            status.success(),
            format!("foreground daemon should exit successfully after SIGTERM; got {status}"),
        )?;
        ensure(
            !socket_path.exists(),
            "foreground daemon must unlink its socket during SIGTERM shutdown",
        )
    })();

    let cleanup = (|| {
        if child
            .try_wait()
            .map_err(|error| format!("inspect foreground child exit: {error}"))?
            .is_none()
        {
            terminate_process(child.id(), "-KILL")?;
            wait_for_child_exit(&mut child, Duration::from_secs(5))?;
        }
        ensure(
            !socket_path.exists(),
            "foreground shutdown must remove its socket",
        )
    })();
    combine_test_results(result, cleanup)
}

#[test]
fn daemon_start_detached_socket_is_connectable_before_success() -> TestResult {
    let socket_path = secure_socket_path("ee-daemon-lifecycle.sock")?;

    let result: TestResult = (|| {
        let envelope = run_daemon_start(&socket_path)?;
        ensure(
            envelope
                .pointer("/success")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            format!("detached start must report success:true; got {envelope}"),
        )?;
        ensure(
            envelope
                .pointer("/data/foreground")
                .and_then(Value::as_bool)
                == Some(false),
            format!("detached start data.foreground must be false; got {envelope}"),
        )?;
        let reported = envelope
            .pointer("/data/socketPath")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("envelope missing data.socketPath; got {envelope}"))?;
        ensure(
            reported == socket_path.display().to_string(),
            format!(
                "reported socketPath must equal the requested path; got {reported}, want {}",
                socket_path.display()
            ),
        )?;

        // The core anti-regression: the success envelope promised a
        // live daemon, so a connect to the printed path must succeed
        // right now (not ECONNREFUSED against an orphan socket file).
        // A short retry budget tolerates probe/connect scheduling skew
        // on loaded CI hosts but stays far under the would-be-bug
        // signature (a connect that never succeeds).
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut connected = false;
        let mut last_err = None;
        while Instant::now() < deadline {
            match UnixStream::connect(&socket_path) {
                Ok(_stream) => {
                    connected = true;
                    break;
                }
                Err(error) => {
                    last_err = Some(error);
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
        ensure(
            connected,
            format!(
                "UDS connect to the printed socketPath must succeed after success:true; \
                 last error: {last_err:?}"
            ),
        )?;

        // The parent has exited. A malformed request executes the daemon's
        // warn-level stderr event before returning this refusal. RUST_LOG is
        // set by run_daemon_start, so this exercises logging after detachment
        // rather than merely connecting to an idle listener. Startup reporting
        // must not leave a pipe whose vanished reader breaks that log write.
        let mut stream = UnixStream::connect(&socket_path)
            .map_err(|error| format!("connect for post-detach log probe: {error}"))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(|error| format!("bound log probe read: {error}"))?;
        stream
            .set_write_timeout(Some(Duration::from_secs(2)))
            .map_err(|error| format!("bound log probe write: {error}"))?;
        stream
            .write_all(&[0, 0, 0, 1, b'{'])
            .map_err(|error| format!("send malformed log probe: {error}"))?;
        let mut length = [0; 4];
        stream
            .read_exact(&mut length)
            .map_err(|error| format!("read log probe frame: {error}"))?;
        let length = usize::try_from(u32::from_be_bytes(length))
            .map_err(|error| format!("log probe frame length: {error}"))?;
        ensure(length <= 16 * 1024, "log probe response must be bounded")?;
        let mut body = vec![0; length];
        stream
            .read_exact(&mut body)
            .map_err(|error| format!("read log probe response: {error}"))?;
        let response: Value = serde_json::from_slice(&body)
            .map_err(|error| format!("parse log probe response: {error}"))?;
        ensure(
            response.pointer("/error/code").and_then(Value::as_str)
                == Some("daemon_request_decode_failed"),
            format!("post-detach request must reach the logging refusal path: {response}"),
        )?;
        ensure(
            UnixStream::connect(&socket_path).is_ok(),
            "daemon must remain connectable after its post-detach stderr write",
        )?;
        Ok(())
    })();

    combine_test_results(result, teardown_daemon(&socket_path))
}

#[test]
fn daemon_stop_detached_child_exits_and_unlinks_socket() -> TestResult {
    let socket_path = secure_socket_path("ee-daemon-stop-detached.sock")?;

    let result: TestResult = (|| {
        let envelope = run_daemon_start(&socket_path)?;
        ensure(
            envelope.pointer("/success").and_then(Value::as_bool) == Some(true),
            format!("detached start must report success:true; got {envelope}"),
        )?;
        let daemon_pid = wait_for_detached_daemon_pid(&socket_path, Duration::from_secs(2))?;
        ensure(
            daemon_pid > 0,
            format!("detached daemon pid must be positive; got {daemon_pid}"),
        )?;

        let stopped = run_daemon_stop(&socket_path)?;
        ensure(
            stopped.pointer("/success").and_then(Value::as_bool) == Some(true),
            format!("daemon stop must report success:true; got {stopped}"),
        )?;
        ensure(
            stopped.pointer("/data/removed").and_then(Value::as_bool) == Some(true),
            format!("daemon stop must report data.removed:true; got {stopped}"),
        )?;
        wait_for_no_daemon_pids(&socket_path, Duration::from_secs(5))?;
        ensure(
            !socket_path.exists(),
            "daemon stop must let the daemon unlink its socket during shutdown",
        )
    })();

    combine_test_results(result, teardown_daemon(&socket_path))
}

#[test]
fn daemon_start_reports_daemon_already_running_when_socket_is_live() -> TestResult {
    let socket_path = secure_socket_path("ee-daemon-already-running.sock")?;

    let result: TestResult = (|| {
        let first = run_daemon_start(&socket_path)?;
        ensure(
            first.pointer("/success").and_then(Value::as_bool) == Some(true),
            format!("first detached start must report success:true; got {first}"),
        )?;
        let original_pid = wait_for_detached_daemon_pid(&socket_path, Duration::from_secs(2))?;

        let second = run_daemon_start(&socket_path)?;
        ensure(
            second.pointer("/schema").and_then(Value::as_str) == Some("ee.error.v2"),
            format!("second detached start must emit ee.error.v2; got {second}"),
        )?;
        ensure(
            second.pointer("/error/code").and_then(Value::as_str) == Some("daemon_already_running"),
            format!("second detached start must report daemon_already_running; got {second}"),
        )?;
        ensure(
            second
                .pointer("/error/repair")
                .and_then(Value::as_str)
                .is_some(),
            format!("daemon_already_running error must include repair guidance; got {second}"),
        )?;
        ensure(
            daemon_pids_for_socket_path(&socket_path)? == vec![original_pid],
            "rejected second start must preserve exactly the original child",
        )?;
        Ok(())
    })();

    combine_test_results(result, teardown_daemon(&socket_path))
}

#[test]
fn daemon_start_emits_daemon_start_failed_on_unbindable_socket() -> TestResult {
    // Make the socket's parent path a regular FILE so the child's
    // `create_dir_all` / bind can never succeed; the parent's readiness
    // probe observes the child exit and must emit the honest failure.
    //
    // THE BLOCKER MUST BE THE ONLY REASON THIS FAILS. Under
    // `tempfile::tempdir()` the enclosing RCH worker sync root is 0o775, so
    // `start_server` refused to publish for an INSECURE PARENT before it ever
    // reached the blocker: the assertions below were satisfied by the
    // environment while this fixture contributed nothing, and deleting the two
    // lines that build it would not have been noticed. This was the one test in
    // this file that PASSED while its four siblings failed on that same parent
    // mode, purely because it wanted a failure
    // (bd-env-satisfied-failure-assertions-0y1e9). Building the blocker inside
    // the secure 0o700 short root removes the competing cause, so a failure
    // here is attributable to the file.
    let blocker = secure_socket_path("not-a-dir")?;
    fs::write(&blocker, b"blocker").map_err(|error| format!("write blocker: {error}"))?;
    let socket_path = blocker.join("daemon.sock");

    let result = (|| {
        // ASSERT THE FIXTURE'S PREMISE, so this arm cannot pass without it
        // (bd-env-satisfied-failure-assertions-0y1e9 acceptance item 2).
        //
        // Choosing the secure short root above removes the COMPETING cause, but
        // it does not prove the intended cause is present: if `secure_socket_path`
        // ever returned a directory, or the write silently produced something
        // other than a regular file, `create_dir_all` would succeed and this test
        // would need a new reason to fail. Its sibling in
        // tests/harness_hook_install_audit.rs guards its premise the same way
        // ("the fixture's socket must be ABSENT, or this arm proves nothing"), and
        // a standing guard is worth more than a one-time fixture-removed control
        // because it is re-run on every execution rather than observed once.
        ensure(
            blocker.is_file(),
            format!(
                "the fixture's blocker must be a regular FILE, or this arm proves nothing: {}",
                blocker.display()
            ),
        )?;
        let envelope = run_daemon_start(&socket_path)?;
        ensure(
            envelope.pointer("/success").and_then(Value::as_bool) == Some(false),
            format!("unbindable start must report success:false; got {envelope}"),
        )?;
        let codes: Vec<&str> = envelope
            .pointer("/degraded")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.pointer("/code").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        ensure(
            codes.contains(&"daemon_start_failed"),
            format!(
                "unbindable start must carry daemon_start_failed; got degraded codes {codes:?}"
            ),
        )?;
        // Preserve the early-exit/deadline distinction AND attribute the
        // failure to the fixture's blocker. Generic readiness prose alone
        // cannot establish why startup failed (bd-detached-daemon-start-opacity-a57es).
        let messages: Vec<&str> = envelope
            .pointer("/degraded")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.pointer("/message").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        ensure(
            messages
                .iter()
                .any(|message| message.contains("exited before its socket became connectable")),
            format!(
                "an unbindable socket parent must make the child exit EARLY, not merely miss \
                 the readiness deadline -- a deadline miss means a slow host satisfied this \
                 test without the blocker; got degraded messages {messages:?}"
            ),
        )?;
        let blocker_path = blocker.display().to_string();
        ensure(
            messages.iter().any(|message| {
                message.contains("Startup error:") && message.contains(&blocker_path)
            }),
            format!(
                "detached startup must retain the child's actual blocker path {blocker_path}; \
                 got degraded messages {messages:?}"
            ),
        )?;
        ensure(
            fs::read(&blocker).map_err(|error| format!("read blocker: {error}"))? == b"blocker",
            "failed daemon startup must preserve the blocking file",
        )?;
        Ok(())
    })();
    combine_test_results(result, teardown_daemon(&socket_path))
}

/// Positive control for `daemon_start_emits_daemon_start_failed_on_unbindable_socket`.
///
/// That test asserts a FAILURE, and an assertion of failure is satisfied by any cause --
/// including causes the fixture did not create. It was in fact satisfied by the environment
/// for as long as it used `tempfile::tempdir()` under a 0o775 worker sync root
/// (bd-env-satisfied-failure-assertions-0y1e9), and deleting the lines that build its blocker
/// would not have changed its verdict.
///
/// This test is the twin that makes the pair decidable. It uses the SAME secure 0o700 short
/// root and the SAME `run_daemon_start` path, and differs in exactly one respect: no blocker
/// file. If this passes and its twin fails, the blocker is the only thing separating them, so
/// the twin's failure is attributable to its fixture. If BOTH fail, the root itself is
/// refusing and the twin's red says nothing about blockers -- which is the state this file was
/// actually in before b767d6d33's sibling fix, and which nothing would have revealed.
#[test]
fn daemon_start_succeeds_under_the_secure_root_without_a_blocker() -> TestResult {
    let socket_path = secure_socket_path("ee-daemon-control.sock")?;
    let result = (|| {
        let envelope = run_daemon_start(&socket_path)?;
        ensure(
            envelope.pointer("/success").and_then(Value::as_bool) == Some(true),
            format!(
                "the secure short root must permit a daemon start, or the unbindable twin's \
                 failure proves nothing about its blocker; got {envelope}"
            ),
        )?;
        ensure(
            socket_path.exists(),
            "a successful start must leave its socket published at the requested path",
        )
    })();
    combine_test_results(result, teardown_daemon(&socket_path))
}

#[test]
fn detached_daemon_process_identity_requires_exact_executable_and_socket() {
    let executable = Path::new("/owned build/ee");
    let socket = Path::new("/tmp/owned/daemon.sock");
    let prefix = "/owned build/ee --workspace /workspace daemon start --foreground --detached-session-child --socket ";
    assert!(is_owned_detached_daemon_command(
        &format!("{prefix}{}", socket.display()),
        executable,
        socket
    ));
    for command in [
        format!("{prefix}/tmp/owned/daemon.sock.other"),
        format!("{prefix}/tmp/owned/daemon.sock --other"),
        "/different/ee --workspace /workspace daemon start --foreground --detached-session-child --socket /tmp/owned/daemon.sock".to_owned(),
        "/owned build/ee --workspace /workspace daemon start --foreground --socket /tmp/owned/daemon.sock".to_owned(),
        "/owned build/ee --workspace /workspace search /tmp/owned/daemon.sock".to_owned(),
    ] {
        assert!(!is_owned_detached_daemon_command(&command, executable, socket), "unowned argv matched: {command}");
    }
}

fn journal_routing_command(socket_path: &Path) -> Result<Command, String> {
    let mut command = daemon_command(socket_path)?;
    command
        .env_remove("EE_DATABASE_PATH")
        .env_remove("EE_INDEX_DIR")
        .env_remove("EE_FS_BOUNDARY")
        .env("EE_DAEMON_WARM", "off")
        .env("EE_JOURNAL_ENABLED", "true");
    Ok(command)
}

fn successful_journal_routing_json(command: &mut Command) -> Result<Value, String> {
    let output = command
        .output()
        .map_err(|error| format!("run journal routing fixture: {error}"))?;
    ensure(
        output.status.success(),
        format!(
            "journal routing fixture exited with {}\nstdout: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    let response: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("decode journal routing response: {error}"))?;
    ensure(
        response["success"].as_bool() == Some(true),
        format!("journal routing fixture reported failure: {response}"),
    )?;
    Ok(response)
}

fn journal_routing_row_count(database: &Path) -> Result<i64, String> {
    let connection = ee::db::DbConnection::open_file_read_only(database)
        .map_err(|error| format!("read journal fixture store: {error}"))?;
    let rows = connection
        .count_table_rows("journal_entries")
        .map_err(|error| format!("count journal fixture entries: {error}"))?;
    connection.close().map_err(|error| error.to_string())?;
    Ok(rows)
}

fn journal_routing_actor_batches(socket_path: &Path) -> Result<u64, String> {
    let request = ee::daemon::protocol::DaemonRequest::new(
        "journal-routing-telemetry",
        "journal-routing-test",
        ee::daemon::server::METHOD_TELEMETRY,
        serde_json::json!({}),
    );
    let response = ee::daemon::server::client_round_trip(socket_path, &request)
        .map_err(|error| format!("read journal daemon telemetry: {error}"))?;
    ensure(
        response.error.is_none(),
        format!("journal daemon telemetry failed: {response:?}"),
    )?;
    response
        .result
        .and_then(|result| result.pointer("/groupCommit/batches").and_then(Value::as_u64))
        .ok_or_else(|| "daemon telemetry is missing groupCommit.batches".to_owned())
}

#[test]
fn journal_daemon_routing_preserves_selected_database_across_process_overrides() -> TestResult {
    let socket_path = secure_socket_path("journal-store.sock")?;
    let workspace = isolated_root_for_socket(&socket_path);
    successful_journal_routing_json(
        journal_routing_command(&socket_path)?.args(["init", "--skip-boilerplate", "--json"]),
    )?;
    let workspace = workspace.canonicalize().map_err(|error| error.to_string())?;
    let alternate_workspace = workspace.join("alternate");
    fs::create_dir(&alternate_workspace).map_err(|error| error.to_string())?;
    successful_journal_routing_json(
        journal_routing_command(&socket_path)?
            .arg("--workspace")
            .arg(&alternate_workspace)
            .args(["init", "--skip-boilerplate", "--json"]),
    )?;
    let primary = workspace.join(".ee/ee.db");
    let alternate = alternate_workspace.join(".ee/ee.db");

    for daemon_override in [false, true] {
        let result = (|| {
            let mut start = journal_routing_command(&socket_path)?;
            start
                .args(["daemon", "start", "--json", "--socket"])
                .arg(&socket_path);
            if daemon_override {
                start.env("EE_DATABASE_PATH", &alternate);
            }
            successful_journal_routing_json(&mut start)?;
            // The two processes deliberately resolve different effective stores.
            // Matching selections also have to reach the daemon write actor.
            for (label, flag, environment, target, through_daemon) in [
                ("default", false, false, &primary, !daemon_override),
                ("explicit", true, false, &alternate, daemon_override),
                ("environment", false, true, &alternate, daemon_override),
            ] {
                let before_primary = journal_routing_row_count(&primary)?;
                let before_alternate = journal_routing_row_count(&alternate)?;
                let before_batches = journal_routing_actor_batches(&socket_path)?;
                let body = format!("journal routing {label}, daemon override {daemon_override}");
                let mut append = journal_routing_command(&socket_path)?;
                append
                    .args(["journal", "append", &body, "--daemon-write", "--daemon-socket"])
                    .arg(&socket_path)
                    .arg("--json");
                if flag {
                    append.arg("--database").arg(&alternate);
                }
                if environment {
                    append.env("EE_DATABASE_PATH", &alternate);
                }
                let response = successful_journal_routing_json(&mut append)?;
                ensure(
                    response.pointer("/data/entry/body").and_then(Value::as_str)
                        == Some(body.as_str()),
                    format!("journal append must return the stored observation: {response}"),
                )?;
                ensure(
                    journal_routing_row_count(&primary)?
                        == before_primary + i64::from(target == &primary)
                        && journal_routing_row_count(&alternate)?
                            == before_alternate + i64::from(target == &alternate),
                    format!(
                        "{label} with daemon override {daemon_override} must write exactly one row to {} and preserve the other store",
                        target.display()
                    ),
                )?;
                if through_daemon {
                    ensure(
                        journal_routing_actor_batches(&socket_path)? > before_batches,
                        "matching stores must reach the real daemon write actor",
                    )?;
                }
            }

            let before = (
                journal_routing_row_count(&primary)?,
                journal_routing_row_count(&alternate)?,
            );
            let missing = workspace.join(".ee/missing-journal.db");
            let output = journal_routing_command(&socket_path)?
                .args([
                    "journal",
                    "append",
                    "An absent target must never write elsewhere",
                ])
                .args(["--daemon-write", "--daemon-socket"])
                .arg(&socket_path)
                .arg("--database")
                .arg(&missing)
                .arg("--json")
                .output()
                .map_err(|error| error.to_string())?;
            ensure(!output.status.success(), "an absent selected store must fail")?;
            ensure(
                !missing.exists()
                    && before
                        == (
                            journal_routing_row_count(&primary)?,
                            journal_routing_row_count(&alternate)?,
                        ),
                "an absent selected store must not create a database or mutate either live store",
            )
        })();
        combine_test_results(result, teardown_daemon(&socket_path))?;
    }
    Ok(())
}

#[test]
fn journal_daemon_never_sends_a_legacy_write_even_after_peer_downgrade() -> TestResult {
    use ee::daemon::protocol::{DaemonResponse, FrameReadError, read_request, write_response};
    use ee::daemon::server::{
        DAEMON_JOURNAL_STORAGE_BINDING_SCHEMA_V1, DAEMON_UNKNOWN_METHOD_CODE, METHOD_CAPABILITIES,
        METHOD_WRITE_JOURNAL, METHOD_WRITE_JOURNAL_V2,
    };

    for peer_version in ["legacy", "missing_binding", "downgraded_after_capabilities"] {
        let socket_path = secure_socket_path("journal-upgrade.sock")?;
        successful_journal_routing_json(
            journal_routing_command(&socket_path)?.args(["init", "--skip-boilerplate", "--json"]),
        )?;
        let workspace = isolated_root_for_socket(&socket_path)
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let database = workspace.join(".ee/ee.db");
        let mut capabilities = serde_json::json!({
            "protocol": "ee.daemon",
            "workspace_path": workspace,
            "request_schemas": [ee::daemon::DAEMON_REQUEST_SCHEMA_V1],
            "response_schemas": [ee::daemon::DAEMON_RESPONSE_SCHEMA_V1],
            "methods": [METHOD_CAPABILITIES, METHOD_WRITE_JOURNAL],
            "authorization": {},
            "method_schemas": {}
        });
        if peer_version != "legacy" {
            capabilities["methods"] =
                serde_json::json!([METHOD_CAPABILITIES, METHOD_WRITE_JOURNAL_V2]);
            capabilities["authorization"][METHOD_WRITE_JOURNAL_V2] =
                serde_json::json!("same_uid_workspace");
        }
        if peer_version == "downgraded_after_capabilities" {
            capabilities["method_schemas"][METHOD_WRITE_JOURNAL_V2] = serde_json::json!({
                "storage_binding": DAEMON_JOURNAL_STORAGE_BINDING_SCHEMA_V1
            });
        }
        let listener = UnixListener::bind(&socket_path).map_err(|error| error.to_string())?;
        listener
            .set_nonblocking(true)
            .map_err(|error| error.to_string())?;
        let finished = Arc::new(AtomicBool::new(false));
        let peer_finished = Arc::clone(&finished);
        // The peer records real framed requests. On the second connection it
        // implements the old daemon's method table, including its refusal of v2.
        let peer = std::thread::spawn(move || -> Result<Vec<_>, String> {
            let mut requests = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(30);
            while !peer_finished.load(Ordering::Acquire) {
                let mut stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if Instant::now() >= deadline {
                            return Err("journal protocol fixture timed out".to_owned());
                        }
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    }
                    Err(error) => return Err(error.to_string()),
                };
                stream
                    .set_nonblocking(false)
                    .map_err(|error| error.to_string())?;
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .map_err(|error| error.to_string())?;
                stream
                    .set_write_timeout(Some(Duration::from_secs(5)))
                    .map_err(|error| error.to_string())?;
                let request = match read_request(&mut stream) {
                    Ok(request) => request,
                    Err(FrameReadError::Eof) => continue,
                    Err(error) => return Err(error.to_string()),
                };
                if request.method == METHOD_WRITE_JOURNAL {
                    return Err("client sent an unfenced legacy journal write".to_owned());
                }
                let response = if request.method == METHOD_CAPABILITIES {
                    DaemonResponse::ok(
                        request.request_id.clone(),
                        request.agent_id.clone(),
                        request.workspace_id.clone(),
                        capabilities.clone(),
                    )
                } else {
                    DaemonResponse::err(
                        request.request_id.clone(),
                        request.agent_id.clone(),
                        request.workspace_id.clone(),
                        DAEMON_UNKNOWN_METHOD_CODE,
                        "method unavailable after daemon replacement",
                    )
                };
                write_response(&mut stream, &response).map_err(|error| error.to_string())?;
                requests.push(request);
            }
            Ok(requests)
        });

        let outcome = successful_journal_routing_json(
            journal_routing_command(&socket_path)?
                .args(["journal", "append", "Retain capture through daemon upgrades"])
                .args(["--daemon-write", "--daemon-socket"])
                .arg(&socket_path)
                .arg("--json"),
        );
        finished.store(true, Ordering::Release);
        let requests = peer
            .join()
            .map_err(|_| "journal protocol fixture panicked".to_owned())??;
        outcome?;
        let expected_requests = if peer_version == "downgraded_after_capabilities" {
            2
        } else {
            1
        };
        ensure(
            requests.len() == expected_requests && requests[0].method == METHOD_CAPABILITIES,
            format!("{peer_version} received unexpected requests: {requests:?}"),
        )?;
        if expected_requests == 2 {
            ensure(
                requests[1].method == METHOD_WRITE_JOURNAL_V2
                    && requests[1].params["database_path"] == serde_json::json!(database),
                "a replacement peer must receive only the versioned write with its selected store",
            )?;
        }
        ensure(
            journal_routing_row_count(&database)? == 1,
            "a declined daemon route must fall back to exactly one local journal row",
        )?;
    }
    Ok(())
}
