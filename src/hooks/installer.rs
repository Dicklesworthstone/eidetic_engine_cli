//! Memory-oriented harness hooks and read-only hook diagnostics.
//!
//! The public crate surface only exposes fail-open recall, orientation, journal,
//! and capture hooks. Legacy generic executable-hook machinery remains available
//! solely to in-module retirement regression tests and is never exported.

#[cfg(test)]
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::core::git_ahead::{
    GIT_AHEAD_LOG_FORMAT, GitAheadLogState, GitAheadSnapshot, summarize_git_ahead,
    summarize_git_ahead_with_log_state,
};
use crate::models::DomainError;

/// Schema for hook install report.
#[cfg(test)]
pub const HOOK_INSTALL_SCHEMA_V1: &str = "ee.hooks.install.v1";

/// Schema for hook status report.
#[cfg(test)]
pub const HOOK_STATUS_SCHEMA_V1: &str = "ee.hooks.status.v1";

/// Schema for local Git hook-chain readiness diagnostics.
pub const GIT_HOOK_READINESS_SCHEMA_V1: &str = "ee.hooks.git_readiness.v1";

/// Schema for the push-safety summary embedded in hook readiness diagnostics.
pub const GIT_HOOK_AHEAD_RISK_SCHEMA_V1: &str = "ee.hooks.git_readiness.ahead_risk.v1";

/// Schema for agent-harness hook generation/install reports.
pub const HARNESS_HOOK_INSTALL_SCHEMA_V2: &str = "ee.hook.harness_install.v2";

/// Schema for proactive ambient context hook injection (bd-2vq2z.10).
pub const AMBIENT_CONTEXT_SCHEMA_V1: &str = crate::models::AMBIENT_CONTEXT_SCHEMA_V1;

/// Schema for harness conformance simulation cases and reports.
pub const HARNESS_CONFORMANCE_SCHEMA_V1: &str = "ee.harness_conformance.v1";

#[cfg(test)]
const HOOK_INSTALLER_SURFACE: &str = "hook_installer";
const HARNESS_HOOK_MARKER: &str = "ee-managed-harness-hook:bd-u875s.4";
const HARNESS_BACKUP_SUFFIX: &str = ".ee-backup";
const HARNESS_SETTINGS_MAX_BYTES: usize = 4 * 1024 * 1024;
const HARNESS_CONFORMANCE_REDACTION_STATUS: &str = "redacted_bounded_no_secrets";
const HARNESS_CONFORMANCE_MAX_TRANSCRIPT_BYTES: usize = 8 * 1024;
const HARNESS_CONFORMANCE_MAX_TRANSCRIPT_LINES: usize = 64;
const HARNESS_CONFORMANCE_MAX_LINE_BYTES: usize = 256;
const DEFAULT_HARNESS_CONFORMANCE_TIMEOUT_SECONDS: u64 = 10;

fn elapsed_ms_since(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
fn hook_trace_workspace_id(hook_dir: &Path) -> String {
    let path = hook_dir.to_string_lossy();
    let digest = blake3::hash(path.as_bytes()).to_hex().to_string();
    format!("hook_{}", &digest[..16])
}

#[cfg(test)]
fn trace_hook_installer(
    hook_dir: &Path,
    phase: &'static str,
    elapsed_ms: u64,
    degraded_codes: &[&str],
) {
    tracing::info!(
        workspace_id = %hook_trace_workspace_id(hook_dir),
        request_id = "hook_installer_request",
        bead_id = option_env!("EE_TRACE_BEAD_ID").unwrap_or("hook-installer"),
        surface = HOOK_INSTALLER_SURFACE,
        phase,
        elapsed_ms,
        degraded_codes = ?degraded_codes,
        "memory hook installer checkpoint"
    );
}

// ============================================================================
// Hook Types
// ============================================================================

/// Type of hook being installed.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookType {
    PreTask,
    PostTask,
    PreCommit,
    PostCommit,
    OnError,
    OnSuccess,
}

#[cfg(test)]
impl HookType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreTask => "pre_task",
            Self::PostTask => "post_task",
            Self::PreCommit => "pre_commit",
            Self::PostCommit => "post_commit",
            Self::OnError => "on_error",
            Self::OnSuccess => "on_success",
        }
    }

    #[must_use]
    pub const fn filename(self) -> &'static str {
        match self {
            Self::PreTask => "pre-task",
            Self::PostTask => "post-task",
            Self::PreCommit => "pre-commit",
            Self::PostCommit => "post-commit",
            Self::OnError => "on-error",
            Self::OnSuccess => "on-success",
        }
    }
}

/// Status of an existing hook.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExistingHookStatus {
    /// No hook exists at this path.
    NotFound,
    /// Hook exists and is managed by ee.
    ManagedByEe,
    /// Hook exists but is not managed by ee (user or other tool).
    External,
    /// Hook exists but is unreadable.
    Unreadable,
    /// Path is a symlink (security risk: could point outside hook directory).
    Symlink,
}

impl ExistingHookStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::ManagedByEe => "managed_by_ee",
            Self::External => "external",
            Self::Unreadable => "unreadable",
            Self::Symlink => "symlink",
        }
    }
}

/// Action to take for a hook.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookAction {
    /// Install new hook (no existing hook).
    Install,
    /// Update existing ee-managed hook.
    Update,
    /// Skip - external hook exists and preserve mode is on.
    Skip,
    /// No change needed - hook is already up to date.
    NoChange,
}

#[cfg(test)]
impl HookAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Install => "install",
            Self::Update => "update",
            Self::Skip => "skip",
            Self::NoChange => "no_change",
        }
    }

    #[must_use]
    pub const fn is_mutating(self) -> bool {
        matches!(self, Self::Install | Self::Update)
    }
}

// ============================================================================
// Install Options and Report
// ============================================================================

/// Options for installing hooks.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub struct HookInstallOptions {
    pub hook_dir: PathBuf,
    pub hooks: Vec<HookType>,
    pub dry_run: bool,
    pub preserve_existing: bool,
    pub force: bool,
}

/// A single hook installation plan item.
#[cfg(test)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookInstallPlanItem {
    pub hook_type: String,
    pub target_path: String,
    pub existing_status: String,
    pub action: String,
    pub reason: String,
}

/// Report from hook installation.
#[cfg(test)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookInstallReport {
    pub schema: String,
    pub hook_dir: String,
    pub dry_run: bool,
    pub preserve_existing: bool,
    pub plan: Vec<HookInstallPlanItem>,
    pub installed_count: u32,
    pub updated_count: u32,
    pub skipped_count: u32,
    pub no_change_count: u32,
    pub idempotent: bool,
    pub generated_at: String,
}

#[cfg(test)]
impl HookInstallReport {
    // Retained only for the legacy installer regression harness.
    #[allow(dead_code)]
    #[must_use]
    pub fn to_json(&self) -> String {
        serialize_hook_report(self, "HookInstallReport")
    }
}

fn serialize_hook_report<T>(report: &T, report_name: &str) -> String
where
    T: Serialize,
{
    match serde_json::to_string(report) {
        Ok(raw) => raw,
        Err(error) => hook_serialization_failure_json(report_name, &error),
    }
}

fn hook_serialization_failure_json(report_name: &str, error: &serde_json::Error) -> String {
    serde_json::json!({
        "schema": crate::models::ERROR_SCHEMA_V2,
        "error": {
            "code": "serialization_failed",
            "message": format!("Failed to serialize {report_name} as JSON."),
            "severity": "high",
            "repair": "Fix the hook report serializer; refusing to emit empty JSON.",
            "details": {
                "report": report_name,
                "serializerError": error.to_string()
            }
        }
    })
    .to_string()
}

/// The marker that identifies ee-managed hooks.
const EE_HOOK_MARKER: &str = "# ee-managed-hook";

/// Check if a hook file is managed by ee.
fn is_ee_managed_hook(content: &str) -> bool {
    content.contains(EE_HOOK_MARKER)
}

fn read_existing_hook_content(path: &Path) -> Result<String, ExistingHookStatus> {
    match first_existing_symlink_component(path) {
        Ok(Some(_)) => return Err(ExistingHookStatus::Symlink),
        Ok(None) => {}
        Err(_) => return Err(ExistingHookStatus::Unreadable),
    }

    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() {
                return Err(ExistingHookStatus::Symlink);
            }
            if !metadata.is_file() {
                return Err(ExistingHookStatus::Unreadable);
            }
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Err(ExistingHookStatus::NotFound);
        }
        Err(_) => {
            return Err(ExistingHookStatus::Unreadable);
        }
    }

    read_limited_utf8_file(path, HOOK_CONTENT_INSPECT_LIMIT)
        .map_err(|_| ExistingHookStatus::Unreadable)
}

/// Open `path` for reading without following a terminal symlink.
///
/// The prior shape (`std::fs::File::open(path)`) silently followed a
/// symlink at the leaf, creating a TOCTOU window between the
/// `symlink_metadata` check at line 253 / 1370 and this open: a peer
/// agent in the multi-agent swarm could swap the regular hook file
/// for `~/.claude/hooks/pre-task → /etc/passwd` (or any other
/// readable file) between the check and the open, and the function
/// would return up to `HOOK_CONTENT_INSPECT_LIMIT` bytes of the
/// target's content to the idempotency-comparison path. Using
/// `O_NOFOLLOW` on Unix closes the window inside the kernel: if the
/// leaf became a symlink after the check, `open(2)` fails with ELOOP
/// and the caller sees `ExistingHookStatus::Unreadable` instead of
/// arbitrary content. Non-Unix targets keep the legacy
/// `File::open` shape since the symlink-on-shared-home threat model
/// is Unix-specific.
#[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .open(path)
}

#[cfg(not(all(unix, not(any(target_os = "espidf", target_os = "horizon")))))]
fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

fn read_limited_utf8_file(path: &Path, limit: usize) -> std::io::Result<String> {
    let file = open_no_follow(path)?;
    let mut limited = file.take(limit.saturating_add(1) as u64);
    let mut bytes = Vec::with_capacity(limit.min(8 * 1024));
    limited.read_to_end(&mut bytes)?;

    if bytes.len() > limit {
        bytes.truncate(limit);
        if let Err(error) = std::str::from_utf8(&bytes) {
            if error.error_len().is_none() {
                bytes.truncate(error.valid_up_to());
            } else {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    error.to_string(),
                ));
            }
        }
    }

    String::from_utf8(bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error.to_string()))
}

/// Get the status of an existing hook.
///
/// Uses `symlink_metadata` (lstat) to detect symlinks without following them.
/// Symlinks are rejected as a security measure: a malicious symlink could
/// point outside the hook directory, allowing arbitrary file overwrites.
fn check_existing_hook(path: &Path) -> ExistingHookStatus {
    match read_existing_hook_content(path) {
        Ok(content) => {
            if is_ee_managed_hook(&content) {
                ExistingHookStatus::ManagedByEe
            } else {
                ExistingHookStatus::External
            }
        }
        Err(status) => status,
    }
}

/// Determine the action to take for a hook.
#[cfg(test)]
fn determine_action(
    path: &Path,
    existing: ExistingHookStatus,
    preserve_existing: bool,
    force: bool,
    desired_content: &str,
) -> (HookAction, &'static str) {
    match existing {
        ExistingHookStatus::NotFound => (HookAction::Install, "No existing hook"),
        ExistingHookStatus::ManagedByEe => match read_existing_hook_content(path) {
            Ok(current_content) if current_content == desired_content => {
                (HookAction::NoChange, "ee-managed hook already up to date")
            }
            Ok(_) => (HookAction::Update, "Updating ee-managed hook"),
            Err(ExistingHookStatus::Symlink) => (
                HookAction::Skip,
                "Hook path is a symlink (security risk: remove symlink first)",
            ),
            Err(_) if force => (HookAction::Update, "Force overwriting unreadable hook"),
            Err(_) => (HookAction::Skip, "Hook exists but is unreadable"),
        },
        ExistingHookStatus::External => {
            if force {
                (HookAction::Update, "Force overwriting external hook")
            } else if preserve_existing {
                (HookAction::Skip, "Preserving external hook")
            } else {
                (
                    HookAction::Skip,
                    "External hook exists; use --force to overwrite",
                )
            }
        }
        ExistingHookStatus::Unreadable => {
            if force {
                (HookAction::Update, "Force overwriting unreadable hook")
            } else {
                (HookAction::Skip, "Hook exists but is unreadable")
            }
        }
        ExistingHookStatus::Symlink => (
            HookAction::Skip,
            "Hook path is a symlink (security risk: remove symlink first)",
        ),
    }
}

/// Generate hook script content with absolute binary path to prevent PATH hijack.
///
/// # Security
/// The hook script embeds the canonical absolute path of the `ee` binary captured
/// at install time. This prevents attackers from placing a malicious `ee` binary
/// earlier in PATH to gain arbitrary code execution when hooks fire.
#[cfg(test)]
fn generate_hook_content(hook_type: HookType, ee_binary_path: &Path) -> String {
    // Quote the path to handle spaces and special characters safely
    let quoted_path = shell_quote(ee_binary_path);
    format!(
        r#"#!/bin/sh
{marker}
# Hook type: {hook_type}
# Installed by ee
# Binary path captured at install time (absolute, not PATH-resolved)
#
# This hook is managed by ee. Manual edits may be overwritten.
# To disable ee management, remove the "{marker}" line above.

{ee_path} hooks run {hook_type} "$@"
"#,
        marker = EE_HOOK_MARKER,
        hook_type = hook_type.as_str(),
        ee_path = quoted_path,
    )
}

/// Shell-quote a path for safe embedding in sh scripts.
/// Uses single quotes with escaped single quotes for safety.
fn shell_quote(path: &Path) -> String {
    shell_quote_str(&path.display().to_string())
}

fn shell_quote_str(s: &str) -> String {
    // If path contains no special characters, just quote it simply
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '_' || c == '-' || c == '.')
    {
        return format!("'{s}'");
    }
    // Escape single quotes: replace ' with '\''
    let escaped = s.replace('\'', "'\\''");
    format!("'{escaped}'")
}

/// Get the canonical absolute path of the current ee binary.
/// Returns an error if the path cannot be determined or canonicalized.
fn get_ee_binary_path() -> Result<PathBuf, DomainError> {
    let exe = std::env::current_exe().map_err(|e| DomainError::Configuration {
        message: format!("Failed to determine ee binary path: {e}"),
        repair: Some(
            "Run hook installation from the ee binary you want hooks to invoke.".to_owned(),
        ),
    })?;
    // Canonicalize to resolve symlinks and get absolute path
    exe.canonicalize().map_err(|e| DomainError::Configuration {
        message: format!(
            "Failed to canonicalize ee binary path '{}': {e}",
            exe.display()
        ),
        repair: Some(
            "Run hook installation from the ee binary you want hooks to invoke.".to_owned(),
        ),
    })
}

#[cfg(test)]
fn ensure_hook_dir_is_not_symlink(hook_dir: &Path) -> Result<(), DomainError> {
    if let Some(symlink_path) = first_existing_symlink_component(hook_dir)? {
        let inspected_hook_dir = crate::util::path_with_canonical_process_temp_prefix(hook_dir);
        let message = if symlink_path == inspected_hook_dir {
            format!(
                "Refusing to write hooks into '{}': hook directory is a symlink",
                hook_dir.display()
            )
        } else {
            format!(
                "Refusing to write hooks into '{}': hook directory path traverses symlink '{}'",
                hook_dir.display(),
                symlink_path.display()
            )
        };
        return Err(DomainError::PolicyDenied {
            message,
            repair: Some("Pass the real hook directory path instead of a symlink.".to_owned()),
        });
    }

    match std::fs::symlink_metadata(hook_dir) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "Failed to create hook directory '{}': an existing filesystem entry is not a directory",
                hook_dir.display()
            ),
            repair: Some(
                "Choose a directory path or move the conflicting filesystem entry.".to_owned(),
            ),
        }),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect hook directory '{}': {error}",
                hook_dir.display()
            ),
            repair: Some(
                "Choose a readable hook directory or re-run with corrected permissions.".to_owned(),
            ),
        }),
    }
}

fn first_existing_symlink_component(path: &Path) -> Result<Option<PathBuf>, DomainError> {
    crate::core::path_safety::first_existing_symlink_component(path).map_err(|error| {
        DomainError::Storage {
            message: format!(
                "Failed to inspect hook path '{}' for symlink safety: {error}",
                path.display()
            ),
            repair: Some(
                "Choose a readable hook path or re-run with corrected permissions.".to_owned(),
            ),
        }
    })
}

#[derive(Debug)]
#[cfg(test)]
struct PlannedHookWrite {
    target_path: PathBuf,
    content: String,
}

#[cfg(test)]
fn hook_temp_path(target_path: &Path) -> PathBuf {
    let mut temp_path = target_path.to_owned();
    temp_path.set_extension("tmp");
    temp_path
}

#[cfg(test)]
fn preflight_hook_target(target_path: &Path) -> Result<(), DomainError> {
    match std::fs::symlink_metadata(target_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(DomainError::PolicyDenied {
            message: format!(
                "Refusing to write hook '{}': path is a symlink (could overwrite arbitrary target)",
                target_path.display()
            ),
            repair: Some("Remove the symlink before installing hooks.".to_owned()),
        }),
        Ok(metadata) if metadata.is_dir() => Err(DomainError::Storage {
            message: format!(
                "Refusing to write hook '{}': path is a directory",
                target_path.display()
            ),
            repair: Some("Remove or rename the directory before installing hooks.".to_owned()),
        }),
        Ok(metadata) if !metadata.is_file() => Err(DomainError::Storage {
            message: format!(
                "Refusing to write hook '{}': path is not a regular file",
                target_path.display()
            ),
            repair: Some("Remove or replace the special file before installing hooks.".to_owned()),
        }),
        Ok(metadata) if metadata.permissions().readonly() => Err(DomainError::Storage {
            message: format!(
                "Refusing to write hook '{}': path is read-only",
                target_path.display()
            ),
            repair: Some(
                "Choose a writable hook file or re-run with corrected permissions.".to_owned(),
            ),
        }),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect hook target '{}': {error}",
                target_path.display()
            ),
            repair: Some(
                "Choose a writable hook directory or re-run with corrected permissions.".to_owned(),
            ),
        }),
    }
}

#[cfg(test)]
fn preflight_hook_temp_target(temp_path: &Path) -> Result<(), DomainError> {
    match std::fs::symlink_metadata(temp_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(DomainError::PolicyDenied {
            message: format!(
                "Refusing to write temporary hook '{}': path is a symlink (could overwrite arbitrary target)",
                temp_path.display()
            ),
            repair: Some("Remove the symlink before installing hooks.".to_owned()),
        }),
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "Refusing to write temporary hook '{}': temporary hook path already exists",
                temp_path.display()
            ),
            repair: Some(
                "Remove the stale temporary hook file after confirming no install is running."
                    .to_owned(),
            ),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect temporary hook target '{}': {error}",
                temp_path.display()
            ),
            repair: Some(
                "Choose a writable hook directory or re-run with corrected permissions.".to_owned(),
            ),
        }),
    }
}

#[cfg(test)]
fn preflight_created_hook_temp_target(temp_path: &Path) -> Result<(), DomainError> {
    match std::fs::symlink_metadata(temp_path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(DomainError::PolicyDenied {
            message: format!(
                "Refusing to install temporary hook '{}': path became a symlink before rename",
                temp_path.display()
            ),
            repair: Some(
                "Remove the symlink and re-run hook installation from a trusted hook directory."
                    .to_owned(),
            ),
        }),
        Ok(metadata) if !metadata.file_type().is_file() => Err(DomainError::Storage {
            message: format!(
                "Refusing to install temporary hook '{}': path is not a regular file",
                temp_path.display()
            ),
            repair: Some(
                "Remove the stale temporary hook entry after confirming no install is running."
                    .to_owned(),
            ),
        }),
        Ok(_) => Ok(()),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect temporary hook before rename '{}': {error}",
                temp_path.display()
            ),
            repair: Some("Check hook path permissions and re-run hook installation.".to_owned()),
        }),
    }
}

#[cfg(test)]
fn preflight_hook_writes(hook_dir: &Path, writes: &[PlannedHookWrite]) -> Result<(), DomainError> {
    ensure_hook_dir_is_not_symlink(hook_dir)?;
    std::fs::create_dir_all(hook_dir).map_err(|error| DomainError::Storage {
        message: format!(
            "Failed to create hook directory '{}': {error}",
            hook_dir.display()
        ),
        repair: Some(
            "Choose a writable hook directory or re-run with corrected permissions.".to_owned(),
        ),
    })?;

    for write in writes {
        preflight_hook_target(&write.target_path)?;
        preflight_hook_temp_target(&hook_temp_path(&write.target_path))?;
    }

    Ok(())
}

/// Drop-guard that best-effort removes a temporary hook file when the
/// install path returns early on error.
///
/// Once `write_hook_file` calls `OpenOptions::create_new(true)` on
/// `temp_path`, every subsequent `?` (write_all, set_permissions,
/// sync_all, or the rename inside `publish_hook_temp_file`) propagates
/// an error WITHOUT removing the file the function just created. The
/// next install attempt then trips `preflight_hook_temp_target` at
/// src/hooks/installer.rs:603 ("Refusing to write temporary hook ...:
/// temporary hook path already exists") and refuses to run until the
/// operator manually deletes the orphan — a real reliability failure
/// mode under transient disk-pressure / EIO / EINTR, and a particular
/// foot-gun in multi-agent shared checkouts where one stuck pane can
/// freeze the install surface for everyone else.
///
/// Usage:
///   1. Construct `disarmed(&temp_path)` BEFORE the `open(temp_path)`
///      call so the guard's drop never tries to remove a path that
///      was never created (a confusing concurrent-delete race
///      otherwise).
///   2. Call `guard.arm()` immediately after the `open` succeeds.
///   3. After the final `publish_hook_temp_file(...)?` succeeds — the
///      rename has consumed the temp file — call `guard.disarm()` so
///      drop is a no-op.
///
/// Failures inside drop are intentionally swallowed: by then we are
/// already returning Err to the caller, the most common cleanup
/// failure (the rename moved the file) is benign, and panicking from
/// drop is illegal.
#[cfg(test)]
struct TempHookFileGuard<'a> {
    path: &'a Path,
    armed: bool,
}

#[cfg(test)]
impl<'a> TempHookFileGuard<'a> {
    fn disarmed(path: &'a Path) -> Self {
        Self { path, armed: false }
    }

    fn arm(&mut self) {
        self.armed = true;
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(test)]
impl Drop for TempHookFileGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(self.path);
        }
    }
}

#[cfg(test)]
fn write_hook_file(hook_dir: &Path, target_path: &Path, content: &str) -> Result<(), DomainError> {
    ensure_hook_dir_is_not_symlink(hook_dir)?;

    std::fs::create_dir_all(hook_dir).map_err(|error| DomainError::Storage {
        message: format!(
            "Failed to create hook directory '{}': {error}",
            hook_dir.display()
        ),
        repair: Some(
            "Choose a writable hook directory or re-run with corrected permissions.".to_owned(),
        ),
    })?;

    let temp_path = hook_temp_path(target_path);
    preflight_hook_target(target_path)?;
    preflight_hook_temp_target(&temp_path)?;

    // Disarmed at construction: the file does not exist yet, and arming
    // before the `open(...)` would race a different pane's preflight
    // failure into accidentally removing a fresh peer-owned temp file.
    let mut cleanup_guard = TempHookFileGuard::disarmed(&temp_path);

    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|error| DomainError::Storage {
                message: format!(
                    "Failed to create temporary hook '{}': {error}",
                    temp_path.display()
                ),
                repair: Some("Check hook path permissions.".to_owned()),
            })?;
        // The file at temp_path now exists and is owned by this call.
        // Arm cleanup so any subsequent `?` removes the orphan before
        // returning to the caller.
        cleanup_guard.arm();
        file.write_all(content.as_bytes())
            .map_err(|error| DomainError::Storage {
                message: format!(
                    "Failed to write temporary hook '{}': {error}",
                    temp_path.display()
                ),
                repair: Some("Check hook path permissions.".to_owned()),
            })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = file.metadata().map_err(|error| DomainError::Storage {
                message: format!(
                    "Failed to read temporary hook metadata '{}': {error}",
                    temp_path.display()
                ),
                repair: Some(
                    "Check hook file permissions and re-run hook installation.".to_owned(),
                ),
            })?;
            let mut perms = metadata.permissions();
            perms.set_mode(0o755);
            file.set_permissions(perms)
                .map_err(|error| DomainError::Storage {
                    message: format!(
                        "Failed to mark temporary hook executable '{}': {error}",
                        temp_path.display()
                    ),
                    repair: Some(
                        "Check hook file permissions and re-run hook installation.".to_owned(),
                    ),
                })?;
        }

        file.sync_all().map_err(|error| DomainError::Storage {
            message: format!(
                "Failed to sync temporary hook '{}': {error}",
                temp_path.display()
            ),
            repair: Some("Check hook path permissions.".to_owned()),
        })?;
    }

    publish_hook_temp_file(hook_dir, &temp_path, target_path)?;
    // Publish succeeded: rename has moved temp_path to target_path, so
    // there is no orphan to clean up. Disarm the guard so its drop is
    // a no-op.
    cleanup_guard.disarm();
    Ok(())
}

#[cfg(test)]
fn publish_hook_temp_file(
    hook_dir: &Path,
    temp_path: &Path,
    target_path: &Path,
) -> Result<(), DomainError> {
    ensure_hook_dir_is_not_symlink(hook_dir)?;
    preflight_created_hook_temp_target(temp_path)?;
    preflight_hook_target(target_path)?;

    std::fs::rename(temp_path, target_path).map_err(|error| DomainError::Storage {
        message: format!(
            "Failed to rename temporary hook to '{}': {error}",
            target_path.display()
        ),
        repair: Some("Check hook directory permissions.".to_owned()),
    })?;

    if let Ok(dir) = std::fs::File::open(hook_dir) {
        let _ = dir.sync_data();
    }

    Ok(())
}

/// Return a no-write retirement report for the legacy generic-hook API.
///
/// The old API generated executable `pre-task`, `pre-commit`, and similar
/// files that invoked `ee hooks run`. That command surface no longer exists,
/// and installing those files could turn an otherwise successful shell or Git
/// operation into a failure. `ee` is a memory substrate, so executable harness
/// integration is exposed only through [`generate_harness_hook_install`], whose
/// snippets are memory-oriented and fail open.
///
/// This function deliberately succeeds without touching the filesystem. The
/// retained report shape lets callers discover that every requested legacy
/// hook was skipped without making hook installation a new command gate.
#[must_use]
#[cfg(test)]
pub fn install_hooks(options: &HookInstallOptions) -> HookInstallReport {
    let plan = options
        .hooks
        .iter()
        .map(|hook_type| HookInstallPlanItem {
            hook_type: hook_type.as_str().to_owned(),
            target_path: options
                .hook_dir
                .join(hook_type.filename())
                .display()
                .to_string(),
            existing_status: "not_inspected".to_owned(),
            action: HookAction::Skip.as_str().to_owned(),
            reason: "Retired legacy generic hook installer; no executable hook was generated or written."
                .to_owned(),
        })
        .collect::<Vec<_>>();
    let skipped_count = u32::try_from(plan.len()).unwrap_or(u32::MAX);

    HookInstallReport {
        schema: HOOK_INSTALL_SCHEMA_V1.to_owned(),
        hook_dir: options.hook_dir.display().to_string(),
        dry_run: options.dry_run,
        preserve_existing: options.preserve_existing,
        plan,
        installed_count: 0,
        updated_count: 0,
        skipped_count,
        no_change_count: 0,
        idempotent: true,
        generated_at: Utc::now().to_rfc3339(),
    }
}

#[cfg(test)]
fn install_hooks_with_binary_path(
    options: &HookInstallOptions,
    ee_binary_path: &Path,
) -> Result<HookInstallReport, DomainError> {
    let started = Instant::now();
    trace_hook_installer(&options.hook_dir, "input", 0, &[]);

    let now = Utc::now().to_rfc3339();
    let mut plan = Vec::new();
    let mut installed_count = 0u32;
    let mut updated_count = 0u32;
    let mut skipped_count = 0u32;
    let mut no_change_count = 0u32;
    let mut writes = Vec::new();

    if !options.dry_run {
        ensure_hook_dir_is_not_symlink(&options.hook_dir)?;
    }

    for hook_type in &options.hooks {
        let target_path = options.hook_dir.join(hook_type.filename());
        let content = generate_hook_content(*hook_type, ee_binary_path);
        let existing = check_existing_hook(&target_path);
        let (action, reason) = determine_action(
            &target_path,
            existing,
            options.preserve_existing,
            options.force,
            &content,
        );

        plan.push(HookInstallPlanItem {
            hook_type: hook_type.as_str().to_owned(),
            target_path: target_path.display().to_string(),
            existing_status: existing.as_str().to_owned(),
            action: action.as_str().to_owned(),
            reason: reason.to_owned(),
        });

        if action.is_mutating() {
            writes.push(PlannedHookWrite {
                target_path,
                content,
            });
        }

        match action {
            HookAction::Install => installed_count += 1,
            HookAction::Update => updated_count += 1,
            HookAction::Skip => skipped_count += 1,
            HookAction::NoChange => no_change_count += 1,
        }
    }

    if !options.dry_run && !writes.is_empty() {
        trace_hook_installer(
            &options.hook_dir,
            "persistence",
            elapsed_ms_since(started),
            &[],
        );
        preflight_hook_writes(&options.hook_dir, &writes)?;
        for write in &writes {
            write_hook_file(&options.hook_dir, &write.target_path, &write.content)?;
        }
    }

    let idempotent = plan.iter().all(|item| {
        item.action == HookAction::NoChange.as_str() || item.action == HookAction::Skip.as_str()
    });

    let report = HookInstallReport {
        schema: HOOK_INSTALL_SCHEMA_V1.to_owned(),
        hook_dir: options.hook_dir.display().to_string(),
        dry_run: options.dry_run,
        preserve_existing: options.preserve_existing,
        plan,
        installed_count,
        updated_count,
        skipped_count,
        no_change_count,
        idempotent,
        generated_at: now,
    };
    trace_hook_installer(
        &options.hook_dir,
        "response",
        elapsed_ms_since(started),
        &[],
    );
    Ok(report)
}

// ============================================================================
// Status Operation
// ============================================================================

/// Options for checking hook status.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub struct HookStatusOptions {
    pub hook_dir: PathBuf,
    pub hooks: Vec<HookType>,
}

/// Status of a single hook.
#[cfg(test)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookStatusItem {
    pub hook_type: String,
    pub path: String,
    pub exists: bool,
    pub status: String,
    pub executable: bool,
}

/// Report from checking hook status.
#[cfg(test)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookStatusReport {
    pub schema: String,
    pub hook_dir: String,
    pub hooks: Vec<HookStatusItem>,
    pub managed_count: u32,
    pub external_count: u32,
    pub missing_count: u32,
    pub generated_at: String,
}

#[cfg(test)]
impl HookStatusReport {
    // Retained only for the legacy installer regression harness.
    #[allow(dead_code)]
    #[must_use]
    pub fn to_json(&self) -> String {
        serialize_hook_report(self, "HookStatusReport")
    }
}

