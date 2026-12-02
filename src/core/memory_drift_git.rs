//! Bounded Git inspection for maintenance. Interactive drift probes retain
//! their existing behavior; maintenance refuses partial or over-budget output.

use std::io::Read;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

const COMMAND_TIMEOUT: Duration = Duration::from_secs(1);
const OUTPUT_LIMIT: usize = 8 * 1024 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Maintenance checkpoints run between anchors and before commit. Each anchor
/// performs a small number of these individually bounded commands.
pub(super) fn output(workspace: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let mut command = Command::new("git");
    command
        .arg("--no-pager")
        .arg("-C")
        .arg(workspace)
        .arg("-c")
        .arg("core.fsmonitor=false")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_NO_LAZY_FETCH", "1");
    bounded_output(&mut command, COMMAND_TIMEOUT, OUTPUT_LIMIT)
}

struct ChildGuard {
    child: Child,
    completed: bool,
    #[cfg(unix)]
    group: rustix::process::Pid,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        // A Git helper must not keep an inherited pipe open after timeout.
        #[cfg(unix)]
        let _ = rustix::process::kill_process_group(self.group, rustix::process::Signal::KILL);
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn bounded_output(command: &mut Command, timeout: Duration, limit: usize) -> Option<Vec<u8>> {
    if timeout.is_zero() || limit == 0 {
        return None;
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    command.process_group(0);
    let started = Instant::now();
    let child = command.spawn().ok()?;
    let mut guard = ChildGuard {
        #[cfg(unix)]
        group: rustix::process::Pid::from_child(&child),
        child,
        completed: false,
    };
    let stdout = guard.child.stdout.take()?;
    let read_limit = u64::try_from(limit).ok()?.checked_add(1)?;
    let (send, receive) = mpsc::sync_channel(1);
    // The reader stops after limit + 1 bytes and never retains an unbounded
    // blob or diff. It is not joined on failure: process-group termination
    // closes the pipe, without making the caller wait for inherited handles.
    let reader = thread::Builder::new()
        .name("ee-freshness-git".to_owned())
        .spawn(move || {
            let mut bytes = Vec::new();
            let result = stdout.take(read_limit).read_to_end(&mut bytes);
            let value = (result.is_ok() && bytes.len() <= limit).then_some(bytes);
            let _ = send.send(value);
        })
        .ok()?;
    let mut bytes = None;
    let mut status = None;
    loop {
        if started.elapsed() >= timeout {
            return None;
        }
        if bytes.is_none() {
            match receive.try_recv() {
                Ok(Some(value)) => bytes = Some(value),
                Ok(None) | Err(TryRecvError::Disconnected) => return None,
                Err(TryRecvError::Empty) => {}
            }
        }
        if status.is_none() {
            status = guard.child.try_wait().ok()?;
        }
        if let Some(status) = status {
            if !status.success() {
                return None;
            }
            if bytes.is_some() {
                reader.join().ok()?;
                guard.completed = true;
                return bytes;
            }
        }
        thread::sleep(POLL_INTERVAL.min(timeout.saturating_sub(started.elapsed())));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn bounded_git_capture_preserves_bytes_and_rejects_partial_output() {
        let command = || {
            let mut command = Command::new("sh");
            command.arg("-c");
            command
        };
        assert_eq!(
            bounded_output(
                command().arg("printf 'a\\000b'"),
                Duration::from_secs(1),
                16
            ),
            Some(b"a\0b".to_vec())
        );
        assert!(
            bounded_output(
                command().arg("printf '%2048s' x"),
                Duration::from_secs(1),
                64
            )
            .is_none()
        );
        assert!(
            bounded_output(
                command().arg("printf partial; exit 7"),
                Duration::from_secs(1),
                64
            )
            .is_none()
        );
    }

    #[test]
    fn bounded_git_capture_kills_a_stalled_process_and_its_pipe_holders() {
        let started = Instant::now();
        let mut command = Command::new("sh");
        command.args(["-c", "sleep 3 & wait"]);
        assert!(bounded_output(&mut command, Duration::from_millis(25), 64).is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
    }
}