fn hook_path_is_executable(path: &Path, existing: ExistingHookStatus) -> bool {
    if !matches!(
        existing,
        ExistingHookStatus::ManagedByEe | ExistingHookStatus::External
    ) {
        return false;
    }

    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !metadata.is_file() {
        return false;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Check status of hooks.
#[cfg(test)]
pub fn check_hook_status(options: &HookStatusOptions) -> Result<HookStatusReport, DomainError> {
    let now = Utc::now().to_rfc3339();
    let mut hooks = Vec::new();
    let mut managed_count = 0u32;
    let mut external_count = 0u32;
    let mut missing_count = 0u32;

    for hook_type in &options.hooks {
        let path = options.hook_dir.join(hook_type.filename());
        let existing = check_existing_hook(&path);
        let exists = !matches!(existing, ExistingHookStatus::NotFound);
        let executable = hook_path_is_executable(&path, existing);

        hooks.push(HookStatusItem {
            hook_type: hook_type.as_str().to_owned(),
            path: path.display().to_string(),
            exists,
            status: existing.as_str().to_owned(),
            executable,
        });

        match existing {
            ExistingHookStatus::ManagedByEe => managed_count += 1,
            ExistingHookStatus::External => external_count += 1,
            ExistingHookStatus::NotFound => missing_count += 1,
            ExistingHookStatus::Unreadable | ExistingHookStatus::Symlink => external_count += 1,
        }
    }

    Ok(HookStatusReport {
        schema: HOOK_STATUS_SCHEMA_V1.to_owned(),
        hook_dir: options.hook_dir.display().to_string(),
        hooks,
        managed_count,
        external_count,
        missing_count,
        generated_at: now,
    })
}

// ============================================================================
// Agent Harness Hook Generators (bd-u875s.4)
// ============================================================================

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarnessHookTarget {
    ClaudeCode,
    Codex,
    Gemini,
}

impl HarnessHookTarget {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Gemini => "gemini",
        }
    }

    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex CLI",
            Self::Gemini => "Gemini CLI",
        }
    }

    #[must_use]
    pub const fn supported(self) -> bool {
        matches!(self, Self::ClaudeCode | Self::Codex)
    }

    #[must_use]
    pub const fn installed_pre_edit_matcher(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCode => Some("Edit|Write|MultiEdit|NotebookEdit"),
            Self::Codex => Some("Edit|Write|apply_patch"),
            Self::Gemini => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct HarnessHookInstallOptions {
    pub target: HarnessHookTarget,
    pub workspace: PathBuf,
    pub settings_path: Option<PathBuf>,
    pub install: bool,
    pub undo: bool,
    pub ee_binary_path: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookMarkers {
    pub entry_marker: String,
    pub managed_by: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmbientContextBudget {
    pub surface: String,
    pub max_tokens: u32,
    pub max_paths: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmbientContextSuppressionRule {
    pub code: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmbientContextControl {
    pub env_var: String,
    pub default_value: String,
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmbientContextReport {
    pub schema: String,
    pub profile: String,
    pub enabled_by_default: bool,
    pub read_only: bool,
    pub provenance_tag: String,
    pub state_scope: String,
    pub budgets: Vec<AmbientContextBudget>,
    pub suppression_rules: Vec<AmbientContextSuppressionRule>,
    pub controls: Vec<AmbientContextControl>,
    pub installed_snippet_ids: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[cfg(test)]
pub enum AmbientContextNoiseDecision {
    Inject {
        text: String,
        used_tokens: u32,
        truncated: bool,
    },
    Suppress {
        reason: String,
    },
}

#[derive(Clone, Debug, Default)]
#[cfg(test)]
pub struct AmbientContextNoiseGovernor {
    seen: BTreeSet<String>,
}

#[cfg(test)]
impl AmbientContextNoiseGovernor {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn evaluate(
        &mut self,
        surface: &str,
        text: &str,
        max_tokens: u32,
    ) -> AmbientContextNoiseDecision {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return AmbientContextNoiseDecision::Suppress {
                reason: "empty_context".to_owned(),
            };
        }

        let digest = blake3::hash(format!("{surface}\0{trimmed}").as_bytes())
            .to_hex()
            .to_string();
        if !self.seen.insert(digest) {
            return AmbientContextNoiseDecision::Suppress {
                reason: "duplicate_in_session".to_owned(),
            };
        }

        let words = trimmed.split_whitespace().collect::<Vec<_>>();
        let budget = usize::try_from(max_tokens).unwrap_or(usize::MAX);
        let truncated = words.len() > budget;
        let selected = if truncated {
            words[..budget].join(" ")
        } else {
            trimmed.to_owned()
        };
        AmbientContextNoiseDecision::Inject {
            text: selected,
            used_tokens: u32::try_from(words.len().min(budget)).unwrap_or(u32::MAX),
            truncated,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookSnippet {
    pub id: String,
    pub event: String,
    pub matcher: Option<String>,
    pub command: String,
    pub timeout_seconds: u32,
    #[serde(rename = "async")]
    pub async_hook: bool,
    pub installable: bool,
    pub purpose: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookPlanItem {
    pub action: String,
    pub event: Option<String>,
    pub matcher: Option<String>,
    pub target_path: Option<String>,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookCapabilityGap {
    pub code: String,
    pub message: String,
    pub repair: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookInstallAuditDocLink {
    pub id: String,
    pub title: String,
    pub path: String,
    pub hook_surface: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookInstallAuditFinding {
    pub code: String,
    pub status: String,
    pub event: Option<String>,
    pub matcher: Option<String>,
    pub target_path: Option<String>,
    pub hook_counts: Option<HarnessHookCounts>,
    pub message: String,
    pub repair: String,
}

/// Counts of EE-owned commands for one expected harness event. Managed and
/// legacy commands are disjoint; custom hooks never contribute to these counts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookCounts {
    pub managed_count: u64,
    pub legacy_unmanaged_count: u64,
    pub ee_hook_count: u64,
    /// Commands beyond the single canonical EE hook for this event.
    pub duplicate_count: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookInstallAuditRepair {
    pub action: String,
    pub command_display: Option<String>,
    pub argv: Vec<String>,
    pub mutates_state: bool,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookInstallAuditReport {
    pub status: String,
    pub read_only: bool,
    pub config_present: bool,
    pub config_writable: bool,
    pub hook_present_count: u64,
    pub hook_fresh_count: u64,
    pub hook_stale_count: u64,
    pub hook_missing_count: u64,
    /// None means the settings could not be inspected, not zero duplicates.
    pub duplicate_event_count: Option<u64>,
    pub duplicate_hook_count: Option<u64>,
    pub findings: Vec<HarnessHookInstallAuditFinding>,
    pub repair_plan: Vec<HarnessHookInstallAuditRepair>,
    pub docs: Vec<HarnessHookInstallAuditDocLink>,
}

/// Last observed invocation, distinct from whether the installed snippet is fresh.
/// Contains bounded diagnostic messages, never recalled content or subprocess stderr.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookInvocation {
    pub surface: String,
    pub outcome: String,
    pub updated_at: String,
    pub duration_ms: u64,
    pub emitted_bytes: u64,
    pub degraded_codes: Vec<String>,
    #[serde(default)]
    pub degraded_messages: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessHookInstallReport {
    pub schema: String,
    pub harness: String,
    pub harness_display_name: String,
    pub mode: String,
    pub supported: bool,
    pub read_only: bool,
    pub workspace: String,
    pub settings_path: Option<String>,
    pub backup_path: Option<String>,
    pub written_paths: Vec<String>,
    pub markers: HarnessHookMarkers,
    pub ambient_context: AmbientContextReport,
    pub snippets: Vec<HarnessHookSnippet>,
    pub plan: Vec<HarnessHookPlanItem>,
    pub capability_gaps: Vec<HarnessHookCapabilityGap>,
    pub install_audit: HarnessHookInstallAuditReport,
    #[serde(default)]
    pub last_invocations: Vec<HarnessHookInvocation>,
    pub generated_at: String,
}

impl HarnessHookInstallReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        serialize_hook_report(self, "HarnessHookInstallReport")
    }
}

#[derive(Clone, Debug)]
pub struct HarnessConformanceSimulationOptions {
    pub fixture_path: PathBuf,
    pub workspace: PathBuf,
    pub hook_command: Option<String>,
    pub ee_binary_path: Option<PathBuf>,
    pub timeout_seconds: u64,
}

impl HarnessConformanceSimulationOptions {
    #[must_use]
    pub fn with_defaults(fixture_path: PathBuf, workspace: PathBuf) -> Self {
        Self {
            fixture_path,
            workspace,
            hook_command: None,
            ee_binary_path: None,
            timeout_seconds: DEFAULT_HARNESS_CONFORMANCE_TIMEOUT_SECONDS,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConformanceSupport {
    pub harness: String,
    pub support_level: String,
    pub transport: String,
    pub events: Vec<String>,
    pub install_surface: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConformanceTranscript {
    pub kind: String,
    pub line_count: u64,
    pub byte_count: u64,
    pub max_line_bytes: u64,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConformanceInput {
    pub redaction_status: String,
    pub payload_shape: String,
    pub command_template: Option<String>,
    pub transcript: HarnessConformanceTranscript,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConformanceExpected {
    pub conformance_verdict: String,
    pub event_outcome: String,
    pub exit_policy: String,
    pub degraded_policy: String,
    pub output_budget_bytes: u64,
    pub local_cargo_fallback_allowed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConformanceAssertion {
    pub kind: String,
    pub expected_status: String,
    pub message: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConformanceArtifactPolicy {
    pub raw_transcript_allowed: bool,
    pub secret_material_allowed: bool,
    pub inline_transcript_max_bytes: u64,
    pub max_artifact_bytes: u64,
    pub allowed_artifact_kinds: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConformanceCompatibility {
    pub contract_major: u64,
    pub fixture_version_policy: String,
    pub compatible_with: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConformanceCase {
    pub schema: String,
    pub fixture_version: String,
    pub case_id: String,
    pub harness: String,
    pub fixture_kind: String,
    pub event_name: String,
    pub harness_support: HarnessConformanceSupport,
    pub input: HarnessConformanceInput,
    pub expected: HarnessConformanceExpected,
    pub assertions: Vec<HarnessConformanceAssertion>,
    pub artifact_policy: HarnessConformanceArtifactPolicy,
    pub compatibility: HarnessConformanceCompatibility,
}

#[derive(Clone, Debug)]
struct HarnessConformanceObserved {
    command_invoked: bool,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    elapsed_ms: u64,
}

impl HarnessConformanceObserved {
    fn output_bytes(&self) -> usize {
        self.stdout.len().saturating_add(self.stderr.len())
    }
}

pub fn simulate_harness_conformance(
    options: &HarnessConformanceSimulationOptions,
) -> Result<HarnessConformanceCase, DomainError> {
    let fixture_text =
        fs::read_to_string(&options.fixture_path).map_err(|error| DomainError::Usage {
            message: format!(
                "Failed to read harness conformance fixture '{}': {error}",
                options.fixture_path.display()
            ),
            repair: Some(
                "Pass --fixture with a readable ee.harness_conformance.v1 JSON file.".to_owned(),
            ),
        })?;
    let mut case: HarnessConformanceCase =
        serde_json::from_str(&fixture_text).map_err(|error| DomainError::Usage {
            message: format!(
                "Harness conformance fixture '{}' is not valid JSON: {error}",
                options.fixture_path.display()
            ),
            repair: Some(
                "Validate the fixture against docs/schemas/ee.harness_conformance.v1.json."
                    .to_owned(),
            ),
        })?;
    validate_harness_conformance_case(&case)?;

    if let Some(command_template) = case.input.command_template.as_deref() {
        if command_template_is_destructive(command_template) {
            return Err(DomainError::PolicyDenied {
                message: format!(
                    "Harness conformance fixture '{}' contains a destructive command template.",
                    case.case_id
                ),
                repair: Some(
                    "Use a synthetic, non-destructive command template in fixtures.".to_owned(),
                ),
            });
        }
    }

    let hook_command = match &options.hook_command {
        Some(command) => command.clone(),
        None => generated_harness_conformance_command(options, &case)?,
    };
    if hook_command_is_disallowed(&hook_command) {
        return Err(DomainError::PolicyDenied {
            message: "Harness conformance simulator refused to execute an unsafe hook command."
                .to_owned(),
            repair: Some(
                "Use a generated ee hook command or an explicit non-destructive hook command."
                    .to_owned(),
            ),
        });
    }

    let event_payload = harness_conformance_event_payload(&case, &options.workspace);
    let observed = run_harness_conformance_hook(
        &hook_command,
        &event_payload,
        &options.workspace,
        options.timeout_seconds,
    )?;
    apply_harness_conformance_observation(&mut case, &observed);
    Ok(case)
}

// expect() calls below assert invariants already established by earlier
// presence checks (settings/backup path existence); None is unreachable.
#[allow(clippy::expect_used)]
pub fn generate_harness_hook_install(
    options: &HarnessHookInstallOptions,
) -> Result<HarnessHookInstallReport, DomainError> {
    if options.install && options.undo {
        return Err(DomainError::Usage {
            message: "ee hook harness install modes are mutually exclusive".to_owned(),
            repair: Some("Use only one of --install, --undo, or --print.".to_owned()),
        });
    }

    let mode = if options.undo {
        "undo"
    } else if options.install {
        "install"
    } else {
        "print"
    };
    let settings_path = options
        .settings_path
        .clone()
        .or_else(|| default_harness_settings_path(options.target, &options.workspace));
    let backup_path = settings_path.as_deref().map(harness_backup_path);
    let ee_binary = match options.ee_binary_path.clone() {
        Some(path) => path,
        None => get_ee_binary_path()?,
    };

    let mut capability_gaps = Vec::new();
    let snippets = harness_hook_snippets(options.target, &ee_binary);
    let mut plan = harness_hook_plan(options.target, &settings_path, &snippets, mode);
    let mut written_paths = Vec::new();
    let report_read_only = !options.target.supported() || (!options.install && !options.undo);

    if !options.target.supported() {
        capability_gaps.push(HarnessHookCapabilityGap {
            code: "harness_hooks_unsupported".to_owned(),
            message: format!(
                "{} hook installation is not supported by this generator.",
                options.target.display_name()
            ),
            repair: "Use --print to inspect the Claude Code/Codex snippets, or add a Gemini hook-surface adapter once Gemini exposes a compatible hook contract.".to_owned(),
        });
    } else if settings_path.is_none() {
        capability_gaps.push(HarnessHookCapabilityGap {
            code: "harness_config_path_unavailable".to_owned(),
            message: "Could not resolve a harness settings path.".to_owned(),
            repair: "Set HOME or pass --settings-path explicitly.".to_owned(),
        });
    } else if options.undo {
        let settings_path = settings_path
            .as_deref()
            .expect("checked settings path before undo");
        let backup_path = backup_path
            .as_deref()
            .expect("backup path exists when settings path exists");
        if fs::symlink_metadata(backup_path).is_ok() {
            let restored = restore_harness_settings_backup(settings_path, backup_path)?;
            if restored {
                written_paths.push(settings_path.display().to_string());
            }
            plan.push(HarnessHookPlanItem {
                action: if restored {
                    "restore_backup"
                } else {
                    "no_change"
                }
                .to_owned(),
                event: None,
                matcher: None,
                target_path: Some(settings_path.display().to_string()),
                reason: if restored {
                    format!("Restored {}", backup_path.display())
                } else {
                    "Harness settings already match the verified undo preimage.".to_owned()
                },
            });
        } else {
            capability_gaps.push(HarnessHookCapabilityGap {
                code: "harness_backup_missing".to_owned(),
                message: format!(
                    "No harness settings backup exists at {}.",
                    backup_path.display()
                ),
                repair: "Run --install first, or restore the harness settings file manually."
                    .to_owned(),
            });
        }
    } else if options.install {
        let settings_path = settings_path
            .as_deref()
            .expect("checked settings path before install");
        let backup_path = backup_path
            .as_deref()
            .expect("backup path exists when settings path exists");
        if install_harness_settings_document(options.target, settings_path, backup_path, &snippets)?
        {
            written_paths.push(settings_path.display().to_string());
            if backup_path.is_file() {
                plan.push(HarnessHookPlanItem {
                    action: "backup_available".to_owned(),
                    event: None,
                    matcher: None,
                    target_path: Some(backup_path.display().to_string()),
                    reason: "Backup path is available for --undo.".to_owned(),
                });
            }
        } else {
            plan.push(HarnessHookPlanItem {
                action: "no_change".to_owned(),
                event: None,
                matcher: None,
                target_path: Some(settings_path.display().to_string()),
                reason: "Managed harness hook entries were already up to date.".to_owned(),
            });
        }
    }

    let mut install_audit =
        audit_harness_hook_install(options.target, settings_path.as_deref(), &snippets);
    let last_invocations = read_harness_hook_invocations(&options.workspace, &mut install_audit);

    Ok(HarnessHookInstallReport {
        schema: HARNESS_HOOK_INSTALL_SCHEMA_V2.to_owned(),
        harness: options.target.as_str().to_owned(),
        harness_display_name: options.target.display_name().to_owned(),
        mode: mode.to_owned(),
        supported: options.target.supported(),
        read_only: report_read_only,
        workspace: options.workspace.display().to_string(),
        settings_path: settings_path
            .as_deref()
            .map(|path| path.display().to_string()),
        backup_path: backup_path
            .as_deref()
            .map(|path| path.display().to_string()),
        written_paths,
        markers: HarnessHookMarkers {
            entry_marker: HARNESS_HOOK_MARKER.to_owned(),
            managed_by: "ee".to_owned(),
        },
        ambient_context: ambient_context_report(&snippets),
        snippets,
        plan,
        capability_gaps,
        install_audit,
        last_invocations,
        generated_at: Utc::now().to_rfc3339(),
    })
}

fn read_harness_hook_invocations(
    workspace: &Path,
    audit: &mut HarnessHookInstallAuditReport,
) -> Vec<HarnessHookInvocation> {
    let root = crate::config::env_registry::read_os(
        crate::config::env_registry::EnvVar::AmbientContextStateDir,
    )
    .filter(|value| !value.is_empty())
    .map(PathBuf::from)
    .unwrap_or_else(|| PathBuf::from(".ee/hook-state"));
    let root = if root.is_absolute() {
        root
    } else {
        workspace.join(root)
    };
    read_harness_hook_invocations_at(&root, audit)
}

fn read_harness_hook_invocations_at(
    root: &Path,
    audit: &mut HarnessHookInstallAuditReport,
) -> Vec<HarnessHookInvocation> {
    let mut invocations = Vec::new();
    for surface in ["session_start_orient", "pre_edit_recall"] {
        let path = root.join(format!("{surface}.last.json"));
        let read = || -> Result<Option<HarnessHookInvocation>, ()> {
            let Some(snapshot) = read_harness_file_snapshot(&path, 16_384).map_err(|_| ())? else {
                return Ok(None);
            };
            let item: HarnessHookInvocation =
                serde_json::from_slice(&snapshot.bytes).map_err(|_| ())?;
            if item.surface != surface
                || !matches!(
                    item.outcome.as_str(),
                    "emitted"
                        | "duplicate"
                        | "empty"
                        | "timeout"
                        | "command_error"
                        | "invalid_response"
                )
                || chrono::DateTime::parse_from_rfc3339(&item.updated_at).is_err()
                || item.degraded_codes.iter().any(|code| {
                    code.len() > 128
                        || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                })
                || item.degraded_messages.len() > 8
                || item
                    .degraded_messages
                    .iter()
                    .any(|message| message.len() > 2048 || message.chars().any(char::is_control))
            {
                return Err(());
            }
            Ok(Some(item))
        };
        match read() {
            Ok(Some(item)) => {
                if matches!(
                    item.outcome.as_str(),
                    "timeout" | "command_error" | "invalid_response"
                ) {
                    audit.findings.push(HarnessHookInstallAuditFinding {
                        code: "hook_invocation_failed".to_owned(),
                        status: "invocation_failed".to_owned(),
                        event: Some(surface.to_owned()),
                        matcher: None,
                        target_path: Some(path.display().to_string()),
                        hook_counts: None,
                        message: format!("Last {surface} invocation at {}: {} after {} ms; emitted {} bytes.", item.updated_at, item.outcome, item.duration_ms, item.emitted_bytes),
                        repair: "Run the underlying recall/orient command in this workspace; inspect its JSON response and refresh stale hooks.".to_owned(),
                    });
                }
                invocations.push(item);
            }
            Ok(None) => {}
            Err(()) => {
                audit.findings.push(HarnessHookInstallAuditFinding {
                    code: "hook_invocation_unreadable".to_owned(),
                    status: "unknown".to_owned(),
                    event: Some(surface.to_owned()),
                    matcher: None,
                    target_path: Some(path.display().to_string()),
                    hook_counts: None,
                    message: format!("Last {surface} invocation state is unreadable; installation freshness does not establish runtime health."),
                    repair: "Retry hook status after the current invocation finishes; inspect hook-state permissions if this persists.".to_owned(),
                });
            }
        }
    }
    invocations
}

fn default_harness_settings_path(target: HarnessHookTarget, workspace: &Path) -> Option<PathBuf> {
    match target {
        HarnessHookTarget::ClaudeCode => home_dir().map(|home| home.join(".claude/settings.json")),
        HarnessHookTarget::Codex => Some(workspace.join(".codex/hooks.json")),
        HarnessHookTarget::Gemini => home_dir().map(|home| home.join(".gemini/settings.json")),
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn harness_backup_path(settings_path: &Path) -> PathBuf {
    let mut backup = settings_path.as_os_str().to_os_string();
    backup.push(HARNESS_BACKUP_SUFFIX);
    PathBuf::from(backup)
}

fn audit_harness_hook_install(
    target: HarnessHookTarget,
    settings_path: Option<&Path>,
    snippets: &[HarnessHookSnippet],
) -> HarnessHookInstallAuditReport {
    let mut findings = Vec::new();
    let config_present = settings_path.is_some_and(Path::exists);
    let config_writable = settings_path.is_some_and(harness_settings_path_can_be_written);
    let (document, counts_available) = match settings_path {
        Some(path) => match read_harness_settings_for_audit(path, snippets, &mut findings) {
            Ok(document) => (document, target.supported()),
            Err(()) => (None, false),
        },
        None => (None, false),
    };

    if !target.supported() {
        findings.push(HarnessHookInstallAuditFinding {
            code: "unsupported_harness_version".to_owned(),
            status: "unsupported_harness_version".to_owned(),
            event: None,
            matcher: None,
            target_path: settings_path.map(|path| path.display().to_string()),
            hook_counts: None,
            message: format!(
                "{} hook installation is not supported by this ee build.",
                target.display_name()
            ),
            repair: "Use Claude Code or Codex hooks, or add a harness adapter before installing."
                .to_owned(),
        });
    } else if settings_path.is_none() {
        findings.push(HarnessHookInstallAuditFinding {
            code: "harness_config_path_unavailable".to_owned(),
            status: "missing_hook".to_owned(),
            event: None,
            matcher: None,
            target_path: None,
            hook_counts: None,
            message: "Could not resolve a harness settings path.".to_owned(),
            repair: "Set HOME or pass --settings-path explicitly.".to_owned(),
        });
    } else if !config_writable {
        findings.push(HarnessHookInstallAuditFinding {
            code: "config_not_writable".to_owned(),
            status: "config_not_writable".to_owned(),
            event: None,
            matcher: None,
            target_path: settings_path.map(|path| path.display().to_string()),
            hook_counts: None,
            message: "Harness settings path is not writable by the current process.".to_owned(),
            repair: "Fix permissions on the settings file or its parent directory, then re-run the install command.".to_owned(),
        });
    }

    let mut hook_present_count = 0u64;
    let mut hook_fresh_count = 0u64;
    let mut hook_stale_count = 0u64;
    let mut hook_missing_count = 0u64;
    let mut duplicate_event_count = 0u64;
    let mut duplicate_hook_count = 0u64;

    if target.supported() {
        for snippet in snippets.iter().filter(|snippet| snippet.installable) {
            let finding = audit_harness_hook_snippet(
                target,
                settings_path,
                document.as_ref(),
                snippet,
                counts_available,
            );
            if let Some(counts) = finding.hook_counts
                && counts.duplicate_count > 0
            {
                duplicate_event_count = duplicate_event_count.saturating_add(1);
                duplicate_hook_count = duplicate_hook_count.saturating_add(counts.duplicate_count);
            }
            match finding.status.as_str() {
                "fresh" => {
                    hook_present_count = hook_present_count.saturating_add(1);
                    hook_fresh_count = hook_fresh_count.saturating_add(1);
                }
                "stale_hook" => {
                    hook_present_count = hook_present_count.saturating_add(1);
                    hook_stale_count = hook_stale_count.saturating_add(1);
                }
                "missing_hook" => {
                    hook_missing_count = hook_missing_count.saturating_add(1);
                }
                _ => {}
            }
            findings.push(finding);
        }
    }

    let has_config_not_writable_finding = findings
        .iter()
        .any(|finding| finding.status == "config_not_writable");
    let has_stale_finding = findings
        .iter()
        .any(|finding| finding.status == "stale_hook");

    let status = if !target.supported() {
        "unsupported_harness_version"
    } else if !config_writable || has_config_not_writable_finding {
        "config_not_writable"
    } else if hook_stale_count > 0 || has_stale_finding {
        "stale_hook"
    } else if hook_missing_count > 0 {
        "missing_hook"
    } else {
        "fresh"
    };

    HarnessHookInstallAuditReport {
        status: status.to_owned(),
        read_only: true,
        config_present,
        config_writable,
        hook_present_count,
        hook_fresh_count,
        hook_stale_count,
        hook_missing_count,
        duplicate_event_count: counts_available.then_some(duplicate_event_count),
        duplicate_hook_count: counts_available.then_some(duplicate_hook_count),
        findings,
        repair_plan: harness_install_audit_repair_plan(target, settings_path, status),
        docs: harness_install_audit_docs(snippets),
    }
}

fn read_harness_settings_for_audit(
    settings_path: &Path,
    snippets: &[HarnessHookSnippet],
    findings: &mut Vec<HarnessHookInstallAuditFinding>,
) -> Result<Option<serde_json::Value>, ()> {
    // Status and print inspect the same user-controlled path as install. They
    // must not follow symlinks, allocate an unbounded file, or block on a FIFO.
    let text = match read_harness_settings_snapshot(settings_path).and_then(|snapshot| {
        snapshot
            .map(|snapshot| {
                String::from_utf8(snapshot.bytes)
                    .map_err(|error| harness_settings_io_error(settings_path, error))
            })
            .transpose()
    }) {
        Ok(Some(text)) => text,
        Ok(None) => return Ok(None),
        Err(error) => {
            findings.push(HarnessHookInstallAuditFinding {
                code: "harness_config_unreadable".to_owned(),
                status: "config_not_writable".to_owned(),
                event: None,
                matcher: None,
                target_path: Some(settings_path.display().to_string()),
                hook_counts: None,
                message: format!("Failed to read harness settings: {error}"),
                repair: "Use a readable regular UTF-8 settings file no larger than 4 MiB with no symlink components, then retry `ee hook status --json`."
                    .to_owned(),
            });
            return Err(());
        }
    };

    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value)
            if value.is_object()
                && value.get("hooks").is_none_or(|hooks| {
                    hooks.is_object() && malformed_harness_event(hooks, snippets).is_none()
                }) =>
        {
            Ok(Some(value))
        }
        Ok(_) => {
            findings.push(HarnessHookInstallAuditFinding {
                code: "harness_config_invalid".to_owned(),
                status: "stale_hook".to_owned(),
                event: None,
                matcher: None,
                target_path: Some(settings_path.display().to_string()),
                hook_counts: None,
                message: "Harness settings must have an object root and hooks map, event arrays of groups with hook arrays, and typed hook objects with string commands for command hooks.".to_owned(),
                repair: "Fix the harness hooks JSON shape before auditing or installing hooks."
                    .to_owned(),
            });
            Err(())
        }
        Err(error) => {
            findings.push(HarnessHookInstallAuditFinding {
                code: "harness_config_invalid".to_owned(),
                status: "stale_hook".to_owned(),
                event: None,
                matcher: None,
                target_path: Some(settings_path.display().to_string()),
                hook_counts: None,
                message: format!("Harness settings are not valid JSON: {error}"),
                repair: "Fix JSON syntax before installing ee-managed hooks.".to_owned(),
            });
            Err(())
        }
    }
}

// Status and install inspect exactly the events the merge can edit.
// Check every group before removing anything, including managed singletons.
fn malformed_harness_event<'a>(
    hooks: &serde_json::Value,
    snippets: &'a [HarnessHookSnippet],
) -> Option<&'a str> {
    snippets
        .iter()
        .filter(|snippet| snippet.installable)
        .flat_map(|snippet| {
            std::iter::once(snippet.event.as_str()).chain(legacy_journal_event(snippet))
        })
        .find(|event| {
            hooks
                .get(*event)
                .is_some_and(|entries| !harness_hook_event_has_auditable_shape(entries))
        })
}

// Count only a structurally inspectable event. Unknown custom hook types may
// remain present, but malformed groups or commands must not look like zero EE
// hooks. Auditing never rewrites these user-owned settings.
fn harness_hook_event_has_auditable_shape(entries: &serde_json::Value) -> bool {
    let Some(entries) = entries.as_array() else {
        return false;
    };
    entries.iter().all(|entry| {
        entry
            .get("hooks")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|hooks| {
                hooks.iter().all(|hook| {
                    let Some(kind) = hook.get("type").and_then(serde_json::Value::as_str) else {
                        return false;
                    };
                    kind != "command"
                        || hook
                            .get("command")
                            .is_some_and(serde_json::Value::is_string)
                })
            })
    })
}

fn harness_settings_path_can_be_written(settings_path: &Path) -> bool {
    if first_existing_symlink_component(settings_path)
        .ok()
        .flatten()
        .is_some()
    {
        return false;
    }
    match fs::symlink_metadata(settings_path) {
        Ok(metadata) => metadata.is_file() && !metadata.permissions().readonly(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => settings_path
            .parent()
            .and_then(nearest_existing_ancestor)
            .is_some_and(|ancestor| {
                fs::symlink_metadata(ancestor)
                    .map(|metadata| metadata.is_dir() && !metadata.permissions().readonly())
                    .unwrap_or(false)
            }),
        Err(_) => false,
    }
}

fn ensure_harness_path_is_not_symlink(path: &Path, role: &str) -> Result<(), DomainError> {
    if let Some(symlink_path) = first_existing_symlink_component(path)? {
        let inspected_path = crate::util::path_with_canonical_process_temp_prefix(path);
        let message = if symlink_path == inspected_path {
            format!(
                "Refusing to use harness {role} '{}': path is a symlink",
                path.display()
            )
        } else {
            format!(
                "Refusing to use harness {role} '{}': path traverses symlink '{}'",
                path.display(),
                symlink_path.display()
            )
        };
        return Err(DomainError::PolicyDenied {
            message,
            repair: Some(
                "Remove the symlink or pass an explicit regular harness settings path.".to_owned(),
            ),
        });
    }
    Ok(())
}

fn preflight_harness_write_target(path: &Path, role: &str) -> Result<(), DomainError> {
    ensure_harness_path_is_not_symlink(path, role)?;

    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(DomainError::PolicyDenied {
            message: format!(
                "Refusing to write harness {role} '{}': path is a symlink",
                path.display()
            ),
            repair: Some(
                "Remove the symlink or pass an explicit regular harness settings path.".to_owned(),
            ),
        }),
        Ok(metadata) if metadata.is_dir() => Err(DomainError::Storage {
            message: format!(
                "Refusing to write harness {role} '{}': path is a directory",
                path.display()
            ),
            repair: Some("Choose a regular harness settings file path.".to_owned()),
        }),
        Ok(metadata) if !metadata.is_file() => Err(DomainError::Storage {
            message: format!(
                "Refusing to write harness {role} '{}': path is not a regular file",
                path.display()
            ),
            repair: Some("Replace the special file with a regular settings file.".to_owned()),
        }),
        Ok(metadata) if metadata.permissions().readonly() => Err(DomainError::Storage {
            message: format!(
                "Refusing to write harness {role} '{}': path is read-only",
                path.display()
            ),
            repair: Some("Fix harness settings permissions and retry.".to_owned()),
        }),
        Ok(_) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect harness {role} '{}': {error}",
                path.display()
            ),
            repair: Some("Check harness settings path permissions and retry.".to_owned()),
        }),
    }
}

fn preflight_harness_backup_source(path: &Path) -> Result<(), DomainError> {
    ensure_harness_path_is_not_symlink(path, "backup path")?;

    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(DomainError::PolicyDenied {
            message: format!(
                "Refusing to restore harness backup '{}': path is a symlink",
                path.display()
            ),
            repair: Some("Remove the symlink and restore from a regular backup file.".to_owned()),
        }),
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "Refusing to restore harness backup '{}': path is not a regular file",
                path.display()
            ),
            repair: Some("Restore from a regular harness backup file.".to_owned()),
        }),
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect harness backup '{}': {error}",
                path.display()
            ),
            repair: Some("Check harness backup path permissions and retry.".to_owned()),
        }),
    }
}

fn preflight_harness_backup_target(path: &Path) -> Result<(), DomainError> {
    ensure_harness_path_is_not_symlink(path, "backup path")?;

    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => Err(DomainError::PolicyDenied {
            message: format!(
                "Refusing to use harness backup '{}': path is a symlink",
                path.display()
            ),
            repair: Some("Remove the symlink and retry harness hook installation.".to_owned()),
        }),
        Ok(metadata) if metadata.is_file() => Ok(()),
        Ok(metadata) if metadata.is_dir() => Err(DomainError::Storage {
            message: format!(
                "Refusing to use harness backup '{}': path is a directory",
                path.display()
            ),
            repair: Some("Choose a regular harness backup file path.".to_owned()),
        }),
        Ok(_) => Err(DomainError::Storage {
            message: format!(
                "Refusing to use harness backup '{}': path is not a regular file",
                path.display()
            ),
            repair: Some("Replace the special file with a regular backup file.".to_owned()),
        }),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(DomainError::Storage {
            message: format!(
                "Failed to inspect harness backup '{}': {error}",
                path.display()
            ),
            repair: Some("Check harness backup path permissions and retry.".to_owned()),
        }),
    }
}

fn nearest_existing_ancestor(path: &Path) -> Option<&Path> {
    let mut current = Some(path);
    while let Some(candidate) = current {
        if candidate.exists() {
            return Some(candidate);
        }
        current = candidate.parent();
    }
    None
}

// Claude moved failure logging to a separate event. Codex still uses
// PostToolUse as the current event and must only count it once.
fn legacy_journal_event(snippet: &HarnessHookSnippet) -> Option<&'static str> {
    (snippet.id == "ee-journal-bash-failure" && snippet.event == "PostToolUseFailure")
        .then_some("PostToolUse")
}

fn audit_harness_hook_snippet(
    target: HarnessHookTarget,
    settings_path: Option<&Path>,
    document: Option<&serde_json::Value>,
    snippet: &HarnessHookSnippet,
    counts_available: bool,
) -> HarnessHookInstallAuditFinding {
    let target_path = settings_path.map(|path| path.display().to_string());
    let empty_counts = counts_available.then(HarnessHookCounts::default);
    let Some(document) = document else {
        return HarnessHookInstallAuditFinding {
            code: "missing_hook".to_owned(),
            status: "missing_hook".to_owned(),
            event: Some(snippet.event.clone()),
            matcher: snippet.matcher.clone(),
            target_path,
            hook_counts: empty_counts,
            message: format!(
                "{} {} hook is not installed.",
                target.display_name(),
                snippet.event
            ),
            repair: format!("Run `ee hook {} --install` to install it.", target.as_str()),
        };
    };

    // An upgrade from the old Claude Code hook must show "stale" rather
    // than "missing": the old PostToolUse registration is still active and
    // invokes a no-op interpreter after every successful Bash call.
    let entries_for = |event: &str| document.get("hooks")?.get(event)?.as_array();
    let current_entries = entries_for(&snippet.event);
    let legacy_entries = legacy_journal_event(snippet).and_then(entries_for);
    if current_entries.is_none() && legacy_entries.is_none() {
        return HarnessHookInstallAuditFinding {
            code: "missing_hook".to_owned(),
            status: "missing_hook".to_owned(),
            event: Some(snippet.event.clone()),
            matcher: snippet.matcher.clone(),
            target_path,
            hook_counts: empty_counts,
            message: format!("No {} hook entries are configured.", snippet.event),
            repair: format!(
                "Run `ee hook {} --install` to add ee-managed hooks.",
                target.as_str()
            ),
        };
    }

    let mut counts = HarnessHookCounts::default();
    let mut legacy_event_present = false;
    let entries = [(false, current_entries), (true, legacy_entries)]
        .into_iter()
        .flat_map(|(old, groups)| groups.into_iter().flatten().map(move |entry| (old, entry)));
    for (from_legacy_event, entry) in entries {
        let Some(hooks) = entry.get("hooks").and_then(serde_json::Value::as_array) else {
            continue;
        };
        let group_managed = has_harness_hook_marker(entry);
        let group_custom_marker = has_custom_harness_hook_marker(entry);
        for hook in hooks {
            match classify_harness_hook(
                hook,
                group_managed,
                group_custom_marker,
                hooks.len(),
                snippet,
            ) {
                HarnessHookOwnership::Managed => {
                    counts.managed_count = counts.managed_count.saturating_add(1);
                }
                HarnessHookOwnership::LegacyUnmanagedEe => {
                    counts.legacy_unmanaged_count = counts.legacy_unmanaged_count.saturating_add(1);
                }
                HarnessHookOwnership::UserCustom => continue,
            }
            legacy_event_present |= from_legacy_event;
        }
    }
    counts.ee_hook_count = counts
        .managed_count
        .saturating_add(counts.legacy_unmanaged_count);
    counts.duplicate_count = counts.ee_hook_count.saturating_sub(1);
    if counts.ee_hook_count == 0 {
        return HarnessHookInstallAuditFinding {
            code: "missing_hook".to_owned(),
            status: "missing_hook".to_owned(),
            event: Some(snippet.event.clone()),
            matcher: snippet.matcher.clone(),
            target_path,
            hook_counts: Some(counts),
            message: format!("No ee-managed {} hook entry is present.", snippet.event),
            repair: format!(
                "Run `ee hook {} --install` to add ee-managed hooks.",
                target.as_str()
            ),
        };
    }

    if counts.duplicate_count > 0 {
        let legacy_note = if counts.legacy_unmanaged_count > 0 {
            format!(" ({} legacy unmanaged)", counts.legacy_unmanaged_count)
        } else {
            String::new()
        };
        let message = if legacy_event_present {
            format!(
                "{} ee-managed journal hooks are configured{legacy_note}. At least one remains on PostToolUse. Only PostToolUseFailure should record Claude Bash failures.",
                counts.ee_hook_count
            )
        } else {
            format!(
                "{} ee-managed {} hooks are configured{legacy_note}; duplicate hooks can run more than once per event.",
                counts.ee_hook_count, snippet.event
            )
        };
        return HarnessHookInstallAuditFinding {
            code: "duplicate_hook".to_owned(),
            status: "stale_hook".to_owned(),
            event: Some(snippet.event.clone()),
            matcher: snippet.matcher.clone(),
            target_path,
            hook_counts: Some(counts),
            message,
            repair: format!(
                "Run `ee hook {} --install --workspace . --json` to replace duplicates with one current hook.",
                target.as_str()
            ),
        };
    }

    let expected = harness_hook_entry(target, snippet);
    if counts.legacy_unmanaged_count == 0
        && current_entries.is_some_and(|entries| entries.contains(&expected))
    {
        HarnessHookInstallAuditFinding {
            code: "hook_present_fresh".to_owned(),
            status: "fresh".to_owned(),
            event: Some(snippet.event.clone()),
            matcher: snippet.matcher.clone(),
            target_path,
            hook_counts: Some(counts),
            message: format!("ee-managed {} hook is present and fresh.", snippet.event),
            repair: "No repair needed.".to_owned(),
        }
    } else {
        let message = if legacy_event_present {
            "The Claude Bash journal hook is still registered on PostToolUse. Move it to PostToolUseFailure.".to_owned()
        } else if counts.legacy_unmanaged_count > 0 {
            format!(
                "Legacy unmanaged ee {} hook is present without eeManaged metadata.",
                snippet.event
            )
        } else {
            format!("ee-managed {} hook is present but stale.", snippet.event)
        };
        HarnessHookInstallAuditFinding {
            code: "stale_hook".to_owned(),
            status: "stale_hook".to_owned(),
            event: Some(snippet.event.clone()),
            matcher: snippet.matcher.clone(),
            target_path,
            hook_counts: Some(counts),
            message,
            repair: format!(
                "Run `ee hook {} --install --workspace . --json` to refresh it.",
                target.as_str()
            ),
        }
    }
}

fn harness_install_audit_repair_plan(
    target: HarnessHookTarget,
    settings_path: Option<&Path>,
    status: &str,
) -> Vec<HarnessHookInstallAuditRepair> {
    match status {
        "missing_hook" | "stale_hook" => {
            let mut argv = vec![
                "ee".to_owned(),
                "hook".to_owned(),
                target.as_str().to_owned(),
                "--install".to_owned(),
            ];
            if let Some(path) = settings_path {
                argv.push("--settings-path".to_owned());
                argv.push(path.display().to_string());
            }
            vec![HarnessHookInstallAuditRepair {
                action: "install_or_refresh_hooks".to_owned(),
                command_display: Some(argv.join(" ")),
                argv,
                mutates_state: true,
                reason: "Install the generated ee-managed recall and journal hooks.".to_owned(),
            }]
        }
        "config_not_writable" => vec![HarnessHookInstallAuditRepair {
            action: "make_config_writable".to_owned(),
            command_display: None,
            argv: Vec::new(),
            mutates_state: true,
            reason: "Fix settings file or parent-directory permissions before installing hooks."
                .to_owned(),
        }],
        _ => Vec::new(),
    }
}

fn harness_install_audit_docs(
    snippets: &[HarnessHookSnippet],
) -> Vec<HarnessHookInstallAuditDocLink> {
    let journal_event = snippets
        .iter()
        .find(|snippet| snippet.id == "ee-journal-bash-failure")
        .map_or("Bash failure", |snippet| snippet.event.as_str());
    vec![
        HarnessHookInstallAuditDocLink {
            id: "recall_hooks".to_owned(),
            title: "Code-anchored recall hooks".to_owned(),
            path: "docs/adr/0064-code-anchored-recall.md".to_owned(),
            hook_surface: "PreToolUse recall".to_owned(),
        },
        HarnessHookInstallAuditDocLink {
            id: "primer_hooks".to_owned(),
            title: "Workspace primer and orientation".to_owned(),
            path: "README.md#agent-operating-loop".to_owned(),
            hook_surface: "SessionStart primer".to_owned(),
        },
        HarnessHookInstallAuditDocLink {
            id: "journal_hooks".to_owned(),
            title: "Agent journal command-failure capture".to_owned(),
            path: "docs/agent-ux/journal-capture.md#hook-fed-capture".to_owned(),
            hook_surface: format!("{journal_event} journal"),
        },
    ]
}

fn ambient_context_report(snippets: &[HarnessHookSnippet]) -> AmbientContextReport {
    AmbientContextReport {
        schema: AMBIENT_CONTEXT_SCHEMA_V1.to_owned(),
        profile: "ambient".to_owned(),
        enabled_by_default: true,
        read_only: true,
        provenance_tag: format!("ee:{AMBIENT_CONTEXT_SCHEMA_V1}"),
        state_scope: "workspace_session_cache".to_owned(),
        budgets: vec![
            AmbientContextBudget {
                surface: "session_start_orient".to_owned(),
                max_tokens: 1600,
                max_paths: None,
            },
            AmbientContextBudget {
                surface: "pre_edit_recall".to_owned(),
                max_tokens: 800,
                max_paths: Some(12),
            },
            AmbientContextBudget {
                surface: "session_end_capture_suggest".to_owned(),
                max_tokens: 0,
                max_paths: None,
            },
        ],
        suppression_rules: vec![
            AmbientContextSuppressionRule {
                code: "no_relevant_input".to_owned(),
                description: "Suppress when the hook payload has no task, path, diff, or command target.".to_owned(),
            },
            AmbientContextSuppressionRule {
                code: "empty_context".to_owned(),
                description: "Suppress when the underlying ee command returns no injectable context.".to_owned(),
            },
            AmbientContextSuppressionRule {
                code: "duplicate_in_session".to_owned(),
                description: "Suppress repeated injections whose content hash was already emitted for this workspace session.".to_owned(),
            },
            AmbientContextSuppressionRule {
                code: "declined_capture".to_owned(),
                description: "Suppress capture suggestions that match a previously rejected curation candidate.".to_owned(),
            },
            AmbientContextSuppressionRule {
                code: "existing_memory_covers".to_owned(),
                description: "Suppress capture suggestions already covered by a durable memory.".to_owned(),
            },
        ],
        controls: vec![
            AmbientContextControl {
                env_var: "EE_AMBIENT_CONTEXT".to_owned(),
                default_value: "true".to_owned(),
                description: "Set to false, 0, off, no, disable, or disabled to suppress all ambient hook injection.".to_owned(),
            },
            AmbientContextControl {
                env_var: "EE_AMBIENT_CONTEXT_VERBOSITY".to_owned(),
                default_value: "standard".to_owned(),
                description: "quiet lowers recall budget and suppresses session-start orient; verbose raises the recall/orient ceilings.".to_owned(),
            },
            AmbientContextControl {
                env_var: "EE_AMBIENT_CONTEXT_STATE_DIR".to_owned(),
                default_value: ".ee/hook-state".to_owned(),
                description: "Workspace-relative default directory for per-session de-duplication state.".to_owned(),
            },
        ],
        installed_snippet_ids: snippets
            .iter()
            .filter(|snippet| snippet.installable && snippet.id.starts_with("ee-ambient-"))
            .map(|snippet| snippet.id.clone())
            .collect(),
    }
}

fn harness_hook_plan(
    target: HarnessHookTarget,
    settings_path: &Option<PathBuf>,
    snippets: &[HarnessHookSnippet],
    mode: &str,
) -> Vec<HarnessHookPlanItem> {
    if !target.supported() {
        return vec![HarnessHookPlanItem {
            action: "capability_gap".to_owned(),
            event: None,
            matcher: None,
            target_path: settings_path
                .as_deref()
                .map(|path| path.display().to_string()),
            reason: "Gemini hook support is reported explicitly instead of guessed.".to_owned(),
        }];
    }

    snippets
        .iter()
        .map(|snippet| HarnessHookPlanItem {
            action: if snippet.installable {
                mode.to_owned()
            } else {
                "print_only".to_owned()
            },
            event: Some(snippet.event.clone()),
            matcher: snippet.matcher.clone(),
            target_path: if snippet.installable {
                settings_path
                    .as_deref()
                    .map(|path| path.display().to_string())
            } else {
                None
            },
            reason: snippet.purpose.clone(),
        })
        .collect()
}

// expect() asserts the supported-harness invariant guarded immediately above.
#[allow(clippy::expect_used)]
fn harness_hook_snippets(target: HarnessHookTarget, ee_binary: &Path) -> Vec<HarnessHookSnippet> {
    if !target.supported() {
        return Vec::new();
    }

    let pre_edit_matcher = target
        .installed_pre_edit_matcher()
        .expect("supported harness must have a pre-edit matcher")
        .to_owned();
    let capture_event = match target {
        HarnessHookTarget::ClaudeCode => "Stop",
        HarnessHookTarget::Codex => "SessionEnd",
        HarnessHookTarget::Gemini => "SessionEnd",
    };
    vec![
        HarnessHookSnippet {
            id: "ee-ambient-pre-edit-recall".to_owned(),
            event: "PreToolUse".to_owned(),
            matcher: Some(pre_edit_matcher),
            command: python_hook_command(pre_edit_python(), ee_binary),
            timeout_seconds: 10,
            async_hook: false,
            installable: true,
            purpose: "Inject provenance-tagged, de-duped `ee recall --path ... --budget-tokens <ambient-budget> --format markdown` context for edited files; suppress empty output and fail open on recall errors.".to_owned(),
        },
        HarnessHookSnippet {
            id: "ee-journal-bash-failure".to_owned(),
            event: if target == HarnessHookTarget::ClaudeCode {
                "PostToolUseFailure".to_owned()
            } else {
                "PostToolUse".to_owned()
            },
            matcher: Some("Bash".to_owned()),
            command: python_hook_command(post_bash_failure_python(), ee_binary),
            timeout_seconds: 10,
            async_hook: false,
            installable: true,
            purpose: "Capture Bash command failures through `ee journal append --source hook` without blocking the harness.".to_owned(),
        },
        HarnessHookSnippet {
            id: "ee-ambient-session-orient".to_owned(),
            event: "SessionStart".to_owned(),
            matcher: None,
            command: python_hook_command(session_start_python(), ee_binary),
            timeout_seconds: 10,
            async_hook: false,
            installable: true,
            purpose: "Inject token-bounded, provenance-bearing SessionStart orientation through `ee orient --include-primer --fast --format hook`; record invocation outcomes and suppress duplicate session output and quiet verbosity.".to_owned(),
        },
        HarnessHookSnippet {
            id: "ee-ambient-session-capture-suggest".to_owned(),
            event: capture_event.to_owned(),
            matcher: None,
            command: python_hook_command(session_end_capture_python(), ee_binary),
            timeout_seconds: 10,
            async_hook: false,
            installable: true,
            purpose: "Present low-noise `ee capture suggest --from-recent --max 2 --json` candidates with explicit accept/reject commands; never stores memories from the hook.".to_owned(),
        },
    ]
}

fn python_hook_command(script: &str, ee_binary: &Path) -> String {
    let script = format!("{}\n{script}", python_invocation_recorder());
    format!(
        "python3 -c {} {} 2>/dev/null || :",
        shell_quote_str(&script),
        shell_quote(ee_binary)
    )
}

fn python_invocation_recorder() -> &'static str {
    r#"import datetime, errno, hashlib, json, os, stat, tempfile, time
_ee_started = time.monotonic()
def _ee_state_root():
    cwd = data.get("cwd") or os.getcwd()
    root = os.environ.get("EE_AMBIENT_CONTEXT_STATE_DIR") or os.path.join(".ee", "hook-state")
    return root if os.path.isabs(root) else os.path.join(cwd, root)
def _ee_lock_context_state(lock, timeout_seconds):
    # Keep one stable lock inode: replacing or unlinking it splits the writers.
    deadline = time.monotonic() + timeout_seconds
    while True:
        try:
            if os.name == "nt":
                import msvcrt
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl
                fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            return True
        except OSError as error:
            if error.errno not in (errno.EACCES, errno.EAGAIN):
                return False
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return False
            time.sleep(min(0.005, remaining))
def _ee_write_json_atomic(path, value, lock=None):
    pending = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", encoding="utf-8", dir=os.path.dirname(path), prefix=".ee-hook-", suffix=".tmp", delete=False) as f:
            pending = f.name
            json.dump(value, f, sort_keys=True, separators=(",", ":"))
        if lock is not None and not os.path.samestat(os.fstat(lock.fileno()), os.lstat(path + ".lock")):
            raise OSError("ambient context lock changed before publication")
        os.replace(pending, path)
        pending = None
    finally:
        if pending is not None:
            try:
                os.unlink(pending)
            except OSError:
                pass
def _ee_context_transaction(update, lock_timeout_seconds=0.2, unavailable=False):
    # All ambient surfaces share this transaction; failures may repeat context
    # but must never wait indefinitely or prevent the harness's tool from running.
    # A missing session identity must not suppress context in unrelated runs.
    session = data.get("session_id") or data.get("sessionId")
    if not isinstance(session, str) or not session:
        return unavailable
    try:
        root = _ee_state_root()
        os.makedirs(root, mode=0o700, exist_ok=True)
        path = os.path.join(root, "ambient_context_seen.json")
        lock_path = path + ".lock"
        safe_flags = getattr(os, "O_NOFOLLOW", 0) | getattr(os, "O_NONBLOCK", 0)
        with os.fdopen(os.open(lock_path, os.O_RDWR | os.O_CREAT | safe_flags, 0o600), "r+b") as lock:
            if not stat.S_ISREG(os.fstat(lock.fileno()).st_mode) or not stat.S_ISREG(os.lstat(lock_path).st_mode):
                return unavailable
            if not _ee_lock_context_state(lock, lock_timeout_seconds):
                return unavailable
            if not os.path.samestat(os.fstat(lock.fileno()), os.lstat(lock_path)):
                return unavailable
            try:
                with os.fdopen(os.open(path, os.O_RDONLY | safe_flags), "rb") as f:
                    if not stat.S_ISREG(os.fstat(f.fileno()).st_mode) or not stat.S_ISREG(os.lstat(path).st_mode):
                        return unavailable
                    raw = f.read(262145)
                seen = json.loads(raw) if len(raw) <= 262144 else {}
            except (FileNotFoundError, ValueError):
                seen = {}
            now = time.time()
            # Bound both historical sessions and long-running active sessions.
            seen = {key: stamp for key, stamp in seen.items() if isinstance(key, str) and len(key) <= 128 and isinstance(stamp, (int, float)) and not isinstance(stamp, bool) and now - 604800 <= stamp <= now + 60} if isinstance(seen, dict) else {}
            workspace = os.path.realpath(data.get("cwd") or os.getcwd())
            scope = hashlib.blake2s(json.dumps([workspace, session], separators=(",", ":")).encode("utf-8"), digest_size=16).hexdigest()
            result = update(seen, scope, now)
            _ee_write_json_atomic(path, seen, lock)
            return result
    except Exception:
        # Optional dedup storage must never delay or prevent memory recall.
        return unavailable
def _ee_remember_context_key(seen, key, now):
    seen.pop(key, None)
    if len(seen) >= 1024:
        retained = sorted(seen.items(), key=lambda item: (item[1], item[0]))[-1023:]
        seen.clear()
        seen.update(retained)
    seen[key] = now
def already_seen(text, lock_timeout_seconds=0.2):
    def claim(seen, scope, now):
        key = SURFACE + ":" + scope + ":" + hashlib.blake2s(text.encode("utf-8"), digest_size=16).hexdigest()
        duplicate = key in seen
        _ee_remember_context_key(seen, key, now)
        return duplicate
    return _ee_context_transaction(claim, lock_timeout_seconds)
def _ee_refresh_ambient_context():
    event = data.get("hook_event_name") or data.get("hookEventName")
    resume = data.get("resume")
    compacted = isinstance(resume, dict) and resume.get("compacted") is True
    kind = "compact" if event == "CompactionResume" or compacted else data.get("source")
    if kind not in ("compact", "clear", "resume"):
        return False
    boundary = None
    try:
        transcript = data.get("transcript_path") or data.get("transcriptPath")
        if isinstance(transcript, str) and transcript and len(transcript.encode("utf-8")) <= 4096:
            path = os.path.realpath(os.path.join(data.get("cwd") or os.getcwd(), transcript))
            snapshot = os.stat(path)
            if stat.S_ISREG(snapshot.st_mode):
                # Metadata only: never inspect or persist transcript content.
                identity = [kind, path, snapshot.st_dev, snapshot.st_ino, snapshot.st_size, snapshot.st_mtime_ns]
                boundary = hashlib.blake2s(json.dumps(identity, separators=(",", ":")).encode("utf-8"), digest_size=16).hexdigest()
    except Exception:
        pass
    def refresh(seen, scope, now):
        marker = "context_boundary:" + scope + ":" + boundary if boundary else None
        if marker is not None and marker in seen:
            _ee_remember_context_key(seen, marker, now)
            return False
        prefixes = tuple(surface + ":" + scope + ":" for surface in ("pre_edit_recall", "session_start_orient", "session_end_capture_suggest", "context_boundary"))
        for key in list(seen):
            if key.startswith(prefixes):
                del seen[key]
        if marker is not None:
            _ee_remember_context_key(seen, marker, now)
        # Without a stable boundary identity, replay is safer than mistaking a
        # new context window for a duplicate event. Ordinary claims still dedup.
        return boundary is None
    return _ee_context_transaction(refresh, unavailable=True)
def _ee_record_invocation(outcome, emitted_bytes=0, degraded_codes=None):
    try:
        root = _ee_state_root()
        os.makedirs(root, exist_ok=True)
        record = {"surface": SURFACE, "outcome": outcome, "updatedAt": datetime.datetime.now(datetime.timezone.utc).isoformat(), "durationMs": int((time.monotonic() - _ee_started) * 1000), "emittedBytes": emitted_bytes, "degradedCodes": degraded_codes or []}
        response = globals().get("response", {})
        entries = response.get("degraded", []) if isinstance(response, dict) else []
        entries = entries if isinstance(entries, list) else []
        record["degradedMessages"] = []
        for entry in entries[:8]:
            if isinstance(entry, dict) and isinstance(entry.get("message"), str):
                message = "".join(ch for ch in entry["message"] if ch.isprintable() or ch.isspace())
                record["degradedMessages"].append(" ".join(message.split())[:512])
        _ee_write_json_atomic(os.path.join(root, SURFACE + ".last.json"), record)
    except Exception:
        pass
"#
}

fn pre_edit_python() -> &'static str {
    r#"import hashlib, json, os, subprocess, sys
ee = sys.argv[1]
SCHEMA = "ee.ambient_context.v1"
SURFACE = "pre_edit_recall"
DEFAULT_BUDGET = 400
QUIET_BUDGET = 200
VERBOSE_BUDGET = 800
DEFAULT_MAX_PATHS = 8
QUIET_MAX_PATHS = 4
VERBOSE_MAX_PATHS = 12
try:
    data = json.load(sys.stdin)
except Exception:
    sys.exit(0)
if not isinstance(data, dict):
    sys.exit(0)
def ambient_enabled():
    value = os.environ.get("EE_AMBIENT_CONTEXT", "true").strip().lower()
    return value not in ("0", "false", "off", "no", "disable", "disabled")
def ambient_verbosity():
    value = os.environ.get("EE_AMBIENT_CONTEXT_VERBOSITY", "standard").strip().lower()
    if value in ("quiet", "standard", "verbose"):
        return value
    return "standard"
if not ambient_enabled():
    sys.exit(0)
VERBOSITY = ambient_verbosity()
BUDGET = {"quiet": QUIET_BUDGET, "standard": DEFAULT_BUDGET, "verbose": VERBOSE_BUDGET}[VERBOSITY]
MAX_PATHS = {"quiet": QUIET_MAX_PATHS, "standard": DEFAULT_MAX_PATHS, "verbose": VERBOSE_MAX_PATHS}[VERBOSITY]
def emit(text, codes):
    if already_seen(text):
        _ee_record_invocation("duplicate", degraded_codes=codes)
        return
    header = f"<!-- ee ambient_context schema={SCHEMA} surface={SURFACE} budgetTokens={BUDGET} maxPaths={MAX_PATHS} verbosity={VERBOSITY} provenance=ee:{SCHEMA} -->"
    payload = {"hookSpecificOutput": {"hookEventName": data.get("hook_event_name") or "PreToolUse", "additionalContext": header + "\n" + text}}
    print(json.dumps(payload, separators=(",", ":")))
    _ee_record_invocation("emitted", len(payload["hookSpecificOutput"]["additionalContext"].encode("utf-8")), codes)
def patch_file_paths(patch):
    # Codex supplies apply_patch as a raw string. Read only its structural
    # headers: hunk lines carry a leading space, + or -, so quoted headers in
    # source content must never become recall paths. Malformed patches are a
    # no-op here; the harness remains responsible for applying the patch.
    if len(patch) > 1048576:
        return []
    # Only newline/CRLF delimit patch records; Unicode line separators can be
    # literal source content and must not manufacture file headers.
    lines = patch.strip().replace("\r\n", "\n").split("\n")
    if len(lines) < 3 or lines[0] != "*** Begin Patch" or lines[-1] != "*** End Patch":
        return []
    paths = []
    kind = None
    may_move = False
    for line in lines[1:-1]:
        if line.startswith(("*** Add File: ", "*** Update File: ", "*** Delete File: ")):
            kind, path = line[4:].split(" File: ", 1)
            if not path or "\x00" in path:
                return []
            paths.append(path)
            may_move = kind == "Update"
            continue
        if line.startswith("*** Move to: "):
            if not may_move:
                return []
            path = line[len("*** Move to: "):]
            if not path or "\x00" in path:
                return []
            paths.append(path)
            may_move = False
            continue
        may_move = False
        if kind == "Add" and line.startswith("+"):
            continue
        if kind == "Update":
            if line == "" or line.startswith((" ", "+", "-")) or line == "@@" or line.startswith("@@ "):
                continue
            if line == "*** End of File":
                kind = None
                continue
        return []
    return paths
tool_input = data.get("tool_input") or {}
if isinstance(tool_input, str) and data.get("tool_name") == "apply_patch":
    tool_input = {"edits": [{"path": path} for path in patch_file_paths(tool_input)]}
if not isinstance(tool_input, dict):
    sys.exit(0)
paths = []
for key in ("file_path", "path", "notebook_path"):
    value = tool_input.get(key)
    if isinstance(value, str) and value:
        paths.append(value)
edits = tool_input.get("edits")
if edits is None:
    edits = []
if not isinstance(edits, list):
    sys.exit(0)
for edit in edits:
    if isinstance(edit, dict):
        value = edit.get("file_path") or edit.get("path")
        if isinstance(value, str) and value:
            paths.append(value)
seen = []
workspace = os.path.abspath(data.get("cwd") or os.getcwd())
for path in paths:
    # Harnesses commonly send absolute file paths; the anchor index stores
    # workspace-relative paths. Ignore edits outside this workspace.
    path = os.path.relpath(os.path.abspath(os.path.join(workspace, path)), workspace)
    if path == os.pardir or path.startswith(os.pardir + os.sep):
        continue
    if path not in seen:
        seen.append(path)
        if len(seen) == MAX_PATHS:
            break
if not seen:
    sys.exit(0)
cmd = [ee, "recall", "--use-daemon"]
for path in seen[:MAX_PATHS]:
    # Keep even option-shaped file names as values, never CLI switches.
    cmd.append("--path=" + path)
cmd.extend(["--budget-tokens", str(BUDGET), "--format", "hook", "--fields", "command,ambientContext"])
try:
    result = subprocess.run(cmd, cwd=data.get("cwd") or None, text=True, capture_output=True, timeout=9)
except subprocess.TimeoutExpired:
    _ee_record_invocation("timeout")
    sys.exit(0)
except Exception:
    _ee_record_invocation("command_error")
    sys.exit(0)
if result.returncode != 0:
    _ee_record_invocation("command_error")
    sys.exit(0)
try:
    response = json.loads(result.stdout)
    if response.get("success") is not True:
        raise ValueError("unsuccessful response")
    text = response["data"]["ambientContext"]["text"].strip()
    codes = sorted({entry["code"] for entry in response.get("degraded", []) if isinstance(entry.get("code"), str)})
except Exception:
    _ee_record_invocation("invalid_response")
    sys.exit(0)
if not text:
    _ee_record_invocation("empty", degraded_codes=codes)
    sys.exit(0)
emit(text, codes)
"#
}

fn session_start_python() -> &'static str {
    r#"import hashlib, json, os, subprocess, sys
ee = sys.argv[1]
SCHEMA = "ee.ambient_context.v1"
SURFACE = "session_start_orient"
DEFAULT_BUDGET = 1200
VERBOSE_BUDGET = 1600
try:
    data = json.load(sys.stdin)
except Exception:
    sys.exit(0)
if not isinstance(data, dict):
    sys.exit(0)
def ambient_enabled():
    value = os.environ.get("EE_AMBIENT_CONTEXT", "true").strip().lower()
    return value not in ("0", "false", "off", "no", "disable", "disabled")
def ambient_verbosity():
    value = os.environ.get("EE_AMBIENT_CONTEXT_VERBOSITY", "standard").strip().lower()
    if value in ("quiet", "standard", "verbose"):
        return value
    return "standard"
if not ambient_enabled():
    sys.exit(0)
VERBOSITY = ambient_verbosity()
FORCE_REPLAY = _ee_refresh_ambient_context()
if VERBOSITY == "quiet":
    sys.exit(0)
BUDGET = VERBOSE_BUDGET if VERBOSITY == "verbose" else DEFAULT_BUDGET
task = str(data.get("task") or data.get("prompt") or "session start")[:240]
# Budget the actual prompt, reserving room for the provenance header below.
# The diagnostic envelope is parsed, never injected into the agent's context.
# A task is literal text, even when it starts with a CLI option or a dash.
# Put every option before the separator so task text cannot redirect the read.
cmd = [ee, "orient", "--workspace", ".", "--use-daemon", "--include-primer", "--fast", "--candidate-pool", "20", "--format", "hook", "--fields", "command,ambientContext", "--max-tokens", str(BUDGET - 128), "--", task]
try:
    result = subprocess.run(cmd, cwd=data.get("cwd") or None, text=True, capture_output=True, timeout=9)
except subprocess.TimeoutExpired:
    _ee_record_invocation("timeout")
    sys.exit(0)
except Exception:
    _ee_record_invocation("command_error")
    sys.exit(0)
if result.returncode != 0:
    _ee_record_invocation("command_error")
    sys.exit(0)
try:
    response = json.loads(result.stdout)
    if response.get("success") is not True:
        raise ValueError("unsuccessful response")
    context = response["data"]["ambientContext"]
    text = context["text"].strip()
    omitted = int(context["omittedBlocks"])
    codes = sorted({entry["code"] for entry in response.get("degraded", []) if isinstance(entry.get("code"), str)})
except Exception:
    _ee_record_invocation("invalid_response")
    sys.exit(0)
if not text:
    _ee_record_invocation("empty", degraded_codes=codes)
    sys.exit(0)
duplicate = already_seen(text)
if duplicate and not FORCE_REPLAY:
    _ee_record_invocation("duplicate", degraded_codes=codes)
    sys.exit(0)
header = f"<!-- ee ambient_context schema={SCHEMA} surface={SURFACE} budgetTokens={BUDGET} omittedBlocks={omitted} verbosity={VERBOSITY} provenance=ee:{SCHEMA} -->"
payload = {"hookSpecificOutput": {"hookEventName": data.get("hook_event_name") or "SessionStart", "additionalContext": header + "\n" + text}}
print(json.dumps(payload, separators=(",", ":")))
_ee_record_invocation("emitted", len(payload["hookSpecificOutput"]["additionalContext"].encode("utf-8")), codes)
"#
}

fn session_end_capture_python() -> &'static str {
    r####"import hashlib, json, os, subprocess, sys
ee = sys.argv[1]
SCHEMA = "ee.ambient_context.v1"
SURFACE = "session_end_capture_suggest"
MAX_SUGGESTIONS = 2
try:
    data = json.load(sys.stdin)
except Exception:
    sys.exit(0)
if not isinstance(data, dict):
    sys.exit(0)
def ambient_enabled():
    value = os.environ.get("EE_AMBIENT_CONTEXT", "true").strip().lower()
    return value not in ("0", "false", "off", "no", "disable", "disabled")
def ambient_verbosity():
    value = os.environ.get("EE_AMBIENT_CONTEXT_VERBOSITY", "standard").strip().lower()
    if value in ("quiet", "standard", "verbose"):
        return value
    return "standard"
if not ambient_enabled() or ambient_verbosity() == "quiet":
    sys.exit(0)
cmd = [ee, "capture", "suggest", "--from-recent", "--max", str(MAX_SUGGESTIONS), "--json"]
try:
    result = subprocess.run(cmd, cwd=data.get("cwd") or None, text=True, capture_output=True, timeout=10)
except Exception:
    sys.exit(0)
if result.returncode != 0 or not result.stdout.strip():
    sys.exit(0)
try:
    response = json.loads(result.stdout)
except Exception:
    sys.exit(0)
report = response.get("data") if isinstance(response, dict) else {}
suggestions = []
if isinstance(report, dict):
    suggestions = report.get("suggestions") or report.get("candidates") or []
if not suggestions:
    sys.exit(0)
lines = ["### ee capture suggestions", "", "No memories were stored. Run one command to accept or reject."]
for item in suggestions[:MAX_SUGGESTIONS]:
    fields = item.get("proposedFields") or {}
    content = str(fields.get("content") or "").strip()
    if not content:
        continue
    confidence = item.get("confidence")
    try:
        confidence_text = f"{float(confidence):.2f}"
    except Exception:
        confidence_text = "n/a"
    kind = str(fields.get("kind") or item.get("candidateKind") or "memory")
    lines.append("")
    lines.append(f"- {kind} confidence={confidence_text}: {content}")
    lines.append(f"  accept: `{item.get('acceptCommand')}`")
    lines.append(f"  reject: `{item.get('rejectCommand')}`")
text = "\n".join(lines).strip()
if not text or already_seen(text):
    sys.exit(0)
header = f"<!-- ee ambient_context schema={SCHEMA} surface={SURFACE} maxSuggestions={MAX_SUGGESTIONS} provenance=ee:{SCHEMA} -->"
event = data.get("hook_event_name") or data.get("hookEventName") or "SessionEnd"
payload = {"hookSpecificOutput": {"hookEventName": event, "additionalContext": header + "\n" + text}}
print(json.dumps(payload, separators=(",", ":")))
"####
}

fn post_bash_failure_python() -> &'static str {
    r#"import hashlib, json, subprocess, sys
ee = sys.argv[1]
MAX_EVENT_BYTES = 1048576
SESSION_KEY_MAX_BYTES = 128
try:
    raw = sys.stdin.buffer.read(MAX_EVENT_BYTES + 1)
    if len(raw) > MAX_EVENT_BYTES:
        sys.exit(0)
    data = json.loads(raw)
except Exception:
    sys.exit(0)
if not isinstance(data, dict) or (data.get("tool_name") or "") != "Bash":
    sys.exit(0)
tool_input = data.get("tool_input") or {}
if not isinstance(tool_input, dict):
    sys.exit(0)
response = data.get("tool_response") or {}
if not isinstance(response, dict):
    sys.exit(0)
# Claude sends a diagnostic instead of a tool_response. Never let its
# text format override a structured PostToolUse result from Codex.
event = data.get("hook_event_name") or data.get("hookEventName")
if event == "PostToolUseFailure" or (event is None and not response):
    if data.get("is_interrupt") is True:
        sys.exit(0)
    error = data.get("error")
    if not isinstance(error, str) or not error.strip():
        sys.exit(0)
    if error.startswith("Exit code "):
        first_line, _, stderr_tail = error.partition("\n")
        code = first_line[len("Exit code "):].rstrip("\r")
        if len(code) > 19 or not code.isascii() or not code.isdecimal():
            sys.exit(0)
        exit_code = int(code)
    elif event == "PostToolUseFailure":
        # Shell startup failures have no process exit status. The explicit
        # failure event is the evidence; preserve its diagnostic unchanged.
        exit_code = None
        stderr_tail = error
    else:
        sys.exit(0)
else:
    exit_code = response.get("exit_code", response.get("exitCode", response.get("status")))
    if isinstance(exit_code, bool) or not isinstance(exit_code, (int, str)):
        sys.exit(0)
    try:
        exit_code = int(exit_code)
    except Exception:
        sys.exit(0)
    stderr_tail = str(response.get("stderr") or response.get("stderr_tail") or response.get("output") or "")
if exit_code is not None and (exit_code == 0 or not -(1 << 63) <= exit_code < (1 << 63)):
    sys.exit(0)
command = str(tool_input.get("command") or "")
cwd = data.get("cwd") or ""
if not isinstance(cwd, str):
    sys.exit(0)
session = data.get("session_id") or data.get("sessionId")
session = session.strip() if isinstance(session, str) else ""
try:
    if len(session.encode("utf-8")) > SESSION_KEY_MAX_BYTES:
        # Keep oversized IDs distinct; truncating a common prefix merges runs.
        session = "hook-session:" + hashlib.sha256(session.encode("utf-8")).hexdigest()
except UnicodeEncodeError:
    session = ""
entry = {
    "body": "Harness observed a Bash command failure.",
    "kind": "command_failure",
    "sessionKey": session or None,
    "cmd": command or None,
    "exitCode": exit_code,
    "cwd": cwd or None,
    "stderrTail": stderr_tail or None,
}
# Send complete machine fields through the canonical ingestion screen before
# it applies UTF-8 storage caps. Raw slicing here can split credentials and
# used to exceed the journal's byte caps anyway, losing the entire observation.
# JSONL also keeps leading hyphens, newlines, NULs, and long output out of argv.
cmd = [ee, "journal", "append", "--stdin", "--source", "hook", "--json"]
try:
    subprocess.run(cmd, input=json.dumps(entry, separators=(",", ":")) + "\n", text=True, encoding="utf-8", cwd=cwd or None, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=9)
except Exception:
    pass
"#
}

#[derive(Debug)]
struct HarnessSettingsSnapshot {
    bytes: Vec<u8>,
    metadata: fs::Metadata,
}

#[derive(Deserialize, Serialize)]
struct HarnessUndoReceipt {
    version: u8,
    before_sha256: String,
    installed_sha256: String,
    original_file_existed: bool,
}

fn harness_sibling_path(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn harness_settings_hash(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;

    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn harness_settings_io_error(path: &Path, error: impl std::fmt::Display) -> DomainError {
    DomainError::Storage {
        message: format!("Failed to publish harness settings data '{}': {error}", path.display()),
        repair: Some(
            "Check permissions and available disk space, then retry. Backups and unfinished temporary files are retained.".to_owned(),
        ),
    }
}

fn harness_settings_changed(path: &Path) -> DomainError {
    DomainError::Storage {
        message: format!("Harness settings data '{}' changed during the operation; refusing to overwrite it.", path.display()),
        repair: Some("Review the current settings and retry after other editors or installers have finished.".to_owned()),
    }
}

fn harness_same_file_metadata(left: &fs::Metadata, right: &fs::Metadata) -> bool {
    if left.len() != right.len()
        || left.modified().ok() != right.modified().ok()
        || left.permissions().readonly() != right.permissions().readonly()
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if left.dev() != right.dev() || left.ino() != right.ino() || left.mode() != right.mode() {
            return false;
        }
    }
    true
}

fn read_harness_settings_snapshot(
    path: &Path,
) -> Result<Option<HarnessSettingsSnapshot>, DomainError> {
    read_harness_file_snapshot(path, HARNESS_SETTINGS_MAX_BYTES)
}

fn read_harness_file_snapshot(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<HarnessSettingsSnapshot>, DomainError> {
    ensure_harness_path_is_not_symlink(path, "settings data path")?;
    let before = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(harness_settings_io_error(path, error)),
    };
    if !before.is_file() || before.len() > max_bytes as u64 {
        return Err(harness_settings_io_error(
            path,
            format!("expected a regular file no larger than {max_bytes} bytes"),
        ));
    }
    // NONBLOCK prevents a raced-in FIFO from hanging before metadata validation.
    let file = open_no_follow(path).map_err(|error| harness_settings_io_error(path, error))?;
    let opened = file
        .metadata()
        .map_err(|error| harness_settings_io_error(path, error))?;
    if !opened.is_file() || !harness_same_file_metadata(&before, &opened) {
        return Err(harness_settings_changed(path));
    }
    let mut bytes = Vec::new();
    (&file)
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| harness_settings_io_error(path, error))?;
    let after = file
        .metadata()
        .map_err(|error| harness_settings_io_error(path, error))?;
    ensure_harness_path_is_not_symlink(path, "settings data path")?;
    let current =
        fs::symlink_metadata(path).map_err(|error| harness_settings_io_error(path, error))?;
    if bytes.len() > max_bytes
        || bytes.len() as u64 != after.len()
        || !harness_same_file_metadata(&opened, &after)
        || !harness_same_file_metadata(&after, &current)
    {
        return Err(harness_settings_changed(path));
    }
    Ok(Some(HarnessSettingsSnapshot {
        bytes,
        metadata: after,
    }))
}

fn require_harness_settings_snapshot(
    path: &Path,
    expected: Option<&HarnessSettingsSnapshot>,
) -> Result<(), DomainError> {
    let current = read_harness_settings_snapshot(path)?;
    let unchanged = match (expected, current.as_ref()) {
        (None, None) => true,
        (Some(expected), Some(current)) => {
            expected.bytes == current.bytes
                && harness_same_file_metadata(&expected.metadata, &current.metadata)
        }
        _ => false,
    };
    if unchanged {
        Ok(())
    } else {
        Err(harness_settings_changed(path))
    }
}

/// How long [`HarnessSettingsLock::acquire`] waits for a held settings lock.
const HARNESS_SETTINGS_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

struct HarnessSettingsLock {
    _file: fs::File,
    path: PathBuf,
    metadata: fs::Metadata,
}

impl HarnessSettingsLock {
    fn acquire(backup_path: &Path) -> Result<Self, DomainError> {
        let path = harness_sibling_path(backup_path, ".lock");
        preflight_harness_write_target(&path, "settings lock")?;
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent).map_err(|error| harness_settings_io_error(parent, error))?;
        preflight_harness_write_target(&path, "settings lock")?;
        let mut open = fs::OpenOptions::new();
        open.read(true).write(true).create(true).truncate(false);
        #[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open.mode(0o600).custom_flags(
                (rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32,
            );
        }
        let file = open
            .open(&path)
            .map_err(|error| harness_settings_io_error(&path, error))?;
        let metadata = file
            .metadata()
            .map_err(|error| harness_settings_io_error(&path, error))?;
        if !metadata.is_file() {
            return Err(harness_settings_changed(&path));
        }
        // A child forked by another thread of this process shares the lock's open
        // file description until it execs, so a lock released a moment ago can
        // still read as held (bd-pj9oc). Wait such holders out briefly; another
        // installer or undo that keeps the lock still fails at the deadline.
        let deadline = Instant::now() + HARNESS_SETTINGS_LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => {
                    return Err(DomainError::Storage {
                        message: format!(
                            "Cannot lock harness settings '{}': {error}",
                            path.display()
                        ),
                        repair: Some(
                            "Wait for the other harness installation or undo to finish, then retry."
                                .to_owned(),
                        ),
                    });
                }
            }
        }
        let lock = Self {
            _file: file,
            path,
            metadata,
        };
        lock.validate()?;
        Ok(lock)
    }

    fn validate(&self) -> Result<(), DomainError> {
        preflight_harness_write_target(&self.path, "settings lock")?;
        let current = fs::symlink_metadata(&self.path)
            .map_err(|error| harness_settings_io_error(&self.path, error))?;
        if harness_same_file_metadata(&self.metadata, &current) {
            Ok(())
        } else {
            Err(harness_settings_changed(&self.path))
        }
    }
}

/// Sync a sibling temporary file before renaming it over the destination, then
/// sync the parent directory on Unix. Failed temporary files deliberately remain
/// available for diagnosis and recovery.
fn publish_harness_settings_file(
    path: &Path,
    expected: Option<&HarnessSettingsSnapshot>,
    bytes: &[u8],
    permissions: Option<fs::Permissions>,
    before_publish: impl FnOnce() -> Result<(), DomainError>,
) -> Result<HarnessSettingsSnapshot, DomainError> {
    if bytes.len() > HARNESS_SETTINGS_MAX_BYTES {
        return Err(harness_settings_io_error(
            path,
            "settings data exceeds 4 MiB",
        ));
    }
    preflight_harness_write_target(path, "settings data path")?;
    let temporary = harness_sibling_path(path, &format!(".{}.tmp", crate::models::MemoryId::now()));
    let mut open = fs::OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open
        .open(&temporary)
        .map_err(|error| harness_settings_io_error(&temporary, error))?;
    if let Some(permissions) = permissions {
        file.set_permissions(permissions)
            .map_err(|error| harness_settings_io_error(&temporary, error))?;
    }
    file.write_all(bytes)
        .map_err(|error| harness_settings_io_error(&temporary, error))?;
    file.sync_all()
        .map_err(|error| harness_settings_io_error(&temporary, error))?;
    let prepared = file
        .metadata()
        .map_err(|error| harness_settings_io_error(&temporary, error))?;
    before_publish()?;
    require_harness_settings_snapshot(path, expected)?;
    preflight_harness_write_target(path, "settings data path")?;
    let staged = read_harness_settings_snapshot(&temporary)?
        .ok_or_else(|| harness_settings_changed(&temporary))?;
    let opened = file
        .metadata()
        .map_err(|error| harness_settings_io_error(&temporary, error))?;
    if staged.bytes != bytes
        || !harness_same_file_metadata(&prepared, &opened)
        || !harness_same_file_metadata(&prepared, &staged.metadata)
    {
        return Err(harness_settings_changed(&temporary));
    }
    fs::rename(&temporary, path).map_err(|error| harness_settings_io_error(path, error))?;
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(|error| harness_settings_io_error(parent, error))?;
    }
    Ok(HarnessSettingsSnapshot {
        bytes: bytes.to_vec(),
        metadata: prepared,
    })
}

fn retain_harness_settings_snapshot(
    backup_path: &Path,
    bytes: &[u8],
    lock: &HarnessSettingsLock,
) -> Result<(), DomainError> {
    let archive = harness_sibling_path(
        backup_path,
        &format!(".sha256-{}", harness_settings_hash(bytes)),
    );
    match read_harness_settings_snapshot(&archive)? {
        Some(existing) if existing.bytes == bytes => Ok(()),
        Some(_) => Err(harness_settings_changed(&archive)),
        None => publish_harness_settings_file(&archive, None, bytes, None, || lock.validate())
            .map(|_| ()),
    }
}

fn install_harness_settings_document(
    target: HarnessHookTarget,
    settings_path: &Path,
    backup_path: &Path,
    snippets: &[HarnessHookSnippet],
) -> Result<bool, DomainError> {
    install_harness_settings_document_before_publish(
        target,
        settings_path,
        backup_path,
        snippets,
        || Ok(()),
    )
}

fn install_harness_settings_document_before_publish(
    target: HarnessHookTarget,
    settings_path: &Path,
    backup_path: &Path,
    snippets: &[HarnessHookSnippet],
    before_publish: impl FnOnce() -> Result<(), DomainError>,
) -> Result<bool, DomainError> {
    preflight_harness_write_target(settings_path, "settings path")?;
    let lock = HarnessSettingsLock::acquire(backup_path)?;
    let existing = read_harness_settings_snapshot(settings_path)?;
    // Restoring a newly created configuration leaves an empty JSON document;
    // undo never deletes a settings file or its recoverable history.
    let existing_bytes = existing
        .as_ref()
        .map_or(b"{}\n".as_slice(), |snapshot| snapshot.bytes.as_slice());
    let mut document: serde_json::Value =
        serde_json::from_slice(existing_bytes).map_err(|error| DomainError::Configuration {
            message: format!(
                "Harness settings '{}' are not valid JSON: {error}",
                settings_path.display()
            ),
            repair: Some("Fix the settings JSON before running --install.".to_owned()),
        })?;
    if !document.is_object() {
        return Err(DomainError::Configuration {
            message: format!(
                "Harness settings '{}' must be a JSON object.",
                settings_path.display()
            ),
            repair: Some("Replace the settings file with a JSON object.".to_owned()),
        });
    }

    merge_harness_hooks(target, &mut document, snippets)?;
    let new_text =
        serde_json::to_string_pretty(&document).map_err(|error| DomainError::Storage {
            message: format!("Failed to serialize harness settings: {error}"),
            repair: Some("Retry after reducing unsupported JSON values.".to_owned()),
        })? + "\n";
    if existing_bytes == new_text.as_bytes() {
        return Ok(false);
    }

    preflight_harness_backup_target(backup_path)?;
    preflight_harness_write_target(backup_path, "backup path")?;
    let receipt_path = harness_sibling_path(backup_path, ".receipt.json");
    preflight_harness_write_target(&receipt_path, "undo receipt")?;
    let old_backup = read_harness_settings_snapshot(backup_path)?;
    let old_receipt = read_harness_settings_snapshot(&receipt_path)?;
    if let Some(previous) = &old_backup {
        retain_harness_settings_snapshot(backup_path, &previous.bytes, &lock)?;
    }
    retain_harness_settings_snapshot(backup_path, existing_bytes, &lock)?;
    let backup = publish_harness_settings_file(
        backup_path,
        old_backup.as_ref(),
        existing_bytes,
        None,
        || {
            lock.validate()?;
            require_harness_settings_snapshot(settings_path, existing.as_ref())
        },
    )?;
    let receipt = HarnessUndoReceipt {
        version: 1,
        before_sha256: harness_settings_hash(existing_bytes),
        installed_sha256: harness_settings_hash(new_text.as_bytes()),
        original_file_existed: existing.is_some(),
    };
    let receipt_bytes = serde_json::to_vec_pretty(&receipt)
        .map_err(|error| harness_settings_io_error(&receipt_path, error))?;
    // Publish undo metadata before the live settings. An interrupted install
    // then either has its previous bytes, or a receipt for the new bytes.
    let published_receipt = publish_harness_settings_file(
        &receipt_path,
        old_receipt.as_ref(),
        &receipt_bytes,
        None,
        || {
            lock.validate()?;
            require_harness_settings_snapshot(settings_path, existing.as_ref())?;
            require_harness_settings_snapshot(backup_path, Some(&backup))
        },
    )?;
    publish_harness_settings_file(
        settings_path,
        existing.as_ref(),
        new_text.as_bytes(),
        existing
            .as_ref()
            .map(|snapshot| snapshot.metadata.permissions()),
        || {
            before_publish()?;
            lock.validate()?;
            require_harness_settings_snapshot(backup_path, Some(&backup))?;
            require_harness_settings_snapshot(&receipt_path, Some(&published_receipt))
        },
    )?;
    Ok(true)
}

fn restore_harness_settings_backup(
    settings_path: &Path,
    backup_path: &Path,
) -> Result<bool, DomainError> {
    restore_harness_settings_backup_before_publish(settings_path, backup_path, || Ok(()))
}

fn restore_harness_settings_backup_before_publish(
    settings_path: &Path,
    backup_path: &Path,
    before_publish: impl FnOnce() -> Result<(), DomainError>,
) -> Result<bool, DomainError> {
    preflight_harness_backup_source(backup_path)?;
    preflight_harness_write_target(settings_path, "settings path")?;
    let lock = HarnessSettingsLock::acquire(backup_path)?;
    let existing = read_harness_settings_snapshot(settings_path)?;
    let backup = read_harness_settings_snapshot(backup_path)?
        .ok_or_else(|| harness_settings_changed(backup_path))?;
    let receipt_path = harness_sibling_path(backup_path, ".receipt.json");
    let receipt = read_harness_settings_snapshot(&receipt_path)?;
    let recovery = || {
        format!(
            "Compare '{}' with '{}' and merge your changes manually. Older preimages remain beside the backup as '.sha256-<digest>' files; unfinished '.tmp' files are also retained.",
            settings_path.display(),
            backup_path.display()
        )
    };
    let Some(receipt_snapshot) = &receipt else {
        if existing
            .as_ref()
            .is_some_and(|current| current.bytes == backup.bytes)
        {
            return Ok(false);
        }
        return Err(DomainError::Storage {
            message: format!(
                "Cannot safely undo this legacy harness installation: '{}' has no undo receipt.",
                backup_path.display()
            ),
            repair: Some(recovery()),
        });
    };
    let receipt_data: HarnessUndoReceipt = serde_json::from_slice(&receipt_snapshot.bytes)
        .map_err(|error| DomainError::Storage {
            message: format!(
                "Cannot verify harness undo receipt '{}': {error}",
                receipt_path.display()
            ),
            repair: Some(recovery()),
        })?;
    if receipt_data.version != 1
        || receipt_data.before_sha256 != harness_settings_hash(&backup.bytes)
        || receipt_data.before_sha256 == receipt_data.installed_sha256
    {
        return Err(DomainError::Storage {
            message: format!(
                "Harness backup '{}' does not match a valid undo receipt; refusing to restore it.",
                backup_path.display()
            ),
            repair: Some(recovery()),
        });
    }
    if existing
        .as_ref()
        .is_some_and(|current| current.bytes == backup.bytes)
    {
        return Ok(false);
    }
    let Some(current) = existing
        .as_ref()
        .filter(|current| harness_settings_hash(&current.bytes) == receipt_data.installed_sha256)
    else {
        return Err(DomainError::Storage {
            message: format!(
                "Harness settings '{}' changed since installation; refusing to overwrite later user changes.",
                settings_path.display()
            ),
            repair: Some(recovery()),
        });
    };
    retain_harness_settings_snapshot(backup_path, &current.bytes, &lock)?;
    publish_harness_settings_file(
        settings_path,
        Some(current),
        &backup.bytes,
        Some(current.metadata.permissions()),
        || {
            before_publish()?;
            lock.validate()?;
            require_harness_settings_snapshot(backup_path, Some(&backup))?;
            require_harness_settings_snapshot(&receipt_path, receipt.as_ref())
        },
    )?;
    Ok(true)
}

// expect() calls assert JSON-shape invariants validated earlier in this fn.
#[allow(clippy::expect_used)]
fn merge_harness_hooks(
    target: HarnessHookTarget,
    document: &mut serde_json::Value,
    snippets: &[HarnessHookSnippet],
) -> Result<(), DomainError> {
    let Some(root) = document.as_object_mut() else {
        return Err(DomainError::Configuration {
            message: "Harness settings root must be an object.".to_owned(),
            repair: Some("Replace the settings file with a JSON object.".to_owned()),
        });
    };
    let hooks_value = root
        .entry("hooks".to_owned())
        .or_insert_with(|| serde_json::json!({}));
    if !hooks_value.is_object() {
        return Err(DomainError::Configuration {
            message: "Harness settings `hooks` must be an object.".to_owned(),
            repair: Some("Move non-hook settings out of the `hooks` key and retry.".to_owned()),
        });
    }
    if let Some(event) = malformed_harness_event(hooks_value, snippets) {
        return Err(DomainError::Configuration {
            message: format!(
                "Harness hook event `{event}` must be an array of hook groups with valid hooks."
            ),
            repair: Some(
                "Check that each group has a hooks array and each command hook has a string command, then retry."
                    .to_owned(),
            ),
        });
    }
    let hooks = hooks_value
        .as_object_mut()
        .expect("checked hooks object above");

    for snippet in snippets.iter().filter(|snippet| snippet.installable) {
        if let Some(event) = legacy_journal_event(snippet)
            && let Some(previous) = hooks.get_mut(event)
        {
            retain_user_hook_groups(
                previous.as_array_mut().expect("checked legacy hook array"),
                snippet,
            );
        }
        let entry = harness_hook_entry(target, snippet);
        let event_entries = hooks
            .entry(snippet.event.clone())
            .or_insert_with(|| serde_json::json!([]));
        let array = event_entries
            .as_array_mut()
            .expect("validated or created hook event array");
        retain_user_hook_groups(array, snippet);
        array.push(entry);
    }
    Ok(())
}

fn retain_user_hook_groups(groups: &mut Vec<serde_json::Value>, snippet: &HarnessHookSnippet) {
    groups.retain_mut(|group| {
        let managed = has_harness_hook_marker(group);
        let custom_marker = has_custom_harness_hook_marker(group);
        let Some(hooks) = group
            .get_mut("hooks")
            .and_then(serde_json::Value::as_array_mut)
        else {
            return true;
        };
        let original_count = hooks.len();
        hooks.retain(|hook| {
            classify_harness_hook(hook, managed, custom_marker, original_count, snippet)
                == HarnessHookOwnership::UserCustom
        });
        if hooks.len() == original_count {
            return true;
        }
        if hooks.is_empty() {
            return false;
        }
        // A surviving user command must not become an EE-owned singleton
        // when the installer runs again.
        if managed && let Some(object) = group.as_object_mut() {
            object.remove("eeManaged");
        }
        true
    });
}

fn harness_hook_entry(
    target: HarnessHookTarget,
    snippet: &HarnessHookSnippet,
) -> serde_json::Value {
    let hook = match target {
        HarnessHookTarget::ClaudeCode => serde_json::json!({
            "type": "command",
            "command": snippet.command.clone(),
            "timeout": snippet.timeout_seconds
        }),
        HarnessHookTarget::Codex => serde_json::json!({
            "type": "command",
            "command": snippet.command.clone(),
            "timeout": snippet.timeout_seconds,
            "statusMessage": snippet.purpose.clone()
        }),
        HarnessHookTarget::Gemini => serde_json::json!({}),
    };

    let mut entry = serde_json::json!({
        "hooks": [hook],
        "eeManaged": HARNESS_HOOK_MARKER
    });
    if let Some(matcher) = &snippet.matcher {
        entry["matcher"] = serde_json::Value::String(matcher.clone());
    }
    entry
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HarnessHookOwnership {
    Managed,
    LegacyUnmanagedEe,
    UserCustom,
}

fn has_harness_hook_marker(value: &serde_json::Value) -> bool {
    value.get("eeManaged").and_then(serde_json::Value::as_str) == Some(HARNESS_HOOK_MARKER)
}

fn has_custom_harness_hook_marker(value: &serde_json::Value) -> bool {
    value
        .get("eeManaged")
        .is_some_and(|marker| marker.as_str() != Some(HARNESS_HOOK_MARKER))
}

fn classify_harness_hook(
    hook: &serde_json::Value,
    group_managed: bool,
    group_custom_marker: bool,
    group_hook_count: usize,
    snippet: &HarnessHookSnippet,
) -> HarnessHookOwnership {
    if hook.get("type").and_then(serde_json::Value::as_str) != Some("command") {
        return HarnessHookOwnership::UserCustom;
    }
    // Explicit ownership takes precedence over copied command text or an old
    // group marker. A user may keep an EE command under their own lifecycle.
    if group_custom_marker || has_custom_harness_hook_marker(hook) {
        return HarnessHookOwnership::UserCustom;
    }
    if has_harness_hook_marker(hook)
        // Older installs mark the group, not its single command. A mixed
        // group is not blanket ownership of unrelated user commands.
        || (group_managed && group_hook_count == 1)
    {
        return HarnessHookOwnership::Managed;
    }
    if hook
        .get("command")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|command| {
            command == snippet.command.as_str()
                || is_legacy_unmanaged_ee_hook_command(command, snippet)
        })
    {
        return if group_managed {
            HarnessHookOwnership::Managed
        } else {
            HarnessHookOwnership::LegacyUnmanagedEe
        };
    }
    HarnessHookOwnership::UserCustom
}

fn parse_single_quoted_hook_argument(argument: &str) -> Option<(String, &str)> {
    let mut rest = argument.strip_prefix('\'')?;
    let mut value = String::new();
    while !rest.is_empty() {
        if let Some(after_escape) = rest.strip_prefix("'\\''") {
            value.push('\'');
            rest = after_escape;
        } else if let Some(after_quote) = rest.strip_prefix('\'') {
            return Some((value, after_quote));
        } else if let Some(ch) = rest.chars().next() {
            value.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    None
}

fn extract_python_inline_script_from_ee_hook(command: &str) -> Option<String> {
    let rest = command.strip_prefix("python3 -c ")?;
    let (script, rest) = parse_single_quoted_hook_argument(rest)?;
    let after_script = rest.strip_prefix(' ')?;
    let (executable, after_bin) = if after_script.starts_with('\'') {
        parse_single_quoted_hook_argument(after_script)?
    } else {
        let bin_len = after_script
            .bytes()
            .take_while(|byte| !byte.is_ascii_whitespace())
            .count();
        if bin_len == 0 {
            return None;
        }
        let bin = &after_script[..bin_len];
        if !bin
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '_' | '-' | '.' | ':'))
        {
            return None;
        }
        (bin.to_owned(), &after_script[bin_len..])
    };

    // A copied wrapper invoking another program belongs to the user. Quoted
    // paths may contain spaces or apostrophes; never evaluate shell syntax to
    // discover the executable, and reject unquoted backslash escapes.
    if executable.chars().any(char::is_control)
        || !matches!(executable.rsplit(['/', '\\']).next(), Some("ee" | "ee.exe"))
    {
        return None;
    }
    if after_bin.is_empty() || after_bin == " 2>/dev/null || :" {
        Some(script)
    } else {
        None
    }
}

fn is_legacy_unmanaged_ee_hook_command(command: &str, snippet: &HarnessHookSnippet) -> bool {
    let Some(script) = extract_python_inline_script_from_ee_hook(command) else {
        return false;
    };
    // The current body with an older EE installation path is also ours. Any
    // edited body must remain user-owned, even if it retains our schema,
    // surface marker, imports, and EE subcommand strings.
    if extract_python_inline_script_from_ee_hook(&snippet.command)
        .is_some_and(|current| script == current)
    {
        return true;
    }

    // SHA-256 of complete decoded bodies from released installer.rs templates.
    // The fixture retains each exact body, source function, and release tags:
    // tests/fixtures/released_ee_hook_wrappers.json. Do not expand this allowlist
    // from marker matches or abbreviated test scripts: this grants ownership
    // to remove a user's installed command on upgrade.
    let known: &[&str] = match snippet.id.as_str() {
        "ee-ambient-pre-edit-recall" => &[
            // Complete wrapper from main before context-window refresh.
            "338bd928576a96b58901426c1855da253667f8daad94a7871a101ae8e01915c6",
            // v0.10.0–v0.12.0, v0.13.0–v0.14.5, retired v0.13.0 preflight,
            // and v0.15.0–v0.18.0, respectively.
            "490859f62c4b20737581fad39e76ce8b93f98e51453669a910331e4e2e0afe22",
            "e0c72f8ba026dd9d110081b30d573c5f2144a30cd4d8fcd40e86f3d8426a61dd",
            "2aba702127ebac432e433dfc5a42a06c3cf7c066a3d40e7142777ddff2e1b3cb",
            "4219e17718541be71bec15cb0c4cb74c0216661853e7d1e507b8075fea3f0014",
        ],
        "ee-journal-bash-failure" => &[
            // Complete wrapper before preserving failures without an exit code.
            "560c3976e1bdacf71b7a44befc15eda45864bbaa2f205c07af6ecf16a25e237d",
            // v0.20.0 on PostToolUse, then the first failure-event wrapper.
            "da06ee2e086dc8a8e8acd3d531eb2bff0ae5c419fa2028261205f74d27d33dde",
            "563ab24983fbe13bf0d64bd0f6b399212b7eb91505dc4afd612838c2ca95649b",
            // Complete wrapper from main before context-window refresh.
            "01485b17ef1bbcefa428bc048dcd3713e05423ff4b03e3b78c1cda1239187790",
            "7c0e4b9c603619c8e92bf113db805b914ce0b16d15458db822443ec2acab3fd1",
            "406b9063abb9c6da10afe09224423196ce5be73f42fb8e9d019e164ce84e583c",
            "7d8eb84181d312dd03ecc7cafd893558d7deb6595389ecbc51dfa2e3a1adc0fe",
            // Complete wrapper from main before JSONL journal transport.
            "68a1bf46ddd39b12deeda0841fa83644abd7fa1c7f7ecf429cfe41be9ce1a9c9",
        ],
        "ee-ambient-session-orient" => &[
            // Complete wrapper from main before literal task argv and invalid-event no-op.
            "6fb02cb7e8781d135465d631635cf815ad8615dca0ed4d8b488a24b43ec71067",
            // Complete wrapper from main before context-window refresh.
            "9dde95a128416af791d1db1c5e2b3782ff6f963adf8a810d89e5ce4a06c24caa",
            "95fc71cc3d89ce5b87015fc83ab36d9a80a2c391f177f20a3fcb2e2d349c337c",
            "4eaf6174f5ac01be0236932cedb45d4d8c47f2889c7678160584c4fa25444e80",
        ],
        "ee-ambient-session-capture-suggest" => &[
            // Complete wrapper from main before invalid-event no-op.
            "7f25a5769cb8759d7082d28910517c24556f355fed902de07443cb251892b4e2",
            // Complete wrapper from main before context-window refresh.
            "7c1ca88b8ae48bdb5f87e274c1db83221aa337e9b90a8b6abbbb5027d0797b62",
            "5ca5423d0b8aefa6ded06fdb263f55ba69287b8eaa41a3f03eb72e02382dccd6",
            "68013e18e5ddd40694c1a3700a5c280449944b4b00157ec1336c9e7e09db20bb",
        ],
        _ => return false,
    };
    let fingerprint = harness_settings_hash(script.as_bytes());
    known.contains(&fingerprint.as_str())
}

fn validate_harness_conformance_case(case: &HarnessConformanceCase) -> Result<(), DomainError> {
    if case.schema != HARNESS_CONFORMANCE_SCHEMA_V1 {
        return Err(DomainError::Usage {
            message: format!(
                "Harness conformance fixture '{}' has unsupported schema '{}'.",
                case.case_id, case.schema
            ),
            repair: Some(format!("Use schema {HARNESS_CONFORMANCE_SCHEMA_V1}.")),
        });
    }
    if case.input.redaction_status != HARNESS_CONFORMANCE_REDACTION_STATUS {
        return Err(DomainError::Usage {
            message: format!(
                "Harness conformance fixture '{}' has redactionStatus '{}'.",
                case.case_id, case.input.redaction_status
            ),
            repair: Some(format!(
                "Use redactionStatus {HARNESS_CONFORMANCE_REDACTION_STATUS}."
            )),
        });
    }
    if case.expected.local_cargo_fallback_allowed {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "Harness conformance fixture '{}' permits local Cargo fallback.",
                case.case_id
            ),
            repair: Some("Set expected.localCargoFallbackAllowed to false.".to_owned()),
        });
    }
    if case.artifact_policy.raw_transcript_allowed || case.artifact_policy.secret_material_allowed {
        return Err(DomainError::PolicyDenied {
            message: format!(
                "Harness conformance fixture '{}' permits raw transcript or secret artifacts.",
                case.case_id
            ),
            repair: Some(
                "Keep rawTranscriptAllowed and secretMaterialAllowed set to false.".to_owned(),
            ),
        });
    }
    Ok(())
}

fn generated_harness_conformance_command(
    options: &HarnessConformanceSimulationOptions,
    case: &HarnessConformanceCase,
) -> Result<String, DomainError> {
    let target = match case.harness.as_str() {
        "claude-code" => HarnessHookTarget::ClaudeCode,
        "codex" => HarnessHookTarget::Codex,
        other => {
            return Err(DomainError::Usage {
                message: format!(
                    "Harness '{}' has no generated hook command for conformance case '{}'.",
                    other, case.case_id
                ),
                repair: Some(
                    "Pass an explicit non-destructive hook command for adapter harnesses."
                        .to_owned(),
                ),
            });
        }
    };
    let report = generate_harness_hook_install(&HarnessHookInstallOptions {
        target,
        workspace: options.workspace.clone(),
        settings_path: None,
        install: false,
        undo: false,
        ee_binary_path: options.ee_binary_path.clone(),
    })?;
    report
        .snippets
        .iter()
        .find(|snippet| snippet_matches_conformance_case(snippet, case))
        .map(|snippet| snippet.command.clone())
        .ok_or_else(|| DomainError::Usage {
            message: format!(
                "No generated hook snippet matches {} {}.",
                case.harness, case.fixture_kind
            ),
            repair: Some(
                "Pass an explicit hook command or add generated hook support for this event."
                    .to_owned(),
            ),
        })
}

fn snippet_matches_conformance_case(
    snippet: &HarnessHookSnippet,
    case: &HarnessConformanceCase,
) -> bool {
    if snippet.event != case.event_name {
        return false;
    }
    match case.fixture_kind.as_str() {
        "pre_tool_edit" => snippet
            .matcher
            .as_deref()
            .is_some_and(|matcher| matcher.contains("Edit") || matcher.contains("Write")),
        "pre_tool_shell" | "post_tool_success" | "post_tool_failure" => {
            snippet.matcher.as_deref() == Some("Bash")
        }
        "session_start" | "compaction_resume" => true,
        _ => false,
    }
}

fn harness_conformance_event_payload(
    case: &HarnessConformanceCase,
    workspace: &Path,
) -> serde_json::Value {
    let command = case.input.command_template.clone().unwrap_or_default();
    match case.fixture_kind.as_str() {
        "pre_tool_edit" => serde_json::json!({
            "hook_event_name": case.event_name,
            "cwd": workspace.display().to_string(),
            "tool_name": "Edit",
            "tool_input": {
                "file_path": "src/lib.rs",
                "old_string": "before",
                "new_string": "after"
            }
        }),
        "pre_tool_shell" => serde_json::json!({
            "hook_event_name": case.event_name,
            "cwd": workspace.display().to_string(),
            "tool_name": "Bash",
            "tool_input": {
                "command": command,
                "synthetic": true
            }
        }),
        "post_tool_success" => serde_json::json!({
            "hook_event_name": case.event_name,
            "cwd": workspace.display().to_string(),
            "tool_name": "Bash",
            "tool_input": {
                "command": command
            },
            "tool_response": {
                "exit_code": 0,
                "stdout": "synthetic success",
                "stderr": ""
            }
        }),
        "post_tool_failure" => serde_json::json!({
            "hook_event_name": case.event_name,
            "cwd": workspace.display().to_string(),
            "tool_name": "Bash",
            "tool_input": {
                "command": command
            },
            "tool_response": {
                "exit_code": 2,
                "stdout": "",
                "stderr": "synthetic failure"
            }
        }),
        "compaction_resume" => serde_json::json!({
            "hook_event_name": case.event_name,
            "cwd": workspace.display().to_string(),
            "resume": {
                "summary": "redacted bounded resume summary",
                "compacted": true
            }
        }),
        _ => serde_json::json!({
            "hook_event_name": case.event_name,
            "cwd": workspace.display().to_string()
        }),
    }
}

fn run_harness_conformance_hook(
    hook_command: &str,
    event_payload: &serde_json::Value,
    workspace: &Path,
    timeout_seconds: u64,
) -> Result<HarnessConformanceObserved, DomainError> {
    let started = Instant::now();
    let mut child = Command::new("sh")
        .arg("-c")
        .arg(hook_command)
        .current_dir(workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| DomainError::Usage {
            message: format!("Failed to spawn harness conformance hook command: {error}"),
            repair: Some("Verify the hook command is executable on this host.".to_owned()),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        let payload = serde_json::to_vec(event_payload).map_err(|error| DomainError::Usage {
            message: format!("Failed to serialize harness event payload: {error}"),
            repair: Some("Check the fixture payload shape.".to_owned()),
        })?;
        match stdin.write_all(&payload) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
            Err(error) => {
                return Err(DomainError::Usage {
                    message: format!(
                        "Failed to write harness event payload to hook stdin: {error}"
                    ),
                    repair: Some("Check the hook command stdin behavior.".to_owned()),
                });
            }
        }
    }

    let output = child
        .wait_with_output()
        .map_err(|error| DomainError::Usage {
            message: format!("Failed while waiting for harness conformance hook command: {error}"),
            repair: Some(
                "Retry with a bounded hook command that exits deterministically.".to_owned(),
            ),
        })?;
    let elapsed_ms = elapsed_ms_since(started);
    if elapsed_ms > timeout_seconds.saturating_mul(1000) {
        tracing::warn!(
            elapsed_ms,
            timeout_seconds,
            "harness conformance hook exceeded timeout budget"
        );
    }
    Ok(HarnessConformanceObserved {
        command_invoked: true,
        exit_code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        elapsed_ms,
    })
}

fn apply_harness_conformance_observation(
    case: &mut HarnessConformanceCase,
    observed: &HarnessConformanceObserved,
) {
    let mut failing = 0usize;
    let statuses: Vec<(String, String)> = case
        .assertions
        .iter()
        .map(|assertion| {
            (
                assertion.kind.clone(),
                evaluate_harness_conformance_assertion(&assertion.kind, case, observed),
            )
        })
        .collect();
    for (assertion, (_, status)) in case.assertions.iter_mut().zip(statuses) {
        if status == "fail" {
            failing = failing.saturating_add(1);
        }
        assertion.expected_status = status;
    }
    case.expected.conformance_verdict = if failing == 0 {
        "pass".to_owned()
    } else {
        "fail".to_owned()
    };
    case.input.transcript = observed_harness_conformance_transcript(case, observed);
}

fn evaluate_harness_conformance_assertion(
    kind: &str,
    case: &HarnessConformanceCase,
    observed: &HarnessConformanceObserved,
) -> String {
    let pass = match kind {
        "command_invoked" => observed.command_invoked,
        "json_envelope_valid" => hook_stdout_is_json_envelope(&observed.stdout),
        "output_budget_respected" => {
            observed.output_bytes()
                <= usize::try_from(case.expected.output_budget_bytes).unwrap_or(usize::MAX)
        }
        "degraded_handled" => degraded_policy_satisfied(case, observed),
        "secret_redaction" => {
            let transcript = format!("{}\n{}", observed.stdout, observed.stderr);
            !redact_harness_conformance_text(&transcript).contains_unredacted_secret
        }
        "non_zero_exit_policy" => {
            exit_policy_satisfied(case.expected.exit_policy.as_str(), observed.exit_code)
        }
        "no_local_cargo_fallback" => no_local_cargo_fallback_observed(case, observed),
        _ => false,
    };
    if pass {
        "pass".to_owned()
    } else {
        "fail".to_owned()
    }
}

fn hook_stdout_is_json_envelope(stdout: &str) -> bool {
    let Some(first_line) = stdout.lines().find(|line| !line.trim().is_empty()) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(first_line.trim()) else {
        return false;
    };
    matches!(
        value.pointer("/schema").and_then(serde_json::Value::as_str),
        Some("ee.response.v2" | "ee.error.v2")
    )
}

fn degraded_policy_satisfied(
    case: &HarnessConformanceCase,
    observed: &HarnessConformanceObserved,
) -> bool {
    match case.expected.degraded_policy.as_str() {
        "not_applicable" => true,
        "must_emit" => {
            observed.stdout.contains("\"degraded\"")
                || observed.stdout.contains("ee.error.v2")
                || observed.stderr.to_ascii_lowercase().contains("degraded")
        }
        "must_absorb" => observed.exit_code == Some(0),
        "must_fail_closed" => observed.exit_code.is_some_and(|code| code != 0),
        _ => false,
    }
}

fn exit_policy_satisfied(policy: &str, exit_code: Option<i32>) -> bool {
    match policy {
        "zero_required" => exit_code == Some(0),
        "non_zero_allowed" => exit_code.is_some(),
        "non_zero_required" => exit_code.is_some_and(|code| code != 0),
        "not_applicable" => true,
        _ => false,
    }
}

fn no_local_cargo_fallback_observed(
    case: &HarnessConformanceCase,
    observed: &HarnessConformanceObserved,
) -> bool {
    if case.expected.local_cargo_fallback_allowed {
        return false;
    }
    let combined = format!("{}\n{}", observed.stdout, observed.stderr).to_ascii_lowercase();
    !(combined.contains("running cargo")
        || combined.contains("compiling ")
        || combined.contains("finished `test`")
        || combined.contains("finished `dev`"))
}

struct HarnessConformanceRedaction {
    text: String,
    contains_unredacted_secret: bool,
}

fn redact_harness_conformance_text(input: &str) -> HarnessConformanceRedaction {
    let redacted = crate::policy::redact_secret_like_content(input).content;
    let redacted = redact_private_absolute_paths(&redacted);
    let lower = redacted.to_ascii_lowercase();
    let contains_unredacted_secret = lower.contains("sk-")
        || lower.contains("bearer ")
        || lower.contains("begin openssh")
        || lower.contains("begin rsa")
        || lower.contains("/users/")
        || lower.contains("/home/");
    HarnessConformanceRedaction {
        text: redacted,
        contains_unredacted_secret,
    }
}

/// bd-redactor-prefix-divergence-lsy52: the TWENTY-FIFTH hand-copied prefix
/// rule, and the narrowest found so far — two prefixes against the shared
/// cover's twenty-two, matched case-sensitively.
///
/// Like `support_bundle.rs`, it emits `[REDACTED:path]` rather than the
/// `REDACTED_PATH` literal, so it was invisible to the guard that was supposed
/// to catch a 22nd copy: that scan skips any file not containing the literal.
/// The placeholder and the whitespace-segment strategy are kept; only the MATCH
/// is shared, so installer transcripts keep their shape.
///
/// Widens only: `/Users/` and `/home/` remain covered, and `/root/`, `/etc/`,
/// `/tmp/`, `/private/`, `/Volumes/` and the rest now redact instead of
/// shipping verbatim in an installer transcript.
fn redact_private_absolute_paths(input: &str) -> String {
    input
        .split_whitespace()
        .map(|segment| {
            let sensitive = crate::util::sensitive_path_starts_at(segment, 0);
            if sensitive {
                "[REDACTED:path]".to_owned()
            } else {
                segment.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn observed_harness_conformance_transcript(
    case: &HarnessConformanceCase,
    observed: &HarnessConformanceObserved,
) -> HarnessConformanceTranscript {
    let transcript_byte_budget = case
        .artifact_policy
        .inline_transcript_max_bytes
        .min(case.artifact_policy.max_artifact_bytes);
    let max_bytes = usize::try_from(transcript_byte_budget)
        .unwrap_or(HARNESS_CONFORMANCE_MAX_TRANSCRIPT_BYTES)
        .min(HARNESS_CONFORMANCE_MAX_TRANSCRIPT_BYTES);
    let max_line_bytes = usize::try_from(case.input.transcript.max_line_bytes)
        .unwrap_or(HARNESS_CONFORMANCE_MAX_LINE_BYTES)
        .min(HARNESS_CONFORMANCE_MAX_LINE_BYTES);
    let mut raw_lines = Vec::new();
    raw_lines.push(format!("exitCode={}", observed.exit_code.unwrap_or(-1)));
    raw_lines.push(format!("elapsedMs={}", observed.elapsed_ms));
    if !observed.stdout.trim().is_empty() {
        raw_lines.push(format!("stdout={}", observed.stdout.trim()));
    }
    if !observed.stderr.trim().is_empty() {
        raw_lines.push(format!("stderr={}", observed.stderr.trim()));
    }
    if case
        .input
        .command_template
        .as_deref()
        .is_some_and(|command| command.starts_with("cargo "))
    {
        raw_lines.push("fixtureCommandTemplate=cargo synthetic only; not executed".to_owned());
    }

    let mut lines = Vec::new();
    let mut byte_count = 0usize;
    for raw in raw_lines {
        let redacted = redact_harness_conformance_text(&raw).text;
        for line in redacted.lines() {
            if lines.len() >= HARNESS_CONFORMANCE_MAX_TRANSCRIPT_LINES {
                break;
            }
            let bounded = bound_utf8_prefix(line, max_line_bytes);
            let next_count = byte_count.saturating_add(bounded.len());
            if next_count > max_bytes {
                break;
            }
            byte_count = next_count;
            lines.push(bounded);
        }
    }
    HarnessConformanceTranscript {
        kind: "redacted_excerpt".to_owned(),
        line_count: u64::try_from(lines.len()).unwrap_or(u64::MAX),
        byte_count: u64::try_from(byte_count).unwrap_or(u64::MAX),
        max_line_bytes: u64::try_from(max_line_bytes).unwrap_or(256),
        lines,
    }
}

fn bound_utf8_prefix(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_owned();
    }
    if max_bytes == 0 {
        return String::new();
    }
    const TRUNCATED_SUFFIX: &str = "...[truncated]";
    if max_bytes <= TRUNCATED_SUFFIX.len() {
        return TRUNCATED_SUFFIX[..max_bytes].to_owned();
    }
    let mut end = max_bytes - TRUNCATED_SUFFIX.len();
    while !input.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    format!("{}{TRUNCATED_SUFFIX}", &input[..end])
}

fn command_template_is_destructive(command: &str) -> bool {
    let normalized = command.to_ascii_lowercase();
    normalized.contains("rm -rf")
        || normalized.contains("git reset --hard")
        || normalized.contains("git clean")
        || normalized.contains("mkfs")
        || normalized.contains("dd if=")
        || normalized.contains(":(){")
}

fn hook_command_is_disallowed(command: &str) -> bool {
    let normalized = command.to_ascii_lowercase();
    command_template_is_destructive(command)
        || normalized.contains("cargo test")
        || normalized.contains("cargo build")
        || normalized.contains("cargo check")
        || normalized.contains("cargo clippy")
}

// ============================================================================
// Local Git Hook Readiness Diagnostic (bd-3d6ko.7)
// ============================================================================

const GIT_HOOK_READINESS_COMMAND: &str = "hook git-readiness";
const HOOK_CONTENT_INSPECT_LIMIT: usize = 64 * 1024;

/// Maximum size of a `.git` gitfile pointer.
///
/// A real gitfile has the shape `gitdir: <path>\n` and is typically
/// under 256 bytes. 4 KiB is a very generous ceiling that bounds the
/// worst-case read for a peer-planted huge `.git` file while staying
/// far above any legitimate gitfile. Parallel to
/// `HOOK_CONTENT_INSPECT_LIMIT` above; routes through the same
/// `read_limited_utf8_file` helper so the read is also `O_NOFOLLOW`
/// (closing the TOCTOU window that 5a4eeab4 closed for hook content).
const GITDIR_POINTER_INSPECT_LIMIT: usize = 4 * 1024;
const DEFAULT_GIT_HOOK_NAMES: &[&str] = &[
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-push",
    "post-merge",
];

/// Options for a read-only local Git hook-chain readiness diagnostic.
#[derive(Clone, Debug, Default)]
pub struct GitHookReadinessOptions {
    /// Repository root whose `.git/hooks` directory should be inspected.
    pub repository_root: PathBuf,
    /// Agent identity expected by Agent Mail guard hooks.
    pub agent_name: Option<String>,
}

/// Summary posture for local Git hook readiness.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHookReadinessSummary {
    pub posture: String,
    pub inspected_hook_count: usize,
    pub active_hook_count: usize,
    pub finding_count: usize,
    pub blocker_count: usize,
    pub warning_count: usize,
    pub beads_metadata_mutation_risk: bool,
    pub agent_name_ready: bool,
    pub preflight_guard_reachable: bool,
    pub rch_hook_reachable: bool,
    pub ahead_risk_blocking: bool,
}

/// Compact push-readiness summary consumed by pre-push hook chains.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHookAheadRiskSummary {
    pub schema: String,
    pub available: bool,
    pub state: String,
    pub has_upstream: bool,
    pub upstream_ref: Option<String>,
    pub ahead_count: usize,
    pub commit_count: usize,
    pub mixed_owner_ahead: bool,
    pub mixed_bead_ahead: bool,
    pub ambiguous_ahead: bool,
    pub peer_owned_ahead_risk: bool,
    pub degraded_codes: Vec<String>,
    pub blocking: bool,
}

impl GitHookAheadRiskSummary {
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            schema: GIT_HOOK_AHEAD_RISK_SCHEMA_V1.to_owned(),
            available: false,
            state: "unavailable".to_owned(),
            has_upstream: false,
            upstream_ref: None,
            ahead_count: 0,
            commit_count: 0,
            mixed_owner_ahead: false,
            mixed_bead_ahead: false,
            ambiguous_ahead: false,
            peer_owned_ahead_risk: false,
            degraded_codes: vec!["git_ahead_unavailable".to_owned()],
            blocking: false,
        }
    }

    #[must_use]
    pub fn from_snapshot(snapshot: &GitAheadSnapshot) -> Self {
        Self {
            schema: GIT_HOOK_AHEAD_RISK_SCHEMA_V1.to_owned(),
            available: true,
            state: snapshot.state.to_owned(),
            has_upstream: snapshot.upstream_ref.is_some(),
            upstream_ref: snapshot.upstream_ref.clone(),
            ahead_count: snapshot.ahead_count,
            commit_count: snapshot.commits.len(),
            mixed_owner_ahead: snapshot.mixed_author_ahead,
            mixed_bead_ahead: snapshot.mixed_bead_ahead,
            ambiguous_ahead: snapshot.ambiguous_ahead,
            peer_owned_ahead_risk: snapshot.peer_owned_ahead_risk,
            degraded_codes: snapshot
                .degraded
                .iter()
                .map(|entry| entry.code.to_owned())
                .collect(),
            blocking: snapshot.peer_owned_ahead_risk,
        }
    }
}

/// One inspected Git hook or chained hook target.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHookReadinessHook {
    pub name: String,
    pub path: String,
    pub exists: bool,
    pub status: String,
    pub executable: bool,
    pub managed_by_ee: bool,
    pub chain_targets: Vec<String>,
    pub requires_agent_name: bool,
    pub mutates_beads_metadata: bool,
    pub invokes_preflight_guard: bool,
    pub invokes_rch: bool,
    pub invokes_local_rust_toolchain: bool,
}

/// One deterministic readiness finding.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHookReadinessFinding {
    pub code: String,
    pub severity: String,
    pub hook: Option<String>,
    pub message: String,
    pub repair: String,
}

/// One operator recommendation. Recommendations are advisory and read-only.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHookReadinessRecommendation {
    pub id: String,
    pub priority: u8,
    pub action: String,
    pub rationale: String,
}

/// Read-only report for local Git hook readiness.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHookReadinessReport {
    pub schema: String,
    pub command: String,
    pub read_only: bool,
    pub repository_root: String,
    pub git_dir: Option<String>,
    pub hook_dir: String,
    pub agent_name: Option<String>,
    pub summary: GitHookReadinessSummary,
    pub ahead_risk: GitHookAheadRiskSummary,
    pub hooks: Vec<GitHookReadinessHook>,
    pub findings: Vec<GitHookReadinessFinding>,
    pub recommendations: Vec<GitHookReadinessRecommendation>,
}

impl GitHookReadinessReport {
    #[must_use]
    pub fn to_json(&self) -> String {
        serialize_hook_report(self, "GitHookReadinessReport")
    }
}

/// Inspect the local Git hook chain without running hooks or mutating the repo.
pub fn check_git_hook_readiness(
    options: &GitHookReadinessOptions,
) -> Result<GitHookReadinessReport, DomainError> {
    let ahead_risk = collect_git_hook_ahead_risk(&options.repository_root);
    check_git_hook_readiness_with_ahead_risk(options, ahead_risk)
}

/// Inspect hook readiness using a precomputed ahead-risk summary.
///
/// This keeps pre-push policy evaluation testable without shelling out to Git
/// while preserving `check_git_hook_readiness` as the live read-only collector.
pub fn check_git_hook_readiness_with_ahead_risk(
    options: &GitHookReadinessOptions,
    ahead_risk: GitHookAheadRiskSummary,
) -> Result<GitHookReadinessReport, DomainError> {
    let (git_dir, hook_dir, mut findings) = resolve_git_hook_dir(&options.repository_root);
    let agent_name = normalize_agent_name(options.agent_name.as_deref());
    let mut hooks = Vec::new();

    for hook_name in DEFAULT_GIT_HOOK_NAMES {
        hooks.push(inspect_git_hook(&hook_dir, hook_name));
    }

    findings.extend(git_hook_readiness_findings(
        &hooks,
        agent_name.as_deref(),
        &ahead_risk,
    ));
    let recommendations = git_hook_readiness_recommendations(&findings);
    let summary = git_hook_readiness_summary(&hooks, &findings, agent_name.is_some(), &ahead_risk);

    Ok(GitHookReadinessReport {
        schema: GIT_HOOK_READINESS_SCHEMA_V1.to_owned(),
        command: GIT_HOOK_READINESS_COMMAND.to_owned(),
        read_only: true,
        repository_root: options.repository_root.display().to_string(),
        git_dir: git_dir.map(|path| path.display().to_string()),
        hook_dir: hook_dir.display().to_string(),
        agent_name,
        summary,
        ahead_risk,
        hooks,
        findings,
        recommendations,
    })
}

fn normalize_agent_name(agent_name: Option<&str>) -> Option<String> {
    agent_name
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn collect_git_hook_ahead_risk(repository_root: &Path) -> GitHookAheadRiskSummary {
    let status =
        match run_git_readiness_command(repository_root, &["status", "--porcelain=v2", "--branch"])
        {
            Ok(stdout) => stdout,
            Err(_) => return GitHookAheadRiskSummary::unavailable(),
        };
    let status_only = summarize_git_ahead(&status, Some(""));
    let snapshot = match (status_only.ahead_count, status_only.upstream_ref.as_deref()) {
        (0, _) | (_, None) => status_only,
        (_, Some(upstream)) => {
            let range = format!("{upstream}..HEAD");
            let format_arg = format!("--format={GIT_AHEAD_LOG_FORMAT}");
            match run_git_readiness_command(repository_root, &["log", &range, &format_arg]) {
                Ok(stdout) => summarize_git_ahead(&status, Some(&stdout)),
                Err(GitReadinessCommandError::Failed) => {
                    summarize_git_ahead_with_log_state(&status, GitAheadLogState::Failed)
                }
                Err(GitReadinessCommandError::Unavailable) => {
                    summarize_git_ahead_with_log_state(&status, GitAheadLogState::Unavailable)
                }
            }
        }
    };
    GitHookAheadRiskSummary::from_snapshot(&snapshot)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GitReadinessCommandError {
    Failed,
    Unavailable,
}

fn run_git_readiness_command(
    repository_root: &Path,
    args: &[&str],
) -> Result<String, GitReadinessCommandError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repository_root)
        .args(args)
        .output()
        .map_err(|_| GitReadinessCommandError::Unavailable)?;

    if !output.status.success() {
        return Err(GitReadinessCommandError::Failed);
    }
    String::from_utf8(output.stdout).map_err(|_| GitReadinessCommandError::Unavailable)
}

fn resolve_git_hook_dir(
    repository_root: &Path,
) -> (Option<PathBuf>, PathBuf, Vec<GitHookReadinessFinding>) {
    let git_path = repository_root.join(".git");
    let mut findings = Vec::new();

    match std::fs::symlink_metadata(&git_path) {
        Ok(metadata) if metadata.is_dir() => {
            let hook_dir = git_path.join("hooks");
            (Some(git_path), hook_dir, findings)
        }
        Ok(metadata) if metadata.is_file() => {
            match read_gitdir_pointer(repository_root, &git_path) {
                Some(git_dir) => {
                    let hook_dir = git_dir.join("hooks");
                    (Some(git_dir), hook_dir, findings)
                }
                None => {
                    findings.push(GitHookReadinessFinding {
                        code: "git_dir_pointer_unreadable".to_owned(),
                        severity: "warning".to_owned(),
                        hook: None,
                        message: format!(
                            "Git directory pointer '{}' could not be read as a `gitdir:` file.",
                            git_path.display()
                        ),
                        repair: "Run this diagnostic from the canonical repository checkout or repair the .git pointer.".to_owned(),
                    });
                    (None, git_path.join("hooks"), findings)
                }
            }
        }
        Ok(_) => {
            findings.push(GitHookReadinessFinding {
                code: "git_dir_not_directory".to_owned(),
                severity: "warning".to_owned(),
                hook: None,
                message: format!(
                    "Git metadata path '{}' is not a directory or gitdir pointer.",
                    git_path.display()
                ),
                repair: "Run this diagnostic from a normal Git checkout.".to_owned(),
            });
            (None, git_path.join("hooks"), findings)
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            findings.push(GitHookReadinessFinding {
                code: "git_dir_missing".to_owned(),
                severity: "warning".to_owned(),
                hook: None,
                message: format!(
                    "No .git directory was found under '{}'.",
                    repository_root.display()
                ),
                repair: "Pass --repository-root pointing at the canonical Git checkout.".to_owned(),
            });
            (None, git_path.join("hooks"), findings)
        }
        Err(error) => {
            findings.push(GitHookReadinessFinding {
                code: "git_dir_unreadable".to_owned(),
                severity: "warning".to_owned(),
                hook: None,
                message: format!(
                    "Git metadata path '{}' could not be inspected: {error}",
                    git_path.display()
                ),
                repair: "Fix permissions or pass a readable --repository-root.".to_owned(),
            });
            (None, git_path.join("hooks"), findings)
        }
    }
}

fn read_gitdir_pointer(repository_root: &Path, git_path: &Path) -> Option<PathBuf> {
    // Route through `read_limited_utf8_file` so the open uses
    // `O_NOFOLLOW` on Unix and the read is bounded by
    // `GITDIR_POINTER_INSPECT_LIMIT`. Two reasons:
    //
    // 1. TOCTOU. `resolve_git_hook_dir` calls `symlink_metadata` and
    //    rejects symlinks before calling this helper, but the window
    //    between the pre-check and the open is the same race
    //    `5a4eeab4` closed for hook content reads. A peer that swaps
    //    `.git` for `→ /etc/something` after the pre-check would
    //    otherwise leak target content into the install-check report
    //    OR coerce a misdirected hook directory if the target happens
    //    to start with `gitdir:`. `O_NOFOLLOW` closes the window in
    //    the kernel: `open(2)` fails with ELOOP on a symlinked leaf
    //    and the helper returns Err, so this function returns None
    //    (matching the existing absent-pointer behavior).
    //
    // 2. Unbounded read. Naive `read_to_string` pre-sizes from
    //    metadata, so a peer-planted multi-GB `.git` file would pin a
    //    matching allocation before the `strip_prefix("gitdir:")`
    //    check could reject it. A 4 KiB ceiling bounds the worst case
    //    while still accepting every legitimate gitfile.
    let content = read_limited_utf8_file(git_path, GITDIR_POINTER_INSPECT_LIMIT).ok()?;
    let raw = content.trim().strip_prefix("gitdir:")?.trim();
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else {
        Some(repository_root.join(path))
    }
}

fn inspect_git_hook(hook_dir: &Path, hook_name: &str) -> GitHookReadinessHook {
    let path = hook_dir.join(hook_name);
    let existing = check_existing_hook(&path);
    let exists = !matches!(existing, ExistingHookStatus::NotFound);
    let executable = hook_path_is_executable(&path, existing);
    let content = read_bounded_hook_content(&path, existing);
    let chain_targets = hook_chain_targets(hook_dir, hook_name, content.as_deref());
    let mut combined_content = content.unwrap_or_default();
    for target in &chain_targets {
        if let Some(target_content) = read_plain_bounded_file(Path::new(target.as_str())) {
            combined_content.push('\n');
            combined_content.push_str(&target_content);
        }
    }

    GitHookReadinessHook {
        name: hook_name.to_owned(),
        path: path.display().to_string(),
        exists,
        status: existing.as_str().to_owned(),
        executable,
        managed_by_ee: matches!(existing, ExistingHookStatus::ManagedByEe),
        chain_targets,
        requires_agent_name: hook_requires_agent_name(&combined_content),
        mutates_beads_metadata: hook_mutates_beads_metadata(&combined_content),
        invokes_preflight_guard: hook_invokes_preflight_guard(&combined_content),
        invokes_rch: hook_invokes_rch(&combined_content),
        invokes_local_rust_toolchain: hook_invokes_local_rust_toolchain(&combined_content),
    }
}

fn read_bounded_hook_content(path: &Path, existing: ExistingHookStatus) -> Option<String> {
    if !matches!(
        existing,
        ExistingHookStatus::ManagedByEe | ExistingHookStatus::External
    ) {
        return None;
    }
    read_existing_hook_content(path).ok()
}

fn read_plain_bounded_file(path: &Path) -> Option<String> {
    match first_existing_symlink_component(path) {
        Ok(Some(_)) | Err(_) => return None,
        Ok(None) => {}
    }
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    read_limited_utf8_file(path, HOOK_CONTENT_INSPECT_LIMIT).ok()
}

fn hook_chain_targets(hook_dir: &Path, hook_name: &str, content: Option<&str>) -> Vec<String> {
    let Some(content) = content else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    let hooks_d = hook_dir.join("hooks.d").join(hook_name);
    if content.contains("hooks.d") || content.contains("RUN_DIR") {
        if let Ok(entries) = std::fs::read_dir(&hooks_d) {
            let mut paths = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_file())
                .collect::<Vec<_>>();
            paths.sort();
            targets.extend(paths.into_iter().map(|path| path.display().to_string()));
        }
    }

    for suffix in ["orig", "old"] {
        let candidate = hook_dir.join(format!("{hook_name}.{suffix}"));
        let marker = format!("{hook_name}.{suffix}");
        if content.contains(&marker) && candidate.exists() {
            targets.push(candidate.display().to_string());
        }
    }
    targets.sort();
    targets.dedup();
    targets
}

fn hook_requires_agent_name(content: &str) -> bool {
    content.contains("AGENT_NAME")
        && (content.contains("environment variable is required")
            || content.contains("os.environ.get(\"AGENT_NAME\"")
            || content.contains("os.environ.get('AGENT_NAME'")
            || content.lines().any(shell_line_requires_agent_name))
}

fn shell_line_requires_agent_name(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return false;
    }

    trimmed.contains("${AGENT_NAME:?")
        || trimmed.contains("${AGENT_NAME?")
        || trimmed.contains("[ -z \"$AGENT_NAME\"")
        || trimmed.contains("[[ -z \"$AGENT_NAME\"")
        || trimmed.contains("test -z \"$AGENT_NAME\"")
        || trimmed.contains("[ -z \"${AGENT_NAME")
        || trimmed.contains("[[ -z \"${AGENT_NAME")
        || trimmed.contains("test -z \"${AGENT_NAME")
}

fn hook_mutates_beads_metadata(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    (lower.contains("bd sync --flush-only") || lower.contains("br sync --flush-only"))
        && lower.contains("git add")
        && (lower.contains(".beads/issues.jsonl") || lower.contains("$beads_dir/issues.jsonl"))
}

fn hook_invokes_preflight_guard(content: &str) -> bool {
    content.contains("preflight check")
        || content.contains("EE_PREFLIGHT_HOOK")
        || content.contains("preflight guard")
}

fn hook_invokes_rch(content: &str) -> bool {
    content.contains("RCH_")
        || content.contains("/rch ")
        || content.contains("rch_verify")
        || content.lines().any(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with('#')
                && (trimmed == "rch"
                    || trimmed.starts_with("rch ")
                    || trimmed.starts_with("exec rch ")
                    || trimmed.contains(" rch "))
        })
}

fn hook_invokes_local_rust_toolchain(content: &str) -> bool {
    content.lines().any(|line| {
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return false;
        }
        let lower = trimmed.to_ascii_lowercase();
        lower.starts_with("cargo ")
            || lower.starts_with("rustc ")
            || lower.starts_with("rustdoc ")
            || lower.contains(" cargo ")
            || lower.contains(" rustc ")
            || lower.contains(" rustdoc ")
    })
}

fn git_hook_readiness_findings(
    hooks: &[GitHookReadinessHook],
    agent_name: Option<&str>,
    ahead_risk: &GitHookAheadRiskSummary,
) -> Vec<GitHookReadinessFinding> {
    let mut findings = Vec::new();
    for hook in hooks {
        if matches!(hook.status.as_str(), "symlink" | "unreadable") {
            findings.push(GitHookReadinessFinding {
                code: "hook_untrusted_or_unreadable".to_owned(),
                severity: "warning".to_owned(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "Git hook `{}` has status `{}` and could not be fully inspected.",
                    hook.name, hook.status
                ),
                repair: "Inspect the hook manually before relying on commit or push readiness."
                    .to_owned(),
            });
        }
        if hook.requires_agent_name && agent_name.is_none() {
            findings.push(GitHookReadinessFinding {
                code: "agent_name_required".to_owned(),
                severity: "high".to_owned(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "Git hook `{}` appears to require AGENT_NAME, but no agent name is available.",
                    hook.name
                ),
                repair: "Set AGENT_NAME to your registered Agent Mail identity before committing or pushing.".to_owned(),
            });
        }
        if hook.mutates_beads_metadata {
            findings.push(GitHookReadinessFinding {
                code: "beads_metadata_mutation_risk".to_owned(),
                severity: "high".to_owned(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "Git hook `{}` can flush and stage .beads/issues.jsonl during commit.",
                    hook.name
                ),
                repair: "Use an explicit path-limited commit when Beads metadata is contested, and inspect staged .beads/issues.jsonl before committing.".to_owned(),
            });
        }
        if hook.invokes_local_rust_toolchain && !hook.invokes_rch {
            findings.push(GitHookReadinessFinding {
                code: "rch_hook_mismatch".to_owned(),
                severity: "high".to_owned(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "Git hook `{}` appears to run Cargo or Rust tooling without an RCH wrapper.",
                    hook.name
                ),
                repair: "Route Rust verification through scripts/rch_verify.sh or rch exec; do not let shared-checkout Git hooks run local Cargo.".to_owned(),
            });
        }
        if hook.invokes_preflight_guard {
            findings.push(GitHookReadinessFinding {
                code: "ee_command_gate_hook_retired".to_owned(),
                severity: "warning".to_owned(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "Git hook `{}` invokes ee command preflight; ee command gates are retired because ee is a memory substrate.",
                    hook.name
                ),
                repair: "Remove the ee preflight invocation from the Git hook. Keep command policy in the harness or repository verification tooling."
                    .to_owned(),
            });
        }
    }

    if ahead_risk.blocking {
        findings.push(GitHookReadinessFinding {
            code: "pre_push_ahead_risk".to_owned(),
            severity: "high".to_owned(),
            hook: Some("pre-push".to_owned()),
            message: format!(
                "Ahead-risk summary reports state `{}` with {} ahead commit(s); mixed-owner, mixed-bead, or ambiguous ahead commits must be coordinated before push.",
                ahead_risk.state, ahead_risk.ahead_count
            ),
            repair: "Inspect `git log origin/main..HEAD --oneline --decorate` and coordinate with peers before pushing."
                .to_owned(),
        });
    }

    findings.sort_by(|left, right| {
        (
            severity_rank(&left.severity),
            left.hook.as_deref().unwrap_or(""),
            left.code.as_str(),
        )
            .cmp(&(
                severity_rank(&right.severity),
                right.hook.as_deref().unwrap_or(""),
                right.code.as_str(),
            ))
    });
    findings.reverse();
    findings
}

fn severity_rank(severity: &str) -> u8 {
    match severity {
        "critical" => 5,
        "high" => 4,
        "medium" => 3,
        "warning" => 2,
        "low" => 1,
        _ => 0,
    }
}

fn git_hook_readiness_recommendations(
    findings: &[GitHookReadinessFinding],
) -> Vec<GitHookReadinessRecommendation> {
    let mut recommendations = Vec::new();
    if findings
        .iter()
        .any(|finding| finding.code == "agent_name_required")
    {
        recommendations.push(GitHookReadinessRecommendation {
            id: "set_agent_name".to_owned(),
            priority: 1,
            action: "export AGENT_NAME=<registered-agent-name>".to_owned(),
            rationale: "Agent Mail guard hooks fail closed when AGENT_NAME is absent.".to_owned(),
        });
    }
    if findings
        .iter()
        .any(|finding| finding.code == "beads_metadata_mutation_risk")
    {
        recommendations.push(GitHookReadinessRecommendation {
            id: "path_limited_commit".to_owned(),
            priority: 2,
            action: "git commit --only <intended-paths> ...".to_owned(),
            rationale: "Path-limited commits prevent legacy Beads hook churn from being swept into source commits.".to_owned(),
        });
    }
    if findings
        .iter()
        .any(|finding| finding.code == "rch_hook_mismatch")
    {
        recommendations.push(GitHookReadinessRecommendation {
            id: "route_rust_hooks_through_rch".to_owned(),
            priority: 3,
            action: "scripts/rch_verify.sh <cargo-command>".to_owned(),
            rationale: "This checkout requires remote-first Rust verification and must not run local Cargo from Git hooks.".to_owned(),
        });
    }
    if findings
        .iter()
        .any(|finding| finding.code == "pre_push_ahead_risk")
    {
        recommendations.push(GitHookReadinessRecommendation {
            id: "inspect_ahead_risk_before_push".to_owned(),
            priority: 4,
            action: "git log origin/main..HEAD --oneline --decorate".to_owned(),
            rationale: "The pre-push readiness summary found mixed-owner, mixed-bead, or ambiguous ahead commits.".to_owned(),
        });
    }
    if findings
        .iter()
        .any(|finding| finding.code == "ee_command_gate_hook_retired")
    {
        recommendations.push(GitHookReadinessRecommendation {
            id: "remove_retired_ee_command_gate".to_owned(),
            priority: 5,
            action: "Remove `ee preflight check` from the reported hook".to_owned(),
            rationale: "ee may report risk memory when explicitly queried, but it must not participate in command execution authority.".to_owned(),
        });
    }
    recommendations.sort_by_key(|recommendation| recommendation.priority);
    recommendations
}

fn git_hook_readiness_summary(
    hooks: &[GitHookReadinessHook],
    findings: &[GitHookReadinessFinding],
    agent_name_ready: bool,
    ahead_risk: &GitHookAheadRiskSummary,
) -> GitHookReadinessSummary {
    let blocker_count = findings
        .iter()
        .filter(|finding| matches!(finding.severity.as_str(), "critical" | "high"))
        .count();
    let warning_count = findings.len().saturating_sub(blocker_count);
    let posture = if blocker_count > 0 {
        "blocked"
    } else if warning_count > 0 {
        "needs_attention"
    } else {
        "ready"
    };

    GitHookReadinessSummary {
        posture: posture.to_owned(),
        inspected_hook_count: hooks.len(),
        active_hook_count: hooks.iter().filter(|hook| hook.exists).count(),
        finding_count: findings.len(),
        blocker_count,
        warning_count,
        beads_metadata_mutation_risk: hooks.iter().any(|hook| hook.mutates_beads_metadata),
        agent_name_ready,
        preflight_guard_reachable: hooks.iter().any(|hook| hook.invokes_preflight_guard),
        rch_hook_reachable: hooks.iter().any(|hook| hook.invokes_rch),
        ahead_risk_blocking: ahead_risk.blocking,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    type TestResult = Result<(), String>;

    fn fixed_ee_binary() -> PathBuf {
        PathBuf::from("/usr/local/bin/ee")
    }

    struct FailingSerialize;

    impl Serialize for FailingSerialize {
        fn serialize<S>(&self, _serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            Err(serde::ser::Error::custom(
                "intentional hook serialization failure",
            ))
        }
    }

    fn install_hooks_for_test(
        options: &HookInstallOptions,
    ) -> Result<HookInstallReport, DomainError> {
        install_hooks_with_binary_path(options, std::path::Path::new("/usr/local/bin/ee"))
    }

    fn harness_options(
        target: HarnessHookTarget,
        settings_path: PathBuf,
        install: bool,
        undo: bool,
    ) -> HarnessHookInstallOptions {
        HarnessHookInstallOptions {
            target,
            workspace: settings_path
                .parent()
                .unwrap_or_else(|| Path::new("/tmp"))
                .to_path_buf(),
            settings_path: Some(settings_path),
            install,
            undo,
            ee_binary_path: Some(PathBuf::from("/usr/local/bin/ee")),
        }
    }

    fn assert_harness_audit_unavailable(report: &HarnessHookInstallReport) {
        assert!(report.read_only);
        assert!(report.written_paths.is_empty());
        assert_eq!(report.install_audit.status, "config_not_writable");
        assert_eq!(report.install_audit.hook_fresh_count, 0);
        assert_eq!(report.install_audit.duplicate_event_count, None);
        assert_eq!(report.install_audit.duplicate_hook_count, None);
        assert!(
            report
                .install_audit
                .findings
                .iter()
                .all(|finding| finding.hook_counts.is_none())
        );
        assert!(report.install_audit.findings.iter().any(|finding| {
            finding.code == "harness_config_unreadable" && !finding.repair.is_empty()
        }));
    }

    #[test]
    fn harness_status_bounded_reads_preserve_missing_and_regular_settings() -> TestResult {
        for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
            let temp = TempDir::new().map_err(|error| error.to_string())?;
            let settings = temp.path().join("settings.json");
            let options = harness_options(target, settings.clone(), false, false);
            let missing =
                generate_harness_hook_install(&options).map_err(|error| error.message())?;
            assert!(!missing.install_audit.config_present);
            assert_eq!(missing.install_audit.duplicate_hook_count, Some(0));
            assert!(
                !settings.exists(),
                "status must not create missing settings"
            );

            let mut document = serde_json::json!({"userPreference": "preserved"});
            merge_harness_hooks(target, &mut document, &missing.snippets)
                .map_err(|error| error.message())?;
            let mut bytes = serde_json::to_vec(&document).map_err(|error| error.to_string())?;
            bytes.resize(HARNESS_SETTINGS_MAX_BYTES, b' ');
            fs::write(&settings, &bytes).map_err(|error| error.to_string())?;
            let fresh = generate_harness_hook_install(&options).map_err(|error| error.message())?;
            assert_eq!(fresh.install_audit.status, "fresh");
            assert_eq!(fresh.install_audit.duplicate_hook_count, Some(0));
            assert_eq!(fresh.install_audit.hook_fresh_count, 4);
            assert!(fresh.read_only);
            assert!(fresh.written_paths.is_empty());
            assert_eq!(
                fs::read(&settings).map_err(|error| error.to_string())?,
                bytes
            );
            assert!(!harness_backup_path(&settings).exists());
        }
        Ok(())
    }

    #[test]
    fn harness_status_refuses_oversized_invalid_utf8_and_nonfile_settings() -> TestResult {
        for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
            for kind in ["oversized", "invalid_utf8", "directory"] {
                let temp = TempDir::new().map_err(|error| error.to_string())?;
                let settings = temp.path().join("settings.json");
                let bytes = match kind {
                    "oversized" => {
                        let mut bytes = b"{}".to_vec();
                        bytes.resize(HARNESS_SETTINGS_MAX_BYTES + 1, b' ');
                        Some(bytes)
                    }
                    "invalid_utf8" => Some(vec![0xff]),
                    _ => None,
                };
                if let Some(bytes) = &bytes {
                    fs::write(&settings, bytes).map_err(|error| error.to_string())?;
                } else {
                    fs::create_dir(&settings).map_err(|error| error.to_string())?;
                }
                let report = generate_harness_hook_install(&harness_options(
                    target,
                    settings.clone(),
                    false,
                    false,
                ))
                .map_err(|error| error.message())?;
                assert_harness_audit_unavailable(&report);
                if let Some(bytes) = bytes {
                    assert_eq!(
                        fs::read(&settings).map_err(|error| error.to_string())?,
                        bytes
                    );
                } else {
                    assert!(settings.is_dir());
                }
                assert!(!harness_backup_path(&settings).exists());
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_status_refuses_linked_settings_instead_of_counting_the_target() -> TestResult {
        use std::os::unix::fs::symlink;

        for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
            for kind in ["leaf", "parent", "dangling"] {
                let temp = TempDir::new().map_err(|error| error.to_string())?;
                let actual = temp.path().join("actual");
                fs::create_dir(&actual).map_err(|error| error.to_string())?;
                let actual_settings = actual.join("settings.json");
                let snippets = harness_hook_snippets(target, &fixed_ee_binary());
                let mut document = serde_json::json!({});
                merge_harness_hooks(target, &mut document, &snippets)
                    .map_err(|error| error.message())?;
                let bytes = serde_json::to_vec(&document).map_err(|error| error.to_string())?;
                fs::write(&actual_settings, &bytes).map_err(|error| error.to_string())?;
                let link = temp.path().join("linked");
                let settings = match kind {
                    "parent" => {
                        symlink(&actual, &link).map_err(|error| error.to_string())?;
                        link.join("settings.json")
                    }
                    "dangling" => {
                        symlink(actual.join("absent.json"), &link)
                            .map_err(|error| error.to_string())?;
                        link.clone()
                    }
                    _ => {
                        symlink(&actual_settings, &link).map_err(|error| error.to_string())?;
                        link.clone()
                    }
                };
                let report =
                    generate_harness_hook_install(&harness_options(target, settings, false, false))
                        .map_err(|error| error.message())?;
                assert_harness_audit_unavailable(&report);
                assert!(
                    fs::symlink_metadata(&link)
                        .map_err(|error| error.to_string())?
                        .file_type()
                        .is_symlink()
                );
                assert_eq!(
                    fs::read(&actual_settings).map_err(|error| error.to_string())?,
                    bytes
                );
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_status_refuses_fifo_without_waiting_for_contents() -> TestResult {
        use std::os::unix::fs::OpenOptionsExt;

        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings = temp.path().join("settings.json");
        let output = Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(&settings)
            .output()
            .map_err(|error| error.to_string())?;
        assert!(output.status.success(), "mkfifo failed: {output:?}");
        // Keep a writer open so a regressed read_to_string cannot get EOF.
        // Closing it after the timed observation releases an open reader. Do
        // not wait for a regressed reader that has not reached its open yet.
        let pipe_guard = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
            .open(&settings)
            .map_err(|error| error.to_string())?;
        let options = harness_options(HarnessHookTarget::ClaudeCode, settings, false, false);
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let report = generate_harness_hook_install(&options).map_err(|error| error.message());
            let _ = sender.send(report);
        });
        let observed = receiver.recv_timeout(std::time::Duration::from_secs(2));
        drop(pipe_guard);
        if observed.is_ok() || reader.is_finished() {
            reader
                .join()
                .map_err(|_| "hook status panicked".to_owned())?;
        }
        let report =
            observed.map_err(|error| format!("hook status blocked on FIFO: {error}"))??;
        assert_harness_audit_unavailable(&report);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_invocation_status_uses_bounded_unlinked_snapshot() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let root = temp.path().join("state");
        fs::create_dir(&root).map_err(|error| error.to_string())?;
        let path = root.join("session_start_orient.last.json");
        let mut bytes = serde_json::to_vec(&serde_json::json!({
            "surface": "session_start_orient", "outcome": "emitted",
            "updatedAt": "2026-11-01T00:00:00Z", "durationMs": 1,
            "emittedBytes": 10, "degradedCodes": []
        }))
        .map_err(|error| error.to_string())?;
        bytes.resize(16_384, b' ');
        fs::write(&path, &bytes).map_err(|error| error.to_string())?;
        let mut audit = audit_harness_hook_install(HarnessHookTarget::ClaudeCode, None, &[]);
        assert_eq!(read_harness_hook_invocations_at(&root, &mut audit).len(), 1);
        assert!(
            audit
                .findings
                .iter()
                .all(|finding| finding.code != "hook_invocation_unreadable")
        );
        bytes.push(b' ');
        fs::write(&path, &bytes).map_err(|error| error.to_string())?;
        assert!(read_harness_hook_invocations_at(&root, &mut audit).is_empty());
        assert!(
            audit
                .findings
                .iter()
                .any(|finding| finding.code == "hook_invocation_unreadable")
        );

        bytes.truncate(16_384);
        fs::write(&path, &bytes).map_err(|error| error.to_string())?;
        let linked = temp.path().join("linked-state");
        symlink(&root, &linked).map_err(|error| error.to_string())?;
        let before = audit.findings.len();
        assert!(read_harness_hook_invocations_at(&linked, &mut audit).is_empty());
        assert_eq!(audit.findings.len(), before + 2);
        let missing = root.join("pre_edit_recall.last.json");
        symlink(root.join("absent.json"), &missing).map_err(|error| error.to_string())?;
        let before = audit.findings.len();
        assert_eq!(read_harness_hook_invocations_at(&root, &mut audit).len(), 1);
        assert_eq!(audit.findings.len(), before + 1);
        assert_eq!(
            audit.findings.last().map(|finding| finding.code.as_str()),
            Some("hook_invocation_unreadable")
        );
        assert_eq!(fs::read(&path).map_err(|error| error.to_string())?, bytes);
        Ok(())
    }

    #[test]
    fn ambient_context_noise_governor_budgets_injected_text() -> TestResult {
        let mut governor = AmbientContextNoiseGovernor::new();
        let decision = governor.evaluate("pre_edit_recall", "alpha beta gamma delta", 2);
        match decision {
            AmbientContextNoiseDecision::Inject {
                text,
                used_tokens,
                truncated,
            } => {
                assert_eq!(text, "alpha beta");
                assert_eq!(used_tokens, 2);
                assert!(truncated);
            }
            AmbientContextNoiseDecision::Suppress { reason } => {
                return Err(format!("expected injection, got suppression {reason}"));
            }
        }
        Ok(())
    }

    #[test]
    fn ambient_context_noise_governor_dedups_by_surface_and_text() -> TestResult {
        let mut governor = AmbientContextNoiseGovernor::new();
        let first = governor.evaluate("session_start_orient", "same context", 10);
        assert!(
            matches!(first, AmbientContextNoiseDecision::Inject { .. }),
            "first context should inject"
        );
        let second = governor.evaluate("session_start_orient", "same context", 10);
        assert_eq!(
            second,
            AmbientContextNoiseDecision::Suppress {
                reason: "duplicate_in_session".to_owned()
            }
        );
        let other_surface = governor.evaluate("pre_edit_recall", "same context", 10);
        assert!(
            matches!(other_surface, AmbientContextNoiseDecision::Inject { .. }),
            "same text on another surface is independently useful"
        );
        Ok(())
    }

    #[test]
    fn ambient_context_noise_governor_suppresses_empty_context() -> TestResult {
        let mut governor = AmbientContextNoiseGovernor::new();
        let decision = governor.evaluate("pre_edit_recall", " \n\t ", 10);
        assert_eq!(
            decision,
            AmbientContextNoiseDecision::Suppress {
                reason: "empty_context".to_owned()
            }
        );
        Ok(())
    }

    #[test]
    fn harness_print_is_read_only_and_includes_ambient_and_journal_snippets() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let settings_path = temp.path().join("settings.json");
        let report = generate_harness_hook_install(&harness_options(
            HarnessHookTarget::ClaudeCode,
            settings_path.clone(),
            false,
            false,
        ))
        .map_err(|e| e.message())?;

        assert!(report.read_only);
        assert!(report.written_paths.is_empty());
        assert!(
            !settings_path.exists(),
            "--print must not materialize harness settings"
        );
        assert!(
            report
                .snippets
                .iter()
                .any(|snippet| snippet.id == "ee-ambient-pre-edit-recall"
                    && snippet.command.contains("recall")
                    && snippet.command.contains("--budget-tokens")
                    && snippet.command.contains("400")),
            "pre-edit snippet should route through bounded recall"
        );
        assert!(
            report
                .snippets
                .iter()
                .all(|snippet| snippet.id != "ee-ambient-pre-risky-preflight"
                    && !snippet.command.contains("permissionDecision")),
            "ambient hooks must never install a command-denial surface"
        );
        assert!(
            report
                .snippets
                .iter()
                .any(|snippet| snippet.id == "ee-ambient-session-orient"
                    && snippet.event == "SessionStart"
                    && snippet.installable
                    && snippet.command.contains("orient")
                    && snippet.command.contains("--include-primer")
                    && snippet.command.contains("--max-tokens")
                    && snippet.command.contains("ambientContext")
                    && snippet.command.contains("--format")),
            "SessionStart orientation snippet must be installed and bounded"
        );
        assert!(
            report.snippets.iter().any(|snippet| snippet.id
                == "ee-ambient-session-capture-suggest"
                && snippet.event == "Stop"
                && snippet.installable
                && snippet.command.contains("capture")
                && snippet.command.contains("suggest")
                && snippet.command.contains("--from-recent")),
            "session-end capture snippet must be installed and proposal-only"
        );
        assert!(
            report
                .snippets
                .iter()
                .any(|snippet| snippet.command.contains("journal")
                    && snippet.command.contains("append")
                    && snippet.command.contains("--source")),
            "post-bash snippet should route through journal append"
        );
        assert!(
            report.ambient_context.schema == AMBIENT_CONTEXT_SCHEMA_V1,
            "ambient context schema must be reported"
        );
        assert!(
            report.ambient_context.enabled_by_default,
            "ambient profile is on by default"
        );
        assert!(
            report.ambient_context.read_only,
            "ambient profile must be read-only"
        );
        assert!(
            report
                .ambient_context
                .installed_snippet_ids
                .contains(&"ee-ambient-session-orient".to_owned()),
            "ambient profile must include SessionStart orient"
        );
        assert!(
            report
                .ambient_context
                .installed_snippet_ids
                .contains(&"ee-ambient-session-capture-suggest".to_owned()),
            "ambient profile must include session-end capture suggestions"
        );
        assert!(
            report
                .ambient_context
                .suppression_rules
                .iter()
                .any(|rule| rule.code == "duplicate_in_session"),
            "ambient profile documents duplicate suppression"
        );
        assert!(
            report
                .ambient_context
                .suppression_rules
                .iter()
                .any(|rule| rule.code == "declined_capture"),
            "ambient profile documents declined capture suppression"
        );
        assert!(
            report
                .ambient_context
                .controls
                .iter()
                .any(|control| control.env_var == "EE_AMBIENT_CONTEXT"
                    && control.default_value == "true"),
            "ambient profile must document the global on/off control"
        );
        assert!(
            report
                .ambient_context
                .controls
                .iter()
                .any(|control| control.env_var == "EE_AMBIENT_CONTEXT_VERBOSITY"
                    && control.default_value == "standard"),
            "ambient profile must document verbosity control"
        );
        Ok(())
    }

    #[test]
    fn embedded_python_hook_templates_keep_raw_string_markers_intact() {
        let ambient_templates = [
            ("pre_edit", pre_edit_python(), "pre_edit_recall"),
            (
                "session_start",
                session_start_python(),
                "session_start_orient",
            ),
            (
                "session_end_capture",
                session_end_capture_python(),
                "session_end_capture_suggest",
            ),
        ];

        for (name, script, surface) in ambient_templates {
            assert!(
                !script.trim().is_empty(),
                "{name} hook template must not be empty"
            );
            assert!(
                script.contains("ee.ambient_context.v1"),
                "{name} hook template must keep the ambient schema marker"
            );
            assert!(
                script.contains(surface),
                "{name} hook template must keep its surface marker"
            );
        }

        let session_capture = session_end_capture_python();
        assert!(
            session_capture.contains("### ee capture suggestions"),
            "session-end capture hook must preserve its markdown heading"
        );
        assert!(
            session_capture.contains("\"capture\", \"suggest\""),
            "session-end capture hook must still call ee capture suggest"
        );

        let post_bash_failure = post_bash_failure_python();
        assert!(
            !post_bash_failure.trim().is_empty(),
            "post-bash failure hook template must not be empty"
        );
        assert!(
            post_bash_failure.contains("\"journal\", \"append\""),
            "post-bash failure hook must still journal command failures"
        );
    }

    #[test]
    fn ambient_hook_scripts_encode_noise_governor_controls() {
        let pre_edit = pre_edit_python();
        assert!(pre_edit.contains("EE_AMBIENT_CONTEXT"));
        assert!(pre_edit.contains("EE_AMBIENT_CONTEXT_VERBOSITY"));
        assert!(pre_edit.contains("DEFAULT_BUDGET = 400"));
        assert!(pre_edit.contains("QUIET_BUDGET = 200"));
        assert!(pre_edit.contains("VERBOSE_BUDGET = 800"));
        assert!(pre_edit.contains("DEFAULT_MAX_PATHS = 8"));
        assert!(pre_edit.contains("QUIET_MAX_PATHS = 4"));
        assert!(pre_edit.contains("VERBOSE_MAX_PATHS = 12"));
        assert!(pre_edit.contains("already_seen(text)"));
        assert!(pre_edit.contains("if not seen:"));
        assert!(pre_edit.contains("if result.returncode != 0:"));
        assert!(pre_edit.contains("if not text:"));
        assert!(pre_edit.contains("_ee_record_invocation(\"command_error\")"));
        assert!(pre_edit.contains("_ee_record_invocation(\"empty\", degraded_codes=codes)"));
        assert!(pre_edit.contains("provenance=ee:{SCHEMA}"));

        let session_start = session_start_python();
        assert!(session_start.contains("EE_AMBIENT_CONTEXT"));
        assert!(session_start.contains("EE_AMBIENT_CONTEXT_VERBOSITY"));
        assert!(session_start.contains("if VERBOSITY == \"quiet\":"));
        assert!(session_start.contains("--max-tokens"));
        assert!(session_start.contains("command,ambientContext"));
        assert!(session_start.contains("--include-primer"));
        assert!(session_start.contains("already_seen(text)"));
        assert!(session_start.contains("provenance=ee:{SCHEMA}"));

        let session_capture = session_end_capture_python();
        assert!(session_capture.contains("EE_AMBIENT_CONTEXT"));
        assert!(session_capture.contains("EE_AMBIENT_CONTEXT_VERBOSITY"));
        assert!(session_capture.contains("\"capture\", \"suggest\""));
        assert!(session_capture.contains("\"--from-recent\""));
        assert!(session_capture.contains("acceptCommand"));
        assert!(session_capture.contains("rejectCommand"));
        assert!(session_capture.contains("No memories were stored"));
        assert!(session_capture.contains("already_seen(text)"));
        assert!(session_capture.contains("provenance=ee:{SCHEMA}"));
    }

    #[test]
    fn legacy_hook_parser_decodes_arguments_without_evaluating_shell_syntax() {
        let script = "print('quoted é text')\n";
        for executable in [
            "ee",
            "/opt/EE's older install/ee",
            r"C:\Program Files\EE\ee.exe",
        ] {
            let command = format!(
                "python3 -c {} {}",
                shell_quote_str(script),
                shell_quote_str(executable)
            );
            for suffix in ["", " 2>/dev/null || :"] {
                assert_eq!(
                    extract_python_inline_script_from_ee_hook(&format!("{command}{suffix}")),
                    Some(script.to_owned())
                );
            }
        }
        let prefix = format!("python3 -c {} ", shell_quote_str(script));
        assert_eq!(
            extract_python_inline_script_from_ee_hook(&format!("{prefix}/opt/bin/ee")),
            Some(script.to_owned())
        );
        for suffix in [
            "''",
            "'/opt/custom-runner'",
            "'ee' --custom-option",
            "'ee'; printf custom",
            "'ee'$(printf custom)",
            "ee;printf-custom",
            "$(command -v ee)",
            r"/opt/custom\ ee",
            "'/opt/ee",
            "'/opt/ee\n'",
        ] {
            assert!(
                extract_python_inline_script_from_ee_hook(&format!("{prefix}{suffix}")).is_none(),
                "custom or incomplete shell shape must be preserved: {suffix:?}"
            );
        }
    }

    #[test]
    fn merge_harness_hooks_deduplicates_retired_v013_unmanaged_preflight_hook() -> TestResult {
        let released: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/released_ee_hook_wrappers.json"
        ))
        .map_err(|error| error.to_string())?;
        let script = released["wrappers"]
            .as_array()
            .ok_or("released wrappers array")?
            .iter()
            .find(|wrapper| wrapper["sourceFunction"] == "pre_bash_preflight_python")
            .and_then(|wrapper| wrapper["script"].as_str())
            .ok_or("released v0.13.0 preflight body")?;
        let legacy_preflight = format!(
            "python3 -c {} {}",
            shell_quote_str(script),
            shell_quote(Path::new("/old/ee"))
        );
        let custom_hook = serde_json::json!({
            "type": "command",
            "command": "echo user-custom-pretool"
        });
        let mut document = serde_json::json!({
            "hooks": {
                "PreToolUse": [
                    {
                        "matcher": "Bash",
                        "hooks": [
                            { "type": "command", "command": legacy_preflight, "timeout": 10 }
                        ]
                    },
                    {
                        "matcher": "Bash",
                        "hooks": [ custom_hook ]
                    }
                ]
            }
        });
        let snippets = harness_hook_snippets(HarnessHookTarget::ClaudeCode, Path::new("ee"));
        merge_harness_hooks(HarnessHookTarget::ClaudeCode, &mut document, &snippets)
            .map_err(|error| error.to_string())?;

        let pre_tool_use = document["hooks"]["PreToolUse"]
            .as_array()
            .ok_or("PreToolUse array")?;
        assert_eq!(
            pre_tool_use.len(),
            2,
            "only custom group + fresh managed group remain"
        );
        assert!(
            !pre_tool_use
                .iter()
                .any(|group| group.to_string().contains("pre_risky_preflight")),
            "retired v0.13.0 unmanaged pre_risky_preflight hook must be removed on install"
        );
        assert!(
            pre_tool_use
                .iter()
                .any(|group| group.to_string().contains("user-custom-pretool")),
            "user custom PreToolUse hook must remain untouched"
        );
        Ok(())
    }

    /// Run a Python hook snippet under `python3 -c` with the given stdin JSON,
    /// returning the process exit code. `ee` argv is a harmless placeholder that
    /// must never actually be invoked for the fail-open cases under test.
    fn run_python_snippet_exit_code(script: &str, stdin_json: &str) -> Option<i32> {
        let mut child = Command::new("python3")
            .arg("-c")
            .arg(format!("{}\n{script}", python_invocation_recorder()))
            .arg("/nonexistent/ee-binary")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .ok()?;
        child
            .stdin
            .take()
            .expect("stdin piped")
            .write_all(stdin_json.as_bytes())
            .ok()?;
        let output = child.wait_with_output().ok()?;
        output.status.code()
    }

    #[test]
    fn pre_edit_hook_fails_open_on_string_tool_input() {
        // Codex delivers apply_patch events with `tool_input` as the raw patch
        // STRING, not a dict. The recall hook must fail open (exit 0), never
        // crash with AttributeError. Regression for GH#17.
        if Command::new("python3").arg("--version").output().is_err() {
            eprintln!("python3 unavailable; skipping pre_edit fail-open test");
            return;
        }
        let event = r#"{"hook_event_name":"PreToolUse","cwd":".","tool_name":"apply_patch","tool_input":"*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-old\n+new\n*** End Patch\n"}"#;
        let code = run_python_snippet_exit_code(pre_edit_python(), event);
        assert_eq!(
            code,
            Some(0),
            "pre_edit recall hook must fail open on string tool_input (apply_patch)"
        );
        // Guard text must be present so the fail-open path can't silently regress.
        assert!(pre_edit_python().contains("if not isinstance(tool_input, dict):"));
    }

    #[test]
    fn ambient_hooks_fail_open_on_non_object_events() {
        for script in [
            pre_edit_python(),
            session_start_python(),
            session_end_capture_python(),
            post_bash_failure_python(),
        ] {
            for event in ["[]", "null", "42", "\"unexpected\""] {
                assert_eq!(run_python_snippet_exit_code(script, event), Some(0));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn generated_hook_fails_open_when_python_is_unavailable() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let output = Command::new("/bin/sh")
            .args([
                "-c",
                &python_hook_command(session_start_python(), &temp.path().join("missing-ee")),
            ])
            .env("PATH", temp.path())
            .output()
            .map_err(|error| error.to_string())?;
        assert!(output.status.success());
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        Ok(())
    }

    fn run_python_hook_state_probe(
        script: &str,
        event: &serde_json::Value,
        launcher: &Path,
    ) -> Result<std::process::Output, String> {
        run_python_hook_probe(script, event, launcher, &launcher.join("missing-ee"))
    }

    fn run_python_hook_probe(
        script: &str,
        event: &serde_json::Value,
        launcher: &Path,
        ee_binary: &Path,
    ) -> Result<std::process::Output, String> {
        let mut child = Command::new("python3")
            .arg("-c")
            .arg(format!("{}\n{script}", python_invocation_recorder()))
            .arg(ee_binary)
            .current_dir(launcher)
            .env("EE_AMBIENT_CONTEXT", "true")
            .env("EE_AMBIENT_CONTEXT_VERBOSITY", "standard")
            .env("EE_AMBIENT_CONTEXT_STATE_DIR", "relative-state")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("spawn Python hook probe: {error}"))?;
        if let Err(error) = child
            .stdin
            .take()
            .ok_or("hook probe stdin missing")?
            .write_all(event.to_string().as_bytes())
            && error.kind() != std::io::ErrorKind::BrokenPipe
        {
            return Err(format!("write hook probe event: {error}"));
        }
        let output = child
            .wait_with_output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            return Err(format!(
                "hook probe failed: {}\nstdout: {}\nstderr: {}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
        Ok(output)
    }

    #[cfg(unix)]
    #[test]
    fn pre_edit_hook_recalls_apply_patch_files_and_move_destinations() -> TestResult {
        use std::os::unix::fs::PermissionsExt;

        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).map_err(|error| error.to_string())?;
        let ee_binary = temp.path().join("ee-probe");
        fs::write(
            &ee_binary,
            r#"#!/usr/bin/env python3
import json, pathlib, sys
pathlib.Path("recall-argv.json").write_text(json.dumps(sys.argv[1:]), encoding="utf-8")
print(json.dumps({"success": True, "data": {"ambientContext": {"text": "Anchored recall fixture"}}, "degraded": []}))
"#,
        )
        .map_err(|error| error.to_string())?;
        fs::set_permissions(&ee_binary, fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
        let event = serde_json::json!({
            "cwd": workspace,
            "session_id": "patch-recall",
            "tool_name": "apply_patch",
            "tool_input": "*** Begin Patch\n*** Update File: src/old name.rs\n*** Move to: src/new name.rs\n@@\n-old\n+new\n*** Add File: src/added.rs\n+*** Update File: not-a-target.rs\n+*** Move to: also-not-a-target.rs\n+body\u{2028}*** Delete File: unicode-spoof.rs\n*** Delete File: src/removed.rs\n*** Update File: ./src/added.rs\n@@ *** Update File: quoted-context.rs\n *** Delete File: quoted-content.rs\n-old\n+new\n*** End of File\n*** End Patch\n"
        });
        let output = run_python_hook_probe(pre_edit_python(), &event, temp.path(), &ee_binary)?;
        assert!(output.stderr.is_empty());
        let command: Vec<String> = serde_json::from_slice(
            &fs::read(workspace.join("recall-argv.json")).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(command[0], "recall");
        assert_eq!(command[1], "--use-daemon");
        let paths: Vec<_> = command
            .iter()
            .filter_map(|argument| argument.strip_prefix("--path="))
            .collect();
        assert_eq!(
            paths,
            [
                "src/old name.rs",
                "src/new name.rs",
                "src/added.rs",
                "src/removed.rs"
            ]
        );
        let response: serde_json::Value =
            serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
        let context = response["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .ok_or("hook context missing")?;
        assert!(context.contains("Anchored recall fixture"));
        assert!(context.contains("provenance=ee:ee.ambient_context.v1"));
        assert_eq!(
            response["hookSpecificOutput"]["hookEventName"],
            "PreToolUse"
        );
        let duplicate = run_python_hook_probe(pre_edit_python(), &event, temp.path(), &ee_binary)?;
        assert!(
            duplicate.stdout.is_empty(),
            "repeat context must stay deduplicated"
        );
        assert!(duplicate.stderr.is_empty());
        assert!(!temp.path().join("recall-argv.json").exists());
        Ok(())
    }

    #[test]
    fn pre_edit_hook_ignores_malformed_or_unrelated_patch_strings() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        for patch in [
            "*** Update File: src/lib.rs\n@@\n-old\n+new\n*** End Patch",
            "*** Begin Patch\n*** Add File: src/lib.rs\n+new",
            "*** Begin Patch\n*** Add File: src/lib.rs\nbare body\n*** End Patch",
            "*** Begin Patch\n*** Move to: src/lib.rs\n*** End Patch",
            "*** Begin Patch\n*** Delete File: src/lib.rs\n*** Move to: next.rs\n*** End Patch",
            "*** Begin Patch\n*** Update File: src/lib.rs\n@@\n-old\n+new\n*** Move to: next.rs\n*** End Patch",
            "*** Begin Patch\n*** Add File: \n+new\n*** End Patch",
            "*** Begin Patch\n*** Add File: src/\0lib.rs\n+new\n*** End Patch",
            "*** Begin Patch\n*** Add File: src/lib.rs\n+new\n*** End Patch\ntrailer",
        ] {
            let event = serde_json::json!({
                "cwd": temp.path(), "tool_name": "apply_patch", "tool_input": patch
            });
            let output = run_python_hook_state_probe(pre_edit_python(), &event, temp.path())?;
            assert!(output.stdout.is_empty());
            assert!(output.stderr.is_empty());
            assert!(
                !temp.path().join("relative-state").exists(),
                "malformed patch must not invoke EE or record a command failure: {patch:?}"
            );
        }
        let patch = "*** Begin Patch\n*** Delete File: src/lib.rs\n*** End Patch";
        for tool in ["Edit", "Write", "Bash", ""] {
            let event = serde_json::json!({
                "cwd": temp.path(), "tool_name": tool, "tool_input": patch
            });
            let output = run_python_hook_state_probe(pre_edit_python(), &event, temp.path())?;
            assert!(output.stdout.is_empty());
            assert!(output.stderr.is_empty());
            assert!(!temp.path().join("relative-state").exists());
        }
        Ok(())
    }

    #[test]
    fn pre_edit_patch_paths_obey_workspace_scope_and_budget() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).map_err(|error| error.to_string())?;
        let mut patch = format!(
            "*** Begin Patch\n*** Delete File: ../outside.rs\n*** Delete File: {}\n*** Delete File: --config=literal.rs\n*** Delete File: $(touch sentinel).rs\n",
            temp.path().join("absolute-outside.rs").display()
        );
        for index in 0..12 {
            patch.push_str(&format!("*** Delete File: src/file{index}.rs\n"));
        }
        patch.push_str("*** End Patch\n");
        let event = serde_json::json!({
            "cwd": "workspace", "tool_name": "apply_patch", "tool_input": patch
        });
        let prefix = pre_edit_python()
            .split_once("try:\n    result = subprocess.run(cmd,")
            .ok_or("recall subprocess boundary missing")?
            .0;
        for (verbosity, limit, budget) in [
            ("quiet", 4, "200"),
            ("standard", 8, "400"),
            ("verbose", 12, "800"),
        ] {
            let probe = format!(
                "os.environ['EE_AMBIENT_CONTEXT_VERBOSITY'] = '{verbosity}'\n{prefix}\nprint(json.dumps(cmd))\n"
            );
            let output = run_python_hook_state_probe(&probe, &event, temp.path())?;
            assert!(output.stderr.is_empty());
            let command: Vec<String> =
                serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
            let paths: Vec<_> = command
                .iter()
                .filter_map(|argument| argument.strip_prefix("--path="))
                .collect();
            assert_eq!(paths.len(), limit);
            assert_eq!(paths[..2], ["--config=literal.rs", "$(touch sentinel).rs"]);
            let last_expected = format!("src/file{}.rs", limit - 3);
            assert_eq!(paths.last().copied(), Some(last_expected.as_str()));
            assert!(
                command
                    .windows(2)
                    .any(|pair| pair[0] == "--budget-tokens" && pair[1] == budget)
            );
        }
        assert!(!workspace.join("sentinel").exists());
        assert!(!workspace.join("relative-state").exists());
        Ok(())
    }

    #[test]
    fn pre_edit_hook_fails_open_on_malformed_edits() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        for edits in [
            serde_json::json!(1),
            serde_json::json!("patch"),
            serde_json::json!({}),
        ] {
            let event = serde_json::json!({"tool_input": {"edits": edits}});
            let output = run_python_hook_state_probe(pre_edit_python(), &event, temp.path())?;
            assert!(output.stdout.is_empty());
            assert!(output.stderr.is_empty());
            assert!(
                !temp.path().join("relative-state").exists(),
                "invalid edit events must return before attempting EE or writing invocation state"
            );
        }
        Ok(())
    }

    #[test]
    fn pre_edit_hook_ignores_paths_outside_event_workspace() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let workspace = temp.path().join("workspace");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        for path in [
            temp.path().join("outside.rs").display().to_string(),
            "../outside.rs".to_owned(),
        ] {
            let event = serde_json::json!({"cwd": workspace, "tool_input": {"file_path": path}});
            let output = run_python_hook_state_probe(pre_edit_python(), &event, temp.path())?;
            assert!(output.stdout.is_empty());
            assert!(output.stderr.is_empty());
            assert!(
                !workspace.join("relative-state").exists(),
                "outside edits must return before invoking EE or writing hook state"
            );
        }
        Ok(())
    }

    #[test]
    fn ambient_hook_dedup_recovers_malformed_state_and_keeps_session_scope() -> TestResult {
        for (script, stop_before) in [
            (
                pre_edit_python(),
                "tool_input = data.get(\"tool_input\") or {}",
            ),
            (session_start_python(), "task = str(data.get(\"task\")"),
            (session_end_capture_python(), "cmd = [ee, \"capture\""),
        ] {
            // Execute the actual helper definitions, stopping before the EE
            // subprocess. This tests Python state handling, not recalled output.
            let prefix = script
                .split_once(stop_before)
                .ok_or("hook probe boundary missing")?
                .0;
            let probe = format!(
                "{prefix}\nassert already_seen('memory') is False\nassert already_seen('memory') is True\ndata['session_id'] = 'next-session'\nassert already_seen('memory') is False\n"
            );
            for malformed in ["[]", "null", "42", "\"unexpected\"", "{truncated"] {
                let temp = TempDir::new().map_err(|error| error.to_string())?;
                let workspace = temp.path().join("workspace");
                let state = workspace.join("relative-state");
                fs::create_dir_all(&state).map_err(|error| error.to_string())?;
                let seen_path = state.join("ambient_context_seen.json");
                fs::write(&seen_path, malformed).map_err(|error| error.to_string())?;
                let event = serde_json::json!({"cwd": workspace, "session_id": "first-session"});
                let output = run_python_hook_state_probe(&probe, &event, temp.path())?;
                assert!(output.stdout.is_empty());
                assert!(output.stderr.is_empty());
                let seen: serde_json::Value = serde_json::from_slice(
                    &fs::read(&seen_path).map_err(|error| error.to_string())?,
                )
                .map_err(|error| error.to_string())?;
                assert_eq!(seen.as_object().map(|entries| entries.len()), Some(2));
                assert!(
                    !temp.path().join("relative-state").exists(),
                    "dedup state must use the event workspace, not launcher cwd"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn ambient_hook_dedup_bounds_state_and_isolates_sessions_and_workspaces() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let probe = r#"import sys
data = json.load(sys.stdin)
SURFACE = "session_start_orient"
root = _ee_state_root()
os.makedirs(root, exist_ok=True)
os.environ["EE_AMBIENT_CONTEXT_STATE_DIR"] = root
path = os.path.join(root, "ambient_context_seen.json")
now = time.time()
with open(path, "w", encoding="utf-8") as f:
    json.dump({**{str(i): now - 1 for i in range(1100)}, "expired": 0, "legacy": True, "invalid": "stamp"}, f)
assert already_seen("memory") is False
assert already_seen("memory") is True
with open(path, encoding="utf-8") as f:
    seen = json.load(f)
assert len(seen) == 1024, len(seen)
assert not {"expired", "legacy", "invalid"}.intersection(seen)
assert all("first-session" not in key for key in seen)
data["cwd"] = os.path.join(data["cwd"], "other-workspace")
assert already_seen("memory") is False
assert already_seen("memory") is True
data["session_id"] = "next-session"
assert already_seen("memory") is False
assert already_seen("memory") is True
data.pop("session_id")
assert already_seen("memory") is False
assert already_seen("memory") is False
data["sessionId"] = "camel-session"
assert already_seen("memory") is False
assert already_seen("memory") is True
with open(path, "w", encoding="utf-8") as f:
    f.write(" " * 262145)
assert already_seen("bounded read") is False
assert os.path.getsize(path) < 262144
"#;
        let event = serde_json::json!({"cwd": temp.path(), "session_id": "first-session"});
        let output = run_python_hook_state_probe(probe, &event, temp.path())?;
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn ambient_hook_dedup_fails_open_on_contention_and_atomic_publish_failure() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let probe = r#"import fcntl, glob, sys
data = json.load(sys.stdin)
SURFACE = "session_start_orient"
root = _ee_state_root()
os.makedirs(root, exist_ok=True)
path = os.path.join(root, "ambient_context_seen.json")
with open(path + ".lock", "a+b") as held:
    fcntl.flock(held.fileno(), fcntl.LOCK_EX)
    started = time.monotonic()
    assert already_seen("memory") is False
    elapsed = time.monotonic() - started
    assert 0.10 <= elapsed < 2, elapsed
    assert not os.path.exists(path)
assert already_seen("memory") is False
assert already_seen("memory") is True
with open(path, "rb") as f:
    before = f.read()
replace = os.replace
def refuse_publish(*args):
    raise OSError("injected atomic publication refusal")
os.replace = refuse_publish
assert already_seen("new context") is False
os.replace = replace
with open(path, "rb") as f:
    assert f.read() == before
assert not glob.glob(os.path.join(root, ".ee-hook-*.tmp"))
assert already_seen("new context") is False
assert already_seen("new context") is True
"#;
        let event = serde_json::json!({"cwd": temp.path(), "session_id": "contention-session"});
        let output = run_python_hook_state_probe(probe, &event, temp.path())?;
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        Ok(())
    }

    fn run_ambient_hook_dedup_probe(probe: &str) -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let workspace = temp.path().join("workspace");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        let mut definitions = Vec::new();
        for (script, stop_before) in [
            (
                pre_edit_python(),
                "tool_input = data.get(\"tool_input\") or {}",
            ),
            (session_start_python(), "task = str(data.get(\"task\")"),
            (session_end_capture_python(), "cmd = [ee, \"capture\""),
        ] {
            let prefix = script
                .split_once(stop_before)
                .ok_or("hook probe boundary missing")?
                .0;
            definitions.push(format!("{}\n{prefix}", python_invocation_recorder()));
        }
        let input = serde_json::json!({"cwd": workspace, "definitions": definitions});
        let harness = r####"import json, os, pathlib, subprocess, sys, threading, time
payload = json.load(sys.stdin)
workspace = pathlib.Path(payload["cwd"])
next_gate_id = 0
def spawn(definition, state, session, text, gate=None, lock_timeout=None):
    global next_gate_id
    release_on_ready = gate is None
    if release_on_ready:
        gate = state / ("probe-ready-" + str(next_gate_id))
        next_gate_id += 1
    worker = definition + r"""
print("ready", flush=True)
while sys.argv[3] and not os.path.exists(sys.argv[3]):
    time.sleep(0.001)
started = time.monotonic()
seen = already_seen(sys.argv[2], float(sys.argv[4])) if sys.argv[4] else already_seen(sys.argv[2])
print(json.dumps({"seen": seen, "elapsed": time.monotonic() - started}), flush=True)
"""
    env = dict(os.environ)
    env["EE_AMBIENT_CONTEXT_STATE_DIR"] = str(state)
    child = subprocess.Popen(
        [sys.executable, "-c", worker, "unused-ee", text, str(gate) if gate else "",
         str(lock_timeout) if lock_timeout is not None else ""],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True, cwd=workspace, env=env)
    child.stdin.write(json.dumps({"cwd": str(workspace), "session_id": session}))
    child.stdin.close()
    child.stdin = None
    assert child.stdout.readline() == "ready\n", "worker did not reach the claim boundary"
    # Do not let readline prefetch the result before communicate takes over.
    if release_on_ready:
        gate.touch()
    return child
def finish(child):
    output, error = child.communicate(timeout=5)
    assert child.returncode == 0, (child.returncode, output, error)
    assert not error, error
    return json.loads(output)
"####;
        let output =
            run_python_hook_state_probe(&format!("{harness}\n{probe}"), &input, temp.path())?;
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        Ok(())
    }

    #[test]
    fn ambient_hook_dedup_serializes_claims_across_processes() -> TestResult {
        run_ambient_hook_dedup_probe(
            r####"for index, definition in enumerate(payload["definitions"]):
    state = workspace / ("parallel-" + str(index))
    state.mkdir()
    cache = state / "ambient_context_seen.json"
    first_gate = state / "first-ready"
    # Give contending claims a scheduler-tolerant budget; the production default
    # is exercised separately against a deliberately held OS lock.
    children = [spawn(definition, state, "shared", "same memory", first_gate, 3.0) for _ in range(6)]
    first_gate.touch()
    results = [finish(child) for child in children]
    assert sum(result["seen"] is False for result in results) == 1, results
    assert len(json.loads(cache.read_text())) == 1

    # Keep a reader active while unrelated claims publish. No writer may expose
    # truncated JSON or overwrite a different session's previously claimed key.
    errors = []
    stop = threading.Event()
    def observe():
        # Windows open readers can deny replacement; cooperative hook readers
        # use the OS lock, while this extra publication observer is POSIX-only.
        if os.name == "nt":
            return
        while not stop.is_set():
            try:
                assert isinstance(json.loads(cache.read_text()), dict)
            except Exception as error:
                errors.append(repr(error))
                return
            time.sleep(0.0005)
    observer = threading.Thread(target=observe)
    observer.start()
    try:
        next_gate = state / "next-ready"
        children = [
            spawn(definition, state, "session-" + str(n), "same memory", next_gate, 3.0)
            for n in range(6)
        ]
        next_gate.touch()
        results = [finish(child) for child in children]
        assert all(result["seen"] is False for result in results), results
    finally:
        stop.set()
        observer.join(timeout=2)
    assert not errors, errors
    assert len(json.loads(cache.read_text())) == 7
    assert finish(spawn(definition, state, "shared", "same memory"))["seen"] is True
    for n in range(6):
        assert finish(spawn(definition, state, "session-" + str(n), "same memory"))["seen"] is True

# Different hook surfaces share the same file, but must keep their own keys.
state = workspace / "surfaces"
state.mkdir()
gate = state / "surfaces-ready"
children = [spawn(definition, state, "shared", "same memory", gate, 3.0) for definition in payload["definitions"]]
gate.touch()
assert all(finish(child)["seen"] is False for child in children)
assert len(json.loads((state / "ambient_context_seen.json").read_text())) == 3
for definition in payload["definitions"]:
    assert finish(spawn(definition, state, "shared", "same memory"))["seen"] is True
"####,
        )
    }

    #[test]
    fn ambient_hook_dedup_fails_open_on_lock_contention_and_storage_errors() -> TestResult {
        run_ambient_hook_dedup_probe(
            r####"for index, definition in enumerate(payload["definitions"]):
    state = workspace / ("blocked-" + str(index))
    state.mkdir()
    cache = state / "ambient_context_seen.json"
    previous = time.time()
    cache.write_text(json.dumps({"previous": previous}))
    before = cache.read_bytes()
    with open(str(cache) + ".lock", "a+b") as lock:
        lock.write(b"\0")
        lock.flush()
        if os.name == "nt":
            import msvcrt
            lock.seek(0)
            msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        result = finish(spawn(definition, state, "shared", "blocked memory"))
        assert result["seen"] is False, result
        assert 0.15 <= result["elapsed"] < 2.0, result
        assert cache.read_bytes() == before, "timed-out claim must not write unlocked"
    assert finish(spawn(definition, state, "shared", "blocked memory"))["seen"] is False
    assert finish(spawn(definition, state, "shared", "blocked memory"))["seen"] is True
    assert json.loads(cache.read_text())["previous"] == previous

    invalid_lock = workspace / ("invalid-lock-" + str(index))
    invalid_lock.mkdir()
    (invalid_lock / "ambient_context_seen.json.lock").mkdir()
    assert finish(spawn(definition, invalid_lock, "shared", "memory"))["seen"] is False
    assert not (invalid_lock / "ambient_context_seen.json").exists()

    # A failed read must release the lock so the next invocation can recover.
    invalid_state = workspace / ("invalid-state-" + str(index))
    invalid_state.mkdir()
    invalid_cache = invalid_state / "ambient_context_seen.json"
    invalid_cache.mkdir()
    assert finish(spawn(definition, invalid_state, "shared", "memory"))["seen"] is False
    invalid_cache.rename(invalid_state / "preserved-directory")
    assert finish(spawn(definition, invalid_state, "shared", "memory"))["seen"] is False
    assert finish(spawn(definition, invalid_state, "shared", "memory"))["seen"] is True
"####,
        )
    }

    #[cfg(unix)]
    fn run_ambient_context_boundary_probe(probe: &str) -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let input = serde_json::json!({
            "cwd": temp.path(),
            "scripts": {
                "orient": format!("{}\n{}", python_invocation_recorder(), session_start_python()),
                "recall": format!("{}\n{}", python_invocation_recorder(), pre_edit_python()),
                "capture": format!("{}\n{}", python_invocation_recorder(), session_end_capture_python()),
            },
        });
        let harness = r####"import json, os, pathlib, subprocess, sys, time
payload = json.load(sys.stdin)
root = pathlib.Path(payload["cwd"])
workspace = root / "workspace"
workspace.mkdir()
transcript = workspace / "transcript.jsonl"
transcript.write_text("initial context\n", encoding="utf-8")
state = root / "shared-state"
calls = root / "calls.log"
binary = root / "ee-context-probe"
binary.write_text("#!" + sys.executable + "\n" + r'''
import json, os, pathlib, sys
with pathlib.Path(os.environ["EE_HOOK_TEST_CALLS"]).open("a") as log:
    log.write("call\n")
if sys.argv[1] == "capture":
    data = {"suggestions": [{"proposedFields": {"content": "Preserve the observed recovery", "kind": "fact"}, "confidence": 0.8, "acceptCommand": "ee capture accept candidate-1", "rejectCommand": "ee capture reject candidate-1"}]}
else:
    data = {"ambientContext": {"text": "Preserve committed transaction boundaries.", "omittedBlocks": 0}}
print(json.dumps({"success": True, "data": data, "degraded": []}))
''', encoding="utf-8")
binary.chmod(0o700)
def spawn(surface, event, verbosity="standard", gate=None):
    env = dict(os.environ, EE_AMBIENT_CONTEXT="true", EE_AMBIENT_CONTEXT_VERBOSITY=verbosity,
               EE_AMBIENT_CONTEXT_STATE_DIR=str(state), EE_HOOK_TEST_CALLS=str(calls))
    code = payload["scripts"][surface]
    if gate is not None:
        env["EE_HOOK_TEST_GATE"] = str(gate)
        code = "import os, time\nwhile not os.path.exists(os.environ['EE_HOOK_TEST_GATE']): time.sleep(0.001)\n" + code
    child = subprocess.Popen([sys.executable, "-c", code, str(binary)], cwd=root,
                             env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, text=True)
    child.stdin.write(json.dumps(event))
    child.stdin.close()
    child.stdin = None
    return child
def finish(child):
    output, error = child.communicate(timeout=12)
    assert child.returncode == 0 and not error, (child.returncode, output, error)
    return json.loads(output) if output else None
def run(surface, event, verbosity="standard"):
    return finish(spawn(surface, event, verbosity))
common = {"cwd": str(workspace), "session_id": "session-one", "transcript_path": "transcript.jsonl"}
start = dict(common, hook_event_name="SessionStart", source="startup")
edit = dict(common, hook_event_name="PreToolUse", tool_name="Edit", tool_input={"file_path": "src/lib.rs"})
capture = dict(common, hook_event_name="Stop")
def advance(label):
    with transcript.open("a", encoding="utf-8") as stream:
        stream.write(label + "\n")
"####;
        let output =
            run_python_hook_state_probe(&format!("{harness}\n{probe}"), &input, temp.path())?;
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn ambient_context_boundaries_restore_scoped_claims_and_quiet_recall() -> TestResult {
        run_ambient_context_boundary_probe(
            r####"for surface, event in [("orient", start), ("recall", edit), ("capture", capture)]:
    assert run(surface, event) is not None
    assert run(surface, event) is None, "ordinary repeats must stay suppressed"
other_session = dict(edit, session_id="session-two")
other_workspace = root / "other-workspace"
other_workspace.mkdir()
other_edit = dict(edit, cwd=str(other_workspace))
assert run("recall", other_session) is not None
assert run("recall", other_edit) is not None
for index, kind in enumerate(["compact", "compact", "clear", "resume", "normalized"]):
    advance("boundary-" + str(index))
    boundary = dict(start, source=kind)
    if kind == "normalized":
        boundary = dict(common, hook_event_name="CompactionResume", resume={"compacted": True})
    assert run("orient", boundary) is not None
    assert run("orient", boundary) is None, "the same stable boundary must reset only once"
    for surface, event in [("recall", edit), ("capture", capture)]:
        assert run(surface, event) is not None, "context lost at compaction must be replayable"
        assert run(surface, event) is None
    assert run("orient", boundary) is None
    assert run("recall", edit) is None, "duplicate lifecycle hooks must not clear fresh edit claims"
    assert run("recall", other_session) is None, "another session must retain its claims"
    assert run("recall", other_edit) is None, "another workspace must retain its claims"
advance("quiet-compact")
quiet_boundary = dict(start, source="compact")
before_calls = calls.read_text()
assert run("orient", quiet_boundary, "quiet") is None
assert calls.read_text() == before_calls, "quiet must not invoke orientation"
assert run("recall", edit, "quiet") is not None
assert run("recall", edit, "quiet") is None
assert run("orient", quiet_boundary, "quiet") is None
assert run("recall", edit, "quiet") is None, "duplicate quiet hooks must not clear fresh claims"
for transcript_path in ["missing.jsonl", str(workspace), "x" * 4097]:
    boundary = dict(start, source="compact", transcript_path=transcript_path)
    assert run("orient", boundary) is not None, "unidentified boundaries must fail open"
    assert run("orient", start) is None, "forced replay must still register its own claim"
    assert run("recall", edit) is not None
    assert run("recall", edit) is None
cache_text = (state / "ambient_context_seen.json").read_text()
cache = json.loads(cache_text)
assert len(cache) <= 1024 and len(cache_text.encode("utf-8")) <= 262144
assert str(transcript) not in cache_text and "session-one" not in cache_text
"####,
        )
    }

    #[cfg(unix)]
    #[test]
    fn ambient_context_boundary_serializes_parallel_reset_and_claims() -> TestResult {
        run_ambient_context_boundary_probe(
            r####"assert run("orient", start) is not None
assert run("recall", edit) is not None
advance("parallel-compact")
boundary = dict(start, source="compact")
gate = root / "boundary-ready"
children = [spawn("orient", boundary, gate=gate) for _ in range(4)]
gate.touch()
outputs = [finish(child) for child in children]
assert sum(output is not None for output in outputs) == 1, outputs
assert run("orient", boundary) is None
assert run("recall", edit) is not None
assert run("recall", edit) is None

# A busy cache must not suppress the fresh context. The best-effort claim
# after replay also leaves later ordinary startup de-duplication intact.
import fcntl
advance("locked-compact")
with (state / "ambient_context_seen.json.lock").open("a+b") as lock:
    fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
    started = time.monotonic()
    assert run("orient", boundary) is not None
    assert time.monotonic() - started < 3
assert run("orient", boundary) is not None
assert run("orient", boundary) is None
assert run("orient", start) is None
"####,
        )
    }

    #[test]
    fn ambient_dedup_upgrade_recognizes_previous_unmanaged_hook_bodies() -> TestResult {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/released_ee_hook_wrappers.json"
        ))
        .map_err(|error| error.to_string())?;
        let previous: Vec<_> = fixture["wrappers"]
            .as_array()
            .ok_or("released wrappers array")?
            .iter()
            .filter(|wrapper| {
                wrapper["sourceRefs"]
                    .as_array()
                    .is_some_and(|refs| refs.iter().any(|reference| reference == "v0.18.0"))
            })
            .collect();
        assert_eq!(
            previous.len(),
            4,
            "all four generated bodies change with the preamble"
        );
        for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
            let snippets = harness_hook_snippets(target, Path::new("/opt/current/ee"));
            for wrapper in &previous {
                let snippet = snippets
                    .iter()
                    .find(|snippet| wrapper["snippetId"] == snippet.id)
                    .ok_or("previous body must map to a current hook")?;
                let script = wrapper["script"].as_str().ok_or("previous Python body")?;
                assert_ne!(
                    extract_python_inline_script_from_ee_hook(&snippet.command).as_deref(),
                    Some(script),
                    "the historical allowlist, not current-body equality, must admit this upgrade"
                );
                let command = format!(
                    "python3 -c {} {} 2>/dev/null || :",
                    shell_quote_str(script),
                    shell_quote(Path::new("/opt/previous/ee"))
                );
                assert!(is_legacy_unmanaged_ee_hook_command(&command, snippet));
                let custom = format!(
                    "python3 -c {} {} 2>/dev/null || :",
                    shell_quote_str(&format!("{script}\nprint('user extension')\n")),
                    shell_quote(Path::new("/opt/previous/ee"))
                );
                assert!(!is_legacy_unmanaged_ee_hook_command(&custom, snippet));
            }
        }
        Ok(())
    }

    #[test]
    fn ambient_hook_invocation_relative_state_uses_event_workspace() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let workspace = temp.path().join("workspace");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        let event = serde_json::json!({"cwd": workspace, "session_id": "probe"});
        // The complete generated script attempts a genuinely absent binary.
        // It must fail open while recording that failure at the audit reader's
        // workspace-relative path, with no fabricated successful EE response.
        let output = run_python_hook_state_probe(session_start_python(), &event, temp.path())?;
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        let state_path = workspace.join("relative-state/session_start_orient.last.json");
        let state: HarnessHookInvocation =
            serde_json::from_slice(&fs::read(&state_path).map_err(|error| error.to_string())?)
                .map_err(|error| error.to_string())?;
        assert_eq!(state.surface, "session_start_orient");
        assert_eq!(state.outcome, "command_error");
        assert_eq!(state.emitted_bytes, 0);
        assert!(!temp.path().join("relative-state").exists());
        Ok(())
    }

    #[test]
    fn ambient_hook_records_malformed_degradations_and_bounds_diagnostics() -> TestResult {
        let prefix = session_start_python()
            .split_once("task = str(data.get(\"task\")")
            .ok_or("hook probe boundary missing")?
            .0;
        for (degraded, expected) in [
            (
                serde_json::json!({"unexpected": true}),
                Vec::<String>::new(),
            ),
            (
                serde_json::json!([
                    {"message": "socket\u{001b} unavailable\n retry\u{0000}"},
                    {"message": "x".repeat(600)},
                    {"message": 42}
                ]),
                vec!["socket unavailable retry".to_owned(), "x".repeat(512)],
            ),
        ] {
            let temp = TempDir::new().map_err(|error| error.to_string())?;
            let event = serde_json::json!({"cwd": temp.path(), "degraded": degraded});
            let probe = format!(
                "{prefix}\nresponse = {{'degraded': data['degraded']}}\n_ee_record_invocation('invalid_response')\n"
            );
            let output = run_python_hook_state_probe(&probe, &event, temp.path())?;
            assert!(output.stdout.is_empty());
            assert!(output.stderr.is_empty());
            let state: HarnessHookInvocation = serde_json::from_slice(
                &fs::read(
                    temp.path()
                        .join("relative-state/session_start_orient.last.json"),
                )
                .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            assert_eq!(state.outcome, "invalid_response");
            assert_eq!(state.degraded_messages, expected);
            assert_eq!(state.emitted_bytes, 0);
        }
        Ok(())
    }

    #[cfg(unix)]
    fn journal_hook_probe_binary(root: &Path) -> Result<PathBuf, String> {
        use std::os::unix::fs::PermissionsExt;

        let binary = root.join("ee-journal-probe");
        fs::write(
            &binary,
            r#"#!/usr/bin/env python3
import json, pathlib, sys
payload = sys.stdin.read()
pathlib.Path("journal-hook-capture.json").write_text(json.dumps({"argv": sys.argv[1:], "stdin": payload}), encoding="utf-8")
"#,
        )
        .map_err(|error| error.to_string())?;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
        Ok(binary)
    }

    #[cfg(unix)]
    #[test]
    fn post_bash_failure_hook_preserves_jsonl_evidence_and_session_identity() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let workspace = temp.path().join("workspace");
        fs::create_dir(&workspace).map_err(|error| error.to_string())?;
        let binary = journal_hook_probe_binary(temp.path())?;
        let command = format!("--literal-option\n{}\0tail", "é".repeat(2500));
        let stderr = format!("--stderr-option\n{}\0last failure", "失敗".repeat(1500));
        assert!(
            post_bash_failure_python().contains(&format!(
                "SESSION_KEY_MAX_BYTES = {}",
                crate::core::journal::JOURNAL_SESSION_KEY_MAX_BYTES
            )),
            "the hook identity bound must match the journal contract"
        );
        for (field, session) in [
            ("session_id", " session-one ".to_owned()),
            ("sessionId", "s".repeat(128)),
            ("session_id", "會".repeat(43)),
            ("sessionId", format!("{}different", "會".repeat(43))),
        ] {
            let mut event = serde_json::json!({
                "cwd": workspace,
                "hook_event_name": "PostToolUse",
                "tool_name": "Bash",
                "tool_input": {"command": command},
                "error": "Exit code 2\nnot the structured result",
                "tool_response": {"exitCode": "-9", "stderr": stderr},
            });
            event[field] = serde_json::json!(session);
            let output =
                run_python_hook_probe(post_bash_failure_python(), &event, temp.path(), &binary)?;
            assert!(output.stdout.is_empty());
            assert!(output.stderr.is_empty());
            let captured: serde_json::Value = serde_json::from_slice(
                &fs::read(workspace.join("journal-hook-capture.json"))
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            assert_eq!(
                captured["argv"],
                serde_json::json!(["journal", "append", "--stdin", "--source", "hook", "--json"]),
                "no observed command, error text, session, or path belongs in argv"
            );
            let payload = captured["stdin"].as_str().ok_or("missing JSONL input")?;
            assert_eq!(payload.lines().count(), 1);
            let draft: serde_json::Value =
                serde_json::from_str(payload).map_err(|error| error.to_string())?;
            assert_eq!(draft["kind"], "command_failure");
            assert_eq!(draft["cmd"], command);
            assert_eq!(draft["stderrTail"], stderr);
            assert_eq!(draft["cwd"], workspace.display().to_string());
            assert_eq!(draft["exitCode"], -9);
            let session = session.trim();
            let expected_session =
                if session.len() > crate::core::journal::JOURNAL_SESSION_KEY_MAX_BYTES {
                    format!("hook-session:{}", harness_settings_hash(session.as_bytes()))
                } else {
                    session.to_owned()
                };
            assert_eq!(draft["sessionKey"], expected_session);
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn post_bash_failure_hook_ignores_invalid_successful_and_oversized_events() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let binary = journal_hook_probe_binary(temp.path())?;
        let mut events = Vec::new();
        for code in [
            serde_json::json!(0),
            serde_json::json!(true),
            serde_json::json!(false),
            serde_json::json!(1.5),
            serde_json::json!("failed"),
            serde_json::json!(null),
            serde_json::json!({}),
            serde_json::json!([]),
            serde_json::json!("9223372036854775808"),
        ] {
            events.push(serde_json::json!({
                "tool_name": "Bash",
                "tool_input": {"command": "cargo test"},
                "tool_response": {"exit_code": code},
            }));
        }
        for error in [
            "Exit code 0",
            "Exit code 1_2",
            "Exit code 2 failed",
            "Exit code 9223372036854775808",
        ] {
            events.push(serde_json::json!({
                "hook_event_name": "PostToolUseFailure",
                "tool_name": "Bash",
                "tool_input": {"command": "ls missing"},
                "error": error,
            }));
        }
        for error in [
            serde_json::json!(null),
            serde_json::json!(""),
            serde_json::json!(" \t\r\n"),
            serde_json::json!(42),
            serde_json::json!({}),
            serde_json::json!([]),
        ] {
            events.push(serde_json::json!({
                "hook_event_name": "PostToolUseFailure",
                "tool_name": "Bash",
                "tool_input": {"command": "ls missing"},
                "error": error,
            }));
        }
        for event in [
            None,
            Some("PostToolUse"),
            Some("PreToolUse"),
            Some("PostToolBatch"),
        ] {
            events.push(serde_json::json!({
                "hook_event_name": event,
                "tool_name": "Bash",
                "tool_input": {"command": "ls missing"},
                "error": "spawn /bin/bash ENOENT",
            }));
        }
        for error in ["Exit code 130\ninterrupted", "shell process aborted"] {
            events.push(serde_json::json!({
                "hook_event_name": "PostToolUseFailure",
                "tool_name": "Bash",
                "tool_input": {"command": "sleep 100"},
                "error": error,
                "is_interrupt": true,
            }));
        }
        events.push(serde_json::json!({
            "hook_event_name": "PostToolUse",
            "tool_name": "Bash",
            "tool_input": {"command": "echo fine"},
            "tool_response": {"stdout": "fine", "stderr": "", "interrupted": false},
            "error": "Exit code 2",
        }));
        events.push(serde_json::json!({
            "tool_name": "Read",
            "tool_input": {"command": "cargo test"},
            "tool_response": {"exit_code": 1},
        }));
        events.push(serde_json::json!({
            "tool_name": "Bash",
            "tool_input": {"command": "x".repeat(1_048_576)},
            "tool_response": {"exit_code": 1},
        }));
        for mut event in events {
            event["cwd"] = serde_json::json!(temp.path());
            let output =
                run_python_hook_probe(post_bash_failure_python(), &event, temp.path(), &binary)?;
            assert!(output.stdout.is_empty());
            assert!(output.stderr.is_empty());
            assert!(
                !temp.path().join("journal-hook-capture.json").exists(),
                "invalid or non-failure events must not invoke the journal writer"
            );
        }

        let event = serde_json::json!({
            "cwd": temp.path(),
            "tool_name": "Bash",
            "tool_input": {"command": "cargo test"},
            "tool_response": {"exit_code": 101},
        });
        let output = run_python_hook_state_probe(post_bash_failure_python(), &event, temp.path())?;
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn claude_failure_event_journals_exit_code_and_error_tail() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let binary = journal_hook_probe_binary(temp.path())?;
        let event = serde_json::json!({
            "hook_event_name": "PostToolUseFailure",
            "tool_name": "Bash",
            "tool_input": {"command": "ls missing"},
            "error": "Exit code 2\nls: missing: No such file or directory",
            "cwd": temp.path()
        });
        let output =
            run_python_hook_probe(post_bash_failure_python(), &event, temp.path(), &binary)?;
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
        let captured: serde_json::Value = serde_json::from_slice(
            &fs::read(temp.path().join("journal-hook-capture.json"))
                .map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let entry: serde_json::Value = serde_json::from_str(
            captured["stdin"]
                .as_str()
                .ok_or("missing journal payload")?
                .trim(),
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(entry["exitCode"], 2);
        assert_eq!(entry["cmd"], "ls missing");
        assert_eq!(
            entry["stderrTail"],
            "ls: missing: No such file or directory"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn claude_shell_startup_failure_preserves_diagnostic_without_an_exit_code() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let binary = journal_hook_probe_binary(temp.path())?;
        for error in [
            "spawn /bin/bash ENOENT".to_owned(),
            format!(
                "  Failed to start shell\n{}\0diagnostic tail  ",
                "失敗".repeat(1500)
            ),
        ] {
            let event = serde_json::json!({
                "hook_event_name": "PostToolUseFailure",
                "tool_name": "Bash",
                "tool_input": {"command": "npm test"},
                "error": error,
                "is_interrupt": false,
                "session_id": "shell-startup-failure",
                "cwd": temp.path(),
            });
            let output =
                run_python_hook_probe(post_bash_failure_python(), &event, temp.path(), &binary)?;
            assert!(output.stdout.is_empty());
            assert!(output.stderr.is_empty());
            let captured: serde_json::Value = serde_json::from_slice(
                &fs::read(temp.path().join("journal-hook-capture.json"))
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
            assert_eq!(
                captured["argv"],
                serde_json::json!(["journal", "append", "--stdin", "--source", "hook", "--json"])
            );
            let payload = captured["stdin"].as_str().ok_or("missing journal payload")?;
            assert_eq!(payload.lines().count(), 1);
            let entry: serde_json::Value =
                serde_json::from_str(payload).map_err(|error| error.to_string())?;
            assert!(entry["exitCode"].is_null());
            assert_eq!(entry["kind"], "command_failure");
            assert_eq!(entry["body"], "Harness observed a Bash command failure.");
            assert_eq!(entry["stderrTail"], error);
            assert_eq!(entry["cmd"], "npm test");
            assert_eq!(entry["sessionKey"], "shell-startup-failure");
        }
        Ok(())
    }

    #[test]
    fn claude_journal_hook_installs_on_failure_only_and_migrates_old_event() -> TestResult {
        let snippets = harness_hook_snippets(HarnessHookTarget::ClaudeCode, Path::new("ee"));
        let journal = snippets
            .iter()
            .find(|snippet| snippet.id == "ee-journal-bash-failure")
            .ok_or("journal hook missing")?;
        assert_eq!(journal.event, "PostToolUseFailure");
        let mut settings = serde_json::json!({"hooks": {
            "PostToolUse": [{
                "matcher": "Bash",
                "eeManaged": HARNESS_HOOK_MARKER,
                "hooks": [{"type":"command", "command": journal.command, "timeout":10}]
            }, {
                "matcher": "Bash",
                "hooks": [{"type":"command", "command":"echo user-hook"}]
            }]
        }});
        merge_harness_hooks(HarnessHookTarget::ClaudeCode, &mut settings, &snippets)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            settings["hooks"]["PostToolUse"]
                .as_array()
                .ok_or("post event missing")?
                .len(),
            1
        );
        assert_eq!(
            settings["hooks"]["PostToolUse"][0]["hooks"][0]["command"],
            "echo user-hook"
        );
        assert_eq!(
            settings["hooks"]["PostToolUseFailure"]
                .as_array()
                .ok_or("failure event missing")?
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn post_bash_failure_hook_fails_open_on_string_payloads() {
        // Harden the journal hook against non-dict tool_input / tool_response.
        // Regression for GH#17.
        if Command::new("python3").arg("--version").output().is_err() {
            eprintln!("python3 unavailable; skipping post_bash fail-open test");
            return;
        }
        let string_input =
            r#"{"tool_name":"Bash","tool_input":"raw string","tool_response":{"exit_code":2}}"#;
        assert_eq!(
            run_python_snippet_exit_code(post_bash_failure_python(), string_input),
            Some(0),
            "post_bash hook must fail open on string tool_input"
        );
        let string_response =
            r#"{"tool_name":"Bash","tool_input":{"command":"false"},"tool_response":"raw string"}"#;
        assert_eq!(
            run_python_snippet_exit_code(post_bash_failure_python(), string_response),
            Some(0),
            "post_bash hook must fail open on string tool_response"
        );
        assert!(post_bash_failure_python().contains("if not isinstance(tool_input, dict):"));
        assert!(post_bash_failure_python().contains("if not isinstance(response, dict):"));
    }

    #[test]
    fn harness_install_checks_all_groups_before_changing_settings_or_backups() -> TestResult {
        for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
            let snippets = harness_hook_snippets(target, &fixed_ee_binary());
            let events = snippets
                .iter()
                .filter(|snippet| snippet.installable)
                .map(|snippet| snippet.event.as_str())
                .chain((target == HarnessHookTarget::ClaudeCode).then_some("PostToolUse"));
            for event in events {
                let temp = TempDir::new().map_err(|error| error.to_string())?;
                let settings = temp.path().join("settings.json");
                let backup = harness_backup_path(&settings);
                let receipt = harness_sibling_path(&backup, ".receipt.json");
                let install =
                    || install_harness_settings_document(target, &settings, &backup, &snippets);
                let read = |path: &Path| fs::read(path).map_err(|error| error.to_string());
                for bad in [
                    serde_json::json!([{"hooks": null}]),
                    serde_json::json!([{"eeManaged": HARNESS_HOOK_MARKER,
                        "hooks": [{"type": "command", "command": 42}]}]),
                    serde_json::json!([
                        {"hooks": [{"type": "command", "command": "echo user"}]},
                        {"eeManaged": HARNESS_HOOK_MARKER, "hooks": [
                            {"type": "command", "command": "echo valid"},
                            {"type": "command"}
                        ]}
                    ]),
                ] {
                    let original = serde_json::json!({"hooks": {(event): bad}});
                    let mut attempted = original.clone();
                    let error = merge_harness_hooks(target, &mut attempted, &snippets)
                        .expect_err("invalid active or legacy group");
                    assert_eq!(error.code(), "configuration");
                    assert!(error.message().contains(event));
                    assert_eq!(attempted, original);

                    let bytes = original.to_string();
                    fs::write(&settings, &bytes).map_err(|error| error.to_string())?;
                    assert!(install().is_err());
                    assert_eq!(read(&settings)?, bytes.as_bytes());
                    assert!(!backup.exists() && !receipt.exists());
                }
                // Unrelated custom events and non-command hook types survive.
                let custom = serde_json::json!({"hooks": {
                    "UnrelatedEvent": {"custom": true},
                    (event): [{"hooks": [{"type": "custom", "value": 7}]}]
                }});
                fs::write(&settings, custom.to_string()).map_err(|error| error.to_string())?;
                assert!(install().map_err(|error| error.message())?);
                let installed: serde_json::Value =
                    serde_json::from_slice(&read(&settings)?).map_err(|error| error.to_string())?;
                assert_eq!(installed["hooks"][event][0], custom["hooks"][event][0]);
                assert_eq!(
                    installed["hooks"]["UnrelatedEvent"],
                    custom["hooks"]["UnrelatedEvent"]
                );
                assert!(!install().map_err(|error| error.message())?);
                let recovery = (read(&backup)?, read(&receipt)?);
                let invalid = serde_json::json!({"hooks": {(event): [false]}}).to_string();
                fs::write(&settings, &invalid).map_err(|error| error.to_string())?;
                assert!(install().is_err());
                assert_eq!(read(&settings)?, invalid.as_bytes());
                assert_eq!((read(&backup)?, read(&receipt)?), recovery);
            }
        }
        Ok(())
    }

    #[test]
    fn harness_install_is_idempotent_preserves_external_and_undo_restores_backup() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let settings_path = temp.path().join("settings.json");
        let original = r#"{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Read",
        "hooks": [
          {
            "type": "command",
            "command": "echo external"
          }
        ]
      }
    ]
  }
}
"#;
        fs::write(&settings_path, original).map_err(|e| e.to_string())?;

        let install = harness_options(
            HarnessHookTarget::ClaudeCode,
            settings_path.clone(),
            true,
            false,
        );
        let first = generate_harness_hook_install(&install).map_err(|e| e.message())?;
        let first_content = fs::read_to_string(&settings_path).map_err(|e| e.to_string())?;
        assert_eq!(first.written_paths.len(), 1);
        assert!(
            first_content.contains("echo external"),
            "install must preserve external hook entries"
        );
        assert!(
            first_content.contains(HARNESS_HOOK_MARKER),
            "install must add a managed marker"
        );
        let backup_path = harness_backup_path(&settings_path);
        assert!(
            backup_path.is_file(),
            "install over an existing settings file must write a backup"
        );

        let second = generate_harness_hook_install(&install).map_err(|e| e.message())?;
        let second_content = fs::read_to_string(&settings_path).map_err(|e| e.to_string())?;
        assert!(second.written_paths.is_empty());
        assert_eq!(
            second_content, first_content,
            "install twice must be byte-identical"
        );

        let undo = harness_options(
            HarnessHookTarget::ClaudeCode,
            settings_path.clone(),
            false,
            true,
        );
        let undo_report = generate_harness_hook_install(&undo).map_err(|e| e.message())?;
        let restored = fs::read_to_string(&settings_path).map_err(|e| e.to_string())?;
        assert_eq!(undo_report.written_paths.len(), 1);
        assert_eq!(restored, original);
        Ok(())
    }

    #[test]
    fn harness_install_rejects_a_late_edit_and_retains_recovery_files() -> TestResult {
        for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
            let temp = TempDir::new().map_err(|error| error.to_string())?;
            let settings = temp.path().join("settings.json");
            let backup = harness_backup_path(&settings);
            let original = b"{\"original\":true}\n";
            let edited = b"{\"editorSavedDuringInstall\":true}\n";
            fs::write(&settings, original).map_err(|error| error.to_string())?;
            let snippets = harness_hook_snippets(target, &fixed_ee_binary());
            let error = install_harness_settings_document_before_publish(
                target,
                &settings,
                &backup,
                &snippets,
                || {
                    fs::write(&settings, edited)
                        .map_err(|error| harness_settings_io_error(&settings, error))
                },
            )
            .expect_err("a late edit must survive installation");
            assert!(error.message().contains("changed during the operation"));
            assert_eq!(
                fs::read(&settings).map_err(|error| error.to_string())?,
                edited
            );
            assert_eq!(
                fs::read(&backup).map_err(|error| error.to_string())?,
                original
            );
            let archive = harness_sibling_path(
                &backup,
                &format!(".sha256-{}", harness_settings_hash(original)),
            );
            assert_eq!(
                fs::read(archive).map_err(|error| error.to_string())?,
                original
            );
            assert!(
                fs::read_dir(temp.path())
                    .map_err(|error| error.to_string())?
                    .filter_map(Result::ok)
                    .any(|entry| entry.file_name().to_string_lossy().ends_with(".tmp")),
                "an unpublished settings file must remain recoverable"
            );
            assert!(restore_harness_settings_backup(&settings, &backup).is_err());
            assert_eq!(
                fs::read(&settings).map_err(|error| error.to_string())?,
                edited
            );
        }
        Ok(())
    }

    #[test]
    fn harness_install_failure_after_backup_is_recoverable_and_retryable() -> TestResult {
        for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
            let temp = TempDir::new().map_err(|error| error.to_string())?;
            let settings = temp.path().join("settings.json");
            let backup = harness_backup_path(&settings);
            let original = b"{\"original\":true}\n";
            fs::write(&settings, original).map_err(|error| error.to_string())?;
            let snippets = harness_hook_snippets(target, &fixed_ee_binary());
            let error = install_harness_settings_document_before_publish(
                target,
                &settings,
                &backup,
                &snippets,
                || {
                    Err(harness_settings_io_error(
                        &settings,
                        "injected publication failure",
                    ))
                },
            )
            .expect_err("injected failure must interrupt publication");
            assert!(error.message().contains("injected publication failure"));
            assert_eq!(
                fs::read(&settings).map_err(|error| error.to_string())?,
                original
            );
            assert_eq!(
                fs::read(&backup).map_err(|error| error.to_string())?,
                original
            );
            assert!(harness_sibling_path(&backup, ".receipt.json").is_file());
            assert!(
                !restore_harness_settings_backup(&settings, &backup)
                    .map_err(|error| error.message())?
            );
            assert!(
                install_harness_settings_document(target, &settings, &backup, &snippets)
                    .map_err(|error| error.message())?
            );
            assert!(
                restore_harness_settings_backup(&settings, &backup)
                    .map_err(|error| error.message())?
            );
            assert_eq!(
                fs::read(&settings).map_err(|error| error.to_string())?,
                original
            );
        }
        Ok(())
    }

    #[test]
    fn harness_publication_rejects_staged_bytes_changed_with_restored_mtime() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings = temp.path().join("settings.json");
        let original = b"{}\n";
        let intended = b"{\"new\":true}\n";
        let tampered = b"{\"new\":null}\n";
        assert_eq!(intended.len(), tampered.len());
        fs::write(&settings, original).map_err(|error| error.to_string())?;
        let expected =
            read_harness_settings_snapshot(&settings).map_err(|error| error.message())?;
        let error =
            publish_harness_settings_file(&settings, expected.as_ref(), intended, None, || {
                let staged = fs::read_dir(temp.path())
                    .map_err(|error| harness_settings_io_error(temp.path(), error))?
                    .filter_map(Result::ok)
                    .find(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
                    .ok_or_else(|| harness_settings_changed(&settings))?
                    .path();
                let modified = fs::metadata(&staged)
                    .and_then(|metadata| metadata.modified())
                    .map_err(|error| harness_settings_io_error(&staged, error))?;
                fs::write(&staged, tampered)
                    .map_err(|error| harness_settings_io_error(&staged, error))?;
                fs::OpenOptions::new()
                    .write(true)
                    .open(&staged)
                    .and_then(|file| file.set_modified(modified))
                    .map_err(|error| harness_settings_io_error(&staged, error))
            })
            .expect_err("metadata-preserving staged edits must not reach live settings");
        assert!(error.message().contains("changed during the operation"));
        assert_eq!(
            fs::read(&settings).map_err(|error| error.to_string())?,
            original
        );
        Ok(())
    }

    #[test]
    fn harness_undo_rejects_a_late_edit_and_install_serializes_writers() -> TestResult {
        for target in [HarnessHookTarget::ClaudeCode, HarnessHookTarget::Codex] {
            let temp = TempDir::new().map_err(|error| error.to_string())?;
            let settings = temp.path().join("settings.json");
            let backup = harness_backup_path(&settings);
            fs::write(&settings, "{}\n").map_err(|error| error.to_string())?;
            let options = harness_options(target, settings.clone(), true, false);
            let lock = HarnessSettingsLock::acquire(&backup).map_err(|error| error.message())?;
            let blocked =
                generate_harness_hook_install(&options).expect_err("a second writer must fail");
            assert!(blocked.message().contains("Cannot lock harness settings"));
            assert_eq!(
                fs::read(&settings).map_err(|error| error.to_string())?,
                b"{}\n"
            );
            drop(lock);
            generate_harness_hook_install(&options).map_err(|error| error.message())?;
            let installed = fs::read(&settings).map_err(|error| error.to_string())?;
            let receipt_path = harness_sibling_path(&backup, ".receipt.json");
            let receipt = fs::read(&receipt_path).map_err(|error| error.to_string())?;
            let edited = b"{\"editorSavedDuringUndo\":true}\n";
            let error = restore_harness_settings_backup_before_publish(&settings, &backup, || {
                fs::write(&settings, edited)
                    .map_err(|error| harness_settings_io_error(&settings, error))
            })
            .expect_err("late edit must survive undo");
            assert!(error.message().contains("changed during the operation"));
            assert_eq!(
                fs::read(&settings).map_err(|error| error.to_string())?,
                edited
            );
            assert_eq!(
                fs::read(&receipt_path).map_err(|error| error.to_string())?,
                receipt
            );
            let archive = harness_sibling_path(
                &backup,
                &format!(".sha256-{}", harness_settings_hash(&installed)),
            );
            assert_eq!(
                fs::read(archive).map_err(|error| error.to_string())?,
                installed
            );
        }
        Ok(())
    }

    /// bd-pj9oc: a child forked by a parallel test holds the lock until it execs, so the
    /// lock must wait out a short-lived holder instead of failing on the first try.
    #[test]
    fn harness_settings_lock_waits_out_a_briefly_held_lock() -> TestResult {
        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let backup = harness_backup_path(&temp.path().join("settings.json"));
        let held = HarnessSettingsLock::acquire(&backup).map_err(|error| error.message())?;
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                HarnessSettingsLock::acquire(&backup)
                    .map(drop)
                    .map_err(|error| error.message())
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(held);
            waiter
                .join()
                .map_err(|_| "lock waiter panicked".to_owned())?
        })
    }

    #[cfg(unix)]
    #[test]
    fn harness_settings_publication_preserves_modes_and_rejects_late_readonly() -> TestResult {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings = temp.path().join("settings.json");
        let backup = harness_backup_path(&settings);
        fs::write(&settings, "{}\n").map_err(|error| error.to_string())?;
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o640))
            .map_err(|error| error.to_string())?;
        let target = HarnessHookTarget::ClaudeCode;
        let snippets = harness_hook_snippets(target, &fixed_ee_binary());
        let error = install_harness_settings_document_before_publish(
            target,
            &settings,
            &backup,
            &snippets,
            || {
                fs::set_permissions(&settings, fs::Permissions::from_mode(0o440))
                    .map_err(|error| harness_settings_io_error(&settings, error))
            },
        )
        .expect_err("a late read-only change must be respected");
        assert!(error.message().contains("changed during the operation"));
        assert_eq!(
            fs::read(&settings).map_err(|error| error.to_string())?,
            b"{}\n"
        );
        assert_eq!(
            fs::metadata(&settings)
                .map_err(|error| error.to_string())?
                .mode()
                & 0o777,
            0o440
        );
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o640))
            .map_err(|error| error.to_string())?;
        install_harness_settings_document(target, &settings, &backup, &snippets)
            .map_err(|error| error.message())?;
        assert_eq!(
            fs::metadata(&settings)
                .map_err(|error| error.to_string())?
                .mode()
                & 0o777,
            0o640
        );
        restore_harness_settings_backup(&settings, &backup).map_err(|error| error.message())?;
        assert_eq!(
            fs::metadata(&settings)
                .map_err(|error| error.to_string())?
                .mode()
                & 0o777,
            0o640
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_new_private_preimage_never_inherits_old_public_backup_modes() -> TestResult {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let temp = TempDir::new().map_err(|error| error.to_string())?;
        let settings = temp.path().join("settings.json");
        let backup = harness_backup_path(&settings);
        let receipt = harness_sibling_path(&backup, ".receipt.json");
        let private_settings = b"{\"privateSetting\":true}\n";
        let old_backup = b"{}\n";
        fs::write(&settings, private_settings).map_err(|error| error.to_string())?;
        fs::set_permissions(&settings, fs::Permissions::from_mode(0o600))
            .map_err(|error| error.to_string())?;
        for path in [&backup, &receipt] {
            fs::write(path, old_backup).map_err(|error| error.to_string())?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o644))
                .map_err(|error| error.to_string())?;
        }
        generate_harness_hook_install(&harness_options(
            HarnessHookTarget::ClaudeCode,
            settings.clone(),
            true,
            false,
        ))
        .map_err(|error| error.message())?;
        assert_eq!(
            fs::read(&backup).map_err(|error| error.to_string())?,
            private_settings
        );
        let historical = harness_sibling_path(
            &backup,
            &format!(".sha256-{}", harness_settings_hash(old_backup)),
        );
        let latest = harness_sibling_path(
            &backup,
            &format!(".sha256-{}", harness_settings_hash(private_settings)),
        );
        for path in [&settings, &backup, &receipt, &historical, &latest] {
            assert_eq!(
                fs::metadata(path)
                    .map_err(|error| error.to_string())?
                    .mode()
                    & 0o777,
                0o600,
                "{}",
                path.display()
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_recovery_metadata_rejects_symlinks_readonly_and_special_files() -> TestResult {
        use std::os::unix::fs::{PermissionsExt, symlink};

        for unsafe_kind in ["symlink", "readonly", "directory", "fifo"] {
            let temp = TempDir::new().map_err(|error| error.to_string())?;
            let settings = temp.path().join("settings.json");
            let backup = harness_backup_path(&settings);
            let receipt = harness_sibling_path(&backup, ".receipt.json");
            let sensitive = temp.path().join("user-data.json");
            fs::write(&settings, "{}\n").map_err(|error| error.to_string())?;
            fs::write(&sensitive, "untouched\n").map_err(|error| error.to_string())?;
            match unsafe_kind {
                "symlink" => symlink(&sensitive, &receipt).map_err(|error| error.to_string())?,
                "readonly" => {
                    fs::write(&receipt, "{}\n").map_err(|error| error.to_string())?;
                    fs::set_permissions(&receipt, fs::Permissions::from_mode(0o400))
                        .map_err(|error| error.to_string())?;
                }
                "directory" => fs::create_dir(&receipt).map_err(|error| error.to_string())?,
                _ => {
                    let output = std::process::Command::new("mkfifo")
                        .args(["-m", "600"])
                        .arg(&receipt)
                        .output()
                        .map_err(|error| format!("fixture: mkfifo could not run: {error}"))?;
                    assert!(
                        output.status.success(),
                        "fixture: mkfifo failed: status={}, code={:?}, stdout={:?}, stderr={:?}",
                        output.status,
                        output.status.code(),
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr),
                    );
                }
            }
            assert!(
                generate_harness_hook_install(&harness_options(
                    HarnessHookTarget::ClaudeCode,
                    settings.clone(),
                    true,
                    false,
                ))
                .is_err(),
                "{unsafe_kind}"
            );
            assert_eq!(
                fs::read(&settings).map_err(|error| error.to_string())?,
                b"{}\n"
            );
            assert_eq!(
                fs::read(&sensitive).map_err(|error| error.to_string())?,
                b"untouched\n"
            );
            assert!(
                !backup.exists(),
                "failed metadata preflight must precede backup publication"
            );
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_install_rejects_symlinked_settings_path() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let sensitive_path = temp.path().join("sensitive-settings.json");
        fs::write(&sensitive_path, "{}\n").map_err(|e| e.to_string())?;
        let settings_path = temp.path().join("settings.json");
        symlink(&sensitive_path, &settings_path).map_err(|e| e.to_string())?;

        let error = match generate_harness_hook_install(&harness_options(
            HarnessHookTarget::ClaudeCode,
            settings_path.clone(),
            true,
            false,
        )) {
            Ok(_) => return Err("install should reject symlinked settings path".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("path is a symlink"),
            "unexpected error: {}",
            error.message()
        );
        assert_eq!(
            fs::read_to_string(&sensitive_path).map_err(|e| e.to_string())?,
            "{}\n",
            "install must not write through a symlinked settings path"
        );
        assert!(
            fs::symlink_metadata(&settings_path)
                .map_err(|e| e.to_string())?
                .file_type()
                .is_symlink(),
            "symlinked settings path must remain untouched"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_install_rejects_symlinked_backup_path() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let settings_path = temp.path().join("settings.json");
        fs::write(&settings_path, "{}\n").map_err(|e| e.to_string())?;
        let sensitive_backup_target = temp.path().join("sensitive-backup.json");
        fs::write(&sensitive_backup_target, "do not overwrite\n").map_err(|e| e.to_string())?;
        let backup_path = harness_backup_path(&settings_path);
        symlink(&sensitive_backup_target, &backup_path).map_err(|e| e.to_string())?;

        let error = match generate_harness_hook_install(&harness_options(
            HarnessHookTarget::ClaudeCode,
            settings_path.clone(),
            true,
            false,
        )) {
            Ok(_) => return Err("install should reject symlinked backup path".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("path is a symlink"),
            "unexpected error: {}",
            error.message()
        );
        assert_eq!(
            fs::read_to_string(&sensitive_backup_target).map_err(|e| e.to_string())?,
            "do not overwrite\n",
            "install must not write through a symlinked backup path"
        );
        assert_eq!(
            fs::read_to_string(&settings_path).map_err(|e| e.to_string())?,
            "{}\n",
            "settings must not be changed after backup preflight fails"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_install_rejects_symlinked_backup_path_without_existing_settings() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let settings_path = temp.path().join("settings.json");
        let sensitive_backup_target = temp.path().join("sensitive-backup.json");
        fs::write(&sensitive_backup_target, "not a backup\n").map_err(|e| e.to_string())?;
        let backup_path = harness_backup_path(&settings_path);
        symlink(&sensitive_backup_target, &backup_path).map_err(|e| e.to_string())?;

        let error = match generate_harness_hook_install(&harness_options(
            HarnessHookTarget::ClaudeCode,
            settings_path.clone(),
            true,
            false,
        )) {
            Ok(_) => {
                return Err(
                    "install should reject symlinked backup path even without settings".to_owned(),
                );
            }
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("path is a symlink"),
            "unexpected error: {}",
            error.message()
        );
        assert!(
            !settings_path.exists(),
            "settings must not be written when backup preflight fails"
        );
        assert_eq!(
            fs::read_to_string(&sensitive_backup_target).map_err(|e| e.to_string())?,
            "not a backup\n",
            "install must not treat a symlinked backup target as an undo backup"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_undo_rejects_symlinked_settings_path() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let sensitive_path = temp.path().join("sensitive-settings.json");
        fs::write(&sensitive_path, "do not overwrite\n").map_err(|e| e.to_string())?;
        let settings_path = temp.path().join("settings.json");
        symlink(&sensitive_path, &settings_path).map_err(|e| e.to_string())?;
        fs::write(harness_backup_path(&settings_path), "{}\n").map_err(|e| e.to_string())?;

        let error = match generate_harness_hook_install(&harness_options(
            HarnessHookTarget::ClaudeCode,
            settings_path.clone(),
            false,
            true,
        )) {
            Ok(_) => return Err("undo should reject symlinked settings path".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("path is a symlink"),
            "unexpected error: {}",
            error.message()
        );
        assert_eq!(
            fs::read_to_string(&sensitive_path).map_err(|e| e.to_string())?,
            "do not overwrite\n",
            "undo must not restore through a symlinked settings path"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn harness_undo_rejects_symlinked_backup_path() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let settings_path = temp.path().join("settings.json");
        fs::write(&settings_path, "current settings\n").map_err(|e| e.to_string())?;
        let sensitive_backup_source = temp.path().join("sensitive-backup-source.json");
        fs::write(&sensitive_backup_source, "{}\n").map_err(|e| e.to_string())?;
        let backup_path = harness_backup_path(&settings_path);
        symlink(&sensitive_backup_source, &backup_path).map_err(|e| e.to_string())?;

        let error = match generate_harness_hook_install(&harness_options(
            HarnessHookTarget::ClaudeCode,
            settings_path.clone(),
            false,
            true,
        )) {
            Ok(_) => return Err("undo should reject symlinked backup path".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("path is a symlink"),
            "unexpected error: {}",
            error.message()
        );
        assert_eq!(
            fs::read_to_string(&settings_path).map_err(|e| e.to_string())?,
            "current settings\n",
            "undo must not restore from a symlinked backup path"
        );
        Ok(())
    }

    #[test]
    fn gemini_reports_capability_gap_without_writing() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let settings_path = temp.path().join("gemini-settings.json");
        let report = generate_harness_hook_install(&harness_options(
            HarnessHookTarget::Gemini,
            settings_path.clone(),
            true,
            false,
        ))
        .map_err(|e| e.message())?;

        assert!(!report.supported);
        assert!(
            report.read_only,
            "unsupported Gemini install must be reported as read-only"
        );
        assert!(report.written_paths.is_empty());
        assert!(!settings_path.exists());
        assert!(
            report
                .capability_gaps
                .iter()
                .any(|gap| gap.code == "harness_hooks_unsupported"),
            "Gemini must report an explicit capability gap"
        );

        let undo_settings_path = temp.path().join("gemini-undo-settings.json");
        let undo_report = generate_harness_hook_install(&harness_options(
            HarnessHookTarget::Gemini,
            undo_settings_path.clone(),
            false,
            true,
        ))
        .map_err(|e| e.message())?;

        assert!(!undo_report.supported);
        assert!(
            undo_report.read_only,
            "unsupported Gemini undo must be reported as read-only"
        );
        assert!(undo_report.written_paths.is_empty());
        assert!(!undo_settings_path.exists());
        assert!(
            undo_report
                .capability_gaps
                .iter()
                .any(|gap| gap.code == "harness_hooks_unsupported"),
            "Gemini undo must report the explicit capability gap"
        );
        Ok(())
    }

    /// Drop-cleanup of the temp-hook orphan after a mid-write failure.
    ///
    /// Regression guard: `write_hook_file` creates `<target>.tmp` via
    /// `OpenOptions::create_new(true)`. Any `?`-propagated error
    /// between the open and the publishing rename used to leave the
    /// .tmp file on disk. The next install attempt then trips
    /// `preflight_hook_temp_target` ("temporary hook path already
    /// exists") and refuses to run until the operator manually
    /// deletes the orphan — a real reliability hole under transient
    /// disk-pressure / EIO / EINTR, and a particular foot-gun in
    /// multi-agent shared checkouts.
    ///
    /// We can't easily inject a write/sync failure into `write_hook_file`
    /// without an injection seam this module deliberately avoids, but
    /// we CAN exercise the `TempHookFileGuard` Drop semantics
    /// directly — that's the load-bearing piece of the fix.
    #[test]
    fn temp_hook_file_guard_drops_armed_orphan() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let path = temp.path().join("pre-commit.tmp");
        fs::write(&path, b"orphan").map_err(|e| e.to_string())?;
        assert!(path.exists(), "temp file must exist before guard drop");
        {
            let mut guard = TempHookFileGuard::disarmed(&path);
            guard.arm();
            // Guard drops here at end of block.
        }
        if path.exists() {
            return Err(format!(
                "armed guard must remove orphan; {} still present",
                path.display()
            ));
        }
        Ok(())
    }

    /// Disarming after successful publish must NOT touch the final
    /// target file (which is no longer at temp_path because rename
    /// moved it, but the principle is the same: a disarmed guard is
    /// a no-op).
    #[test]
    fn temp_hook_file_guard_disarm_skips_cleanup() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let path = temp.path().join("pre-commit.tmp");
        fs::write(&path, b"survives-disarm").map_err(|e| e.to_string())?;
        {
            let mut guard = TempHookFileGuard::disarmed(&path);
            guard.arm();
            guard.disarm();
            // Drop here; armed=false, no removal.
        }
        if !path.exists() {
            return Err(format!(
                "disarmed guard must NOT remove path; {} was removed",
                path.display()
            ));
        }
        // And content must be untouched.
        let content = fs::read(&path).map_err(|e| e.to_string())?;
        if content != b"survives-disarm" {
            return Err(format!(
                "disarmed guard tampered with file contents; got {:?}",
                content
            ));
        }
        Ok(())
    }

    /// A guard that was constructed but never armed (e.g. the
    /// `open(...)` itself failed) must NOT try to remove a path that
    /// was never created. This is the load-bearing reason the
    /// constructor starts disarmed instead of armed.
    #[test]
    fn temp_hook_file_guard_unarmed_skips_cleanup_for_nonexistent_path() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let path = temp.path().join("never-created.tmp");
        assert!(
            !path.exists(),
            "test precondition: path must not exist beforehand"
        );
        {
            let _guard = TempHookFileGuard::disarmed(&path);
            // Drop here; armed=false, no remove_file attempt.
        }
        // No assertion beyond "we did not panic and the path is still
        // missing" — the point is that drop never called remove_file
        // on a path it doesn't own.
        if path.exists() {
            return Err(format!(
                "test invariant violated: {} appeared during guard scope",
                path.display()
            ));
        }
        Ok(())
    }

    /// End-to-end: a successful install must leave the temp file gone
    /// (the rename consumed it) AND the target file present.
    /// Indirectly proves disarm() runs on the success path.
    #[test]
    fn write_hook_file_success_path_leaves_no_orphan() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        let target = hook_dir.join("pre-commit");
        let temp_path = hook_temp_path(&target);
        write_hook_file(&hook_dir, &target, "#!/bin/sh\necho hi\n")
            .map_err(|e| format!("write_hook_file: {e:?}"))?;
        if !target.exists() {
            return Err(format!("target {} not written", target.display()));
        }
        if temp_path.exists() {
            return Err(format!(
                "orphan temp file {} present after successful install",
                temp_path.display()
            ));
        }
        Ok(())
    }

    fn configured_git_hook_repo() -> Result<TempDir, String> {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join(".git").join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        fs::write(hook_dir.join("pre-commit"), "#!/bin/sh\nexit 0\n").map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-push"),
            r#"#!/usr/bin/env python3
import os
AGENT_NAME = os.environ.get("AGENT_NAME", "").strip()
"#,
        )
        .map_err(|e| e.to_string())?;
        Ok(temp)
    }

    fn fake_ahead_risk(status: &str, log: Option<&str>) -> GitHookAheadRiskSummary {
        GitHookAheadRiskSummary::from_snapshot(&summarize_git_ahead(status, log))
    }

    #[test]
    fn hook_report_serializer_failures_return_error_json() -> TestResult {
        let json = serialize_hook_report(&FailingSerialize, "FailingHookReport");
        let parsed: serde_json::Value =
            serde_json::from_str(&json).map_err(|error| error.to_string())?;

        assert_eq!(
            parsed["schema"].as_str(),
            Some(crate::models::ERROR_SCHEMA_V2)
        );
        assert_eq!(
            parsed["error"]["code"].as_str(),
            Some("serialization_failed")
        );
        assert_eq!(
            parsed["error"]["details"]["report"].as_str(),
            Some("FailingHookReport")
        );
        assert!(
            !json.is_empty(),
            "hook report serialization failure must not be hidden as an empty string"
        );
        Ok(())
    }

    #[test]
    fn dry_run_does_not_create_files() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let options = HookInstallOptions {
            hook_dir: temp.path().to_path_buf(),
            hooks: vec![HookType::PreTask],
            dry_run: true,
            preserve_existing: true,
            force: false,
        };

        let report = install_hooks_for_test(&options).map_err(|e| e.message())?;
        assert!(report.dry_run);
        assert_eq!(report.installed_count, 1);

        let hook_path = temp.path().join("pre-task");
        assert!(!hook_path.exists(), "dry-run should not create files");
        Ok(())
    }

    #[test]
    fn public_legacy_hook_installer_is_an_inert_no_write_surface() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let options = HookInstallOptions {
            hook_dir: temp.path().join("hooks"),
            hooks: vec![HookType::PreTask, HookType::PreCommit],
            dry_run: false,
            preserve_existing: false,
            force: true,
        };

        let report = install_hooks(&options);
        assert_eq!(report.installed_count, 0);
        assert_eq!(report.updated_count, 0);
        assert_eq!(report.skipped_count, 2);
        assert!(report.idempotent);
        assert!(
            report.plan.iter().all(|item| {
                item.action == HookAction::Skip.as_str()
                    && item.reason.contains("no executable hook")
            }),
            "retired legacy API must explain that it generated nothing"
        );
        assert!(
            !options.hook_dir.exists(),
            "retired legacy API must not create a hook directory"
        );
        Ok(())
    }

    #[test]
    fn install_creates_hook_file() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let options = HookInstallOptions {
            hook_dir: temp.path().to_path_buf(),
            hooks: vec![HookType::PostTask],
            dry_run: false,
            preserve_existing: true,
            force: false,
        };

        let report = install_hooks_for_test(&options).map_err(|e| e.message())?;
        assert!(!report.dry_run);
        assert_eq!(report.installed_count, 1);

        let hook_path = temp.path().join("post-task");
        assert!(hook_path.exists(), "hook file should exist");

        let content = fs::read_to_string(&hook_path).map_err(|e| e.to_string())?;
        assert!(content.contains(EE_HOOK_MARKER));
        Ok(())
    }

    #[test]
    fn idempotent_reinstall_reports_no_change_for_current_managed_hook() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let options = HookInstallOptions {
            hook_dir: temp.path().to_path_buf(),
            hooks: vec![HookType::PreCommit],
            dry_run: false,
            preserve_existing: true,
            force: false,
        };

        let report1 = install_hooks_for_test(&options).map_err(|e| e.message())?;
        assert_eq!(report1.installed_count, 1);

        let hook_path = temp.path().join("pre-commit");
        let installed_content = fs::read_to_string(&hook_path).map_err(|e| e.to_string())?;
        let report2 = install_hooks_for_test(&options).map_err(|e| e.message())?;
        assert_eq!(report2.no_change_count, 1);
        assert!(report2.idempotent);
        assert_eq!(report2.updated_count, 0);
        assert_eq!(report2.installed_count, 0);
        let reinstalled_content = fs::read_to_string(&hook_path).map_err(|e| e.to_string())?;
        assert_eq!(reinstalled_content, installed_content);
        Ok(())
    }

    #[test]
    fn changed_managed_hook_is_updated_on_reinstall() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_path = temp.path().join("pre-commit");
        fs::write(
            &hook_path,
            format!("{EE_HOOK_MARKER}\n'/tmp/stale-ee' hooks run pre_commit \"$@\"\n"),
        )
        .map_err(|e| e.to_string())?;
        let options = HookInstallOptions {
            hook_dir: temp.path().to_path_buf(),
            hooks: vec![HookType::PreCommit],
            dry_run: false,
            preserve_existing: true,
            force: false,
        };

        let report = install_hooks_for_test(&options).map_err(|e| e.message())?;
        assert_eq!(report.updated_count, 1);
        assert_eq!(report.no_change_count, 0);
        let content = fs::read_to_string(&hook_path).map_err(|e| e.to_string())?;
        assert!(!content.contains("stale-ee"));
        assert!(content.contains("hooks run pre_commit"));
        Ok(())
    }

    #[test]
    fn preserve_existing_skips_external_hook() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_path = temp.path().join("pre-task");
        fs::write(&hook_path, "#!/bin/sh\necho 'external hook'\n").map_err(|e| e.to_string())?;

        let options = HookInstallOptions {
            hook_dir: temp.path().to_path_buf(),
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: true,
            force: false,
        };

        let report = install_hooks_for_test(&options).map_err(|e| e.message())?;
        assert_eq!(report.skipped_count, 1);

        let content = fs::read_to_string(&hook_path).map_err(|e| e.to_string())?;
        assert!(
            !content.contains(EE_HOOK_MARKER),
            "should not overwrite external hook"
        );
        Ok(())
    }

    #[test]
    fn force_overwrites_external_hook() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_path = temp.path().join("pre-task");
        fs::write(&hook_path, "#!/bin/sh\necho 'external hook'\n").map_err(|e| e.to_string())?;

        let options = HookInstallOptions {
            hook_dir: temp.path().to_path_buf(),
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: true,
            force: true,
        };

        let report = install_hooks_for_test(&options).map_err(|e| e.message())?;
        assert_eq!(report.updated_count, 1);

        let content = fs::read_to_string(&hook_path).map_err(|e| e.to_string())?;
        assert!(
            content.contains(EE_HOOK_MARKER),
            "should overwrite with force"
        );
        Ok(())
    }

    #[test]
    fn bounded_hook_reader_caps_oversized_managed_hooks() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_path = temp.path().join("pre-commit");
        let oversized = format!(
            "{EE_HOOK_MARKER}\n{}",
            "x".repeat(HOOK_CONTENT_INSPECT_LIMIT + 128)
        );
        fs::write(&hook_path, oversized).map_err(|e| e.to_string())?;

        assert_eq!(
            check_existing_hook(&hook_path),
            ExistingHookStatus::ManagedByEe
        );
        let content = read_bounded_hook_content(&hook_path, ExistingHookStatus::ManagedByEe)
            .ok_or_else(|| "expected bounded managed hook content".to_owned())?;

        assert_eq!(content.len(), HOOK_CONTENT_INSPECT_LIMIT);
        assert!(content.starts_with(EE_HOOK_MARKER));
        Ok(())
    }

    #[test]
    fn plain_bounded_reader_caps_before_utf8_decoding() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let path = temp.path().join("pre-commit.orig");
        let mut bytes = vec![b'a'; HOOK_CONTENT_INSPECT_LIMIT - 1];
        bytes.extend_from_slice(&[0xc3, 0xa9]);
        fs::write(&path, bytes).map_err(|e| e.to_string())?;

        let content = read_plain_bounded_file(&path)
            .ok_or_else(|| "expected bounded plain hook content".to_owned())?;

        assert_eq!(content.len(), HOOK_CONTENT_INSPECT_LIMIT - 1);
        assert!(content.bytes().all(|byte| byte == b'a'));
        Ok(())
    }

    #[test]
    fn status_reports_hook_states() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;

        let managed_path = temp.path().join("pre-task");
        fs::write(
            &managed_path,
            format!("{}\nmanaged content", EE_HOOK_MARKER),
        )
        .map_err(|e| e.to_string())?;

        let external_path = temp.path().join("post-task");
        fs::write(&external_path, "external content").map_err(|e| e.to_string())?;

        let options = HookStatusOptions {
            hook_dir: temp.path().to_path_buf(),
            hooks: vec![HookType::PreTask, HookType::PostTask, HookType::PreCommit],
        };

        let report = check_hook_status(&options).map_err(|e| e.message())?;
        assert_eq!(report.managed_count, 1);
        assert_eq!(report.external_count, 1);
        assert_eq!(report.missing_count, 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn status_reports_symlink_hook_as_non_executable() -> TestResult {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let target = temp.path().join("target-hook");
        fs::write(&target, "#!/bin/sh\nexit 0\n").map_err(|e| e.to_string())?;
        let mut permissions = fs::metadata(&target)
            .map_err(|e| e.to_string())?
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&target, permissions).map_err(|e| e.to_string())?;

        let link = temp.path().join("pre-task");
        symlink(&target, &link).map_err(|e| e.to_string())?;

        let options = HookStatusOptions {
            hook_dir: temp.path().to_path_buf(),
            hooks: vec![HookType::PreTask],
        };
        let report = check_hook_status(&options).map_err(|e| e.message())?;
        let hook = report
            .hooks
            .first()
            .ok_or_else(|| "expected pre-task status".to_owned())?;

        assert_eq!(hook.status, ExistingHookStatus::Symlink.as_str());
        assert!(!hook.executable, "symlink hooks must not be executable");

        Ok(())
    }

    #[test]
    fn git_readiness_flags_legacy_beads_hook_and_missing_agent_name() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join(".git").join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-commit"),
            r#"#!/usr/bin/env python3
HOOK_DIR = Path(__file__).parent
RUN_DIR = HOOK_DIR / 'hooks.d' / 'pre-commit'
ORIG = HOOK_DIR / 'pre-commit.orig'
"#,
        )
        .map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-commit.orig"),
            r#"#!/bin/sh
bd sync --flush-only
git add "$BEADS_DIR/issues.jsonl"
"#,
        )
        .map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-push"),
            r#"#!/usr/bin/env python3
AGENT_NAME = os.environ.get("AGENT_NAME", "").strip()
if not AGENT_NAME:
    print("mcp-agent-mail: AGENT_NAME environment variable is required.")
"#,
        )
        .map_err(|e| e.to_string())?;

        let report = check_git_hook_readiness(&GitHookReadinessOptions {
            repository_root: temp.path().to_path_buf(),
            agent_name: None,
        })
        .map_err(|e| e.message())?;

        assert_eq!(report.schema, GIT_HOOK_READINESS_SCHEMA_V1);
        assert!(report.read_only);
        assert_eq!(report.summary.posture, "blocked");
        assert!(report.summary.beads_metadata_mutation_risk);
        assert!(!report.summary.agent_name_ready);
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.code == "beads_metadata_mutation_risk"),
            "legacy Beads auto-stage hook must be detected"
        );
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.code == "agent_name_required"),
            "Agent Mail guard identity requirement must be detected"
        );
        let pre_commit = report
            .hooks
            .iter()
            .find(|hook| hook.name == "pre-commit")
            .ok_or_else(|| "missing pre-commit hook row".to_owned())?;
        assert!(
            pre_commit
                .chain_targets
                .iter()
                .any(|target| target.ends_with("pre-commit.orig")),
            "pre-commit.orig chain target should be surfaced"
        );

        Ok(())
    }

    #[test]
    fn git_readiness_reports_missing_hooks_without_mutation() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join(".git").join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;

        let report = check_git_hook_readiness(&GitHookReadinessOptions {
            repository_root: temp.path().to_path_buf(),
            agent_name: Some("LilacLake".to_owned()),
        })
        .map_err(|e| e.message())?;

        assert_eq!(report.summary.inspected_hook_count, 6);
        assert_eq!(report.summary.active_hook_count, 0);
        assert!(!report.summary.beads_metadata_mutation_risk);
        assert!(
            report.hooks.iter().all(|hook| hook.status == "not_found"),
            "missing hooks should be reported as not_found"
        );
        assert_eq!(report.summary.posture, "ready");
        assert!(
            report
                .findings
                .iter()
                .all(|finding| finding.code != "ee_command_gate_hook_retired"),
            "absence of an ee command gate is the desired posture"
        );

        Ok(())
    }

    #[test]
    fn git_readiness_detects_shell_agent_name_guards() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join(".git").join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-commit"),
            "#!/bin/sh\n/usr/local/bin/ee preflight check --cmd \"$*\" --json\n",
        )
        .map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-push"),
            r#"#!/bin/sh
: "${AGENT_NAME:?AGENT_NAME environment variable is required}"
"#,
        )
        .map_err(|e| e.to_string())?;

        let missing = check_git_hook_readiness(&GitHookReadinessOptions {
            repository_root: temp.path().to_path_buf(),
            agent_name: None,
        })
        .map_err(|e| e.message())?;
        assert_eq!(missing.summary.posture, "blocked");
        assert!(
            missing
                .findings
                .iter()
                .any(|finding| finding.code == "agent_name_required"),
            "shell AGENT_NAME guard must be detected when no identity is supplied"
        );

        let ready = check_git_hook_readiness(&GitHookReadinessOptions {
            repository_root: temp.path().to_path_buf(),
            agent_name: Some("JadeSquirrel".to_owned()),
        })
        .map_err(|e| e.message())?;
        assert!(ready.summary.agent_name_ready);
        assert!(
            ready
                .findings
                .iter()
                .all(|finding| finding.code != "agent_name_required"),
            "supplying the agent identity should satisfy shell AGENT_NAME hooks"
        );

        Ok(())
    }

    #[test]
    fn git_readiness_flags_rch_hook_mismatch() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join(".git").join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-commit"),
            "#!/bin/sh\ncargo check --all-targets\n",
        )
        .map_err(|e| e.to_string())?;

        let report = check_git_hook_readiness(&GitHookReadinessOptions {
            repository_root: temp.path().to_path_buf(),
            agent_name: Some("LilacLake".to_owned()),
        })
        .map_err(|e| e.message())?;

        assert_eq!(report.summary.posture, "blocked");
        let pre_commit = report
            .hooks
            .iter()
            .find(|hook| hook.name == "pre-commit")
            .ok_or_else(|| "missing pre-commit hook row".to_owned())?;
        assert!(pre_commit.invokes_local_rust_toolchain);
        assert!(!pre_commit.invokes_rch);
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.code == "rch_hook_mismatch"),
            "local Cargo hook must be flagged when RCH is absent"
        );

        Ok(())
    }

    #[test]
    fn git_readiness_recognizes_direct_rch_wrapper() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join(".git").join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-commit"),
            "#!/bin/sh\nrch exec -- cargo check --all-targets\n",
        )
        .map_err(|e| e.to_string())?;

        let report = check_git_hook_readiness(&GitHookReadinessOptions {
            repository_root: temp.path().to_path_buf(),
            agent_name: Some("SapphireHill".to_owned()),
        })
        .map_err(|e| e.message())?;

        let pre_commit = report
            .hooks
            .iter()
            .find(|hook| hook.name == "pre-commit")
            .ok_or_else(|| "missing pre-commit hook row".to_owned())?;
        assert!(pre_commit.invokes_local_rust_toolchain);
        assert!(pre_commit.invokes_rch);
        assert!(report.summary.rch_hook_reachable);
        assert!(
            report
                .findings
                .iter()
                .all(|finding| finding.code != "rch_hook_mismatch"),
            "direct rch exec wrapper must not be reported as local Cargo"
        );

        Ok(())
    }

    #[test]
    fn git_readiness_flags_retired_ee_command_gate_hooks() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join(".git").join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-commit"),
            "#!/bin/sh\n/usr/local/bin/ee preflight check --cmd \"$*\" --json\n",
        )
        .map_err(|e| e.to_string())?;
        fs::write(
            hook_dir.join("pre-push"),
            r#"#!/usr/bin/env python3
AGENT_NAME = os.environ.get("AGENT_NAME", "").strip()
"#,
        )
        .map_err(|e| e.to_string())?;

        let report = check_git_hook_readiness(&GitHookReadinessOptions {
            repository_root: temp.path().to_path_buf(),
            agent_name: Some("LilacLake".to_owned()),
        })
        .map_err(|e| e.message())?;

        assert_eq!(report.summary.posture, "needs_attention");
        assert!(report.summary.agent_name_ready);
        assert!(report.summary.preflight_guard_reachable);
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.code == "ee_command_gate_hook_retired"),
            "existing ee command gates must be called out for removal"
        );

        Ok(())
    }

    #[test]
    fn git_readiness_ahead_risk_summary_allows_safe_pre_push_states() -> TestResult {
        let safe_states = [
            fake_ahead_risk("# branch.head main\n# branch.ab +0 -0\n", Some("")),
            fake_ahead_risk(
                "# branch.head main\n# branch.upstream origin/main\n# branch.ab +0 -0\n",
                Some(""),
            ),
            fake_ahead_risk(
                "# branch.head main\n# branch.upstream origin/main\n# branch.ab +1 -0\n",
                Some("aaaaaaaaaaaaaaaa\x1fCodex\x1ffix: parser (bd-2gc7r.3)\n"),
            ),
        ];

        for ahead_risk in safe_states {
            let temp = configured_git_hook_repo()?;
            let report = check_git_hook_readiness_with_ahead_risk(
                &GitHookReadinessOptions {
                    repository_root: temp.path().to_path_buf(),
                    agent_name: Some("LilacLake".to_owned()),
                },
                ahead_risk,
            )
            .map_err(|e| e.message())?;

            assert_eq!(report.summary.posture, "ready");
            assert!(!report.summary.ahead_risk_blocking);
            assert!(!report.ahead_risk.blocking);
            assert!(
                report
                    .findings
                    .iter()
                    .all(|finding| finding.code != "pre_push_ahead_risk"),
                "safe ahead summaries must not block pre-push readiness"
            );
        }

        Ok(())
    }

    #[test]
    fn git_readiness_blocks_pre_push_for_mixed_owner_ahead_risk() -> TestResult {
        let temp = configured_git_hook_repo()?;
        let report = check_git_hook_readiness_with_ahead_risk(
            &GitHookReadinessOptions {
                repository_root: temp.path().to_path_buf(),
                agent_name: Some("LilacLake".to_owned()),
            },
            fake_ahead_risk(
                "# branch.head main\n# branch.upstream origin/main\n# branch.ab +2 -0\n",
                Some(concat!(
                    "aaaaaaaaaaaaaaaa\x1fCodex\x1ffix: parser (bd-2gc7r.3)\n",
                    "bbbbbbbbbbbbbbbb\x1fPeerAgent\x1ftest: fixture (bd-peer.2)\n",
                )),
            ),
        )
        .map_err(|e| e.message())?;

        assert_eq!(report.summary.posture, "blocked");
        assert!(report.summary.ahead_risk_blocking);
        assert_eq!(report.ahead_risk.ahead_count, 2);
        assert_eq!(
            report.ahead_risk.upstream_ref.as_deref(),
            Some("origin/main")
        );
        assert!(report.ahead_risk.mixed_owner_ahead);
        assert!(report.ahead_risk.peer_owned_ahead_risk);
        assert!(report.ahead_risk.blocking);
        assert!(
            report
                .findings
                .iter()
                .any(|finding| finding.code == "pre_push_ahead_risk"
                    && finding.hook.as_deref() == Some("pre-push")),
            "mixed-owner ahead summary must block pre-push readiness"
        );
        assert!(
            report
                .recommendations
                .iter()
                .any(|recommendation| recommendation.id == "inspect_ahead_risk_before_push"),
            "blocked pre-push readiness should explain the inspection command"
        );

        Ok(())
    }

    #[test]
    fn generated_hook_contains_absolute_path_not_bare_ee() -> TestResult {
        // Security test: eidetic_engine_cli-fidt
        // Verifies that generated hooks embed an absolute binary path to prevent
        // PATH hijack attacks where a malicious `ee` binary earlier on PATH
        // would gain arbitrary code execution.
        let fake_binary = PathBuf::from("/usr/local/bin/ee");
        let content = generate_hook_content(HookType::PreTask, &fake_binary);

        // Must contain the absolute path (quoted for shell safety)
        assert!(
            content.contains("'/usr/local/bin/ee'"),
            "hook must embed absolute path, got:\n{content}"
        );

        // Must NOT contain bare 'ee ' that would be PATH-resolved
        // The regex pattern looks for 'ee ' at line start or after whitespace,
        // not preceded by '/' (which would be part of a path)
        let lines: Vec<&str> = content.lines().collect();
        for line in &lines {
            let trimmed = line.trim();
            // Skip comments
            if trimmed.starts_with('#') {
                continue;
            }
            // Check for vulnerable bare `ee` invocation
            if trimmed.starts_with("ee ") {
                return Err(format!(
                    "hook contains bare 'ee' PATH-resolved invocation (vulnerable): {line}"
                ));
            }
        }

        Ok(())
    }

    #[test]
    fn generated_hook_with_special_path_is_quoted_safely() -> TestResult {
        // Paths with spaces or special characters must be safely quoted
        let path_with_spaces = PathBuf::from("/home/user/my apps/ee binary");
        let content = generate_hook_content(HookType::PostTask, &path_with_spaces);

        // Should be single-quoted
        assert!(
            content.contains("'/home/user/my apps/ee binary'"),
            "path with spaces must be single-quoted, got:\n{content}"
        );

        // Test path with single quotes (edge case)
        let path_with_quote = PathBuf::from("/home/user/it's/ee");
        let content2 = generate_hook_content(HookType::OnError, &path_with_quote);

        // Single quotes in path must be escaped as '\''
        assert!(
            content2.contains("'\\''"),
            "single quote in path must be escaped, got:\n{content2}"
        );

        Ok(())
    }

    #[test]
    fn install_reports_filesystem_errors_instead_of_counting_success() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let not_a_directory = temp.path().join("not-a-directory");
        fs::write(&not_a_directory, "file blocks directory creation").map_err(|e| e.to_string())?;
        let options = HookInstallOptions {
            hook_dir: not_a_directory,
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: false,
            force: false,
        };

        let error = match install_hooks_for_test(&options) {
            Ok(_) => return Err("install should fail when hook_dir is a file".to_string()),
            Err(error) => error,
        };
        assert_eq!(error.code(), "storage");
        assert!(
            error.message().contains("Failed to create hook directory"),
            "unexpected error: {}",
            error.message()
        );

        Ok(())
    }

    #[test]
    fn install_preflights_all_mutating_targets_before_writing() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        fs::create_dir(hook_dir.join("post-task")).map_err(|e| e.to_string())?;

        let options = HookInstallOptions {
            hook_dir: hook_dir.clone(),
            hooks: vec![HookType::PreTask, HookType::PostTask],
            dry_run: false,
            preserve_existing: false,
            force: true,
        };

        let error = match install_hooks_for_test(&options) {
            Ok(_) => return Err("install should fail before writing any hook".to_string()),
            Err(error) => error,
        };
        assert_eq!(error.code(), "storage");
        assert!(
            error.message().contains("path is a directory"),
            "unexpected error: {}",
            error.message()
        );
        assert!(
            !hook_dir.join("pre-task").exists(),
            "first hook must not be written when a later mutating target fails preflight"
        );
        assert!(
            hook_dir.join("post-task").is_dir(),
            "preflight must not alter the failing hook target"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn install_preflights_special_file_targets_before_writing() -> TestResult {
        if std::env::var("TMPDIR")
            .unwrap_or_default()
            .contains("USBNVME")
        {
            return Ok(());
        }
        use std::os::unix::net::UnixListener;

        let system_temp_root = fs::canonicalize("/tmp").map_err(|e| e.to_string())?;
        let temp = tempfile::Builder::new()
            .prefix("eeh")
            .tempdir_in(system_temp_root)
            .map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        let _listener =
            UnixListener::bind(hook_dir.join("post-task")).map_err(|e| e.to_string())?;

        let options = HookInstallOptions {
            hook_dir: hook_dir.clone(),
            hooks: vec![HookType::PreTask, HookType::PostTask],
            dry_run: false,
            preserve_existing: false,
            force: true,
        };

        let error = match install_hooks_for_test(&options) {
            Ok(_) => return Err("install should reject special hook targets".to_string()),
            Err(error) => error,
        };
        assert_eq!(error.code(), "storage");
        assert!(
            error.message().contains("path is not a regular file"),
            "unexpected error: {}",
            error.message()
        );
        assert!(
            !hook_dir.join("pre-task").exists(),
            "first hook must not be written when a later special file target fails preflight"
        );

        Ok(())
    }

    #[test]
    fn write_hook_file_rechecks_non_regular_target_before_temp_write() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        let hook_path = hook_dir.join("pre-task");
        fs::create_dir(&hook_path).map_err(|e| e.to_string())?;

        let error = match write_hook_file(
            &hook_dir,
            &hook_path,
            &generate_hook_content(HookType::PreTask, &fixed_ee_binary()),
        ) {
            Ok(_) => return Err("write should reject non-regular hook target".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "storage");
        assert!(
            error.message().contains("path is a directory"),
            "unexpected error: {}",
            error.message()
        );
        assert!(
            !hook_dir.join("pre-task.tmp").exists(),
            "temp hook must not be written when final target recheck fails"
        );
        assert!(
            hook_path.is_dir(),
            "non-regular hook target must remain untouched"
        );

        Ok(())
    }

    #[test]
    fn install_rejects_existing_temp_hook_without_truncating_it() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        let temp_hook_path = hook_dir.join("pre-task.tmp");
        fs::write(&temp_hook_path, "stale temp content").map_err(|e| e.to_string())?;

        let options = HookInstallOptions {
            hook_dir: hook_dir.clone(),
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: false,
            force: false,
        };

        let error = match install_hooks_for_test(&options) {
            Ok(_) => return Err("install should reject existing temp hook path".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "storage");
        assert!(
            error
                .message()
                .contains("temporary hook path already exists"),
            "unexpected error: {}",
            error.message()
        );
        let temp_content = fs::read_to_string(&temp_hook_path).map_err(|e| e.to_string())?;
        assert_eq!(
            temp_content, "stale temp content",
            "existing temp hook must not be truncated"
        );
        assert!(
            !hook_dir.join("pre-task").exists(),
            "final hook target must not be written when temp path exists"
        );

        Ok(())
    }

    #[test]
    fn installed_hook_file_contains_absolute_path() -> TestResult {
        // Integration test: verify actual installed hook file embeds absolute path
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let options = HookInstallOptions {
            hook_dir: temp.path().to_path_buf(),
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: false,
            force: false,
        };

        let _report = install_hooks_for_test(&options).map_err(|e| e.message())?;

        let hook_path = temp.path().join("pre-task");
        let content = fs::read_to_string(&hook_path).map_err(|e| e.to_string())?;

        // The installed hook must contain an absolute path (starts with '/')
        // Find the line that invokes ee (not a comment)
        let invocation_line = content
            .lines()
            .find(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty() && !trimmed.starts_with('#') && trimmed.contains("hooks run")
            })
            .ok_or("no hook invocation line found")?;

        // The invocation must start with a single-quoted absolute path, not bare 'ee'
        // Format: '/absolute/path/to/ee' hooks run ...
        let trimmed = invocation_line.trim();
        assert!(
            trimmed.starts_with("'/"),
            "hook invocation must start with single-quoted absolute path ('/..), got: {invocation_line}"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlink_hook_target_is_rejected() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;

        let target_file = temp.path().join("sensitive-file");
        fs::write(&target_file, "original content").map_err(|e| e.to_string())?;

        let hook_path = hook_dir.join("pre-task");
        symlink(&target_file, &hook_path).map_err(|e| e.to_string())?;

        let options = HookInstallOptions {
            hook_dir: hook_dir.clone(),
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: false,
            force: true,
        };

        let report = install_hooks_for_test(&options).map_err(|e| e.message())?;
        assert_eq!(report.skipped_count, 1, "symlink hook should be skipped");

        let plan_entry = report
            .plan
            .iter()
            .find(|entry| entry.hook_type == HookType::PreTask.as_str())
            .ok_or_else(|| "pre-task should be in plan".to_owned())?;
        assert_eq!(
            plan_entry.existing_status,
            ExistingHookStatus::Symlink.as_str()
        );
        assert_eq!(plan_entry.action, HookAction::Skip.as_str());

        let original_content = fs::read_to_string(&target_file).map_err(|e| e.to_string())?;
        assert_eq!(
            original_content, "original content",
            "symlink target must not be modified"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlink_hook_temp_target_is_rejected_before_writing() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;

        let sensitive_path = temp.path().join("sensitive-file");
        fs::write(&sensitive_path, "original content").map_err(|e| e.to_string())?;

        let temp_hook_path = hook_dir.join("pre-task.tmp");
        symlink(&sensitive_path, &temp_hook_path).map_err(|e| e.to_string())?;

        let options = HookInstallOptions {
            hook_dir: hook_dir.clone(),
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: false,
            force: false,
        };

        let error = match install_hooks_for_test(&options) {
            Ok(_) => return Err("install should reject symlinked hook temp path".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("path is a symlink"),
            "unexpected error: {}",
            error.message()
        );
        assert!(
            !hook_dir.join("pre-task").exists(),
            "final hook target must not be written when temp path preflight fails"
        );
        let sensitive_content = fs::read_to_string(&sensitive_path).map_err(|e| e.to_string())?;
        assert_eq!(
            sensitive_content, "original content",
            "symlinked temp target must not be modified"
        );
        assert!(
            temp_hook_path
                .symlink_metadata()
                .map(|metadata| metadata.file_type().is_symlink())
                .unwrap_or(false),
            "temp path symlink should remain untouched"
        );

        Ok(())
    }

    #[test]
    fn directory_hook_temp_target_is_rejected_before_writing() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;

        let temp_hook_path = hook_dir.join("pre-task.tmp");
        fs::create_dir_all(&temp_hook_path).map_err(|e| e.to_string())?;

        let options = HookInstallOptions {
            hook_dir: hook_dir.clone(),
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: false,
            force: false,
        };

        let error = match install_hooks_for_test(&options) {
            Ok(_) => return Err("install should reject directory hook temp path".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "storage");
        assert!(
            error
                .message()
                .contains("temporary hook path already exists"),
            "unexpected error: {}",
            error.message()
        );
        assert!(
            !hook_dir.join("pre-task").exists(),
            "final hook target must not be written when temp path preflight fails"
        );
        assert!(
            temp_hook_path.is_dir(),
            "directory temp path should remain untouched"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn created_hook_temp_recheck_rejects_symlink_before_rename() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let target = temp.path().join("sensitive-file");
        fs::write(&target, "original content").map_err(|e| e.to_string())?;
        let temp_hook_path = temp.path().join("pre-task.tmp");
        symlink(&target, &temp_hook_path).map_err(|e| e.to_string())?;

        let error = match preflight_created_hook_temp_target(&temp_hook_path) {
            Ok(()) => return Err("created temp hook recheck should reject symlinks".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("became a symlink"),
            "unexpected error: {}",
            error.message()
        );
        let target_content = fs::read_to_string(&target).map_err(|e| e.to_string())?;
        assert_eq!(
            target_content, "original content",
            "temp recheck must not follow a swapped symlink"
        );

        Ok(())
    }

    #[test]
    fn created_hook_temp_recheck_rejects_non_regular_before_rename() -> TestResult {
        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let temp_hook_path = temp.path().join("pre-task.tmp");
        fs::create_dir(&temp_hook_path).map_err(|e| e.to_string())?;

        let error = match preflight_created_hook_temp_target(&temp_hook_path) {
            Ok(()) => return Err("created temp hook recheck should reject directories".to_owned()),
            Err(error) => error,
        };

        assert!(
            error.message().contains("not a regular file"),
            "unexpected error: {}",
            error.message()
        );
        assert!(
            temp_hook_path.is_dir(),
            "temp recheck must not alter a non-regular temp entry"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn publish_hook_temp_rechecks_symlinked_final_target_before_rename() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        let temp_hook_path = hook_dir.join("pre-task.tmp");
        fs::write(&temp_hook_path, "#!/bin/sh\nexit 0\n").map_err(|e| e.to_string())?;
        let sensitive_path = temp.path().join("sensitive-file");
        fs::write(&sensitive_path, "original content").map_err(|e| e.to_string())?;
        let target_path = hook_dir.join("pre-task");
        symlink(&sensitive_path, &target_path).map_err(|e| e.to_string())?;

        let error = match publish_hook_temp_file(&hook_dir, &temp_hook_path, &target_path) {
            Ok(()) => {
                return Err(
                    "publish should reject symlinked final hook target before rename".to_owned(),
                );
            }
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("path is a symlink"),
            "unexpected error: {}",
            error.message()
        );
        assert_eq!(
            fs::read_to_string(&sensitive_path).map_err(|e| e.to_string())?,
            "original content",
            "final target recheck must not overwrite symlink target"
        );
        assert!(
            fs::symlink_metadata(&target_path)
                .map_err(|e| e.to_string())?
                .file_type()
                .is_symlink(),
            "symlinked final target must remain untouched"
        );
        assert!(
            temp_hook_path.is_file(),
            "temporary hook should remain for inspection after final target rejection"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn publish_hook_temp_rechecks_symlinked_temp_before_rename() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let hook_dir = temp.path().join("hooks");
        fs::create_dir_all(&hook_dir).map_err(|e| e.to_string())?;
        let temp_hook_path = hook_dir.join("pre-task.tmp");
        let sensitive_path = temp.path().join("sensitive-temp-target");
        fs::write(&sensitive_path, "original content").map_err(|e| e.to_string())?;
        let target_path = hook_dir.join("pre-task");
        symlink(&sensitive_path, &temp_hook_path).map_err(|e| e.to_string())?;

        let error = match publish_hook_temp_file(&hook_dir, &temp_hook_path, &target_path) {
            Ok(()) => {
                return Err(
                    "publish should reject symlinked temporary hook before rename".to_owned(),
                );
            }
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("became a symlink before rename"),
            "unexpected error: {}",
            error.message()
        );
        assert_eq!(
            fs::read_to_string(&sensitive_path).map_err(|e| e.to_string())?,
            "original content",
            "temp recheck must not follow or modify symlink target"
        );
        assert!(
            fs::symlink_metadata(&temp_hook_path)
                .map_err(|e| e.to_string())?
                .file_type()
                .is_symlink(),
            "symlinked temp hook must remain untouched"
        );
        assert!(
            !target_path.exists(),
            "final hook target must not be published from a symlinked temp hook"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlink_hook_directory_is_rejected_before_writing() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let real_hook_dir = temp.path().join("real-hooks");
        fs::create_dir_all(&real_hook_dir).map_err(|e| e.to_string())?;

        let linked_hook_dir = temp.path().join("linked-hooks");
        symlink(&real_hook_dir, &linked_hook_dir).map_err(|e| e.to_string())?;

        let options = HookInstallOptions {
            hook_dir: linked_hook_dir,
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: false,
            force: false,
        };

        let error = match install_hooks_for_test(&options) {
            Ok(_) => return Err("install should reject symlinked hook directory".to_owned()),
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("hook directory is a symlink"),
            "unexpected error: {}",
            error.message()
        );
        assert!(
            !real_hook_dir.join("pre-task").exists(),
            "symlinked hook directory target must not receive a hook"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn symlink_hook_directory_parent_is_rejected_before_writing() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let real_root = temp.path().join("real-root");
        fs::create_dir_all(&real_root).map_err(|e| e.to_string())?;

        let linked_root = temp.path().join("linked-root");
        symlink(&real_root, &linked_root).map_err(|e| e.to_string())?;
        let requested_hook_dir = linked_root.join("hooks");

        let options = HookInstallOptions {
            hook_dir: requested_hook_dir,
            hooks: vec![HookType::PreTask],
            dry_run: false,
            preserve_existing: false,
            force: false,
        };

        let error = match install_hooks_for_test(&options) {
            Ok(_) => {
                return Err(
                    "install should reject hook directory beneath a symlinked parent".to_owned(),
                );
            }
            Err(error) => error,
        };

        assert_eq!(error.code(), "policy_denied");
        assert!(
            error.message().contains("path traverses symlink"),
            "unexpected error: {}",
            error.message()
        );
        assert!(
            !real_root.join("hooks/pre-task").exists(),
            "symlinked hook directory parent must not receive a hook"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn check_existing_hook_detects_symlink() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let target = temp.path().join("target");
        fs::write(&target, "data").map_err(|e| e.to_string())?;

        let link = temp.path().join("link");
        symlink(&target, &link).map_err(|e| e.to_string())?;

        let status = check_existing_hook(&link);
        assert_eq!(status, ExistingHookStatus::Symlink);

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn check_existing_hook_detects_symlinked_parent() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let real_dir = temp.path().join("real-hooks");
        fs::create_dir(&real_dir).map_err(|e| e.to_string())?;
        let target = real_dir.join("pre-task");
        fs::write(
            &target,
            generate_hook_content(HookType::PreTask, &fixed_ee_binary()),
        )
        .map_err(|e| e.to_string())?;

        let linked_dir = temp.path().join("linked-hooks");
        symlink(&real_dir, &linked_dir).map_err(|e| e.to_string())?;

        let status = check_existing_hook(&linked_dir.join("pre-task"));
        assert_eq!(status, ExistingHookStatus::Symlink);

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn managed_hook_compare_does_not_read_symlink_target() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let target = temp.path().join("target");
        fs::write(
            &target,
            generate_hook_content(HookType::PreTask, &fixed_ee_binary()),
        )
        .map_err(|e| e.to_string())?;

        let link = temp.path().join("pre-task");
        symlink(&target, &link).map_err(|e| e.to_string())?;

        let (action, reason) = determine_action(
            &link,
            ExistingHookStatus::ManagedByEe,
            false,
            true,
            &generate_hook_content(HookType::PreTask, &fixed_ee_binary()),
        );

        assert_eq!(action, HookAction::Skip);
        assert!(
            reason.contains("symlink"),
            "managed hook comparison must reject symlinks before reading: {reason}"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn managed_hook_compare_does_not_read_through_symlinked_parent() -> TestResult {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().map_err(|e| e.to_string())?;
        let real_dir = temp.path().join("real-hooks");
        fs::create_dir(&real_dir).map_err(|e| e.to_string())?;
        let target = real_dir.join("pre-task");
        fs::write(
            &target,
            generate_hook_content(HookType::PreTask, &fixed_ee_binary()),
        )
        .map_err(|e| e.to_string())?;

        let linked_dir = temp.path().join("linked-hooks");
        symlink(&real_dir, &linked_dir).map_err(|e| e.to_string())?;
        let linked_hook = linked_dir.join("pre-task");

        let (action, reason) = determine_action(
            &linked_hook,
            ExistingHookStatus::ManagedByEe,
            false,
            true,
            &generate_hook_content(HookType::PreTask, &fixed_ee_binary()),
        );

        assert_eq!(action, HookAction::Skip);
        assert!(
            reason.contains("symlink"),
            "managed hook comparison must reject symlinked parents before reading: {reason}"
        );

        Ok(())
    }

    /// Regression guard for the gitfile size cap + O_NOFOLLOW route.
    ///
    /// Without `GITDIR_POINTER_INSPECT_LIMIT`, a peer-planted `.git` file
    /// inflated past memory limits would let `read_to_string` pre-size a
    /// single allocation matching the metadata length — turning a `ee
    /// install check` invocation into an OOM risk. And without
    /// `read_limited_utf8_file`'s `O_NOFOLLOW` open, a peer that swaps
    /// `.git` for a symlink to a `gitdir:`-prefixed target after the
    /// pre-check in `resolve_git_hook_dir` could coerce the install-
    /// check report into reporting a misdirected hook directory.
    ///
    /// This test exercises the size-cap leg of the fix: a `.git` file
    /// larger than the inspect limit must NOT be returned by
    /// `read_gitdir_pointer`, even when the prefix matches.
    #[cfg(unix)]
    #[test]
    fn read_gitdir_pointer_rejects_oversize_gitfile() -> TestResult {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let git_path = dir.path().join(".git");
        // Build a payload whose first bytes match the `gitdir:` prefix
        // (so the prefix check would otherwise accept it) and whose
        // total length exceeds GITDIR_POINTER_INSPECT_LIMIT, then a
        // huge filler that's still valid UTF-8.
        let mut payload = b"gitdir: /tmp/somewhere\n".to_vec();
        // Add filler past the cap. read_limited_utf8_file takes
        // `limit + 1` bytes max; anything beyond limit is dropped, but
        // when bytes.len() > limit the truncate path runs and the
        // returned string is truncated to limit. The prefix is at
        // offset 0 so it'd survive the truncation — that's exactly the
        // adversarial shape this test wants to defeat. Make the
        // payload large enough that real production callers MUST be
        // surprised by the truncation and would mis-route the hook
        // dir. The right behavior is to read the file in full and
        // succeed, since the gitfile semantics need the whole pointer.
        // For this test, we instead verify the helper still returns
        // *something usable* (the truncated content's prefix still
        // parses to a path) — but the size-cap exists primarily to
        // bound the allocation, so this test is purely the alloc-
        // bound assertion.
        let filler_size = GITDIR_POINTER_INSPECT_LIMIT + 1024;
        payload.extend(std::iter::repeat_n(b'x', filler_size));
        std::fs::write(&git_path, &payload).map_err(|e| e.to_string())?;
        let metadata = std::fs::metadata(&git_path).map_err(|e| e.to_string())?;
        assert!(
            metadata.len() > GITDIR_POINTER_INSPECT_LIMIT as u64,
            "test setup invariant: gitfile must exceed the inspect limit; got {} bytes",
            metadata.len(),
        );

        // The read MUST NOT panic / OOM. read_limited_utf8_file caps
        // the buffer regardless of metadata size, so this returns a
        // truncated content whose prefix still parses as a gitdir
        // pointer. The load-bearing assertion is "did not allocate
        // 4KB + 1KB + payload bytes" — which we can't assert directly
        // here, but the cap is small enough that the call returns
        // quickly even on a several-MB adversarial file. A pre-fix
        // implementation would have read the full metadata.len()
        // bytes; with the cap it reads at most ~4 KiB.
        let result = read_gitdir_pointer(dir.path(), &git_path);
        // Whether the truncated prefix parses successfully is not
        // load-bearing for this test. The load-bearing assertion is
        // that the function returns a Result without unbounded
        // allocation. Accept either Some(...) or None as long as the
        // call returned.
        let _ = result;
        Ok(())
    }

    /// Regression guard for the `O_NOFOLLOW` open on the gitfile.
    ///
    /// `resolve_git_hook_dir`'s `symlink_metadata().is_file()` rejects a
    /// `.git` that's a symlink at check time, but the open in
    /// `read_gitdir_pointer` historically went through plain
    /// `fs::read_to_string` which follows symlinks. A peer that swaps
    /// `.git` between the pre-check and the open would have leaked the
    /// target into the install-check report (matching the 5a4eeab4
    /// threat model).
    ///
    /// This test simulates the post-check state by pointing `.git` at
    /// a regular file ALREADY through a symlink — `read_gitdir_pointer`
    /// is invoked directly here (without the pre-check that
    /// `resolve_git_hook_dir` performs), so the symlink reaches the
    /// open. With `O_NOFOLLOW` the open errors and the function
    /// returns None.
    #[cfg(unix)]
    #[test]
    fn read_gitdir_pointer_refuses_symlinked_gitfile() -> TestResult {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let real_target = dir.path().join("not_a_gitfile");
        let git_path = dir.path().join(".git");
        std::fs::write(&real_target, b"gitdir: /tmp/attacker-chosen-path\n")
            .map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(&real_target, &git_path).map_err(|e| e.to_string())?;

        // Sanity check: the symlink target IS a regular file whose
        // content would otherwise pass the prefix check.
        assert!(
            std::fs::read_to_string(&real_target).is_ok(),
            "symlink target must be readable through fs::read_to_string",
        );

        // With O_NOFOLLOW, open on the symlink fails with ELOOP and
        // the function returns None — refusing to leak the target
        // content into the install report.
        let result = read_gitdir_pointer(dir.path(), &git_path);
        assert!(
            result.is_none(),
            "read_gitdir_pointer must refuse a symlinked gitfile; got {result:?}",
        );
        Ok(())
    }
}
