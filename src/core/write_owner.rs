//! Single-write-owner actor for serialized database writes (ADR-0013).
//!
//! All durable writes flow through a single-writer actor to prevent SQLITE_BUSY
//! races between concurrent `ee` invocations. Write requests are submitted to a
//! bounded channel and processed serially in FIFO order.
//!
//! # Architecture
//!
//! ```text
//! ┌─────────────┐     ┌─────────────┐     ┌─────────────┐
//! │  Caller 1   │     │  Caller 2   │     │  Caller N   │
//! └──────┬──────┘     └──────┬──────┘     └──────┬──────┘
//!        │                   │                   │
//!        │ submit(request)   │                   │
//!        ▼                   ▼                   ▼
//! ┌──────────────────────────────────────────────────────┐
//! │                   MPSC Channel                        │
//! │              (bounded, FIFO order)                    │
//! └──────────────────────────┬───────────────────────────┘
//!                            │
//!                            ▼
//!                    ┌───────────────┐
//!                    │  WriteOwner   │
//!                    │  (single Rx)  │
//!                    └───────┬───────┘
//!                            │
//!                            ▼
//!                    ┌───────────────┐
//!                    │   Database    │
//!                    │   (serial)    │
//!                    └───────────────┘
//! ```
//!
//! # Cancel Safety
//!
//! Uses asupersync's two-phase reserve/commit pattern:
//! - If cancelled during reserve: request is not queued
//! - If cancelled after reserve: permit drop aborts cleanly
//! - Response arrives via oneshot channel

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwapOption;
use asupersync::Outcome;
use asupersync::channel::{mpsc, oneshot};
use asupersync::cx::Cx;
use asupersync::time::sleep as asupersync_sleep;
use crossbeam_queue::ArrayQueue;
use serde::Serialize;

use super::duration_millis_saturating;

use crate::config::WriteConfig;
use crate::models::DomainError;
use crate::search::HashEmbedder;

/// Schema for write owner status response.
pub const WRITE_OWNER_STATUS_SCHEMA_V1: &str = "ee.write_owner.status.v1";

/// Schema for write owner busy error.
pub const WRITE_OWNER_BUSY_SCHEMA_V1: &str = "ee.write_owner.busy.v1";

/// Schema for write spool status response.
pub const WRITE_SPOOL_STATUS_SCHEMA_V1: &str = "ee.write_spool.status.v1";

/// Schema for write spool backpressure errors.
pub const WRITE_SPOOL_BACKPRESSURE_SCHEMA_V1: &str = "ee.write_spool.backpressure.v1";

/// Schema for the durable write-spool crash-recovery state marker.
pub const WRITE_SPOOL_RECOVERY_STATE_SCHEMA_V1: &str = "ee.write_spool.recovery_state.v1";

/// Redaction posture for group-commit write-intake telemetry.
pub const WRITE_GROUP_COMMIT_REDACTION_STATUS: &str = "counts_latencies_no_content";

/// Schema for write-immune per-source write stream statistics.
pub const WRITE_IMMUNE_SOURCE_STATS_SCHEMA_V1: &str = "ee.write_immune.source_stats.v1";

/// Schema for write-immune per-source quarantine decisions.
pub const WRITE_IMMUNE_QUARANTINE_DECISION_SCHEMA_V1: &str =
    "ee.write_immune.quarantine_decision.v1";

/// Relative path to the durable write-spool crash-recovery state marker.
pub const WRITE_SPOOL_RECOVERY_STATE_PATH: &str = ".ee/write-spool/recovery-state.json";

/// Hard cap on `.ee/write-spool/recovery-state.json` reads. The schema
/// is `{"schema": "ee.write_spool.recovery_state.v1", "state":
/// "clean"|"uncommitted_write_replay_required"}` — well under 200
/// bytes. 4 KiB is overwhelmingly generous head-room. Without the cap,
/// a peer-planted multi-GB recovery-state file (accidental — `cat
/// /dev/urandom > .ee/write-spool/recovery-state.json` — or hostile in
/// a shared multi-agent checkout) would pin a matching
/// `read_to_string` allocation on every `ee status` invocation (via
/// `workspace_write_replay_required` at status.rs:2611) and on every
/// `mark_write_replay_*` write path call site. Mirrors the
/// `.git`-gitfile 4 KiB cap (c8f33694) and the HMAC key material 1 KiB
/// cap (f067c32c) for parallel small-fixed-schema workspace files.
const RECOVERY_STATE_MAX_BYTES: u64 = 4 * 1024;

const WRITE_SPOOL_RECOVERY_STATE_CLEAN: &str = "clean";
const WRITE_SPOOL_RECOVERY_STATE_REPLAY_REQUIRED: &str = "uncommitted_write_replay_required";
const WRITE_SPOOL_RECOVERY_TEMP_CREATE_ATTEMPTS: usize = 16;

static WRITE_SPOOL_RECOVERY_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
/// Group-commit counters for ONE workspace.
///
/// bd-write-owner-telemetry-scope: these were eleven process-global
/// `AtomicU64`s. `report.telemetry.fsync_count` is a number this product
/// publishes, and a process-global counter is only correct when a process
/// serves exactly one workspace -- a constraint nobody wrote down. A daemon
/// hosting two workspaces attributed every write to whichever workspace the
/// caller happened to ask about.
#[derive(Clone, Copy, Default)]
struct WriteGroupCommitCounters {
    batches: u64,
    batch_writes: u64,
    writes_coalesced: u64,
    fsync_count: u64,
    fsync_saved: u64,
    latency_total_us: u64,
    latency_max_us: u64,
    fallback_disabled: u64,
    fallback_degraded: u64,
    fallback_oversized: u64,
    fallback_single_writer: u64,
}

impl WriteGroupCommitCounters {
    fn merge(&mut self, other: &Self) {
        self.batches = self.batches.saturating_add(other.batches);
        self.batch_writes = self.batch_writes.saturating_add(other.batch_writes);
        self.writes_coalesced = self.writes_coalesced.saturating_add(other.writes_coalesced);
        self.fsync_count = self.fsync_count.saturating_add(other.fsync_count);
        self.fsync_saved = self.fsync_saved.saturating_add(other.fsync_saved);
        self.latency_total_us = self.latency_total_us.saturating_add(other.latency_total_us);
        self.latency_max_us = self.latency_max_us.max(other.latency_max_us);
        self.fallback_disabled = self
            .fallback_disabled
            .saturating_add(other.fallback_disabled);
        self.fallback_degraded = self
            .fallback_degraded
            .saturating_add(other.fallback_degraded);
        self.fallback_oversized = self
            .fallback_oversized
            .saturating_add(other.fallback_oversized);
        self.fallback_single_writer = self
            .fallback_single_writer
            .saturating_add(other.fallback_single_writer);
    }
}

/// Counters keyed by workspace. `None` is the unattributed bucket, used by the
/// batch path, which runs inside `WriteOwner` and carries no workspace.
///
/// Nothing is dropped: a `None` query still aggregates every bucket, which is
/// exactly what the three existing `write_group_commit_telemetry(None)` callers
/// reported before this change.
static WRITE_GROUP_COMMIT_COUNTERS: OnceLock<
    Mutex<HashMap<Option<PathBuf>, WriteGroupCommitCounters>>,
> = OnceLock::new();

/// Key a telemetry bucket by the identity the PRODUCT already uses for a
/// workspace, rather than by whatever `&Path` a caller happened to pass.
///
/// `canonical_workspace_root_or_lexical` is the same helper the daemon, the CLI
/// workspace resolver, trust reports and impact reports use, and its own doc
/// states why: platform aliases such as macOS `/var -> /private/var` must
/// address the same storage. Keying on the raw path would have filed
/// `--workspace .` and `--workspace /abs/path` as two different workspaces and
/// under-reported both -- a new notion of identity invented for telemetry,
/// which is exactly what this must not be.
fn telemetry_workspace_key(workspace: Option<&Path>) -> Option<PathBuf> {
    workspace.map(crate::config::workspace::canonical_workspace_root_or_lexical)
}

fn write_group_commit_counters()
-> &'static Mutex<HashMap<Option<PathBuf>, WriteGroupCommitCounters>> {
    WRITE_GROUP_COMMIT_COUNTERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Counters for one workspace, or the aggregate across all of them when
/// `workspace` is `None`.
fn read_write_group_commit_counters(workspace: Option<&Path>) -> WriteGroupCommitCounters {
    let Ok(store) = write_group_commit_counters().lock() else {
        return WriteGroupCommitCounters::default();
    };
    match telemetry_workspace_key(workspace) {
        Some(key) => store.get(&Some(key)).copied().unwrap_or_default(),
        None => {
            let mut total = WriteGroupCommitCounters::default();
            for counters in store.values() {
                total.merge(counters);
            }
            total
        }
    }
}

/// Default channel capacity for write requests.
pub const DEFAULT_CHANNEL_CAPACITY: usize = 64;

/// Default maximum pending entries in the durable write spool.
pub const DEFAULT_SPOOL_MAX_PENDING: usize = 512;

/// Default maximum entries coalesced into one durable batch.
pub const DEFAULT_SPOOL_MAX_BATCH_SIZE: usize = 32;

/// Default maximum payload bytes waiting in the write spool.
pub const DEFAULT_SPOOL_MAX_PENDING_BYTES: usize = 4 * 1024 * 1024;

/// Default queue age budget before callers receive backpressure.
pub const DEFAULT_SPOOL_QUEUE_TIMEOUT_MS: u64 = 30_000;

/// Default rolling window for write-immune source statistics.
pub const DEFAULT_WRITE_STREAM_WINDOW_MS: u64 = 60 * 60 * 1_000;

/// Default SimHash Hamming threshold for cheap near-duplicate accounting.
pub const DEFAULT_WRITE_STREAM_NEAR_DUPLICATE_HAMMING: u32 = 12;

/// Default deterministic-embedding cosine floor for near-duplicate accounting.
pub const DEFAULT_WRITE_STREAM_COSINE_FLOOR: f32 = 0.97;

/// Default per-source write count threshold before advisory quarantine.
pub const DEFAULT_WRITE_IMMUNE_WRITES_PER_WINDOW: u32 =
    crate::curate::DEFAULT_HARMFUL_PER_SOURCE_PER_HOUR;

/// Default near-duplicate ratio threshold before advisory quarantine.
pub const DEFAULT_WRITE_IMMUNE_NEAR_DUPLICATE_RATIO: f32 = 0.80;

/// Default missing-evidence ratio threshold before advisory quarantine.
pub const DEFAULT_WRITE_IMMUNE_MISSING_EVIDENCE_RATIO: f32 = 0.80;

/// Default high-trust-without-evidence threshold before advisory quarantine.
pub const DEFAULT_WRITE_IMMUNE_HIGH_TRUST_MISSING_EVIDENCE_RATIO: f32 = 0.20;

/// Maximum write observations retained by the in-process write-owner diagnostics.
pub const DEFAULT_WRITE_STREAM_OBSERVATION_CAPACITY: usize = 4_096;

/// `ee remember` evaluates ratios only once a named agent's window holds this
/// many writes. A configured write-count ceiling still applies below this floor.
pub const REMEMBER_WRITE_IMMUNE_MIN_WRITES: u32 = 20;

/// `ee remember`'s per-agent write ceiling for one window. Legitimate bulk
/// capture is bursty, so rate alone trips only far above ordinary use; the
/// near-duplicate ratio is what identifies a flood.
pub const REMEMBER_WRITE_IMMUNE_WRITES_PER_WINDOW: u32 = 500;

/// `ee remember`'s near-duplicate ratio limit: more than half of an agent's
/// window repeating earlier writes is a loop, not capture.
pub const REMEMBER_WRITE_IMMUNE_NEAR_DUPLICATE_RATIO: f32 = 0.5;

/// Thresholds for the write-immune check on `ee remember` (ADR 0059).
///
/// The write ceiling is [`REMEMBER_WRITE_IMMUNE_WRITES_PER_WINDOW`], not the
/// harmful-feedback rate, and the near-duplicate limit is
/// [`REMEMBER_WRITE_IMMUNE_NEAR_DUPLICATE_RATIO`]. Both evidence ratios are
/// off. A remember without `--source` records no provenance, which is the
/// ordinary case, and a named agent's manual remember is stored as
/// `human_explicit`, one of the default high-trust classes. Either ratio
/// would hold every agent's twentieth ordinary write in an hour.
#[must_use]
pub fn remember_write_immune_config() -> WriteImmuneQuarantineConfig {
    WriteImmuneQuarantineConfig {
        max_writes_per_window: REMEMBER_WRITE_IMMUNE_WRITES_PER_WINDOW,
        max_near_duplicate_ratio: REMEMBER_WRITE_IMMUNE_NEAR_DUPLICATE_RATIO,
        max_missing_evidence_ratio: 1.0,
        max_high_trust_missing_evidence_ratio: 1.0,
        ..WriteImmuneQuarantineConfig::default()
    }
}

/// [`remember_write_immune_config`] with a workspace's `[feedback]`
/// `write_immune_*` keys applied (bd-1n0np.8.6). Only the write ceiling, the
/// near-duplicate limit and the source whitelist can be configured: the two
/// evidence ratios stay off for the reason given above.
#[must_use]
pub fn remember_write_immune_config_for(
    feedback: &crate::config::FeedbackConfig,
) -> WriteImmuneQuarantineConfig {
    let mut config = remember_write_immune_config();
    if let Some(writes) = feedback.write_immune_writes_per_hour {
        config.max_writes_per_window = u32::try_from(writes).unwrap_or(u32::MAX);
    }
    if let Some(ratio) = feedback.write_immune_near_duplicate_ratio {
        config.max_near_duplicate_ratio = ratio as f32;
    }
    for source in feedback.write_immune_source_whitelist.iter().flatten() {
        config = config.with_whitelisted_source(source.as_str());
    }
    config
}

/// Default wait-free write-hot-path enqueue capacity.
pub const DEFAULT_WRITE_HOT_PATH_V2_QUEUE_CAPACITY: usize = DEFAULT_SPOOL_MAX_PENDING;

/// Default maximum rows coalesced into one WAL group commit.
pub const DEFAULT_WRITE_HOT_PATH_V2_GROUP_COMMIT_MAX_ROWS: usize = 64;

/// Default maximum group-commit dwell time in microseconds.
pub const DEFAULT_WRITE_HOT_PATH_V2_GROUP_COMMIT_MAX_US: u64 = 2_000;

/// Default pending payload byte ceiling for write-hot-path group commit.
pub const DEFAULT_WRITE_HOT_PATH_V2_MAX_INFLIGHT_BYTES: usize = DEFAULT_SPOOL_MAX_PENDING_BYTES;

/// Default shard count for reader-visible RCU snapshots.
pub const DEFAULT_WRITE_HOT_PATH_V2_SNAPSHOT_SHARDS: usize = 16;

/// Error code for write owner busy condition.
pub const WRITE_OWNER_BUSY_CODE: &str = "write_owner_busy";

/// Repair for a busy or unreachable write owner. `ee diag contention` reports the
/// write-lock queue, read pool and group-commit coalescing. ADR 0013 planned a
/// `ee diag locks` for this, but it was never built.
pub const WRITE_OWNER_CONTENTION_REPAIR: &str = "ee diag contention --json";

/// Error code for write spool backpressure.
pub const WRITE_SPOOL_BACKPRESSURE_CODE: &str = "write_spool_backpressure";

/// User-facing alias for queue-depth write spool backpressure (L1).
pub const WRITE_QUEUE_FULL_CODE: &str = "write_queue_full";

/// SRR3 fake-runner degraded code for writes cancelled before commit.
pub const WRITE_HOT_PATH_CANCELLED_BEFORE_COMMIT_CODE: &str =
    "write_hot_path_cancelled_before_commit";

/// SRR3 fake-runner degraded code for modeled fsync failures.
pub const WRITE_HOT_PATH_FSYNC_FAILURE_CODE: &str = "write_hot_path_fsync_failure";

/// Return the workspace-relative recovery state path.
#[must_use]
pub fn write_spool_recovery_state_path(workspace_path: &Path) -> PathBuf {
    workspace_path.join(WRITE_SPOOL_RECOVERY_STATE_PATH)
}

/// Mark the workspace as having an interrupted write that requires replay.
pub fn mark_write_replay_required(workspace_path: &Path) -> std::io::Result<()> {
    write_recovery_state(workspace_path, WRITE_SPOOL_RECOVERY_STATE_REPLAY_REQUIRED)
}

/// Mark the workspace write-spool recovery state as clean.
pub fn mark_write_replay_clean(workspace_path: &Path) -> std::io::Result<()> {
    write_recovery_state(workspace_path, WRITE_SPOOL_RECOVERY_STATE_CLEAN)
}

/// Returns true when the workspace has an interrupted write requiring replay.
#[must_use]
pub fn workspace_write_replay_required(workspace_path: &Path) -> bool {
    let path = write_spool_recovery_state_path(workspace_path);
    if recovery_state_path_has_symlink_component(&path).unwrap_or(true) {
        return false;
    }
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return false;
    };
    if !metadata.file_type().is_file() {
        return false;
    }
    // Refuse oversized recovery-state files at stat time. The
    // recovery JSON is well under 200 bytes; anything over the 4 KiB
    // cap is corrupt or hostile and we treat it like a missing/
    // unreadable file (return false → no replay) rather than
    // allocating the file into memory. Layer-1 of the bounded-read
    // defense, mirroring the .git-gitfile pre-check shape from
    // c8f33694.
    if metadata.len() > RECOVERY_STATE_MAX_BYTES {
        return false;
    }
    let Ok(raw) = read_recovery_state_file(&path) else {
        return false;
    };
    serde_json::from_str::<serde_json::Value>(&raw)
        .ok()
        .and_then(|value| {
            value
                .get("state")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .as_deref()
        == Some(WRITE_SPOOL_RECOVERY_STATE_REPLAY_REQUIRED)
}

fn read_recovery_state_file(path: &Path) -> io::Result<String> {
    let mut file = open_recovery_state_file_for_read(path)?;
    let mut raw = String::new();
    // Layer-2 of the bounded-read defense: cap peak allocation at
    // `RECOVERY_STATE_MAX_BYTES + 1` regardless of TOCTOU growth
    // between the stat in `workspace_write_replay_required` and this
    // open. The caller treats any read error as
    // `replay_not_required` (returns false), so growth past the cap
    // also degrades to "no replay" rather than crashing. Same shape
    // as the just-landed `read_focus_state_file` (5d22e245) and
    // `context_workspace_config` (85464736) caps.
    (&mut file)
        .take(RECOVERY_STATE_MAX_BYTES.saturating_add(1))
        .read_to_string(&mut raw)?;
    Ok(raw)
}

fn open_recovery_state_file_for_read(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    configure_recovery_state_open_no_follow(&mut options);
    options.open(path)
}

#[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
fn configure_recovery_state_open_no_follow(options: &mut fs::OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;

    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
}

#[cfg(not(all(unix, not(any(target_os = "espidf", target_os = "horizon")))))]
fn configure_recovery_state_open_no_follow(_options: &mut fs::OpenOptions) {}

fn sync_recovery_state_file(file: &fs::File) -> io::Result<()> {
    match file.sync_data() {
        Ok(()) => Ok(()),
        Err(error) if recovery_state_file_sync_is_unsupported(&error) => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn recovery_state_file_sync_is_unsupported(error: &io::Error) -> bool {
    error.raw_os_error() == Some(1)
}

#[cfg(not(windows))]
fn recovery_state_file_sync_is_unsupported(_error: &io::Error) -> bool {
    false
}

fn write_recovery_state(workspace_path: &Path, state: &str) -> std::io::Result<()> {
    let path = write_spool_recovery_state_path(workspace_path);
    ensure_recovery_state_path_has_no_symlink_components(&path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    ensure_recovery_state_path_has_no_symlink_components(&path)?;
    ensure_recovery_state_final_path_is_regular_or_missing(&path)?;
    let payload = format!(
        "{{\"schema\":\"{WRITE_SPOOL_RECOVERY_STATE_SCHEMA_V1}\",\"state\":\"{state}\"}}\n"
    );

    for _ in 0..WRITE_SPOOL_RECOVERY_TEMP_CREATE_ATTEMPTS {
        let temp_path = unique_recovery_state_temp_path(&path)?;
        ensure_recovery_state_path_has_no_symlink_components(&temp_path)?;

        {
            use std::io::Write;
            let open_result = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path);
            let mut file = match open_result {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            };
            file.write_all(payload.as_bytes())?;
            sync_recovery_state_file(&file)?;
        }

        publish_recovery_state_temp_file(&path, &temp_path)?;
        return Ok(());
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "could not create unique write-spool recovery temp path for {} after {WRITE_SPOOL_RECOVERY_TEMP_CREATE_ATTEMPTS} attempts",
            path.display()
        ),
    ))
}

fn unique_recovery_state_temp_path(path: &Path) -> io::Result<PathBuf> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "write-spool recovery state path has no parent: {}",
                path.display()
            ),
        )
    })?;
    let file_name = path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "write-spool recovery state path has no file name: {}",
                path.display()
            ),
        )
    })?;
    let counter = WRITE_SPOOL_RECOVERY_TEMP_COUNTER.fetch_add(1, Ordering::AcqRel);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let mut temp_name = file_name.to_os_string();
    temp_name.push(format!(".{}.{}.{}.tmp", std::process::id(), counter, nanos));
    Ok(parent.join(temp_name))
}

fn publish_recovery_state_temp_file(path: &Path, temp_path: &Path) -> io::Result<()> {
    ensure_recovery_state_path_has_no_symlink_components(path)?;
    ensure_recovery_state_final_path_is_regular_or_missing(path)?;
    ensure_recovery_state_path_has_no_symlink_components(temp_path)?;
    ensure_recovery_state_created_temp_path_is_regular(temp_path)?;
    fs::rename(temp_path, path)?;

    // Attempt to sync the parent directory to persist the rename.
    if let Some(parent) = path.parent() {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_data();
        }
    }

    Ok(())
}

fn ensure_recovery_state_created_temp_path_is_regular(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "write-spool recovery temp path is not a file before publish: {}",
                path.display()
            ),
        )),
        Err(error) => Err(error),
    }
}

fn ensure_recovery_state_final_path_is_regular_or_missing(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "write-spool recovery state path is not a file: {}",
                path.display()
            ),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn ensure_recovery_state_path_has_no_symlink_components(path: &Path) -> io::Result<()> {
    if recovery_state_path_has_symlink_component(path)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing write-spool recovery state path with symlink component: {}",
                path.display()
            ),
        ));
    }
    Ok(())
}

fn recovery_state_path_has_symlink_component(path: &Path) -> io::Result<bool> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        #[cfg(windows)]
        if matches!(
            component,
            std::path::Component::Prefix(_) | std::path::Component::RootDir
        ) {
            continue;
        }
        #[cfg(not(windows))]
        if matches!(component, std::path::Component::RootDir) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Ok(true),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// A request to perform a write operation.
#[derive(Debug)]
pub struct WriteRequest {
    /// The write operation to perform.
    pub operation: WriteOperation,
    /// Oneshot sender for the result.
    pub response_tx: oneshot::Sender<WriteResult>,
    /// Arrival timestamp for fairness tracking.
    pub arrived_at: Instant,
}

/// Types of write operations that flow through the owner.
#[derive(Clone, Debug)]
pub enum WriteOperation {
    /// Create a new memory.
    MemoryCreate {
        workspace_id: String,
        content: String,
        level: String,
        kind: String,
        tags: Vec<String>,
        /// Per-source identity for write-immune rolling statistics.
        source_id: Option<String>,
        /// Trust class requested for this write.
        trust_class: String,
        /// Provenance/evidence URI supplied with this write, when present.
        provenance_uri: Option<String>,
        /// Deterministic observation timestamp supplied by the caller.
        observed_at_ms: u64,
    },
    /// Create a memory link.
    LinkCreate {
        workspace_id: String,
        source_id: String,
        target_id: String,
        relation: String,
    },
    /// Record feedback outcome.
    OutcomeRecord {
        workspace_id: String,
        memory_id: String,
        outcome_type: String,
        details: Option<String>,
    },
    /// Generic write for extensibility.
    Custom {
        operation_type: String,
        payload: serde_json::Value,
    },
}

impl WriteOperation {
    /// Returns a human-readable operation type string.
    #[must_use]
    pub fn operation_type(&self) -> &'static str {
        match self {
            Self::MemoryCreate { .. } => "memory_create",
            Self::LinkCreate { .. } => "link_create",
            Self::OutcomeRecord { .. } => "outcome_record",
            Self::Custom { .. } => "custom",
        }
    }

    /// Conservative byte estimate used only for bounded group-commit intake.
    #[must_use]
    pub fn estimated_payload_bytes(&self) -> usize {
        match self {
            Self::MemoryCreate {
                workspace_id,
                content,
                level,
                kind,
                tags,
                source_id,
                trust_class,
                provenance_uri,
                ..
            } => workspace_id
                .len()
                .saturating_add(content.len())
                .saturating_add(level.len())
                .saturating_add(kind.len())
                .saturating_add(tags.iter().map(String::len).sum::<usize>())
                .saturating_add(source_id.as_ref().map_or(0, String::len))
                .saturating_add(trust_class.len())
                .saturating_add(provenance_uri.as_ref().map_or(0, String::len)),
            Self::LinkCreate {
                workspace_id,
                source_id,
                target_id,
                relation,
            } => workspace_id
                .len()
                .saturating_add(source_id.len())
                .saturating_add(target_id.len())
                .saturating_add(relation.len()),
            Self::OutcomeRecord {
                workspace_id,
                memory_id,
                outcome_type,
                details,
            } => workspace_id
                .len()
                .saturating_add(memory_id.len())
                .saturating_add(outcome_type.len())
                .saturating_add(details.as_ref().map_or(0, String::len)),
            Self::Custom {
                operation_type,
                payload,
            } => operation_type.len().saturating_add(
                serde_json::to_vec(payload).map_or(usize::MAX / 2, |bytes| bytes.len()),
            ),
        }
    }

    /// Extract the write-immune observation carried by a memory-create request.
    #[must_use]
    pub fn write_stream_observation(&self) -> Option<WriteStreamObservation> {
        match self {
            Self::MemoryCreate {
                content,
                source_id,
                trust_class,
                provenance_uri,
                observed_at_ms,
                ..
            } => {
                let source_id = normalized_write_source_id(source_id.as_deref())?;
                Some(WriteStreamObservation::memory_create(
                    source_id,
                    content,
                    trust_class,
                    provenance_uri.as_deref(),
                    *observed_at_ms,
                ))
            }
            Self::LinkCreate { .. } | Self::OutcomeRecord { .. } | Self::Custom { .. } => None,
        }
    }
}

/// One deterministic write-owner observation used by the write-immune layer.
#[derive(Clone, Debug, PartialEq)]
pub struct WriteStreamObservation {
    /// Source identity: agent, import batch, or mesh peer.
    pub source_id: String,
    /// Stable exact-content hash for collision/duplicate accounting.
    pub content_hash: String,
    /// Stable SimHash fingerprint for cheap near-duplicate accounting.
    pub content_simhash: crate::search::simhash::SimHash128,
    /// Deterministic hash embedding for cosine confirmation after SimHash match.
    pub content_embedding: Vec<f32>,
    /// Trust class requested for the write.
    pub trust_class: String,
    /// Whether this write included explicit evidence/provenance.
    pub evidence_present: bool,
    /// Deterministic observation timestamp supplied by the caller.
    pub observed_at_ms: u64,
}

impl WriteStreamObservation {
    /// Build a memory-create observation from caller-supplied write metadata.
    #[must_use]
    pub fn memory_create(
        source_id: String,
        content: &str,
        trust_class: &str,
        provenance_uri: Option<&str>,
        observed_at_ms: u64,
    ) -> Self {
        Self {
            source_id,
            content_hash: write_stream_content_hash(content),
            content_simhash: crate::search::simhash::simhash_128(content),
            content_embedding: HashEmbedder::default_256().embed_sync(content),
            trust_class: normalized_write_trust_class(trust_class),
            evidence_present: provenance_uri.is_some_and(|value| !value.trim().is_empty()),
            observed_at_ms,
        }
    }
}

/// Explicit rolling-window settings for source write statistics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WriteStreamStatsConfig {
    /// Inclusive lower bound for observations.
    pub window_start_ms: u64,
    /// Inclusive upper bound for observations.
    pub window_end_ms: u64,
    /// SimHash distance at or below this value is counted as near-duplicate.
    pub near_duplicate_hamming: u32,
    /// Cosine similarity floor required to confirm a SimHash near-duplicate.
    pub near_duplicate_cosine_floor: f32,
}

impl WriteStreamStatsConfig {
    /// Create an explicit rolling window.
    #[must_use]
    pub const fn new(
        window_start_ms: u64,
        window_end_ms: u64,
        near_duplicate_hamming: u32,
    ) -> Self {
        Self {
            window_start_ms,
            window_end_ms,
            near_duplicate_hamming,
            near_duplicate_cosine_floor: DEFAULT_WRITE_STREAM_COSINE_FLOOR,
        }
    }

    /// Override the deterministic-embedding cosine floor.
    #[must_use]
    pub const fn with_cosine_floor(mut self, near_duplicate_cosine_floor: f32) -> Self {
        self.near_duplicate_cosine_floor = near_duplicate_cosine_floor;
        self
    }

    /// Build the default one-hour rolling window ending at `window_end_ms`.
    #[must_use]
    pub const fn one_hour_ending_at(window_end_ms: u64) -> Self {
        Self {
            window_start_ms: window_end_ms.saturating_sub(DEFAULT_WRITE_STREAM_WINDOW_MS),
            window_end_ms,
            near_duplicate_hamming: DEFAULT_WRITE_STREAM_NEAR_DUPLICATE_HAMMING,
            near_duplicate_cosine_floor: DEFAULT_WRITE_STREAM_COSINE_FLOOR,
        }
    }
}

/// Deterministic per-source write stream statistics.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceWriteStats {
    /// Schema identifier for machine consumers.
    pub schema: &'static str,
    /// Source identity these stats describe.
    pub source_id: String,
    /// Window lower bound used for the calculation.
    pub window_start_ms: u64,
    /// Window upper bound used for the calculation.
    pub window_end_ms: u64,
    /// Number of writes seen in the window.
    pub write_count: u32,
    /// Writes whose exact content hash repeated a prior write in the window.
    pub duplicate_content_hash_count: u32,
    /// Writes that repeated exact content or matched a prior SimHash near-duplicate.
    pub near_duplicate_count: u32,
    /// SimHash Hamming threshold used for candidate selection.
    pub near_duplicate_hamming: u32,
    /// Hash-embedding cosine floor used to confirm SimHash candidates.
    pub near_duplicate_cosine_floor: f32,
    /// `near_duplicate_count / write_count`.
    pub near_duplicate_ratio: f32,
    /// Counts by requested trust class.
    pub trust_class_counts: BTreeMap<String, u32>,
    /// Missing-evidence counts grouped by requested trust class.
    pub evidence_missing_by_trust_class: BTreeMap<String, u32>,
    /// Writes with explicit evidence/provenance.
    pub evidence_present_count: u32,
    /// Writes missing explicit evidence/provenance.
    pub evidence_missing_count: u32,
    /// `evidence_present_count / write_count`.
    pub evidence_presence_ratio: f32,
}

/// Compute deterministic per-source rolling write statistics.
#[must_use]
pub fn compute_source_write_stats<'a>(
    observations: impl IntoIterator<Item = &'a WriteStreamObservation>,
    config: WriteStreamStatsConfig,
) -> Vec<SourceWriteStats> {
    let mut by_source = BTreeMap::<String, Vec<WriteStreamObservation>>::new();
    for observation in observations {
        if observation.observed_at_ms < config.window_start_ms
            || observation.observed_at_ms > config.window_end_ms
        {
            continue;
        }
        by_source
            .entry(observation.source_id.clone())
            .or_default()
            .push(observation.clone());
    }

    by_source
        .into_iter()
        .map(|(source_id, mut observations)| {
            observations.sort_by(|left, right| {
                left.observed_at_ms
                    .cmp(&right.observed_at_ms)
                    .then_with(|| left.content_hash.cmp(&right.content_hash))
                    .then_with(|| left.trust_class.cmp(&right.trust_class))
            });
            source_write_stats_for_observations(source_id, observations, config)
        })
        .collect()
}

fn source_write_stats_for_observations(
    source_id: String,
    observations: Vec<WriteStreamObservation>,
    config: WriteStreamStatsConfig,
) -> SourceWriteStats {
    let mut seen_hashes = BTreeSet::<String>::new();
    let mut trust_class_counts = BTreeMap::<String, u32>::new();
    let mut evidence_missing_by_trust_class = BTreeMap::<String, u32>::new();
    let mut duplicate_content_hash_count = 0_u32;
    let mut near_duplicate_count = 0_u32;
    let mut evidence_present_count = 0_u32;
    let mut prior_embeddings = Vec::<PriorWriteEmbedding>::new();

    for observation in &observations {
        let duplicate_hash = !seen_hashes.insert(observation.content_hash.clone());
        if duplicate_hash {
            duplicate_content_hash_count = duplicate_content_hash_count.saturating_add(1);
        }
        let confirmed_near_duplicate = !duplicate_hash
            && crate::search::simhash::first_confirmed_simhash_candidate(
                observation.content_simhash,
                &observation.content_embedding,
                prior_embeddings.iter().map(|prior| {
                    (
                        prior.candidate_id.as_str(),
                        prior.content_simhash,
                        prior.content_embedding.as_slice(),
                    )
                }),
                config.near_duplicate_hamming,
                config.near_duplicate_cosine_floor,
            )
            .is_some();
        if duplicate_hash || confirmed_near_duplicate {
            near_duplicate_count = near_duplicate_count.saturating_add(1);
        }
        prior_embeddings.push(PriorWriteEmbedding {
            candidate_id: observation.content_hash.clone(),
            content_simhash: observation.content_simhash,
            content_embedding: observation.content_embedding.clone(),
        });

        *trust_class_counts
            .entry(observation.trust_class.clone())
            .or_insert(0) += 1;
        if observation.evidence_present {
            evidence_present_count = evidence_present_count.saturating_add(1);
        } else {
            *evidence_missing_by_trust_class
                .entry(observation.trust_class.clone())
                .or_insert(0) += 1;
        }
    }

    let write_count = capped_u32(observations.len());
    let evidence_missing_count = write_count.saturating_sub(evidence_present_count);

    SourceWriteStats {
        schema: WRITE_IMMUNE_SOURCE_STATS_SCHEMA_V1,
        source_id,
        window_start_ms: config.window_start_ms,
        window_end_ms: config.window_end_ms,
        write_count,
        duplicate_content_hash_count,
        near_duplicate_count,
        near_duplicate_hamming: config.near_duplicate_hamming,
        near_duplicate_cosine_floor: config.near_duplicate_cosine_floor,
        near_duplicate_ratio: ratio_u32(near_duplicate_count, write_count),
        trust_class_counts,
        evidence_missing_by_trust_class,
        evidence_present_count,
        evidence_missing_count,
        evidence_presence_ratio: ratio_u32(evidence_present_count, write_count),
    }
}

struct PriorWriteEmbedding {
    candidate_id: String,
    content_simhash: crate::search::simhash::SimHash128,
    content_embedding: Vec<f32>,
}

fn write_stream_content_hash(content: &str) -> String {
    format!("blake3:{}", blake3::hash(content.as_bytes()).to_hex())
}

fn normalized_write_source_id(source_id: Option<&str>) -> Option<String> {
    source_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn normalized_write_trust_class(trust_class: &str) -> String {
    let normalized = trust_class.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        "unknown".to_owned()
    } else {
        normalized
    }
}

fn ratio_u32(numerator: u32, denominator: u32) -> f32 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f32 / denominator as f32
    }
}

fn capped_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Threshold configuration for per-source write-immune advisory quarantine.
#[derive(Clone, Debug, PartialEq)]
pub struct WriteImmuneQuarantineConfig {
    /// Maximum writes allowed in the explicit stats window.
    pub max_writes_per_window: u32,
    /// Maximum allowed near-duplicate ratio.
    pub max_near_duplicate_ratio: f32,
    /// Maximum allowed missing-evidence ratio.
    pub max_missing_evidence_ratio: f32,
    /// Maximum allowed high-trust missing-evidence ratio.
    pub max_high_trust_missing_evidence_ratio: f32,
    /// Trust classes considered high-trust for evidence-abuse checks.
    pub high_trust_classes: BTreeSet<String>,
    /// Source ids allowed to bypass advisory quarantine.
    pub source_whitelist: BTreeSet<String>,
}

impl Default for WriteImmuneQuarantineConfig {
    fn default() -> Self {
        Self {
            max_writes_per_window: DEFAULT_WRITE_IMMUNE_WRITES_PER_WINDOW,
            max_near_duplicate_ratio: DEFAULT_WRITE_IMMUNE_NEAR_DUPLICATE_RATIO,
            max_missing_evidence_ratio: DEFAULT_WRITE_IMMUNE_MISSING_EVIDENCE_RATIO,
            max_high_trust_missing_evidence_ratio:
                DEFAULT_WRITE_IMMUNE_HIGH_TRUST_MISSING_EVIDENCE_RATIO,
            high_trust_classes: [
                "human_explicit",
                "peer_human_attested",
                "agent_validated",
                "cass_evidence",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
            source_whitelist: BTreeSet::new(),
        }
    }
}

impl WriteImmuneQuarantineConfig {
    /// Return a copy with an added orchestrator-approved source bypass.
    #[must_use]
    pub fn with_whitelisted_source(mut self, source_id: impl Into<String>) -> Self {
        let source_id = source_id.into();
        if !source_id.trim().is_empty() {
            self.source_whitelist.insert(source_id.trim().to_owned());
        }
        self
    }
}

/// A single threshold reason supporting an advisory quarantine decision.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteImmuneQuarantineReason {
    /// Stable machine code for the reason.
    pub code: &'static str,
    /// Observed value for the threshold.
    pub observed: f32,
    /// Configured limit for the threshold.
    pub limit: f32,
}

/// Deterministic advisory quarantine decision for one source stats row.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteImmuneQuarantineDecision {
    /// Schema identifier for machine consumers.
    pub schema: &'static str,
    /// Source identity this decision applies to.
    pub source_id: String,
    /// `allow` or `quarantine`.
    pub action: &'static str,
    /// Whether an orchestrator whitelist bypassed threshold reasons.
    pub whitelisted: bool,
    /// Threshold reasons that would otherwise trip advisory quarantine.
    pub reasons: Vec<WriteImmuneQuarantineReason>,
    /// Write count observed in the explicit window.
    pub write_count: u32,
    /// Near-duplicate ratio observed in the explicit window.
    pub near_duplicate_ratio: f32,
    /// Missing-evidence ratio observed in the explicit window.
    pub missing_evidence_ratio: f32,
    /// High-trust missing-evidence ratio observed among high-trust writes.
    pub high_trust_missing_evidence_ratio: f32,
}

/// Decide whether one source's write stream should enter advisory quarantine.
#[must_use]
pub fn evaluate_write_immune_quarantine(
    stats: &SourceWriteStats,
    config: &WriteImmuneQuarantineConfig,
) -> WriteImmuneQuarantineDecision {
    let missing_evidence_ratio = ratio_u32(stats.evidence_missing_count, stats.write_count);
    let high_trust_missing_evidence_count =
        high_trust_missing_evidence_count(stats, &config.high_trust_classes);
    let high_trust_writes = high_trust_write_count(stats, &config.high_trust_classes);
    let high_trust_missing_evidence_ratio =
        ratio_u32(high_trust_missing_evidence_count, high_trust_writes);

    let mut reasons = Vec::new();
    if stats.write_count > config.max_writes_per_window {
        reasons.push(WriteImmuneQuarantineReason {
            code: "writes_per_window_exceeded",
            observed: stats.write_count as f32,
            limit: config.max_writes_per_window as f32,
        });
    }
    if stats.near_duplicate_ratio > config.max_near_duplicate_ratio {
        reasons.push(WriteImmuneQuarantineReason {
            code: "near_duplicate_ratio_exceeded",
            observed: stats.near_duplicate_ratio,
            limit: config.max_near_duplicate_ratio,
        });
    }
    if missing_evidence_ratio > config.max_missing_evidence_ratio {
        reasons.push(WriteImmuneQuarantineReason {
            code: "missing_evidence_ratio_exceeded",
            observed: missing_evidence_ratio,
            limit: config.max_missing_evidence_ratio,
        });
    }
    if high_trust_missing_evidence_ratio > config.max_high_trust_missing_evidence_ratio {
        reasons.push(WriteImmuneQuarantineReason {
            code: "high_trust_missing_evidence_ratio_exceeded",
            observed: high_trust_missing_evidence_ratio,
            limit: config.max_high_trust_missing_evidence_ratio,
        });
    }

    let whitelisted = config.source_whitelist.contains(&stats.source_id);
    let action = if reasons.is_empty() || whitelisted {
        "allow"
    } else {
        "quarantine"
    };

    WriteImmuneQuarantineDecision {
        schema: WRITE_IMMUNE_QUARANTINE_DECISION_SCHEMA_V1,
        source_id: stats.source_id.clone(),
        action,
        whitelisted,
        reasons,
        write_count: stats.write_count,
        near_duplicate_ratio: stats.near_duplicate_ratio,
        missing_evidence_ratio,
        high_trust_missing_evidence_ratio,
    }
}

fn high_trust_missing_evidence_count(
    stats: &SourceWriteStats,
    high_trust_classes: &BTreeSet<String>,
) -> u32 {
    high_trust_classes
        .iter()
        .filter_map(|trust_class| stats.evidence_missing_by_trust_class.get(trust_class))
        .copied()
        .fold(0_u32, u32::saturating_add)
}

fn high_trust_write_count(stats: &SourceWriteStats, high_trust_classes: &BTreeSet<String>) -> u32 {
    high_trust_classes
        .iter()
        .filter_map(|trust_class| stats.trust_class_counts.get(trust_class))
        .copied()
        .fold(0_u32, u32::saturating_add)
}

/// Feedback-quarantine `signal` value used for write-immune advisory holds.
///
/// The write-immune system is the write-side analogue of the existing
/// harmful-feedback burst quarantine, so it reuses the `harmful` signal already
/// allowed by the `feedback_quarantine` table contract (bd-1n0np.8.6).
pub const WRITE_IMMUNE_QUARANTINE_SIGNAL: &str = "harmful";

/// Feedback-quarantine `source_type` value for write-immune advisory holds.
///
/// Write-immune quarantine is produced by a deterministic automated check, so it
/// maps to the `automated_check` source type in the table contract.
pub const WRITE_IMMUNE_QUARANTINE_SOURCE_TYPE: &str = "automated_check";

/// Feedback-quarantine `target_type` value for write-immune advisory holds.
///
/// Quarantine holds the freshly-written memory back from packs/curation by
/// targeting it directly; `curate` disqualifies any memory whose id appears in a
/// pending `target_type = "memory"` quarantine row (the existing hold-from-packs
/// mechanism — see `core::curate`).
pub const WRITE_IMMUNE_QUARANTINE_TARGET_TYPE: &str = "memory";

/// Default advisory weight for a write-immune quarantine row (within the table's
/// `[0.0, 10.0]` weight bound).
pub const WRITE_IMMUNE_QUARANTINE_WEIGHT: f32 = 1.0;

/// Bridge a [`WriteImmuneQuarantineDecision`] onto the existing
/// `feedback_quarantine` persistence contract (bd-1n0np.8.6).
///
/// This is a pure, deterministic mapping: no clock, no id generation, and no
/// I/O. The caller supplies the (already-deterministic) `recorded_at`,
/// `raw_event_hash`, and ids and passes the result to the existing audited
/// insert (`core::outcome::insert_feedback_quarantine_audited_with_id`), which
/// writes the quarantine row plus its audit row in one transaction. `curate`
/// then holds the memory back from packs via the pending-quarantine disqualifier.
///
/// Returns `None` unless `decision.action == "quarantine"` — an `allow` decision
/// (no tripped reasons, or an orchestrator-whitelisted source) never produces a
/// quarantine row, preserving the per-source advisory / never-a-global-stall and
/// whitelist-bypass invariants. When the decision quarantines, the tripped
/// reason codes form a non-empty human-readable `reason`, and the full decision
/// is serialized into `evidence_json` for the audit trail.
#[must_use]
pub fn build_write_immune_quarantine_input(
    decision: &WriteImmuneQuarantineDecision,
    workspace_id: &str,
    memory_id: &str,
    recorded_at: &str,
    raw_event_hash: &str,
    session_id: Option<&str>,
) -> Option<crate::db::CreateFeedbackQuarantineInput> {
    if decision.action != "quarantine" {
        return None;
    }
    let reason_codes = decision
        .reasons
        .iter()
        .map(|reason| reason.code)
        .collect::<Vec<_>>()
        .join(", ");
    let reason = format!("write-immune advisory quarantine: {reason_codes}");
    let evidence_json = serde_json::to_string(decision).ok();
    Some(crate::db::CreateFeedbackQuarantineInput {
        workspace_id: workspace_id.to_owned(),
        source_id: decision.source_id.clone(),
        target_type: WRITE_IMMUNE_QUARANTINE_TARGET_TYPE.to_owned(),
        target_id: memory_id.to_owned(),
        signal: WRITE_IMMUNE_QUARANTINE_SIGNAL.to_owned(),
        weight: WRITE_IMMUNE_QUARANTINE_WEIGHT,
        source_type: WRITE_IMMUNE_QUARANTINE_SOURCE_TYPE.to_owned(),
        proposed_event_id: None,
        recorded_at: recorded_at.to_owned(),
        reason,
        event_reason: None,
        evidence_json,
        session_id: session_id.map(str::to_owned),
        raw_event_hash: raw_event_hash.to_owned(),
    })
}

/// Result of a write operation.
#[derive(Clone, Debug)]
pub enum WriteResult {
    /// Operation succeeded with optional ID of created entity.
    Success { entity_id: Option<String> },
    /// The memory and its audit/index job committed. Derived work may still
    /// need repair; callers must not retry the source write in that case.
    MemoryCommitted { memory: Box<CommittedMemoryWrite> },
    /// A controlled remember returned its canonical created or replay result.
    /// Replays retain their original identity without claiming a new commit.
    MemoryRemembered { memory: Box<RememberedMemoryWrite> },
    /// Operation failed with domain error.
    Failed { error: DomainError },
    /// Write owner is shutting down.
    Shutdown,
}

impl WriteResult {
    /// Returns true if the operation succeeded.
    #[must_use]
    pub const fn is_success(&self) -> bool {
        matches!(
            self,
            Self::Success { .. } | Self::MemoryCommitted { .. } | Self::MemoryRemembered { .. }
        )
    }

    /// Returns the entity ID if present.
    #[must_use]
    pub fn entity_id(&self) -> Option<&str> {
        match self {
            Self::Success { entity_id } => entity_id.as_deref(),
            Self::MemoryCommitted { memory } => Some(&memory.memory_id),
            Self::MemoryRemembered { memory } => Some(&memory.memory_id),
            _ => None,
        }
    }
}

/// Acknowledgement of a committed memory, separate from optional post-commit
/// housekeeping and index publication. IDs are captured before finishing work
/// so an audit-stream or index failure cannot turn COMMIT into a retryable
/// source failure.
#[derive(Clone, Debug)]
pub struct CommittedMemoryWrite {
    pub memory_id: String,
    pub workspace_id: String,
    pub workspace_path: PathBuf,
    pub index_job_id: String,
    pub index_status: String,
    /// Full canonical remember report when post-commit reporting completed.
    /// `None` is explicit: reconstructing missing side-effect results would
    /// invent a report about work that may not have run.
    pub report: Option<Box<super::memory::RememberMemoryReport>>,
    pub degraded: Vec<super::memory::RememberSuggestedLinkDegradation>,
}

/// The original controlled result and the request's stable retry identity.
/// A replay deliberately has no fabricated index job or created-memory report.
#[derive(Clone, Debug)]
pub struct RememberedMemoryWrite {
    pub memory_id: String,
    pub workspace_path: PathBuf,
    pub idempotency_key: String,
    pub outcome: super::memory::RememberOutcome,
}

/// Breakdown of group-commit fallback reasons.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct WriteGroupCommitFallbackReasons {
    /// Group commit disabled by merged runtime config.
    pub disabled: u64,
    /// Storage posture or runtime context required the per-write path.
    pub degraded: u64,
    /// The write exceeded `max_inflight_bytes`.
    pub oversized: u64,
    /// No sibling write arrived before the batch closed.
    pub single_writer: u64,
}

/// Redaction-safe `ee.write_group_commit.v1` telemetry.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteGroupCommitTelemetry {
    /// Schema identifier.
    pub schema: &'static str,
    /// Wall-clock generation time for this snapshot.
    pub generated_at: String,
    /// Whether merged runtime config enables group-commit intake.
    pub enabled: bool,
    /// Telemetry redaction posture.
    pub redaction_status: &'static str,
    /// Number of batch commit boundaries executed while enabled.
    pub batches: u64,
    /// Number of writes that shared a commit boundary with at least one sibling.
    pub writes_coalesced: u64,
    /// Average row count across enabled batch boundaries.
    pub avg_batch_size: f64,
    /// Number of durable commit callbacks invoked by the intake.
    pub fsync_count: u64,
    /// Commit callbacks avoided by coalescing N writes into one callback.
    pub fsync_saved: u64,
    /// Approximate commit latency p50 in microseconds.
    pub commit_latency_p50_us: u64,
    /// Approximate commit latency p99 in microseconds.
    pub commit_latency_p99_us: u64,
    /// Total fallback count across all reasons.
    pub fallback_count: u64,
    /// Per-reason fallback counters.
    pub fallback_reasons: WriteGroupCommitFallbackReasons,
}

/// Result returned by the write-owner group-commit loop.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteGroupCommitRunReport {
    /// Redaction-safe telemetry accumulated by this run.
    pub telemetry: WriteGroupCommitTelemetry,
    /// Number of successful durable commit boundaries.
    ///
    /// Generation semantics: one successful batch callback represents exactly
    /// one durable transaction boundary and advances the DB generation once,
    /// regardless of the number of writes in that batch. A failed batch resolves
    /// every accepted request with the same failure and advances no generation.
    pub generation_advances: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WriteGroupCommitFallbackReason {
    Disabled,
    Degraded,
    Oversized,
    SingleWriter,
}

#[derive(Debug, Default)]
struct WriteGroupCommitAccumulator {
    enabled: bool,
    batches: u64,
    batch_writes: u64,
    writes_coalesced: u64,
    fsync_count: u64,
    fsync_saved: u64,
    latencies_us: Vec<u64>,
    fallback_reasons: WriteGroupCommitFallbackReasons,
    generation_advances: u64,
}

impl WriteGroupCommitAccumulator {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    fn record_commit(
        &mut self,
        row_count: usize,
        latency_us: u64,
        fallback: Option<WriteGroupCommitFallbackReason>,
        generation_advanced: bool,
    ) {
        let row_count_u64 = u64::try_from(row_count).unwrap_or(u64::MAX);
        self.fsync_count = self.fsync_count.saturating_add(1);
        self.latencies_us.push(latency_us);

        if self.enabled {
            self.batches = self.batches.saturating_add(1);
            self.batch_writes = self.batch_writes.saturating_add(row_count_u64);
            if row_count > 1 {
                self.writes_coalesced = self.writes_coalesced.saturating_add(row_count_u64);
                self.fsync_saved = self
                    .fsync_saved
                    .saturating_add(row_count_u64.saturating_sub(1));
            }
        }

        if generation_advanced {
            self.generation_advances = self.generation_advances.saturating_add(1);
        }

        if let Some(reason) = fallback {
            self.record_fallback(reason, row_count_u64);
        }
    }

    fn record_fallback(&mut self, reason: WriteGroupCommitFallbackReason, count: u64) {
        match reason {
            WriteGroupCommitFallbackReason::Disabled => {
                self.fallback_reasons.disabled =
                    self.fallback_reasons.disabled.saturating_add(count);
            }
            WriteGroupCommitFallbackReason::Degraded => {
                self.fallback_reasons.degraded =
                    self.fallback_reasons.degraded.saturating_add(count);
            }
            WriteGroupCommitFallbackReason::Oversized => {
                self.fallback_reasons.oversized =
                    self.fallback_reasons.oversized.saturating_add(count);
            }
            WriteGroupCommitFallbackReason::SingleWriter => {
                self.fallback_reasons.single_writer =
                    self.fallback_reasons.single_writer.saturating_add(count);
            }
        }
    }

    fn into_report(self) -> WriteGroupCommitRunReport {
        let telemetry = self.telemetry(write_group_commit_generated_at());
        WriteGroupCommitRunReport {
            telemetry,
            generation_advances: self.generation_advances,
        }
    }

    fn telemetry(&self, generated_at: String) -> WriteGroupCommitTelemetry {
        let fallback_count = write_group_commit_fallback_count(&self.fallback_reasons);
        let avg_batch_size = if self.batches == 0 {
            0.0
        } else {
            self.batch_writes as f64 / self.batches as f64
        };
        WriteGroupCommitTelemetry {
            schema: crate::models::WRITE_GROUP_COMMIT_SCHEMA_V1,
            generated_at,
            enabled: self.enabled,
            redaction_status: WRITE_GROUP_COMMIT_REDACTION_STATUS,
            batches: self.batches,
            writes_coalesced: self.writes_coalesced,
            avg_batch_size,
            fsync_count: self.fsync_count,
            fsync_saved: self.fsync_saved,
            commit_latency_p50_us: write_group_commit_percentile(&self.latencies_us, 50),
            commit_latency_p99_us: write_group_commit_percentile(&self.latencies_us, 99),
            fallback_count,
            fallback_reasons: self.fallback_reasons.clone(),
        }
    }
}

/// Snapshot process-local group-commit telemetry for status/diagnostics.
#[must_use]
pub fn write_group_commit_telemetry(workspace_path: Option<&Path>) -> WriteGroupCommitTelemetry {
    let config = workspace_path
        .map(write_hot_path_config)
        .unwrap_or_default();
    write_group_commit_telemetry_for_config(workspace_path, config.enabled)
}

/// `[write]` merged across every layer (environment, project, user, built-in).
/// The project file alone ignored `EE_WRITE_GROUP_COMMIT_*` and the user
/// config, and lacked the built-in bounds, so `group_commit_enabled = true` on
/// its own resolved to disabled (bd-advertised-defaults-not-read-nh9xk). An
/// unreadable config keeps the per-write path, as before.
fn write_hot_path_config(workspace_path: &Path) -> WriteHotPathConfig {
    crate::core::config_surface::merged_workspace_config(workspace_path)
        .map(|merged| WriteHotPathConfig::from_write_config(&merged.values.write))
        .unwrap_or_default()
}

/// Reset process-local group-commit telemetry for integration tests.
#[doc(hidden)]
pub fn reset_write_group_commit_telemetry_for_test() {
    if let Ok(mut store) = write_group_commit_counters().lock() {
        store.clear();
    }
}

/// Run a one-shot durable write through the group-commit intake accounting.
///
/// One-shot CLI invocations normally close as a single-writer fallback because
/// there is no long-lived actor to accumulate siblings. The wrapped write still
/// executes through the existing direct DB path, preserving byte-identical
/// public response envelopes while exposing the same counters the daemon intake
/// uses.
pub fn run_one_shot_write_intake<T, F>(
    workspace_path: &Path,
    operation: &WriteOperation,
    write: F,
) -> Result<T, DomainError>
where
    F: FnOnce() -> Result<T, DomainError>,
{
    let config = write_hot_path_config(workspace_path);
    let payload_bytes = operation.estimated_payload_bytes();
    let fallback = if !config.enabled {
        WriteGroupCommitFallbackReason::Disabled
    } else if workspace_write_replay_required(workspace_path) {
        WriteGroupCommitFallbackReason::Degraded
    } else if payload_bytes > config.max_inflight_bytes.max(1) {
        WriteGroupCommitFallbackReason::Oversized
    } else {
        WriteGroupCommitFallbackReason::SingleWriter
    };
    let started = Instant::now();
    let result = write();
    record_write_group_commit_global(
        Some(workspace_path),
        config.enabled,
        1,
        duration_micros_saturating(started.elapsed()),
        Some(fallback),
        result.is_ok(),
    );
    result
}

fn write_group_commit_telemetry_for_config(
    workspace: Option<&Path>,
    enabled: bool,
) -> WriteGroupCommitTelemetry {
    let counters = read_write_group_commit_counters(workspace);
    let batches = counters.batches;
    let batch_writes = counters.batch_writes;
    let fallback_reasons = WriteGroupCommitFallbackReasons {
        disabled: counters.fallback_disabled,
        degraded: counters.fallback_degraded,
        oversized: counters.fallback_oversized,
        single_writer: counters.fallback_single_writer,
    };
    let fsync_count = counters.fsync_count;
    let latency_avg = counters
        .latency_total_us
        .checked_div(fsync_count)
        .unwrap_or(0);
    WriteGroupCommitTelemetry {
        schema: crate::models::WRITE_GROUP_COMMIT_SCHEMA_V1,
        generated_at: write_group_commit_generated_at(),
        enabled,
        redaction_status: WRITE_GROUP_COMMIT_REDACTION_STATUS,
        batches,
        writes_coalesced: counters.writes_coalesced,
        avg_batch_size: if batches == 0 {
            0.0
        } else {
            batch_writes as f64 / batches as f64
        },
        fsync_count,
        fsync_saved: counters.fsync_saved,
        commit_latency_p50_us: latency_avg,
        commit_latency_p99_us: counters.latency_max_us,
        fallback_count: write_group_commit_fallback_count(&fallback_reasons),
        fallback_reasons,
    }
}

fn record_write_group_commit_global(
    workspace: Option<&Path>,
    enabled: bool,
    row_count: usize,
    latency_us: u64,
    fallback: Option<WriteGroupCommitFallbackReason>,
    generation_advanced: bool,
) {
    let row_count_u64 = u64::try_from(row_count).unwrap_or(u64::MAX);

    if let Ok(mut store) = write_group_commit_counters().lock() {
        let counters = store
            .entry(telemetry_workspace_key(workspace))
            .or_insert_with(WriteGroupCommitCounters::default);
        counters.fsync_count = counters.fsync_count.saturating_add(1);
        counters.latency_total_us = counters.latency_total_us.saturating_add(latency_us);
        counters.latency_max_us = counters.latency_max_us.max(latency_us);

        if enabled {
            counters.batches = counters.batches.saturating_add(1);
            counters.batch_writes = counters.batch_writes.saturating_add(row_count_u64);
            if row_count > 1 {
                counters.writes_coalesced = counters.writes_coalesced.saturating_add(row_count_u64);
                counters.fsync_saved = counters
                    .fsync_saved
                    .saturating_add(row_count_u64.saturating_sub(1));
            }
        }

        match fallback {
            Some(WriteGroupCommitFallbackReason::Disabled) => {
                counters.fallback_disabled =
                    counters.fallback_disabled.saturating_add(row_count_u64);
            }
            Some(WriteGroupCommitFallbackReason::Degraded) => {
                counters.fallback_degraded =
                    counters.fallback_degraded.saturating_add(row_count_u64);
            }
            Some(WriteGroupCommitFallbackReason::Oversized) => {
                counters.fallback_oversized =
                    counters.fallback_oversized.saturating_add(row_count_u64);
            }
            Some(WriteGroupCommitFallbackReason::SingleWriter) => {
                counters.fallback_single_writer = counters
                    .fallback_single_writer
                    .saturating_add(row_count_u64);
            }
            None => {}
        }
    }

    if generation_advanced {
        tracing::trace!(
            target: "ee::write_group_commit",
            row_count,
            latency_us,
            "write group-commit generation advanced"
        );
    }
}

fn write_group_commit_generated_at() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn duration_micros_saturating(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

fn write_group_commit_fallback_count(reasons: &WriteGroupCommitFallbackReasons) -> u64 {
    reasons
        .disabled
        .saturating_add(reasons.degraded)
        .saturating_add(reasons.oversized)
        .saturating_add(reasons.single_writer)
}

fn write_group_commit_percentile(latencies: &[u64], percentile: usize) -> u64 {
    if latencies.is_empty() {
        return 0;
    }
    let mut sorted = latencies.to_vec();
    sorted.sort_unstable();
    let rank = sorted.len().saturating_mul(percentile).saturating_add(99) / 100;
    let index = rank.saturating_sub(1).min(sorted.len().saturating_sub(1));
    sorted[index]
}

/// Status of the write owner actor.
#[derive(Clone, Debug, Serialize)]
pub struct WriteOwnerStatus {
    /// Schema identifier.
    pub schema: &'static str,
    /// Whether the actor is running.
    pub running: bool,
    /// Number of pending requests in the queue.
    pub queue_depth: usize,
    /// Total requests processed since start.
    pub total_processed: u64,
    /// Average wait time in milliseconds (rolling).
    pub avg_wait_ms: f64,
    /// Maximum wait time observed in milliseconds.
    pub max_wait_ms: u64,
}

impl Default for WriteOwnerStatus {
    fn default() -> Self {
        Self {
            schema: WRITE_OWNER_STATUS_SCHEMA_V1,
            running: false,
            queue_depth: 0,
            total_processed: 0,
            avg_wait_ms: 0.0,
            max_wait_ms: 0,
        }
    }
}

/// Handle for submitting write requests to the owner.
#[derive(Clone)]
pub struct WriteHandle {
    tx: mpsc::Sender<WriteRequest>,
}

impl WriteHandle {
    /// Submit a write request and wait for the result.
    ///
    /// Returns `Err` if the channel is disconnected or the operation times out.
    pub async fn submit(
        &self,
        cx: &Cx,
        operation: WriteOperation,
    ) -> Result<WriteResult, DomainError> {
        let (response_tx, mut response_rx) = oneshot::channel();
        let request = WriteRequest {
            operation,
            response_tx,
            arrived_at: Instant::now(),
        };

        // Phase 1: Reserve a slot in the channel
        let permit = self
            .tx
            .reserve(cx)
            .await
            .map_err(|e| DomainError::Storage {
                message: format!("write owner channel error: {e}"),
                repair: Some(WRITE_OWNER_CONTENTION_REPAIR.into()),
            })?;

        // Phase 2: Commit the request
        permit.try_send(request).map_err(|e| DomainError::Storage {
            message: format!("write owner disconnected: {e}"),
            repair: Some("Restart the write owner actor".into()),
        })?;

        // Wait for response
        response_rx
            .recv(cx)
            .await
            .map_err(|_| DomainError::Storage {
                message: "write owner response channel closed".into(),
                repair: Some("Restart the write owner actor".into()),
            })
    }

    /// Try to submit a write request without blocking.
    ///
    /// Returns `None` if the channel is full or disconnected.
    pub fn try_submit(&self, operation: WriteOperation) -> Option<oneshot::Receiver<WriteResult>> {
        let (response_tx, response_rx) = oneshot::channel();
        let request = WriteRequest {
            operation,
            response_tx,
            arrived_at: Instant::now(),
        };

        match self.tx.try_send(request) {
            Ok(()) => Some(response_rx),
            Err(_) => None,
        }
    }
}

impl fmt::Debug for WriteHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteHandle")
            .field("connected", &!self.tx.is_closed())
            .finish()
    }
}

/// The single-write-owner actor.
///
/// Receives write requests from multiple producers and processes them serially.
pub struct WriteOwner {
    rx: mpsc::Receiver<WriteRequest>,
    stats: WriteOwnerStats,
}

/// Internal statistics for the write owner.
#[derive(Default)]
struct WriteOwnerStats {
    total_processed: u64,
    total_wait_ms: u64,
    max_wait_ms: u64,
    source_observations: VecDeque<WriteStreamObservation>,
}

impl WriteOwnerStats {
    fn record_operation(&mut self, operation: &WriteOperation) {
        let Some(observation) = operation.write_stream_observation() else {
            return;
        };
        self.source_observations.push_back(observation);
        while self.source_observations.len() > DEFAULT_WRITE_STREAM_OBSERVATION_CAPACITY {
            self.source_observations.pop_front();
        }
    }

    fn source_write_stats(&self, config: WriteStreamStatsConfig) -> Vec<SourceWriteStats> {
        compute_source_write_stats(&self.source_observations, config)
    }
}

impl WriteOwner {
    /// Create a new write owner with the given channel capacity.
    ///
    /// Returns the owner and a clonable handle for submitting requests.
    #[must_use]
    pub fn new(capacity: usize) -> (Self, WriteHandle) {
        let (tx, rx) = mpsc::channel(capacity);
        let owner = Self {
            rx,
            stats: WriteOwnerStats::default(),
        };
        let handle = WriteHandle { tx };
        (owner, handle)
    }

    /// Create a new write owner with default capacity.
    #[must_use]
    pub fn with_default_capacity() -> (Self, WriteHandle) {
        Self::new(DEFAULT_CHANNEL_CAPACITY)
    }

    /// Run the write owner actor loop.
    ///
    /// This method processes requests until the channel is closed or cancelled.
    /// The `process` callback is invoked for each operation.
    pub async fn run<F>(self, cx: &Cx, mut process: F)
    where
        F: FnMut(WriteOperation) -> WriteResult,
    {
        let _ = self
            .run_group_commit(cx, WriteHotPathConfig::default(), |operations| {
                let mut results = Vec::with_capacity(operations.len());
                for operation in operations.iter().cloned() {
                    results.push(process(operation));
                }
                Ok(results)
            })
            .await;
    }

    /// Run the write owner with bounded group-commit coalescing.
    ///
    /// When `config.enabled` is false this degenerates to the original
    /// per-write FIFO loop and records `disabled` fallbacks. When enabled, the
    /// owner waits up to `group_commit_max_us` for sibling requests, closes the
    /// batch at `group_commit_max_rows` or `max_inflight_bytes`, then invokes
    /// `process_batch` once for that durable transaction boundary.
    pub async fn run_group_commit<F>(
        mut self,
        cx: &Cx,
        config: WriteHotPathConfig,
        mut process_batch: F,
    ) -> Outcome<WriteGroupCommitRunReport, DomainError>
    where
        F: FnMut(&[WriteOperation]) -> Result<Vec<WriteResult>, DomainError>,
    {
        let mut accumulator = WriteGroupCommitAccumulator::new(config.enabled);
        let mut pending = VecDeque::new();

        loop {
            let first = match pending.pop_front() {
                Some(request) => request,
                None => match self.rx.recv(cx).await {
                    Ok(request) => request,
                    Err(mpsc::RecvError::Disconnected) => break,
                    Err(mpsc::RecvError::Cancelled) | Err(mpsc::RecvError::Empty) => {
                        let error = write_group_commit_cancelled_error();
                        self.fail_available_requests(cx, error.clone());
                        return Outcome::Err(error);
                    }
                },
            };

            if cx.checkpoint().is_err() {
                let error = write_group_commit_cancelled_error();
                self.fail_request_group(
                    cx,
                    std::iter::once(first).chain(pending.drain(..)),
                    &error,
                );
                self.fail_available_requests(cx, error.clone());
                return Outcome::Err(error);
            }

            let mut batch = vec![first];
            let mut batch_bytes = batch[0].operation.estimated_payload_bytes();
            let max_batch_rows = config.group_commit_max_rows.max(1);
            let max_inflight_bytes = config.max_inflight_bytes.max(1);
            let fallback = if !config.enabled {
                Some(WriteGroupCommitFallbackReason::Disabled)
            } else if batch_bytes > max_inflight_bytes {
                Some(WriteGroupCommitFallbackReason::Oversized)
            } else {
                self.drain_group_commit_candidates(
                    &mut batch,
                    &mut pending,
                    &config,
                    &mut batch_bytes,
                );
                if batch.len() < max_batch_rows && config.group_commit_max_us > 0 {
                    asupersync_sleep(cx.now(), Duration::from_micros(config.group_commit_max_us))
                        .await;
                    if cx.checkpoint().is_err() {
                        let error = write_group_commit_cancelled_error();
                        self.fail_request_group(
                            cx,
                            batch.into_iter().chain(pending.drain(..)),
                            &error,
                        );
                        self.fail_available_requests(cx, error.clone());
                        return Outcome::Err(error);
                    }
                    self.drain_group_commit_candidates(
                        &mut batch,
                        &mut pending,
                        &config,
                        &mut batch_bytes,
                    );
                }
                if batch.len() == 1 {
                    Some(WriteGroupCommitFallbackReason::SingleWriter)
                } else {
                    None
                }
            };

            let batch = order_group_commit_requests(batch, max_batch_rows);
            for request in &batch {
                self.record_request_stats(request);
            }
            let operations = batch
                .iter()
                .map(|request| request.operation.clone())
                .collect::<Vec<_>>();
            let started = Instant::now();
            let outcome = process_batch(&operations);
            let latency_us = duration_micros_saturating(started.elapsed());
            let (results, generation_advanced) = match outcome {
                Ok(results) if results.len() == batch.len() => (results, true),
                Ok(results) => {
                    let error = DomainError::Storage {
                        message: format!(
                            "group-commit callback returned {} result(s) for {} write(s)",
                            results.len(),
                            batch.len()
                        ),
                        repair: Some("Retry the write through the per-write path.".to_owned()),
                    };
                    (vec![WriteResult::Failed { error }; batch.len()], false)
                }
                Err(error) => (vec![WriteResult::Failed { error }; batch.len()], false),
            };

            accumulator.record_commit(batch.len(), latency_us, fallback, generation_advanced);
            record_write_group_commit_global(
                None,
                config.enabled,
                batch.len(),
                latency_us,
                fallback,
                generation_advanced,
            );

            for (request, result) in batch.into_iter().zip(results) {
                let _ = request.response_tx.send(cx, result);
            }
        }

        Outcome::Ok(accumulator.into_report())
    }

    fn record_request_stats(&mut self, request: &WriteRequest) {
        let wait_ms = duration_millis_saturating(request.arrived_at.elapsed());
        self.stats.total_processed = self.stats.total_processed.saturating_add(1);
        self.stats.total_wait_ms = self.stats.total_wait_ms.saturating_add(wait_ms);
        if wait_ms > self.stats.max_wait_ms {
            self.stats.max_wait_ms = wait_ms;
        }
        self.stats.record_operation(&request.operation);
    }

    fn drain_group_commit_candidates(
        &mut self,
        batch: &mut Vec<WriteRequest>,
        pending: &mut VecDeque<WriteRequest>,
        config: &WriteHotPathConfig,
        batch_bytes: &mut usize,
    ) {
        let max_batch_rows = config.group_commit_max_rows.max(1);
        let max_inflight_bytes = config.max_inflight_bytes.max(1);
        while batch.len() < max_batch_rows {
            let Some(request) = pending.pop_front() else {
                break;
            };
            let request_bytes = request.operation.estimated_payload_bytes();
            if batch_bytes.saturating_add(request_bytes) > max_inflight_bytes {
                pending.push_front(request);
                return;
            }
            *batch_bytes = batch_bytes.saturating_add(request_bytes);
            batch.push(request);
        }
        while batch.len() < max_batch_rows {
            let request = match self.rx.try_recv() {
                Ok(request) => request,
                Err(mpsc::RecvError::Empty) | Err(mpsc::RecvError::Disconnected) => return,
                Err(mpsc::RecvError::Cancelled) => return,
            };
            let request_bytes = request.operation.estimated_payload_bytes();
            if batch_bytes.saturating_add(request_bytes) > max_inflight_bytes {
                pending.push_back(request);
                return;
            }
            *batch_bytes = batch_bytes.saturating_add(request_bytes);
            batch.push(request);
        }
    }

    fn fail_available_requests(&mut self, cx: &Cx, error: DomainError) {
        while let Ok(request) = self.rx.try_recv() {
            let _ = request.response_tx.send(
                cx,
                WriteResult::Failed {
                    error: error.clone(),
                },
            );
        }
    }

    fn fail_request_group<I>(&self, cx: &Cx, requests: I, error: &DomainError)
    where
        I: IntoIterator<Item = WriteRequest>,
    {
        for request in requests {
            let _ = request.response_tx.send(
                cx,
                WriteResult::Failed {
                    error: error.clone(),
                },
            );
        }
    }

    /// Get current status of the write owner.
    #[must_use]
    pub fn status(&self) -> WriteOwnerStatus {
        let avg_wait_ms = if self.stats.total_processed > 0 {
            self.stats.total_wait_ms as f64 / self.stats.total_processed as f64
        } else {
            0.0
        };

        WriteOwnerStatus {
            schema: WRITE_OWNER_STATUS_SCHEMA_V1,
            running: false,
            queue_depth: self.rx.len(),
            total_processed: self.stats.total_processed,
            avg_wait_ms,
            max_wait_ms: self.stats.max_wait_ms,
        }
    }

    /// Compute write-immune source statistics for observations retained by this owner.
    #[must_use]
    pub fn source_write_stats(&self, config: WriteStreamStatsConfig) -> Vec<SourceWriteStats> {
        self.stats.source_write_stats(config)
    }
}

fn order_group_commit_requests(requests: Vec<WriteRequest>, max_rows: usize) -> Vec<WriteRequest> {
    if requests.len() <= 1 {
        return requests;
    }
    let queue = WriteHotPathQueue::new(requests.len());
    for request in requests {
        if let Err(request) = queue.try_enqueue(request) {
            let mut ordered = queue
                .drain_group_commit(max_rows)
                .rows
                .into_iter()
                .map(|entry| entry.payload)
                .collect::<Vec<_>>();
            ordered.push(request);
            return ordered;
        }
    }
    queue
        .drain_group_commit(max_rows)
        .rows
        .into_iter()
        .map(|entry| entry.payload)
        .collect()
}

fn write_group_commit_cancelled_error() -> DomainError {
    DomainError::Storage {
        message: "write group-commit intake cancelled before commit".to_owned(),
        repair: Some("Retry the write after restarting the write owner actor.".to_owned()),
    }
}

/// Error returned when the write owner is busy.
#[derive(Clone, Debug, Serialize)]
pub struct WriteOwnerBusyError {
    /// Schema identifier.
    pub schema: &'static str,
    /// Error code.
    pub code: &'static str,
    /// Human-readable message.
    pub message: String,
    /// Current queue depth.
    pub queue_depth: usize,
    /// Suggested repair action.
    pub repair: &'static str,
}

impl WriteOwnerBusyError {
    /// Create a new busy error with the given queue depth.
    #[must_use]
    pub fn new(queue_depth: usize) -> Self {
        Self {
            schema: WRITE_OWNER_BUSY_SCHEMA_V1,
            code: WRITE_OWNER_BUSY_CODE,
            message: format!(
                "Write owner is busy with {queue_depth} pending requests. Try again later."
            ),
            queue_depth,
            repair: WRITE_OWNER_CONTENTION_REPAIR,
        }
    }
}

impl fmt::Display for WriteOwnerBusyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for WriteOwnerBusyError {}

/// Configuration for the batched write spool.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriteSpoolConfig {
    /// Maximum number of writes waiting for the owner.
    pub max_pending: usize,
    /// Maximum writes in one coalesced batch.
    pub max_batch_size: usize,
    /// Maximum payload bytes waiting for the owner.
    pub max_pending_bytes: usize,
    /// Maximum permitted age for the oldest queued write.
    pub max_queue_age_ms: u64,
}

impl Default for WriteSpoolConfig {
    fn default() -> Self {
        Self {
            max_pending: DEFAULT_SPOOL_MAX_PENDING,
            max_batch_size: DEFAULT_SPOOL_MAX_BATCH_SIZE,
            max_pending_bytes: DEFAULT_SPOOL_MAX_PENDING_BYTES,
            max_queue_age_ms: DEFAULT_SPOOL_QUEUE_TIMEOUT_MS,
        }
    }
}

impl WriteSpoolConfig {
    /// Create a test-friendly config with explicit limits.
    #[must_use]
    pub const fn new(
        max_pending: usize,
        max_batch_size: usize,
        max_pending_bytes: usize,
        max_queue_age_ms: u64,
    ) -> Self {
        Self {
            max_pending,
            max_batch_size,
            max_pending_bytes,
            max_queue_age_ms,
        }
    }

    fn effective_batch_size(&self) -> usize {
        self.max_batch_size.max(1)
    }
}

/// Durable write categories accepted by the spool.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteSpoolIntentKind {
    /// `ee remember` memory write.
    Remember,
    /// `ee outcome` feedback write.
    Outcome,
    /// CASS/import checkpoint or imported row write.
    Import,
    /// Recorder event or transcript write.
    Recorder,
}

impl WriteSpoolIntentKind {
    /// Stable machine string for JSON, audit rows, and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Remember => "remember",
            Self::Outcome => "outcome",
            Self::Import => "import",
            Self::Recorder => "recorder",
        }
    }

    /// Default durability class for this write category.
    #[must_use]
    pub const fn default_durability(self) -> WriteSpoolDurability {
        match self {
            Self::Import => WriteSpoolDurability::Immediate,
            Self::Remember | Self::Outcome | Self::Recorder => WriteSpoolDurability::Batched,
        }
    }
}

/// Whether a write may be coalesced with matching writes.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteSpoolDurability {
    /// May share a transaction with matching writes.
    Batched,
    /// Must become its own durable batch boundary.
    Immediate,
}

impl WriteSpoolDurability {
    /// Stable machine string for JSON and audit rows.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Batched => "batched",
            Self::Immediate => "immediate",
        }
    }
}

/// Write request accepted by the batched spool.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriteSpoolIntent {
    /// Idempotency key supplied by the caller.
    pub idempotency_key: String,
    /// Workspace this write mutates.
    pub workspace_id: String,
    /// Write category.
    pub kind: WriteSpoolIntentKind,
    /// Durability and batching behavior.
    pub durability: WriteSpoolDurability,
    /// Approximate serialized payload size for budget accounting.
    pub payload_bytes: usize,
    /// Stable audit subject written alongside the batch boundary.
    pub audit_subject: String,
}

impl WriteSpoolIntent {
    /// Build a write intent with the default durability for its kind.
    #[must_use]
    pub fn new(
        kind: WriteSpoolIntentKind,
        workspace_id: impl Into<String>,
        idempotency_key: impl Into<String>,
        payload_bytes: usize,
    ) -> Self {
        let idempotency_key = idempotency_key.into();
        Self {
            idempotency_key: idempotency_key.clone(),
            workspace_id: workspace_id.into(),
            kind,
            durability: kind.default_durability(),
            payload_bytes,
            audit_subject: format!("{}:{idempotency_key}", kind.as_str()),
        }
    }

    /// Force immediate durability for a write that normally batches.
    #[must_use]
    pub const fn immediate(mut self) -> Self {
        self.durability = WriteSpoolDurability::Immediate;
        self
    }

    /// Force batched durability for a write that normally commits alone.
    #[must_use]
    pub const fn batched(mut self) -> Self {
        self.durability = WriteSpoolDurability::Batched;
        self
    }

    /// Override the audit subject used in batch metadata.
    #[must_use]
    pub fn with_audit_subject(mut self, audit_subject: impl Into<String>) -> Self {
        self.audit_subject = audit_subject.into();
        self
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct WriteSpoolBatchKey {
    workspace_id: String,
    kind: WriteSpoolIntentKind,
    durability: WriteSpoolDurability,
}

/// Durable state for a spooled write after crash recovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteSpoolRecordStatus {
    /// Accepted by the spool but not durably committed.
    Pending,
    /// Committed by the write owner.
    Committed,
    /// Cancelled before commit.
    Cancelled,
    /// Failed during commit.
    Failed,
}

impl WriteSpoolRecordStatus {
    /// Stable machine string for JSON and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Committed => "committed",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    const fn is_terminal(self) -> bool {
        matches!(self, Self::Committed | Self::Cancelled | Self::Failed)
    }
}

/// Persistent recovery record for one spooled write.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteSpoolRecord {
    /// Monotonic request ID assigned by the spool.
    pub request_id: u64,
    /// Caller-supplied idempotency key.
    pub idempotency_key: String,
    /// Workspace this write mutates.
    pub workspace_id: String,
    /// Write category.
    pub kind: WriteSpoolIntentKind,
    /// Durability and batching behavior.
    pub durability: WriteSpoolDurability,
    /// Current durable state.
    pub status: WriteSpoolRecordStatus,
    /// Batch ID assigned when the write owner drains the record.
    pub batch_id: Option<u64>,
    /// Virtual or wall-clock enqueue time in milliseconds.
    pub enqueued_at_ms: u64,
    /// Terminal timestamp when committed, cancelled, or failed.
    pub terminal_at_ms: Option<u64>,
    /// Approximate serialized payload size.
    pub payload_bytes: usize,
    /// Stable audit subject emitted with the batch.
    pub audit_subject: String,
    /// Failure message when status is failed.
    pub failure: Option<String>,
}

impl WriteSpoolRecord {
    fn from_intent(request_id: u64, intent: WriteSpoolIntent, enqueued_at_ms: u64) -> Self {
        Self {
            request_id,
            idempotency_key: intent.idempotency_key,
            workspace_id: intent.workspace_id,
            kind: intent.kind,
            durability: intent.durability,
            status: WriteSpoolRecordStatus::Pending,
            batch_id: None,
            enqueued_at_ms,
            terminal_at_ms: None,
            payload_bytes: intent.payload_bytes,
            audit_subject: intent.audit_subject,
            failure: None,
        }
    }

    fn batch_key(&self) -> WriteSpoolBatchKey {
        WriteSpoolBatchKey {
            workspace_id: self.workspace_id.clone(),
            kind: self.kind,
            durability: self.durability,
        }
    }
}

/// Ticket returned by enqueue, including idempotent duplicate detection.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteSpoolTicket {
    /// Monotonic request ID assigned to this idempotency key.
    pub request_id: u64,
    /// Caller-supplied idempotency key.
    pub idempotency_key: String,
    /// True when enqueue reused an existing idempotency key.
    pub duplicate: bool,
    /// Current state of the existing or new record.
    pub status: WriteSpoolRecordStatus,
}

/// Batch boundary handed to the single write owner.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteSpoolBatch {
    /// Monotonic batch ID.
    pub batch_id: u64,
    /// Workspace shared by every row in this batch.
    pub workspace_id: String,
    /// Write category shared by every row in this batch.
    pub kind: WriteSpoolIntentKind,
    /// Durability class for this boundary.
    pub durability: WriteSpoolDurability,
    /// Request IDs included in FIFO order.
    pub request_ids: Vec<u64>,
    /// Audit subjects included in FIFO order.
    pub audit_subjects: Vec<String>,
    /// Stable audit row ID for this batch boundary.
    pub audit_row_id: String,
    /// Stable job row ID for this batch boundary.
    pub job_row_id: String,
}

impl WriteSpoolBatch {
    /// Number of write rows in this batch.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.request_ids.len()
    }
}

/// Reason a caller hit write-spool backpressure.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteSpoolBackpressureReason {
    /// Queue depth exceeded configured budget.
    QueueDepth,
    /// Pending payload bytes exceeded configured budget.
    PendingBytes,
    /// Oldest queued write exceeded age budget.
    QueueTimeout,
    /// Monotonic request or batch identifier space is exhausted.
    IdentifierExhausted,
}

impl WriteSpoolBackpressureReason {
    /// Stable machine string for JSON and diagnostics.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QueueDepth => "queue_depth",
            Self::PendingBytes => "pending_bytes",
            Self::QueueTimeout => "queue_timeout",
            Self::IdentifierExhausted => "identifier_exhausted",
        }
    }
}

/// JSON-serializable error returned when the spool refuses more writes.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteSpoolBackpressureError {
    /// Schema identifier.
    pub schema: &'static str,
    /// Error code.
    pub code: &'static str,
    /// Machine-readable budget reason.
    pub reason: WriteSpoolBackpressureReason,
    /// Human-readable message.
    pub message: String,
    /// Current queue depth.
    pub queue_depth: usize,
    /// Queue depth limit.
    pub max_pending: usize,
    /// Current pending payload bytes.
    pub pending_bytes: usize,
    /// Pending payload byte limit.
    pub max_pending_bytes: usize,
    /// Age of the oldest pending write, if any.
    pub oldest_queued_age_ms: Option<u64>,
    /// Suggested repair command.
    pub repair: &'static str,
    /// Suggested next diagnostic command.
    pub next: &'static str,
}

impl WriteSpoolBackpressureError {
    fn new(
        reason: WriteSpoolBackpressureReason,
        status: &WriteSpoolStatus,
        config: &WriteSpoolConfig,
    ) -> Self {
        let message = match reason {
            WriteSpoolBackpressureReason::QueueDepth => format!(
                "Write spool queue depth {} exceeded the configured limit {}.",
                status.queue_depth, config.max_pending
            ),
            WriteSpoolBackpressureReason::PendingBytes => format!(
                "Write spool has {} pending bytes, exceeding the configured limit {}.",
                status.pending_bytes, config.max_pending_bytes
            ),
            WriteSpoolBackpressureReason::QueueTimeout => format!(
                "Write spool oldest queued write is {} ms old, exceeding the configured limit {} ms.",
                status.oldest_queued_age_ms.unwrap_or(0),
                config.max_queue_age_ms
            ),
            WriteSpoolBackpressureReason::IdentifierExhausted => {
                "Write spool exhausted its monotonic identifier space; refusing writes before IDs can be reused.".to_string()
            }
        };

        Self {
            schema: WRITE_SPOOL_BACKPRESSURE_SCHEMA_V1,
            code: WRITE_SPOOL_BACKPRESSURE_CODE,
            reason,
            message,
            queue_depth: status.queue_depth,
            max_pending: config.max_pending,
            pending_bytes: status.pending_bytes,
            max_pending_bytes: config.max_pending_bytes,
            oldest_queued_age_ms: status.oldest_queued_age_ms,
            repair: "ee daemon status --json",
            next: "ee support bundle --workspace . --redacted --out <dir> --json",
        }
    }
}

impl fmt::Display for WriteSpoolBackpressureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for WriteSpoolBackpressureError {}

type WriteSpoolBackpressureResult<T> = Result<T, Box<WriteSpoolBackpressureError>>;

/// Last failed write metadata for status/support bundles.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteSpoolFailure {
    /// Failed request ID.
    pub request_id: u64,
    /// Failed idempotency key.
    pub idempotency_key: String,
    /// Failure message.
    pub message: String,
    /// Failure timestamp in milliseconds.
    pub failed_at_ms: u64,
}

/// Status exposed by `status` and support-bundle diagnostics.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteSpoolStatus {
    /// Schema identifier.
    pub schema: &'static str,
    /// Number of records waiting to be drained.
    pub queue_depth: usize,
    /// Approximate queued payload bytes.
    pub pending_bytes: usize,
    /// Age of the oldest queued write.
    pub oldest_queued_age_ms: Option<u64>,
    /// Queue depth limit.
    pub max_pending: usize,
    /// Pending payload byte limit.
    pub max_pending_bytes: usize,
    /// Queue age limit.
    pub max_queue_age_ms: u64,
    /// Total unique writes accepted.
    pub total_enqueued: u64,
    /// Total rows committed.
    pub total_committed: u64,
    /// Total rows cancelled.
    pub total_cancelled: u64,
    /// Total rows failed.
    pub total_failed: u64,
    /// Total batches emitted to the write owner.
    pub total_batches: u64,
    /// Size of the most recent batch.
    pub last_batch_size: usize,
    /// Largest batch emitted since start.
    pub max_batch_size_observed: usize,
    /// Committed rows per second since the spool started.
    pub rows_per_sec: f64,
    /// Most recent failure, if any.
    pub last_failure: Option<WriteSpoolFailure>,
}

/// Opt-in settings for the SRR3 write-hot-path v2 primitives.
///
/// `enabled` defaults to false so existing command behavior remains
/// byte-identical until config/env routing opts into the new path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriteHotPathConfig {
    /// Whether durable writes should use the SRR3 hot path.
    pub enabled: bool,
    /// Capacity of the wait-free producer queue.
    pub queue_capacity: usize,
    /// Maximum rows in one WAL group-commit boundary.
    pub group_commit_max_rows: usize,
    /// Maximum group-commit dwell time in microseconds.
    pub group_commit_max_us: u64,
    /// Maximum pending payload bytes admitted to group-commit intake.
    pub max_inflight_bytes: usize,
    /// Number of independently published reader snapshot shards.
    pub snapshot_shards: usize,
}

impl Default for WriteHotPathConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            queue_capacity: DEFAULT_WRITE_HOT_PATH_V2_QUEUE_CAPACITY,
            group_commit_max_rows: DEFAULT_WRITE_HOT_PATH_V2_GROUP_COMMIT_MAX_ROWS,
            group_commit_max_us: DEFAULT_WRITE_HOT_PATH_V2_GROUP_COMMIT_MAX_US,
            max_inflight_bytes: DEFAULT_WRITE_HOT_PATH_V2_MAX_INFLIGHT_BYTES,
            snapshot_shards: DEFAULT_WRITE_HOT_PATH_V2_SNAPSHOT_SHARDS,
        }
    }
}

impl WriteHotPathConfig {
    /// Create an opt-in config with explicit queue, batch, and snapshot limits.
    #[must_use]
    pub const fn enabled(
        queue_capacity: usize,
        group_commit_max_rows: usize,
        group_commit_max_us: u64,
        snapshot_shards: usize,
    ) -> Self {
        Self {
            enabled: true,
            queue_capacity,
            group_commit_max_rows,
            group_commit_max_us,
            max_inflight_bytes: DEFAULT_WRITE_HOT_PATH_V2_MAX_INFLIGHT_BYTES,
            snapshot_shards,
        }
    }

    /// Resolve the merged `[write]` config into hot-path limits.
    ///
    /// Invalid zero or overflowing bounds disable group commit and preserve
    /// the existing per-write path even when the master switch requested it.
    #[must_use]
    pub fn from_write_config(config: &WriteConfig) -> Self {
        let batch_window_us = config
            .batch_window_ms
            .and_then(|value| value.checked_mul(1_000))
            .filter(|value| *value > 0);
        let max_batch_size = nonzero_usize(config.max_batch_size);
        let max_inflight_bytes = nonzero_usize(config.max_inflight_bytes);
        let enabled = config.group_commit_enabled.unwrap_or(false)
            && batch_window_us.is_some()
            && max_batch_size.is_some()
            && max_inflight_bytes.is_some();

        Self {
            enabled,
            queue_capacity: DEFAULT_WRITE_HOT_PATH_V2_QUEUE_CAPACITY,
            group_commit_max_rows: max_batch_size
                .unwrap_or(DEFAULT_WRITE_HOT_PATH_V2_GROUP_COMMIT_MAX_ROWS),
            group_commit_max_us: batch_window_us
                .unwrap_or(DEFAULT_WRITE_HOT_PATH_V2_GROUP_COMMIT_MAX_US),
            max_inflight_bytes: max_inflight_bytes
                .unwrap_or(DEFAULT_WRITE_HOT_PATH_V2_MAX_INFLIGHT_BYTES),
            snapshot_shards: DEFAULT_WRITE_HOT_PATH_V2_SNAPSHOT_SHARDS,
        }
    }

    /// Translate the group-commit row budget into the existing spool model.
    #[must_use]
    pub fn spool_config(&self) -> WriteSpoolConfig {
        let max_queue_age_ms = self.group_commit_max_us.saturating_add(999) / 1_000;
        WriteSpoolConfig::new(
            self.queue_capacity.max(1),
            self.group_commit_max_rows.max(1),
            self.max_inflight_bytes.max(1),
            max_queue_age_ms.max(1),
        )
    }
}

fn nonzero_usize(value: Option<u64>) -> Option<usize> {
    usize::try_from(value?).ok().filter(|value| *value > 0)
}

/// One accepted producer item with a deterministic global sequence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteHotPathQueueEntry<T> {
    /// Monotonic sequence assigned before enqueue.
    pub sequence: u64,
    /// Producer payload.
    pub payload: T,
}

/// Non-blocking producer-side queue for SRR3 durable writes.
///
/// Producers either publish into the bounded queue immediately or get
/// their payload back as explicit backpressure; they never wait for
/// the single consumer. The consumer sorts drained rows by the stable
/// sequence so cross-producer ties remain deterministic.
pub struct WriteHotPathQueue<T> {
    queue: ArrayQueue<WriteHotPathQueueEntry<T>>,
    next_sequence: AtomicU64,
}

impl<T> WriteHotPathQueue<T> {
    /// Build an empty bounded queue. A zero capacity is coerced to one.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            queue: ArrayQueue::new(capacity.max(1)),
            next_sequence: AtomicU64::new(1),
        }
    }

    /// Build a shareable queue handle for multiple producers.
    #[must_use]
    pub fn shared(capacity: usize) -> Arc<Self> {
        Arc::new(Self::new(capacity))
    }

    /// Try to enqueue without blocking. Returns the payload if full.
    pub fn try_enqueue(&self, payload: T) -> Result<u64, T> {
        let Some(sequence) = self.try_reserve_sequence() else {
            return Err(payload);
        };
        let entry = WriteHotPathQueueEntry { sequence, payload };
        self.queue
            .push(entry)
            .map(|()| sequence)
            .map_err(|entry| entry.payload)
    }

    /// Drain up to `max_rows` accepted rows in deterministic sequence order.
    #[must_use]
    pub fn drain_group_commit(&self, max_rows: usize) -> WriteHotPathGroupCommit<T> {
        let mut rows = Vec::new();
        let limit = max_rows.max(1);
        while rows.len() < limit {
            let Some(entry) = self.queue.pop() else {
                break;
            };
            rows.push(entry);
        }
        rows.sort_by_key(|entry| entry.sequence);
        WriteHotPathGroupCommit { rows }
    }

    /// Number of accepted rows waiting for the consumer.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Returns true when no accepted rows are waiting.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Configured queue capacity.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.queue.capacity()
    }

    fn try_reserve_sequence(&self) -> Option<u64> {
        let mut current = self.next_sequence.load(Ordering::Acquire);
        loop {
            let next = current.checked_add(1)?;
            match self.next_sequence.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(current),
                Err(observed) => current = observed,
            }
        }
    }
}

/// Rows selected for one WAL group-commit transaction.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteHotPathGroupCommit<T> {
    /// Rows in deterministic commit order.
    pub rows: Vec<WriteHotPathQueueEntry<T>>,
}

impl<T> WriteHotPathGroupCommit<T> {
    /// Number of rows in this group-commit boundary.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Returns true when the drain found no rows to commit.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// Reader-visible snapshot published after a durable group commit.
#[derive(Debug, Eq, PartialEq)]
pub struct WriteHotPathSnapshot<T> {
    /// Monotonic generation for this shard.
    pub generation: u64,
    /// Snapshot payload owned by readers through `Arc`.
    pub value: T,
}

/// Sharded RCU-style snapshot store for write-hot-path readers.
///
/// Publishing swaps an `Arc` into one shard. Readers clone the current
/// `Arc` and can keep using it while later batches publish newer
/// generations; old snapshots are reclaimed by normal `Arc` drops.
pub struct WriteHotPathSnapshotStore<T> {
    shards: Vec<ArcSwapOption<WriteHotPathSnapshot<T>>>,
}

impl<T> WriteHotPathSnapshotStore<T> {
    /// Build an empty snapshot store. A zero shard count is coerced to one.
    #[must_use]
    pub fn new(shards: usize) -> Self {
        let shard_count = shards.max(1);
        Self {
            shards: (0..shard_count)
                .map(|_| ArcSwapOption::<WriteHotPathSnapshot<T>>::from(None))
                .collect(),
        }
    }

    /// Publish a new generation for the shard selected by `shard_key`.
    pub fn publish(&self, shard_key: impl AsRef<[u8]>, generation: u64, value: T) {
        let index = self.shard_index(shard_key.as_ref());
        self.shards[index].store(Some(Arc::new(WriteHotPathSnapshot { generation, value })));
    }

    /// Load the current snapshot for the shard selected by `shard_key`.
    #[must_use]
    pub fn load(&self, shard_key: impl AsRef<[u8]>) -> Option<Arc<WriteHotPathSnapshot<T>>> {
        let index = self.shard_index(shard_key.as_ref());
        self.shards[index].load_full()
    }

    /// Number of snapshot shards.
    #[must_use]
    pub fn shard_count(&self) -> usize {
        self.shards.len()
    }

    fn shard_index(&self, shard_key: &[u8]) -> usize {
        let hash = blake3::hash(shard_key);
        let mut bytes = [0_u8; 8];
        bytes.copy_from_slice(&hash.as_bytes()[..8]);
        let raw = u64::from_be_bytes(bytes);
        let shard_count = u64::try_from(self.shards.len()).unwrap_or(1).max(1);
        usize::try_from(raw % shard_count).unwrap_or(0)
    }
}

/// Deterministic batched write spool for daemon/write-owner mode.
#[derive(Clone, Debug)]
pub struct WriteSpool {
    config: WriteSpoolConfig,
    next_request_id: u64,
    next_batch_id: u64,
    started_at_ms: u64,
    pending_order: VecDeque<u64>,
    records: Vec<WriteSpoolRecord>,
    idempotency: HashMap<String, u64>,
    pending_bytes: usize,
    stats: WriteSpoolStats,
}

#[derive(Clone, Debug, Default)]
struct WriteSpoolStats {
    total_enqueued: u64,
    total_committed: u64,
    total_cancelled: u64,
    total_failed: u64,
    total_batches: u64,
    last_batch_size: usize,
    max_batch_size_observed: usize,
    last_failure: Option<WriteSpoolFailure>,
}

impl WriteSpool {
    /// Create an empty spool.
    #[must_use]
    pub fn new(config: WriteSpoolConfig, started_at_ms: u64) -> Self {
        Self {
            config,
            next_request_id: 1,
            next_batch_id: 1,
            started_at_ms,
            pending_order: VecDeque::new(),
            records: Vec::new(),
            idempotency: HashMap::new(),
            pending_bytes: 0,
            stats: WriteSpoolStats::default(),
        }
    }

    /// Rebuild in-memory queue state from persisted recovery records.
    #[must_use]
    pub fn from_recovery_records(
        config: WriteSpoolConfig,
        started_at_ms: u64,
        records: Vec<WriteSpoolRecord>,
    ) -> Self {
        let mut pending_order = VecDeque::new();
        let mut idempotency = HashMap::new();
        let mut pending_bytes = 0usize;
        let mut stats = WriteSpoolStats::default();
        let mut next_request_id = 1u64;
        let mut next_batch_id = 1u64;

        for record in &records {
            next_request_id =
                next_request_id.max(record.request_id.checked_add(1).unwrap_or(u64::MAX));
            if let Some(batch_id) = record.batch_id {
                next_batch_id = next_batch_id.max(batch_id.checked_add(1).unwrap_or(u64::MAX));
            }
            idempotency.insert(record.idempotency_key.clone(), record.request_id);

            match record.status {
                WriteSpoolRecordStatus::Pending => {
                    pending_order.push_back(record.request_id);
                    pending_bytes = pending_bytes.saturating_add(record.payload_bytes);
                    stats.total_enqueued = stats.total_enqueued.saturating_add(1);
                }
                WriteSpoolRecordStatus::Committed => {
                    stats.total_enqueued = stats.total_enqueued.saturating_add(1);
                    stats.total_committed = stats.total_committed.saturating_add(1);
                }
                WriteSpoolRecordStatus::Cancelled => {
                    stats.total_enqueued = stats.total_enqueued.saturating_add(1);
                    stats.total_cancelled = stats.total_cancelled.saturating_add(1);
                }
                WriteSpoolRecordStatus::Failed => {
                    stats.total_enqueued = stats.total_enqueued.saturating_add(1);
                    stats.total_failed = stats.total_failed.saturating_add(1);
                    if let (Some(message), Some(failed_at_ms)) =
                        (&record.failure, record.terminal_at_ms)
                    {
                        stats.last_failure = Some(WriteSpoolFailure {
                            request_id: record.request_id,
                            idempotency_key: record.idempotency_key.clone(),
                            message: message.clone(),
                            failed_at_ms,
                        });
                    }
                }
            }
        }

        Self {
            config,
            next_request_id,
            next_batch_id,
            started_at_ms,
            pending_order,
            records,
            idempotency,
            pending_bytes,
            stats,
        }
    }

    /// Enqueue a write intent or return the existing idempotency ticket.
    pub fn enqueue(
        &mut self,
        intent: WriteSpoolIntent,
        now_ms: u64,
    ) -> WriteSpoolBackpressureResult<WriteSpoolTicket> {
        if let Some(request_id) = self.idempotency.get(&intent.idempotency_key).copied() {
            if let Some(record) = self.record(request_id) {
                return Ok(WriteSpoolTicket {
                    request_id,
                    idempotency_key: record.idempotency_key.clone(),
                    duplicate: true,
                    status: record.status,
                });
            }
            self.idempotency.remove(&intent.idempotency_key);
        }

        self.ensure_accepting(intent.payload_bytes, now_ms)?;

        let request_id = self.next_request_id;
        let Some(next_request_id) = self.next_request_id.checked_add(1) else {
            return Err(self.identifier_exhausted_error(now_ms));
        };
        self.next_request_id = next_request_id;

        let record = WriteSpoolRecord::from_intent(request_id, intent, now_ms);
        self.pending_bytes = self.pending_bytes.saturating_add(record.payload_bytes);
        self.pending_order.push_back(request_id);
        self.idempotency
            .insert(record.idempotency_key.clone(), request_id);
        self.stats.total_enqueued = self.stats.total_enqueued.saturating_add(1);

        let ticket = WriteSpoolTicket {
            request_id,
            idempotency_key: record.idempotency_key.clone(),
            duplicate: false,
            status: record.status,
        };
        self.records.push(record);
        Ok(ticket)
    }

    /// Drain the next FIFO-compatible batch.
    pub fn next_batch(&mut self) -> WriteSpoolBackpressureResult<Option<WriteSpoolBatch>> {
        if self.next_batch_id == u64::MAX {
            return Err(self.identifier_exhausted_error(self.started_at_ms));
        }
        let (first_id, first) = loop {
            let Some(first_id) = self.pending_order.pop_front() else {
                return Ok(None);
            };
            if let Some(record) = self.record(first_id) {
                break (first_id, record.clone());
            }
        };
        let key = first.batch_key();
        let mut selected = vec![first_id];

        if key.durability == WriteSpoolDurability::Batched {
            let mut retained = VecDeque::with_capacity(self.pending_order.len());
            while let Some(request_id) = self.pending_order.pop_front() {
                let should_batch = selected.len() < self.config.effective_batch_size()
                    && self
                        .record(request_id)
                        .is_some_and(|record| record.batch_key() == key);
                if should_batch {
                    selected.push(request_id);
                } else {
                    retained.push_back(request_id);
                }
            }
            self.pending_order = retained;
        }

        let batch_id = self.next_batch_id;
        let Some(next_batch_id) = self.next_batch_id.checked_add(1) else {
            return Err(self.identifier_exhausted_error(self.started_at_ms));
        };
        self.next_batch_id = next_batch_id;

        let mut audit_subjects = Vec::with_capacity(selected.len());
        let mut request_ids = Vec::with_capacity(selected.len());
        for request_id in &selected {
            let (payload_bytes, audit_subject) = {
                let Some(record) = self.record_mut(*request_id) else {
                    continue;
                };
                record.batch_id = Some(batch_id);
                (record.payload_bytes, record.audit_subject.clone())
            };
            self.pending_bytes = self.pending_bytes.saturating_sub(payload_bytes);
            request_ids.push(*request_id);
            audit_subjects.push(audit_subject);
        }
        if request_ids.is_empty() {
            return Ok(None);
        }

        self.stats.total_batches = self.stats.total_batches.saturating_add(1);
        self.stats.last_batch_size = request_ids.len();
        self.stats.max_batch_size_observed =
            self.stats.max_batch_size_observed.max(request_ids.len());

        Ok(Some(WriteSpoolBatch {
            batch_id,
            workspace_id: key.workspace_id,
            kind: key.kind,
            durability: key.durability,
            request_ids,
            audit_subjects,
            audit_row_id: format!("audit_batch_{batch_id:016}"),
            job_row_id: format!("job_batch_{batch_id:016}"),
        }))
    }

    /// Mark every pending record in the batch committed.
    pub fn mark_batch_committed(&mut self, batch_id: u64, now_ms: u64) -> usize {
        let mut committed = 0usize;
        for record in &mut self.records {
            if record.batch_id == Some(batch_id) && record.status == WriteSpoolRecordStatus::Pending
            {
                record.status = WriteSpoolRecordStatus::Committed;
                record.terminal_at_ms = Some(now_ms);
                committed += 1;
            }
        }
        self.stats.total_committed = self.stats.total_committed.saturating_add(committed as u64);
        committed
    }

    /// Mark every pending record in the batch failed.
    pub fn mark_batch_failed(
        &mut self,
        batch_id: u64,
        now_ms: u64,
        message: impl Into<String>,
    ) -> usize {
        let message = message.into();
        let mut failed = 0usize;
        let mut last_failure = None;
        for record in &mut self.records {
            if record.batch_id == Some(batch_id) && record.status == WriteSpoolRecordStatus::Pending
            {
                record.status = WriteSpoolRecordStatus::Failed;
                record.terminal_at_ms = Some(now_ms);
                record.failure = Some(message.clone());
                failed += 1;
                last_failure = Some(WriteSpoolFailure {
                    request_id: record.request_id,
                    idempotency_key: record.idempotency_key.clone(),
                    message: message.clone(),
                    failed_at_ms: now_ms,
                });
            }
        }
        self.stats.total_failed = self.stats.total_failed.saturating_add(failed as u64);
        if last_failure.is_some() {
            self.stats.last_failure = last_failure;
        }
        failed
    }

    /// Cancel a pending record by request ID.
    pub fn cancel_pending(&mut self, request_id: u64, now_ms: u64) -> bool {
        let Some(index) = self.records.iter().position(|r| r.request_id == request_id) else {
            return false;
        };
        if self.records[index].status.is_terminal() {
            return false;
        }

        self.pending_order
            .retain(|queued_id| *queued_id != request_id);
        if self.records[index].batch_id.is_none() {
            self.pending_bytes = self
                .pending_bytes
                .saturating_sub(self.records[index].payload_bytes);
        }
        self.records[index].status = WriteSpoolRecordStatus::Cancelled;
        self.records[index].terminal_at_ms = Some(now_ms);
        self.stats.total_cancelled = self.stats.total_cancelled.saturating_add(1);
        true
    }

    /// Return stable recovery records for persistence or support bundles.
    #[must_use]
    pub fn recovery_records(&self) -> Vec<WriteSpoolRecord> {
        let mut records = self.records.clone();
        records.sort_by_key(|record| record.request_id);
        records
    }

    /// Current status for `ee status` and support bundles.
    #[must_use]
    pub fn status(&self, now_ms: u64) -> WriteSpoolStatus {
        let elapsed_ms = now_ms.saturating_sub(self.started_at_ms);
        let rows_per_sec = if elapsed_ms == 0 {
            0.0
        } else {
            self.stats.total_committed as f64 / (elapsed_ms as f64 / 1_000.0)
        };

        WriteSpoolStatus {
            schema: WRITE_SPOOL_STATUS_SCHEMA_V1,
            queue_depth: self.pending_order.len(),
            pending_bytes: self.pending_bytes,
            oldest_queued_age_ms: self.oldest_queued_age_ms(now_ms),
            max_pending: self.config.max_pending,
            max_pending_bytes: self.config.max_pending_bytes,
            max_queue_age_ms: self.config.max_queue_age_ms,
            total_enqueued: self.stats.total_enqueued,
            total_committed: self.stats.total_committed,
            total_cancelled: self.stats.total_cancelled,
            total_failed: self.stats.total_failed,
            total_batches: self.stats.total_batches,
            last_batch_size: self.stats.last_batch_size,
            max_batch_size_observed: self.stats.max_batch_size_observed,
            rows_per_sec,
            last_failure: self.stats.last_failure.clone(),
        }
    }

    /// Look up a record by request ID.
    #[must_use]
    pub fn record(&self, request_id: u64) -> Option<&WriteSpoolRecord> {
        self.records
            .iter()
            .find(|record| record.request_id == request_id)
    }

    fn record_mut(&mut self, request_id: u64) -> Option<&mut WriteSpoolRecord> {
        self.records
            .iter_mut()
            .find(|record| record.request_id == request_id)
    }

    fn ensure_accepting(
        &self,
        additional_bytes: usize,
        now_ms: u64,
    ) -> WriteSpoolBackpressureResult<()> {
        let status = self.status(now_ms);
        if status.queue_depth >= self.config.max_pending {
            return Err(Box::new(WriteSpoolBackpressureError::new(
                WriteSpoolBackpressureReason::QueueDepth,
                &status,
                &self.config,
            )));
        }
        let Some(next_pending_bytes) = self.pending_bytes.checked_add(additional_bytes) else {
            return Err(Box::new(WriteSpoolBackpressureError::new(
                WriteSpoolBackpressureReason::PendingBytes,
                &status,
                &self.config,
            )));
        };
        if next_pending_bytes > self.config.max_pending_bytes {
            return Err(Box::new(WriteSpoolBackpressureError::new(
                WriteSpoolBackpressureReason::PendingBytes,
                &status,
                &self.config,
            )));
        }
        if status
            .oldest_queued_age_ms
            .is_some_and(|age_ms| age_ms > self.config.max_queue_age_ms)
        {
            return Err(Box::new(WriteSpoolBackpressureError::new(
                WriteSpoolBackpressureReason::QueueTimeout,
                &status,
                &self.config,
            )));
        }
        Ok(())
    }

    fn identifier_exhausted_error(&self, now_ms: u64) -> Box<WriteSpoolBackpressureError> {
        Box::new(WriteSpoolBackpressureError::new(
            WriteSpoolBackpressureReason::IdentifierExhausted,
            &self.status(now_ms),
            &self.config,
        ))
    }

    fn oldest_queued_age_ms(&self, now_ms: u64) -> Option<u64> {
        self.pending_order
            .front()
            .and_then(|request_id| self.record(*request_id))
            .map(|record| now_ms.saturating_sub(record.enqueued_at_ms))
    }
}

#[cfg(test)]
// Write-owner tests use expect for fixture-only assertions around queued intents.
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// Two workspaces recording concurrently must each see only their own
    /// writes.
    ///
    /// bd-write-owner-telemetry-scope. This is the assertion the old code could
    /// not satisfy: the counters were eleven process-global `AtomicU64`s, so
    /// ANY concurrent writer inflated every reader. On the old code workspace A
    /// would observe 5 (its own 2 plus B's 3) and the `assert_eq!(.., 2)` below
    /// would fail -- which is the point. A test that cannot fail against the
    /// defect demonstrates nothing.
    ///
    /// It is also the shape that produced the original symptom: a sibling test
    /// moved the counter that `write_group_commit_one_shot_intake_...` compared,
    /// which is why that row read 17 where its own fixture produced 6, and why
    /// it passes alone in 0.01s.
    #[test]
    fn group_commit_counters_are_scoped_per_workspace() {
        reset_write_group_commit_telemetry_for_test();

        let workspace_a = PathBuf::from("/tmp/ee-telemetry-scope-a");
        let workspace_b = PathBuf::from("/tmp/ee-telemetry-scope-b");

        // Interleaved on purpose: alternating writers are what a shared counter
        // cannot distinguish.
        record_write_group_commit_global(Some(&workspace_a), false, 1, 10, None, false);
        record_write_group_commit_global(Some(&workspace_b), false, 1, 10, None, false);
        record_write_group_commit_global(Some(&workspace_a), false, 1, 10, None, false);
        record_write_group_commit_global(Some(&workspace_b), false, 1, 10, None, false);
        record_write_group_commit_global(Some(&workspace_b), false, 1, 10, None, false);

        let a = read_write_group_commit_counters(Some(&workspace_a));
        let b = read_write_group_commit_counters(Some(&workspace_b));
        assert_eq!(a.fsync_count, 2, "workspace A must see only its own writes");
        assert_eq!(b.fsync_count, 3, "workspace B must see only its own writes");

        // The unattributed bucket is where the batch path records, because
        // `WriteOwner::run_group_commit` carries no workspace. It must not leak
        // into either workspace's count.
        record_write_group_commit_global(None, false, 1, 10, None, false);
        let a_after = read_write_group_commit_counters(Some(&workspace_a));
        assert_eq!(
            a_after.fsync_count, 2,
            "an unattributed write must not be charged to a workspace"
        );

        // Nothing is dropped: a `None` query still aggregates every bucket,
        // which is what the three existing telemetry(None) callers report.
        //
        // Asserted as a monotone lower bound, NOT an exact total, and the
        // reason matters. `WriteOwner::run_group_commit` records to the
        // unattributed bucket, and sibling tests in this same binary call it
        // concurrently -- so an exact aggregate here would be a value another
        // thread can move, which is the precise defect this change exists to
        // bound. Asserting it exactly would reproduce the disease in the test
        // written to cure it. The per-workspace assertions above are immune
        // because their keys are unique to this test, and they are the ones
        // that fail against the old code.
        // Two spellings of the SAME workspace must land in one bucket. This is
        // the property the ruling is about: key by the identity the product
        // already uses, not by whatever `&Path` a caller passed. Under the
        // raw-path keying this replaced, `/w/.` and `/w` were two buckets and
        // both under-reported. Holds whether or not the path exists --
        // canonicalize() resolves it when it does, normalize_lexical drops the
        // `.` component when it does not, and record and read use one helper.
        let spelled_with_curdir = workspace_a.join(".");
        record_write_group_commit_global(Some(&spelled_with_curdir), false, 1, 10, None, false);
        let a_aliased = read_write_group_commit_counters(Some(&workspace_a));
        assert_eq!(
            a_aliased.fsync_count, 3,
            "an alias of the same workspace must share its bucket, not open a new one"
        );

        let total = read_write_group_commit_counters(None);
        assert!(
            total.fsync_count > a_aliased.fsync_count + b.fsync_count,
            "aggregate must include both workspaces and the unattributed write; \
             got {} with a={} b={}",
            total.fsync_count,
            a_aliased.fsync_count,
            b.fsync_count
        );

        reset_write_group_commit_telemetry_for_test();
    }

    use proptest::test_runner::{Config as ProptestConfig, TestCaseError};
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::sync::Arc;

    #[test]
    fn write_immune_defaults_treat_peer_human_attestation_as_high_trust() {
        let config = WriteImmuneQuarantineConfig::default();
        assert!(config.high_trust_classes.contains("peer_human_attested"));
    }

    #[derive(Clone, Debug)]
    struct ScheduledSpoolWrite {
        producer_id: u8,
        kind: WriteSpoolIntentKind,
        payload_bytes: usize,
        cancel_before_drain: bool,
    }

    fn scheduled_spool_write_strategy() -> impl Strategy<Value = ScheduledSpoolWrite> {
        (0_u8..8, 0_u8..4, 1_usize..512, proptest::bool::ANY).prop_map(
            |(producer_id, kind_index, payload_bytes, cancel_before_drain)| {
                let kind = match kind_index {
                    0 => WriteSpoolIntentKind::Remember,
                    1 => WriteSpoolIntentKind::Outcome,
                    2 => WriteSpoolIntentKind::Import,
                    _ => WriteSpoolIntentKind::Recorder,
                };
                ScheduledSpoolWrite {
                    producer_id,
                    kind,
                    payload_bytes,
                    cancel_before_drain,
                }
            },
        )
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Srr3CancellationPoint {
        None,
        BeforeEnqueue,
        AfterEnqueueBeforeCommit,
        DuringBatchAssembly,
        AfterCommit,
    }

    #[derive(Clone, Debug)]
    struct Srr3ScheduledWrite {
        producer_id: u8,
        kind: WriteSpoolIntentKind,
        payload_bytes: usize,
        cancellation_point: Srr3CancellationPoint,
    }

    #[derive(Clone, Debug)]
    struct Srr3PropertySchedule {
        max_batch_size: usize,
        writes: Vec<Srr3ScheduledWrite>,
        fsync_failure_batches: BTreeSet<u64>,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Srr3WriteMetadata {
        producer_id: u8,
        producer_sequence: u16,
        kind: WriteSpoolIntentKind,
        payload_bytes: usize,
        cancellation_point: Srr3CancellationPoint,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Srr3DurableRow {
        request_id: u64,
        producer_id: u8,
        producer_sequence: u16,
        batch_id: u64,
        kind: WriteSpoolIntentKind,
        payload_bytes: usize,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Srr3ModeledResult {
        durable_rows: Vec<Srr3DurableRow>,
        audit_chain_hashes: Vec<String>,
        published_snapshots: Vec<u64>,
    }

    #[derive(Clone, Debug)]
    struct Srr3ReferenceRecord {
        request_id: u64,
        metadata: Srr3WriteMetadata,
        durability: WriteSpoolDurability,
        audit_subject: String,
        status: WriteSpoolRecordStatus,
        batch_id: Option<u64>,
    }

    impl Srr3ReferenceRecord {
        fn kind(&self) -> WriteSpoolIntentKind {
            self.metadata.kind
        }
    }

    fn srr3_property_schedule_strategy() -> impl Strategy<Value = Srr3PropertySchedule> {
        (1_u8..=32, 0_usize..=1000, 1_usize..=64).prop_flat_map(
            |(producer_count, write_count, max_batch_size)| {
                let write = (0_u8..producer_count, 0_u8..4, 1_usize..256, 0_u8..5).prop_map(
                    |(producer_id, kind_index, payload_bytes, cancellation_index)| {
                        let kind = match kind_index {
                            0 => WriteSpoolIntentKind::Remember,
                            1 => WriteSpoolIntentKind::Outcome,
                            2 => WriteSpoolIntentKind::Import,
                            _ => WriteSpoolIntentKind::Recorder,
                        };
                        let cancellation_point = match cancellation_index {
                            0 => Srr3CancellationPoint::None,
                            1 => Srr3CancellationPoint::BeforeEnqueue,
                            2 => Srr3CancellationPoint::AfterEnqueueBeforeCommit,
                            3 => Srr3CancellationPoint::DuringBatchAssembly,
                            _ => Srr3CancellationPoint::AfterCommit,
                        };
                        Srr3ScheduledWrite {
                            producer_id,
                            kind,
                            payload_bytes,
                            cancellation_point,
                        }
                    },
                );

                (
                    prop::collection::vec(write, write_count),
                    prop::collection::btree_set(1_u64..=1000, 0..32),
                )
                    .prop_map(move |(writes, fsync_failure_batches)| {
                        Srr3PropertySchedule {
                            max_batch_size,
                            writes,
                            fsync_failure_batches,
                        }
                    })
            },
        )
    }

    fn srr3_intent(
        kind: WriteSpoolIntentKind,
        producer_id: u8,
        producer_sequence: u16,
        payload_bytes: usize,
    ) -> WriteSpoolIntent {
        WriteSpoolIntent::new(
            kind,
            "workspace",
            format!("p{producer_id:02}-s{producer_sequence:04}"),
            payload_bytes,
        )
    }

    fn srr3_audit_chain_hash(
        previous: &str,
        batch_id: u64,
        outcome: &str,
        request_ids: &[u64],
        audit_subjects: &[String],
    ) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(previous.as_bytes());
        hasher.update(&batch_id.to_be_bytes());
        hasher.update(outcome.as_bytes());
        for request_id in request_ids {
            hasher.update(&request_id.to_be_bytes());
        }
        for audit_subject in audit_subjects {
            hasher.update(audit_subject.as_bytes());
            hasher.update(b"\0");
        }
        hasher.finalize().to_hex().to_string()
    }

    fn srr3_outcome(
        failed: bool,
        committed_count: usize,
        cancelled_count: usize,
        row_count: usize,
    ) -> &'static str {
        if failed {
            "failed"
        } else if committed_count > 0 {
            "committed"
        } else if cancelled_count == row_count {
            "cancelled"
        } else {
            "empty"
        }
    }

    fn srr3_batch_key_matches(
        record: &Srr3ReferenceRecord,
        workspace_id: &str,
        kind: WriteSpoolIntentKind,
        durability: WriteSpoolDurability,
    ) -> bool {
        record.status == WriteSpoolRecordStatus::Pending
            && record.kind() == kind
            && record.durability == durability
            && workspace_id == "workspace"
    }

    fn srr3_durable_rows_from_reference(records: &[Srr3ReferenceRecord]) -> Vec<Srr3DurableRow> {
        records
            .iter()
            .filter(|record| record.status == WriteSpoolRecordStatus::Committed)
            .filter_map(|record| {
                Some(Srr3DurableRow {
                    request_id: record.request_id,
                    producer_id: record.metadata.producer_id,
                    producer_sequence: record.metadata.producer_sequence,
                    batch_id: record.batch_id?,
                    kind: record.metadata.kind,
                    payload_bytes: record.metadata.payload_bytes,
                })
            })
            .collect()
    }

    fn srr3_durable_rows_from_spool(
        records: &[WriteSpoolRecord],
        metadata: &BTreeMap<u64, Srr3WriteMetadata>,
    ) -> Vec<Srr3DurableRow> {
        records
            .iter()
            .filter(|record| record.status == WriteSpoolRecordStatus::Committed)
            .filter_map(|record| {
                let metadata = metadata.get(&record.request_id)?;
                Some(Srr3DurableRow {
                    request_id: record.request_id,
                    producer_id: metadata.producer_id,
                    producer_sequence: metadata.producer_sequence,
                    batch_id: record.batch_id?,
                    kind: metadata.kind,
                    payload_bytes: metadata.payload_bytes,
                })
            })
            .collect()
    }

    fn interpret_srr3_reference(schedule: &Srr3PropertySchedule) -> Srr3ModeledResult {
        let mut producer_sequences = BTreeMap::<u8, u16>::new();
        let mut records = Vec::<Srr3ReferenceRecord>::new();
        let mut pending_order = VecDeque::<u64>::new();
        let mut next_request_id = 1_u64;

        for write in &schedule.writes {
            let sequence = producer_sequences.entry(write.producer_id).or_default();
            let producer_sequence = *sequence;
            *sequence = sequence.saturating_add(1);

            if write.cancellation_point == Srr3CancellationPoint::BeforeEnqueue {
                continue;
            }

            let intent = srr3_intent(
                write.kind,
                write.producer_id,
                producer_sequence,
                write.payload_bytes,
            );
            let request_id = next_request_id;
            next_request_id = next_request_id.saturating_add(1);
            let metadata = Srr3WriteMetadata {
                producer_id: write.producer_id,
                producer_sequence,
                kind: write.kind,
                payload_bytes: write.payload_bytes,
                cancellation_point: write.cancellation_point,
            };
            records.push(Srr3ReferenceRecord {
                request_id,
                metadata,
                durability: intent.durability,
                audit_subject: intent.audit_subject,
                status: WriteSpoolRecordStatus::Pending,
                batch_id: None,
            });
            pending_order.push_back(request_id);

            if write.cancellation_point == Srr3CancellationPoint::AfterEnqueueBeforeCommit {
                pending_order.retain(|queued_id| *queued_id != request_id);
                if let Some(record) = records
                    .iter_mut()
                    .find(|record| record.request_id == request_id)
                {
                    record.status = WriteSpoolRecordStatus::Cancelled;
                }
            }
        }

        let mut next_batch_id = 1_u64;
        let mut audit_chain_hashes = Vec::<String>::new();
        let mut previous_audit_hash = String::new();
        let mut published_snapshots = Vec::<u64>::new();
        let mut snapshot_generation = 0_u64;

        while let Some(first_id) = pending_order.pop_front() {
            let Some(first) = records
                .iter()
                .find(|record| {
                    record.request_id == first_id
                        && record.status == WriteSpoolRecordStatus::Pending
                })
                .cloned()
            else {
                continue;
            };

            let mut selected = vec![first_id];
            if first.durability == WriteSpoolDurability::Batched {
                let mut retained = VecDeque::with_capacity(pending_order.len());
                while let Some(request_id) = pending_order.pop_front() {
                    let should_batch = selected.len() < schedule.max_batch_size.max(1)
                        && records
                            .iter()
                            .find(|record| record.request_id == request_id)
                            .is_some_and(|record| {
                                srr3_batch_key_matches(
                                    record,
                                    "workspace",
                                    first.kind(),
                                    first.durability,
                                )
                            });
                    if should_batch {
                        selected.push(request_id);
                    } else {
                        retained.push_back(request_id);
                    }
                }
                pending_order = retained;
            }

            let batch_id = next_batch_id;
            next_batch_id = next_batch_id.saturating_add(1);
            let mut audit_subjects = Vec::with_capacity(selected.len());
            for request_id in &selected {
                if let Some(record) = records
                    .iter_mut()
                    .find(|record| record.request_id == *request_id)
                {
                    record.batch_id = Some(batch_id);
                    audit_subjects.push(record.audit_subject.clone());
                    if record.metadata.cancellation_point
                        == Srr3CancellationPoint::DuringBatchAssembly
                    {
                        record.status = WriteSpoolRecordStatus::Cancelled;
                    }
                }
            }

            let failed = schedule.fsync_failure_batches.contains(&batch_id)
                && selected.iter().any(|request_id| {
                    records.iter().any(|record| {
                        record.request_id == *request_id
                            && record.status == WriteSpoolRecordStatus::Pending
                    })
                });
            let mut committed_count = 0_usize;
            let mut cancelled_count = 0_usize;
            for request_id in &selected {
                let Some(record) = records
                    .iter_mut()
                    .find(|record| record.request_id == *request_id)
                else {
                    continue;
                };
                match record.status {
                    WriteSpoolRecordStatus::Pending if failed => {
                        record.status = WriteSpoolRecordStatus::Failed;
                    }
                    WriteSpoolRecordStatus::Pending => {
                        record.status = WriteSpoolRecordStatus::Committed;
                        committed_count = committed_count.saturating_add(1);
                    }
                    WriteSpoolRecordStatus::Cancelled => {
                        cancelled_count = cancelled_count.saturating_add(1);
                    }
                    WriteSpoolRecordStatus::Committed | WriteSpoolRecordStatus::Failed => {}
                }
            }

            let outcome = srr3_outcome(failed, committed_count, cancelled_count, selected.len());
            previous_audit_hash = srr3_audit_chain_hash(
                &previous_audit_hash,
                batch_id,
                outcome,
                &selected,
                &audit_subjects,
            );
            audit_chain_hashes.push(previous_audit_hash.clone());

            if committed_count > 0 {
                snapshot_generation = snapshot_generation.saturating_add(1);
                published_snapshots.push(snapshot_generation);
            }
        }

        Srr3ModeledResult {
            durable_rows: srr3_durable_rows_from_reference(&records),
            audit_chain_hashes,
            published_snapshots,
        }
    }

    fn interpret_srr3_write_spool(schedule: &Srr3PropertySchedule) -> Srr3ModeledResult {
        let mut spool = WriteSpool::new(
            WriteSpoolConfig::new(
                schedule.writes.len().max(1),
                schedule.max_batch_size,
                usize::MAX / 4,
                30_000,
            ),
            0,
        );
        let mut producer_sequences = BTreeMap::<u8, u16>::new();
        let mut metadata = BTreeMap::<u64, Srr3WriteMetadata>::new();

        for (arrival_index, write) in schedule.writes.iter().enumerate() {
            let sequence = producer_sequences.entry(write.producer_id).or_default();
            let producer_sequence = *sequence;
            *sequence = sequence.saturating_add(1);

            if write.cancellation_point == Srr3CancellationPoint::BeforeEnqueue {
                continue;
            }

            let ticket = spool
                .enqueue(
                    srr3_intent(
                        write.kind,
                        write.producer_id,
                        producer_sequence,
                        write.payload_bytes,
                    ),
                    u64::try_from(arrival_index).unwrap_or(u64::MAX),
                )
                .expect("generated SRR3 schedule should fit configured spool budgets");
            metadata.insert(
                ticket.request_id,
                Srr3WriteMetadata {
                    producer_id: write.producer_id,
                    producer_sequence,
                    kind: write.kind,
                    payload_bytes: write.payload_bytes,
                    cancellation_point: write.cancellation_point,
                },
            );

            if write.cancellation_point == Srr3CancellationPoint::AfterEnqueueBeforeCommit {
                assert!(spool.cancel_pending(
                    ticket.request_id,
                    u64::try_from(arrival_index.saturating_add(1_000)).unwrap_or(u64::MAX),
                ));
            }
        }

        let mut audit_chain_hashes = Vec::<String>::new();
        let mut previous_audit_hash = String::new();
        let mut published_snapshots = Vec::<u64>::new();
        let mut snapshot_generation = 0_u64;

        while let Some(batch) = spool
            .next_batch()
            .expect("generated SRR3 schedule should not exhaust batch identifiers")
        {
            for request_id in &batch.request_ids {
                if metadata.get(request_id).is_some_and(|metadata| {
                    metadata.cancellation_point == Srr3CancellationPoint::DuringBatchAssembly
                }) {
                    assert!(spool.cancel_pending(*request_id, 20_000 + batch.batch_id));
                }
            }

            let failed = schedule.fsync_failure_batches.contains(&batch.batch_id)
                && batch.request_ids.iter().any(|request_id| {
                    spool
                        .record(*request_id)
                        .is_some_and(|record| record.status == WriteSpoolRecordStatus::Pending)
                });
            let committed_count = if failed {
                let _failed_count =
                    spool.mark_batch_failed(batch.batch_id, 30_000 + batch.batch_id, "fsync");
                0
            } else {
                spool.mark_batch_committed(batch.batch_id, 30_000 + batch.batch_id)
            };
            let cancelled_count = batch
                .request_ids
                .iter()
                .filter(|request_id| {
                    spool
                        .record(**request_id)
                        .is_some_and(|record| record.status == WriteSpoolRecordStatus::Cancelled)
                })
                .count();

            for request_id in &batch.request_ids {
                if metadata.get(request_id).is_some_and(|metadata| {
                    metadata.cancellation_point == Srr3CancellationPoint::AfterCommit
                }) {
                    let _ = spool.cancel_pending(*request_id, 40_000 + batch.batch_id);
                }
            }

            let outcome = srr3_outcome(
                failed,
                committed_count,
                cancelled_count,
                batch.request_ids.len(),
            );
            previous_audit_hash = srr3_audit_chain_hash(
                &previous_audit_hash,
                batch.batch_id,
                outcome,
                &batch.request_ids,
                &batch.audit_subjects,
            );
            audit_chain_hashes.push(previous_audit_hash.clone());

            if committed_count > 0 {
                snapshot_generation = snapshot_generation.saturating_add(1);
                published_snapshots.push(snapshot_generation);
            }
        }

        Srr3ModeledResult {
            durable_rows: srr3_durable_rows_from_spool(&spool.recovery_records(), &metadata),
            audit_chain_hashes,
            published_snapshots,
        }
    }

    fn srr3_failure_context(
        schedule: &Srr3PropertySchedule,
        expected: &Srr3ModeledResult,
        actual: &Srr3ModeledResult,
    ) -> String {
        format!(
            "schedule writes={} max_batch_size={} fsync_failures={:?}\nexpected={:#?}\nactual={:#?}",
            schedule.writes.len(),
            schedule.max_batch_size,
            schedule.fsync_failure_batches,
            expected,
            actual
        )
    }

    const SRR3_DUPLICATE_SEQUENCE_FAILURE: &str = "duplicate_producer_sequence";
    const SRR3_AUDIT_CHAIN_DISCONTINUITY_FAILURE: &str = "audit_chain_discontinuity";
    const SRR3_DURABLE_ROWS_MISMATCH_FAILURE: &str = "durable_rows_mismatch";

    fn srr3_cancellation_point_as_str(point: Srr3CancellationPoint) -> &'static str {
        match point {
            Srr3CancellationPoint::None => "none",
            Srr3CancellationPoint::BeforeEnqueue => "before_enqueue",
            Srr3CancellationPoint::AfterEnqueueBeforeCommit => "after_enqueue_before_commit",
            Srr3CancellationPoint::DuringBatchAssembly => "during_batch_assembly",
            Srr3CancellationPoint::AfterCommit => "after_commit",
        }
    }

    fn srr3_schedule_hash(schedule: &Srr3PropertySchedule) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(
            &u64::try_from(schedule.max_batch_size)
                .unwrap_or(u64::MAX)
                .to_be_bytes(),
        );
        for write in &schedule.writes {
            hasher.update(&[write.producer_id]);
            hasher.update(write.kind.as_str().as_bytes());
            hasher.update(
                &u64::try_from(write.payload_bytes)
                    .unwrap_or(u64::MAX)
                    .to_be_bytes(),
            );
            hasher.update(srr3_cancellation_point_as_str(write.cancellation_point).as_bytes());
        }
        for batch_id in &schedule.fsync_failure_batches {
            hasher.update(&batch_id.to_be_bytes());
        }
        hasher.finalize().to_hex().to_string()
    }

    fn srr3_audit_chain_digest(result: &Srr3ModeledResult) -> String {
        let mut hasher = blake3::Hasher::new();
        for chain_hash in &result.audit_chain_hashes {
            hasher.update(chain_hash.as_bytes());
            hasher.update(b"\0");
        }
        hasher.finalize().to_hex().to_string()
    }

    fn srr3_accepted_count(schedule: &Srr3PropertySchedule) -> usize {
        schedule
            .writes
            .iter()
            .filter(|write| write.cancellation_point != Srr3CancellationPoint::BeforeEnqueue)
            .count()
    }

    fn srr3_rejected_count(schedule: &Srr3PropertySchedule, result: &Srr3ModeledResult) -> usize {
        schedule
            .writes
            .len()
            .saturating_sub(result.durable_rows.len())
    }

    fn srr3_cancelled_before_commit_sequences(
        schedule: &Srr3PropertySchedule,
    ) -> BTreeSet<(u8, u16)> {
        let mut producer_sequences = BTreeMap::<u8, u16>::new();
        let mut cancelled = BTreeSet::new();
        for write in &schedule.writes {
            let sequence = producer_sequences.entry(write.producer_id).or_default();
            let producer_sequence = *sequence;
            *sequence = sequence.saturating_add(1);
            if matches!(
                write.cancellation_point,
                Srr3CancellationPoint::AfterEnqueueBeforeCommit
                    | Srr3CancellationPoint::DuringBatchAssembly
            ) {
                cancelled.insert((write.producer_id, producer_sequence));
            }
        }
        cancelled
    }

    fn srr3_first_failure(
        schedule: &Srr3PropertySchedule,
        expected: &Srr3ModeledResult,
        observed: &Srr3ModeledResult,
    ) -> Option<&'static str> {
        let mut durable_sequences = BTreeSet::new();
        for row in &observed.durable_rows {
            if !durable_sequences.insert((row.producer_id, row.producer_sequence)) {
                return Some(SRR3_DUPLICATE_SEQUENCE_FAILURE);
            }
        }

        let cancelled = srr3_cancelled_before_commit_sequences(schedule);
        if observed
            .durable_rows
            .iter()
            .any(|row| cancelled.contains(&(row.producer_id, row.producer_sequence)))
        {
            return Some(WRITE_HOT_PATH_CANCELLED_BEFORE_COMMIT_CODE);
        }

        if !schedule.fsync_failure_batches.is_empty()
            && observed.published_snapshots != expected.published_snapshots
        {
            return Some(WRITE_HOT_PATH_FSYNC_FAILURE_CODE);
        }

        if observed.audit_chain_hashes != expected.audit_chain_hashes {
            return Some(SRR3_AUDIT_CHAIN_DISCONTINUITY_FAILURE);
        }

        if observed.durable_rows != expected.durable_rows {
            if !schedule.fsync_failure_batches.is_empty() {
                return Some(WRITE_HOT_PATH_FSYNC_FAILURE_CODE);
            }
            return Some(SRR3_DURABLE_ROWS_MISMATCH_FAILURE);
        }

        None
    }

    fn srr3_fake_runner_event_line(
        schedule: &Srr3PropertySchedule,
        observed: &Srr3ModeledResult,
    ) -> String {
        let expected = interpret_srr3_reference(schedule);
        let first_failure = srr3_first_failure(schedule, &expected, observed).unwrap_or("none");
        let event = serde_json::json!({
            "schema": "ee.test_event.v1",
            "ts": "1970-01-01T00:00:00Z",
            "test_id": format!("srr3_fake_runner:blake3:{}", srr3_schedule_hash(schedule)),
            "kind": "note",
            "fields": {
                "scheduleHash": format!("blake3:{}", srr3_schedule_hash(schedule)),
                "acceptedCount": srr3_accepted_count(schedule),
                "rejectedCount": srr3_rejected_count(schedule, observed),
                "batchCount": observed.audit_chain_hashes.len(),
                "firstFailure": first_failure,
                "auditChainDigest": format!("blake3:{}", srr3_audit_chain_digest(observed)),
            }
        });
        serde_json::to_string(&event).expect("SRR3 fake-runner event should serialize")
    }

    fn srr3_fake_runner_first_failure(event_line: &str) -> Result<String, String> {
        let value: serde_json::Value =
            serde_json::from_str(event_line).map_err(|error| error.to_string())?;
        value
            .pointer("/fields/firstFailure")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| "missing firstFailure field".to_string())
    }

    fn srr3_fake_runner_cancellation_schedule() -> Srr3PropertySchedule {
        Srr3PropertySchedule {
            max_batch_size: 4,
            writes: vec![
                Srr3ScheduledWrite {
                    producer_id: 0,
                    kind: WriteSpoolIntentKind::Remember,
                    payload_bytes: 64,
                    cancellation_point: Srr3CancellationPoint::AfterEnqueueBeforeCommit,
                },
                Srr3ScheduledWrite {
                    producer_id: 0,
                    kind: WriteSpoolIntentKind::Remember,
                    payload_bytes: 64,
                    cancellation_point: Srr3CancellationPoint::None,
                },
            ],
            fsync_failure_batches: BTreeSet::new(),
        }
    }

    fn srr3_fake_runner_fsync_schedule() -> Srr3PropertySchedule {
        Srr3PropertySchedule {
            max_batch_size: 1,
            writes: vec![
                Srr3ScheduledWrite {
                    producer_id: 0,
                    kind: WriteSpoolIntentKind::Remember,
                    payload_bytes: 64,
                    cancellation_point: Srr3CancellationPoint::None,
                },
                Srr3ScheduledWrite {
                    producer_id: 1,
                    kind: WriteSpoolIntentKind::Remember,
                    payload_bytes: 64,
                    cancellation_point: Srr3CancellationPoint::None,
                },
            ],
            fsync_failure_batches: BTreeSet::from([2]),
        }
    }

    fn next_snapshot_generation(current: u64, batch_committed: bool) -> u64 {
        if batch_committed {
            current.saturating_add(1)
        } else {
            current
        }
    }

    fn assert_write_spool_schedule_invariants(
        schedule: &[ScheduledSpoolWrite],
    ) -> Result<(), TestCaseError> {
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(256, 8, 1_000_000, 30_000), 0);
        let mut producer_sequences = BTreeMap::<u8, u16>::new();
        let mut producer_request_ids = BTreeMap::<u8, Vec<u64>>::new();
        let mut cancelled_request_ids = BTreeSet::<u64>::new();

        for (arrival_index, write) in schedule.iter().enumerate() {
            let sequence = producer_sequences.entry(write.producer_id).or_default();
            let idempotency_key = format!("p{}-s{sequence}", write.producer_id);
            *sequence = sequence.saturating_add(1);

            let ticket = spool
                .enqueue(
                    WriteSpoolIntent::new(
                        write.kind,
                        "workspace",
                        idempotency_key,
                        write.payload_bytes,
                    ),
                    u64::try_from(arrival_index)
                        .map_err(|error| TestCaseError::fail(error.to_string()))?,
                )
                .map_err(|error| TestCaseError::fail(error.to_string()))?;
            producer_request_ids
                .entry(write.producer_id)
                .or_default()
                .push(ticket.request_id);

            if write.cancel_before_drain {
                let cancelled = spool.cancel_pending(
                    ticket.request_id,
                    u64::try_from(arrival_index.saturating_add(1_000))
                        .map_err(|error| TestCaseError::fail(error.to_string()))?,
                );
                prop_assert!(cancelled, "scheduled cancellation should succeed");
                cancelled_request_ids.insert(ticket.request_id);
            }
        }

        let mut committed_request_ids = BTreeSet::<u64>::new();
        let mut failed_request_ids = BTreeSet::<u64>::new();
        let mut batch_ids = BTreeSet::<u64>::new();
        let mut snapshot_generations = Vec::<u64>::new();
        let mut snapshot_generation = 0_u64;

        loop {
            let Some(batch) = spool
                .next_batch()
                .map_err(|error| TestCaseError::fail(error.to_string()))?
            else {
                break;
            };
            let mut sorted_request_ids = batch.request_ids.clone();
            sorted_request_ids.sort_unstable();
            prop_assert_eq!(
                &batch.request_ids,
                &sorted_request_ids,
                "batch request IDs must stay in deterministic FIFO order"
            );
            let expected_audit_row_id = format!("audit_batch_{:016}", batch.batch_id);
            prop_assert_eq!(batch.audit_row_id.as_str(), expected_audit_row_id);
            let expected_job_row_id = format!("job_batch_{:016}", batch.batch_id);
            prop_assert_eq!(batch.job_row_id.as_str(), expected_job_row_id);
            prop_assert!(batch_ids.insert(batch.batch_id));

            for request_id in &batch.request_ids {
                prop_assert!(
                    !cancelled_request_ids.contains(request_id),
                    "cancelled request must not appear in a durable batch"
                );
                let record = spool
                    .record(*request_id)
                    .ok_or_else(|| TestCaseError::fail(format!("missing record {request_id}")))?;
                prop_assert_eq!(record.batch_id, Some(batch.batch_id));
                prop_assert_eq!(record.workspace_id.as_str(), batch.workspace_id.as_str());
                prop_assert_eq!(record.kind, batch.kind);
                prop_assert_eq!(record.durability, batch.durability);
            }

            if batch.batch_id % 7 == 0 {
                let failed =
                    spool.mark_batch_failed(batch.batch_id, 10_000 + batch.batch_id, "fsync");
                prop_assert_eq!(failed, batch.request_ids.len());
                failed_request_ids.extend(batch.request_ids.iter().copied());
                snapshot_generation = next_snapshot_generation(snapshot_generation, false);
            } else {
                let committed = spool.mark_batch_committed(batch.batch_id, 10_000 + batch.batch_id);
                prop_assert_eq!(committed, batch.request_ids.len());
                committed_request_ids.extend(batch.request_ids.iter().copied());
                snapshot_generation = next_snapshot_generation(snapshot_generation, true);
                snapshot_generations.push(snapshot_generation);
            }
        }

        let records = spool.recovery_records();
        prop_assert_eq!(records.len(), schedule.len());
        for (index, record) in records.iter().enumerate() {
            prop_assert_eq!(
                record.request_id,
                u64::try_from(index.saturating_add(1))
                    .map_err(|error| TestCaseError::fail(error.to_string()))?
            );
        }

        for request_ids in producer_request_ids.values() {
            for adjacent in request_ids.windows(2) {
                prop_assert!(
                    adjacent[0] < adjacent[1],
                    "producer request IDs must preserve per-producer FIFO order"
                );
            }
        }

        for record in &records {
            match record.status {
                WriteSpoolRecordStatus::Committed => {
                    prop_assert!(committed_request_ids.contains(&record.request_id));
                    prop_assert!(record.batch_id.is_some());
                }
                WriteSpoolRecordStatus::Failed => {
                    prop_assert!(failed_request_ids.contains(&record.request_id));
                    prop_assert!(record.batch_id.is_some());
                    prop_assert_eq!(record.failure.as_deref(), Some("fsync"));
                }
                WriteSpoolRecordStatus::Cancelled => {
                    prop_assert!(cancelled_request_ids.contains(&record.request_id));
                    prop_assert_eq!(record.batch_id, None);
                }
                WriteSpoolRecordStatus::Pending => {
                    prop_assert!(false, "all non-cancelled records should be drained");
                }
            }
        }

        for expected_batch_id in 1..=u64::try_from(batch_ids.len())
            .map_err(|error| TestCaseError::fail(error.to_string()))?
        {
            prop_assert!(
                batch_ids.contains(&expected_batch_id),
                "batch audit chain must not have holes"
            );
        }
        for adjacent in snapshot_generations.windows(2) {
            prop_assert!(
                adjacent[0] < adjacent[1],
                "snapshot generations must be monotone after committed batches"
            );
        }
        prop_assert_eq!(spool.status(20_000).queue_depth, 0);
        Ok(())
    }

    #[test]
    fn write_operation_type_strings() {
        let op = WriteOperation::MemoryCreate {
            workspace_id: "ws".into(),
            content: "test".into(),
            level: "semantic".into(),
            kind: "note".into(),
            tags: vec![],
            source_id: Some("agent:MagentaPlateau".into()),
            trust_class: "agent_assertion".into(),
            provenance_uri: Some("manual://test".into()),
            observed_at_ms: 1_000,
        };
        assert_eq!(op.operation_type(), "memory_create");
        assert!(op.write_stream_observation().is_some());

        let op = WriteOperation::LinkCreate {
            workspace_id: "ws".into(),
            source_id: "src".into(),
            target_id: "tgt".into(),
            relation: "supports".into(),
        };
        assert_eq!(op.operation_type(), "link_create");

        let op = WriteOperation::OutcomeRecord {
            workspace_id: "ws".into(),
            memory_id: "mem".into(),
            outcome_type: "positive".into(),
            details: None,
        };
        assert_eq!(op.operation_type(), "outcome_record");

        let op = WriteOperation::Custom {
            operation_type: "test".into(),
            payload: serde_json::json!({}),
        };
        assert_eq!(op.operation_type(), "custom");
    }

    /// The owner's retained observations become per-source rolling stats
    /// (bd-1n0np.8.5, ADR 0059) -- and a write with no source identity
    /// contributes nothing.
    ///
    /// This covers the link that had no caller at all. `compute_source_write_stats`
    /// was well tested as a pure function over synthetic observations, and
    /// `WriteOwner::source_write_stats` -- the accessor that feeds it the
    /// observations the owner actually retained -- had ZERO callers outside this
    /// module, production or test. So the chokepoint half of the acceptance was
    /// unexercised even though both ends of it worked.
    ///
    /// THE NEGATIVE ARM IS THE REGRESSION GUARD. `src/core/memory.rs` hard-coded
    /// `source_id: None` on the only production constructor of `MemoryCreate`,
    /// and `write_stream_observation` short-circuits on None, so every real
    /// `ee remember` recorded nothing and every window stayed empty forever. The
    /// second arm here is what that bug looks like from the owner's side: a
    /// sourceless write leaves the stats empty, so if the production call site
    /// ever reverts to None this is the shape that should fail.
    #[test]
    fn owner_stats_group_retained_writes_by_source_and_ignore_sourceless_ones() {
        fn memory_write(source: Option<&str>, content: &str, at_ms: u64) -> WriteOperation {
            WriteOperation::MemoryCreate {
                workspace_id: "ws".into(),
                content: content.into(),
                level: "semantic".into(),
                kind: "note".into(),
                tags: vec![],
                source_id: source.map(str::to_owned),
                trust_class: "agent_assertion".into(),
                provenance_uri: Some("manual://test".into()),
                observed_at_ms: at_ms,
            }
        }

        let config = WriteStreamStatsConfig::new(0, 10_000, 128);

        let mut stats = WriteOwnerStats::default();
        stats.record_operation(&memory_write(Some("agent:Alpha"), "first", 10));
        stats.record_operation(&memory_write(Some("agent:Alpha"), "second", 20));
        stats.record_operation(&memory_write(Some("agent:Beta"), "third", 30));
        let computed = stats.source_write_stats(config);

        assert_eq!(
            computed.len(),
            2,
            "two distinct sources must yield two stat rows, got {computed:?}"
        );
        let alpha = computed
            .iter()
            .find(|row| row.source_id == "agent:Alpha")
            .expect("alpha stats");
        assert_eq!(alpha.write_count, 2);
        assert_eq!(
            alpha.evidence_present_count, 2,
            "both carry a provenance uri"
        );
        assert_eq!(
            alpha.trust_class_counts.get("agent_assertion").copied(),
            Some(2)
        );
        let beta = computed
            .iter()
            .find(|row| row.source_id == "agent:Beta")
            .expect("beta stats");
        assert_eq!(beta.write_count, 1);

        // The shape of the production bug this wiring fixed.
        let mut sourceless = WriteOwnerStats::default();
        sourceless.record_operation(&memory_write(None, "first", 10));
        sourceless.record_operation(&memory_write(None, "second", 20));
        assert!(
            sourceless.source_write_stats(config).is_empty(),
            "a write with no source identity must contribute no stats; if this \
             starts passing with rows, the None short-circuit in \
             write_stream_observation changed"
        );
    }

    #[test]
    fn write_result_accessors() {
        let success = WriteResult::Success {
            entity_id: Some("id-123".into()),
        };
        assert!(success.is_success());
        assert_eq!(success.entity_id(), Some("id-123"));

        let committed = WriteResult::MemoryCommitted {
            memory: Box::new(CommittedMemoryWrite {
                memory_id: "mem-committed".to_owned(),
                workspace_id: "workspace".to_owned(),
                workspace_path: PathBuf::from("/workspace"),
                index_job_id: "index-job".to_owned(),
                index_status: "failed".to_owned(),
                report: None,
                degraded: Vec::new(),
            }),
        };
        assert!(
            committed.is_success(),
            "derived failure does not undo a committed source"
        );
        assert_eq!(committed.entity_id(), Some("mem-committed"));

        let failed = WriteResult::Failed {
            error: DomainError::Storage {
                message: "test error".to_string(),
                repair: None,
            },
        };
        assert!(!failed.is_success());
        assert_eq!(failed.entity_id(), None);

        let shutdown = WriteResult::Shutdown;
        assert!(!shutdown.is_success());
        assert_eq!(shutdown.entity_id(), None);
    }

    #[test]
    fn write_owner_busy_error_format() {
        let err = WriteOwnerBusyError::new(5);
        assert_eq!(err.code, WRITE_OWNER_BUSY_CODE);
        assert!(err.message.contains("5 pending"));
        assert_eq!(err.repair, "ee diag contention --json");
    }

    #[test]
    fn source_write_stats_are_deterministic_by_source_and_window() {
        let observations = vec![
            WriteStreamObservation::memory_create(
                "agent:beta".to_owned(),
                "Run cargo fmt before release.",
                "agent_assertion",
                Some("manual://beta-1"),
                20,
            ),
            WriteStreamObservation::memory_create(
                "agent:alpha".to_owned(),
                "Run cargo fmt before release.",
                "human_explicit",
                Some("manual://alpha-1"),
                10,
            ),
            WriteStreamObservation::memory_create(
                "agent:alpha".to_owned(),
                "Run cargo fmt before release.",
                "human_explicit",
                None,
                11,
            ),
            WriteStreamObservation::memory_create(
                "agent:alpha".to_owned(),
                "Run cargo fmt before releases.",
                "agent_assertion",
                Some("manual://alpha-3"),
                12,
            ),
            WriteStreamObservation::memory_create(
                "agent:alpha".to_owned(),
                "outside the rolling window",
                "agent_assertion",
                None,
                200,
            ),
        ];

        let stats =
            compute_source_write_stats(&observations, WriteStreamStatsConfig::new(0, 100, 128));

        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].source_id, "agent:alpha");
        assert_eq!(stats[0].write_count, 3);
        assert_eq!(stats[0].duplicate_content_hash_count, 1);
        // bd-381ak: the two identical "release." writes produce exactly one
        // exact content-hash duplicate; "releases." does NOT cosine-confirm
        // against "release." at the deliberate DEFAULT_WRITE_STREAM_COSINE_FLOOR
        // (0.97) through HashEmbedder, so it is not a near-duplicate. The true
        // count is 1 (the hash duplicate only). Production floor unchanged.
        assert_eq!(stats[0].near_duplicate_count, 1);
        assert_eq!(stats[0].evidence_present_count, 2);
        assert_eq!(stats[0].evidence_missing_count, 1);
        assert_eq!(
            stats[0]
                .evidence_missing_by_trust_class
                .get("human_explicit"),
            Some(&1)
        );
        assert_eq!(stats[0].trust_class_counts.get("human_explicit"), Some(&2));
        assert_eq!(stats[0].trust_class_counts.get("agent_assertion"), Some(&1));

        assert_eq!(stats[1].source_id, "agent:beta");
        assert_eq!(stats[1].write_count, 1);
        assert_eq!(stats[1].near_duplicate_count, 0);
    }

    #[test]
    fn memory_create_without_source_is_not_observed_for_write_immune_stats() {
        let op = WriteOperation::MemoryCreate {
            workspace_id: "ws".into(),
            content: "test".into(),
            level: "semantic".into(),
            kind: "note".into(),
            tags: vec![],
            source_id: Some("   ".into()),
            trust_class: "agent_assertion".into(),
            provenance_uri: None,
            observed_at_ms: 1,
        };

        assert_eq!(op.write_stream_observation(), None);
    }

    #[test]
    fn write_immune_quarantine_decision_trips_per_source_thresholds() {
        let observations = vec![
            WriteStreamObservation::memory_create(
                "agent:alpha".to_owned(),
                "Run cargo fmt before release.",
                "agent_validated",
                None,
                10,
            ),
            WriteStreamObservation::memory_create(
                "agent:alpha".to_owned(),
                "Run cargo fmt before release.",
                "agent_validated",
                None,
                11,
            ),
            WriteStreamObservation::memory_create(
                "agent:alpha".to_owned(),
                "Run cargo fmt before releases.",
                "agent_validated",
                None,
                12,
            ),
        ];
        let stats =
            compute_source_write_stats(&observations, WriteStreamStatsConfig::new(0, 100, 128));

        let decision = evaluate_write_immune_quarantine(
            &stats[0],
            &WriteImmuneQuarantineConfig {
                max_writes_per_window: 2,
                // bd-381ak: the true near_duplicate_count here is 1 over 3
                // writes (ratio ~0.333) because "releases." does not cosine-
                // confirm against "release." at the 0.97 floor. Keep this
                // test's near-duplicate threshold below 0.333 so the
                // near_duplicate_ratio_exceeded reason still trips on the real
                // computed ratio (strict greater-than at evaluate time).
                max_near_duplicate_ratio: 0.30,
                max_missing_evidence_ratio: 0.50,
                max_high_trust_missing_evidence_ratio: 0.10,
                ..WriteImmuneQuarantineConfig::default()
            },
        );

        assert_eq!(decision.action, "quarantine");
        assert!(!decision.whitelisted);
        let reason_codes = decision
            .reasons
            .iter()
            .map(|reason| reason.code)
            .collect::<BTreeSet<_>>();
        assert!(reason_codes.contains("writes_per_window_exceeded"));
        assert!(reason_codes.contains("near_duplicate_ratio_exceeded"));
        assert!(reason_codes.contains("missing_evidence_ratio_exceeded"));
        assert!(reason_codes.contains("high_trust_missing_evidence_ratio_exceeded"));
    }

    #[test]
    fn write_immune_quarantine_decision_whitelist_bypasses_hold() {
        let observations = vec![
            WriteStreamObservation::memory_create(
                "agent:orchestrator".to_owned(),
                "High volume write.",
                "agent_validated",
                None,
                1,
            ),
            WriteStreamObservation::memory_create(
                "agent:orchestrator".to_owned(),
                "High volume write.",
                "agent_validated",
                None,
                2,
            ),
        ];
        let stats =
            compute_source_write_stats(&observations, WriteStreamStatsConfig::new(0, 10, 128));
        let config = WriteImmuneQuarantineConfig {
            max_writes_per_window: 1,
            max_near_duplicate_ratio: 0.10,
            max_missing_evidence_ratio: 0.10,
            max_high_trust_missing_evidence_ratio: 0.10,
            ..WriteImmuneQuarantineConfig::default()
        }
        .with_whitelisted_source("agent:orchestrator");

        let decision = evaluate_write_immune_quarantine(&stats[0], &config);

        assert_eq!(decision.action, "allow");
        assert!(decision.whitelisted);
        assert!(!decision.reasons.is_empty());
    }

    /// bd-1n0np.8.6: unset keys leave `ee remember`'s thresholds alone, and
    /// set ones replace only what they name. The evidence ratios stay off.
    #[test]
    fn remember_write_immune_config_for_applies_only_the_configured_keys() {
        assert_eq!(
            remember_write_immune_config_for(&crate::config::FeedbackConfig::default()),
            remember_write_immune_config(),
        );

        let config = remember_write_immune_config_for(&crate::config::FeedbackConfig {
            write_immune_writes_per_hour: Some(50),
            write_immune_near_duplicate_ratio: Some(0.75),
            write_immune_source_whitelist: Some(vec![" orchestrator ".to_owned(), String::new()]),
            ..crate::config::FeedbackConfig::default()
        });
        assert_eq!(config.max_writes_per_window, 50);
        assert!((config.max_near_duplicate_ratio - 0.75).abs() < f32::EPSILON);
        assert_eq!(
            config.source_whitelist,
            BTreeSet::from(["orchestrator".to_owned()]),
            "names are trimmed and a blank entry whitelists nobody"
        );
        assert!((config.max_missing_evidence_ratio - 1.0).abs() < f32::EPSILON);
        assert!((config.max_high_trust_missing_evidence_ratio - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn write_owner_status_default() {
        let status = WriteOwnerStatus::default();
        assert!(!status.running);
        assert_eq!(status.queue_depth, 0);
        assert_eq!(status.total_processed, 0);
        assert_eq!(status.avg_wait_ms, 0.0);
        assert_eq!(status.max_wait_ms, 0);
    }

    #[test]
    fn write_owner_status_reports_enqueued_requests() -> Result<(), String> {
        let (owner, handle) = WriteOwner::new(4);
        assert!(!owner.status().running);
        assert_eq!(owner.status().queue_depth, 0);

        let _first_response = handle
            .try_submit(WriteOperation::Custom {
                operation_type: "first".to_string(),
                payload: serde_json::json!({}),
            })
            .ok_or_else(|| "first write request should enqueue".to_string())?;
        assert!(!owner.status().running);
        assert_eq!(owner.status().queue_depth, 1);

        let _second_response = handle
            .try_submit(WriteOperation::Custom {
                operation_type: "second".to_string(),
                payload: serde_json::json!({}),
            })
            .ok_or_else(|| "second write request should enqueue".to_string())?;
        assert!(!owner.status().running);
        assert_eq!(owner.status().queue_depth, 2);

        Ok(())
    }

    fn group_commit_test_operation(index: usize) -> WriteOperation {
        WriteOperation::Custom {
            operation_type: "group_commit_test".to_owned(),
            payload: serde_json::json!({ "index": index }),
        }
    }

    fn group_commit_test_operation_with_payload(
        index: usize,
        payload_bytes: usize,
    ) -> WriteOperation {
        WriteOperation::Custom {
            operation_type: "group_commit_test".to_owned(),
            payload: serde_json::json!({
                "index": index,
                "payload": "x".repeat(payload_bytes),
            }),
        }
    }

    fn group_commit_test_index(operation: &WriteOperation) -> Result<usize, String> {
        let WriteOperation::Custom { payload, .. } = operation else {
            return Err(format!("unexpected operation: {operation:?}"));
        };
        payload
            .get("index")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| format!("missing numeric index in payload: {payload}"))
    }

    fn group_commit_test_storage_error(message: impl Into<String>) -> DomainError {
        DomainError::Storage {
            message: message.into(),
            repair: None,
        }
    }

    fn expect_success_id(
        receiver: &mut oneshot::Receiver<WriteResult>,
    ) -> Result<Option<String>, String> {
        match receiver.try_recv().map_err(|error| error.to_string())? {
            WriteResult::Success { entity_id } => Ok(entity_id),
            other => Err(format!("expected success result, got {other:?}")),
        }
    }

    #[test]
    fn write_owner_group_commit_coalesces_fifo_requests_into_one_fsync() -> Result<(), String> {
        let (owner, handle) = WriteOwner::new(8);
        let mut receivers = Vec::new();
        for index in 0..3 {
            receivers.push(
                handle
                    .try_submit(group_commit_test_operation(index))
                    .ok_or_else(|| format!("request {index} should enqueue"))?,
            );
        }
        drop(handle);

        let mut fsync_count = 0_u64;
        let outcome = crate::core::run_cli_future(async {
            let cx = Cx::for_testing();
            owner
                .run_group_commit(&cx, WriteHotPathConfig::enabled(8, 8, 0, 1), |operations| {
                    fsync_count = fsync_count.saturating_add(1);
                    Ok(operations
                        .iter()
                        .enumerate()
                        .map(|(index, operation)| WriteResult::Success {
                            entity_id: Some(format!("{}-{index}", operation.operation_type())),
                        })
                        .collect())
                })
                .await
        })
        .map_err(|error| error.to_string())?;
        let Outcome::Ok(report) = outcome else {
            return Err(format!("group-commit run should succeed: {outcome:?}"));
        };

        assert_eq!(fsync_count, 1);
        assert_eq!(report.generation_advances, 1);
        assert_eq!(report.telemetry.batches, 1);
        assert_eq!(report.telemetry.writes_coalesced, 3);
        assert_eq!(report.telemetry.fsync_count, 1);
        assert_eq!(report.telemetry.fsync_saved, 2);
        assert_eq!(report.telemetry.fallback_count, 0);
        assert_eq!(
            receivers
                .iter_mut()
                .map(expect_success_id)
                .collect::<Result<Vec<_>, _>>()?,
            vec![
                Some("custom-0".to_owned()),
                Some("custom-1".to_owned()),
                Some("custom-2".to_owned()),
            ]
        );
        Ok(())
    }

    #[test]
    fn write_owner_group_commit_closes_at_max_rows_and_preserves_fifo_across_batches()
    -> Result<(), String> {
        let (owner, handle) = WriteOwner::new(8);
        let mut receivers = Vec::new();
        for index in 0..5 {
            receivers.push(
                handle
                    .try_submit(group_commit_test_operation(index))
                    .ok_or_else(|| format!("request {index} should enqueue"))?,
            );
        }
        drop(handle);

        let mut observed_batches = Vec::<Vec<usize>>::new();
        let outcome = crate::core::run_cli_future(async {
            let cx = Cx::for_testing();
            owner
                .run_group_commit(&cx, WriteHotPathConfig::enabled(8, 2, 0, 1), |operations| {
                    let indices = operations
                        .iter()
                        .map(group_commit_test_index)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(group_commit_test_storage_error)?;
                    observed_batches.push(indices.clone());
                    Ok(indices
                        .into_iter()
                        .map(|index| WriteResult::Success {
                            entity_id: Some(format!("row-{index}")),
                        })
                        .collect())
                })
                .await
        })
        .map_err(|error| error.to_string())?;
        let Outcome::Ok(report) = outcome else {
            return Err(format!("group-commit run should succeed: {outcome:?}"));
        };

        assert_eq!(observed_batches, vec![vec![0, 1], vec![2, 3], vec![4]]);
        assert_eq!(report.generation_advances, 3);
        assert_eq!(report.telemetry.batches, 3);
        assert_eq!(report.telemetry.writes_coalesced, 4);
        assert_eq!(report.telemetry.fsync_count, 3);
        assert_eq!(report.telemetry.fsync_saved, 2);
        assert_eq!(report.telemetry.fallback_reasons.single_writer, 1);
        assert_eq!(
            receivers
                .iter_mut()
                .map(expect_success_id)
                .collect::<Result<Vec<_>, _>>()?,
            (0..5)
                .map(|index| Some(format!("row-{index}")))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    #[test]
    fn write_owner_group_commit_respects_inflight_bytes_and_recovers_after_oversized()
    -> Result<(), String> {
        let small_first = group_commit_test_operation_with_payload(0, 4);
        let small_second = group_commit_test_operation_with_payload(1, 4);
        let oversized = group_commit_test_operation_with_payload(2, 256);
        let trailing = group_commit_test_operation_with_payload(3, 4);
        let mut config = WriteHotPathConfig::enabled(8, 8, 0, 1);
        config.max_inflight_bytes = small_first
            .estimated_payload_bytes()
            .saturating_add(small_second.estimated_payload_bytes());

        let (owner, handle) = WriteOwner::new(4);
        let mut receivers = Vec::new();
        for operation in [small_first, small_second, oversized, trailing] {
            receivers.push(
                handle
                    .try_submit(operation)
                    .ok_or_else(|| "request should enqueue".to_owned())?,
            );
        }
        drop(handle);

        let mut observed_batches = Vec::<Vec<usize>>::new();
        let outcome = crate::core::run_cli_future(async {
            let cx = Cx::for_testing();
            owner
                .run_group_commit(&cx, config, |operations| {
                    let indices = operations
                        .iter()
                        .map(group_commit_test_index)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(group_commit_test_storage_error)?;
                    observed_batches.push(indices.clone());
                    Ok(indices
                        .into_iter()
                        .map(|index| WriteResult::Success {
                            entity_id: Some(format!("row-{index}")),
                        })
                        .collect())
                })
                .await
        })
        .map_err(|error| error.to_string())?;
        let Outcome::Ok(report) = outcome else {
            return Err(format!("group-commit run should succeed: {outcome:?}"));
        };

        assert_eq!(observed_batches, vec![vec![0, 1], vec![2], vec![3]]);
        assert_eq!(report.generation_advances, 3);
        assert_eq!(report.telemetry.batches, 3);
        assert_eq!(report.telemetry.writes_coalesced, 2);
        assert_eq!(report.telemetry.fsync_count, 3);
        assert_eq!(report.telemetry.fsync_saved, 1);
        assert_eq!(report.telemetry.fallback_reasons.oversized, 1);
        assert_eq!(report.telemetry.fallback_reasons.single_writer, 1);
        assert_eq!(
            receivers
                .iter_mut()
                .map(expect_success_id)
                .collect::<Result<Vec<_>, _>>()?,
            (0..4)
                .map(|index| Some(format!("row-{index}")))
                .collect::<Vec<_>>()
        );
        Ok(())
    }

    #[test]
    fn write_owner_group_commit_shutdown_with_empty_queue_reports_zero_work() -> Result<(), String>
    {
        let (owner, handle) = WriteOwner::new(2);
        drop(handle);

        let outcome = crate::core::run_cli_future(async {
            let cx = Cx::for_testing();
            owner
                .run_group_commit(&cx, WriteHotPathConfig::enabled(2, 2, 0, 1), |_| {
                    Err(group_commit_test_storage_error(
                        "shutdown path must not invoke the commit callback",
                    ))
                })
                .await
        })
        .map_err(|error| error.to_string())?;
        let Outcome::Ok(report) = outcome else {
            return Err(format!(
                "shutdown should return a clean report: {outcome:?}"
            ));
        };

        assert!(report.telemetry.enabled);
        assert_eq!(report.generation_advances, 0);
        assert_eq!(report.telemetry.batches, 0);
        assert_eq!(report.telemetry.fsync_count, 0);
        assert_eq!(report.telemetry.fsync_saved, 0);
        assert_eq!(report.telemetry.fallback_count, 0);
        Ok(())
    }

    #[test]
    fn write_owner_group_commit_disabled_preserves_per_write_fsyncs() -> Result<(), String> {
        let (owner, handle) = WriteOwner::new(8);
        let mut receivers = Vec::new();
        for index in 0..3 {
            receivers.push(
                handle
                    .try_submit(group_commit_test_operation(index))
                    .ok_or_else(|| format!("request {index} should enqueue"))?,
            );
        }
        drop(handle);

        let mut callbacks = 0_u64;
        let outcome = crate::core::run_cli_future(async {
            let cx = Cx::for_testing();
            owner
                .run_group_commit(&cx, WriteHotPathConfig::default(), |operations| {
                    callbacks = callbacks.saturating_add(1);
                    Ok(vec![WriteResult::Success {
                        entity_id: Some(format!("rows-{}", operations.len())),
                    }])
                })
                .await
        })
        .map_err(|error| error.to_string())?;
        let Outcome::Ok(report) = outcome else {
            return Err(format!("disabled run should succeed: {outcome:?}"));
        };

        assert_eq!(callbacks, 3);
        assert!(!report.telemetry.enabled);
        assert_eq!(report.telemetry.batches, 0);
        assert_eq!(report.telemetry.fsync_count, 3);
        assert_eq!(report.telemetry.fallback_reasons.disabled, 3);
        assert_eq!(report.generation_advances, 3);
        for receiver in &mut receivers {
            assert_eq!(expect_success_id(receiver)?, Some("rows-1".to_owned()));
        }
        Ok(())
    }

    fn assert_run_group_commit_property_case(
        payload_lengths: &[usize],
        max_rows: usize,
        max_inflight_bytes: usize,
    ) -> Result<(), TestCaseError> {
        let operations = payload_lengths
            .iter()
            .enumerate()
            .map(|(index, payload_bytes)| {
                group_commit_test_operation_with_payload(index, *payload_bytes)
            })
            .collect::<Vec<_>>();
        let operation_bytes = operations
            .iter()
            .map(WriteOperation::estimated_payload_bytes)
            .collect::<Vec<_>>();
        let operation_count = operations.len();
        let (owner, handle) = WriteOwner::new(operation_count.max(1));
        let mut receivers = Vec::new();
        for operation in operations {
            receivers.push(handle.try_submit(operation).ok_or_else(|| {
                TestCaseError::fail("generated write should fit the owner channel")
            })?);
        }
        drop(handle);

        let mut observed_batches = Vec::<Vec<usize>>::new();
        let mut config = WriteHotPathConfig::enabled(operation_count.max(1), max_rows, 0, 1);
        config.max_inflight_bytes = max_inflight_bytes.max(1);
        let outcome = crate::core::run_cli_future(async {
            let cx = Cx::for_testing();
            owner
                .run_group_commit(&cx, config, |batch| {
                    let indices = batch
                        .iter()
                        .map(group_commit_test_index)
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(group_commit_test_storage_error)?;
                    observed_batches.push(indices.clone());
                    Ok(indices
                        .into_iter()
                        .map(|index| WriteResult::Success {
                            entity_id: Some(format!("entity-{index}")),
                        })
                        .collect())
                })
                .await
        })
        .map_err(|error| TestCaseError::fail(error.to_string()))?;
        let Outcome::Ok(report) = outcome else {
            return Err(TestCaseError::fail(format!(
                "group-commit property run failed: {outcome:?}"
            )));
        };

        let expected_ids = (0..payload_lengths.len())
            .map(|index| Some(format!("entity-{index}")))
            .collect::<Vec<_>>();
        let actual_ids = receivers
            .iter_mut()
            .map(expect_success_id)
            .collect::<Result<Vec<_>, _>>()
            .map_err(TestCaseError::fail)?;
        prop_assert_eq!(actual_ids, expected_ids);

        let flattened = observed_batches
            .iter()
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        prop_assert_eq!(
            flattened,
            (0..payload_lengths.len()).collect::<Vec<_>>(),
            "committed writes must be exactly-once and serial-equivalent"
        );

        for batch in &observed_batches {
            prop_assert!(
                !batch.is_empty(),
                "commit callback must never receive an empty batch"
            );
            prop_assert!(
                batch.len() <= max_rows.max(1),
                "batch exceeded max_rows: batch={batch:?} max_rows={max_rows}"
            );
            if batch.len() > 1 {
                let batch_bytes = batch
                    .iter()
                    .map(|index| operation_bytes[*index])
                    .sum::<usize>();
                prop_assert!(
                    batch_bytes <= max_inflight_bytes.max(1),
                    "coalesced batch exceeded max_inflight_bytes: batch={batch:?} bytes={batch_bytes} limit={max_inflight_bytes}"
                );
            }
        }

        let expected_fsync_count = u64::try_from(observed_batches.len()).unwrap_or(u64::MAX);
        let expected_writes_coalesced = observed_batches
            .iter()
            .filter(|batch| batch.len() > 1)
            .map(|batch| u64::try_from(batch.len()).unwrap_or(u64::MAX))
            .fold(0_u64, u64::saturating_add);
        let expected_fsync_saved = observed_batches
            .iter()
            .filter(|batch| batch.len() > 1)
            .map(|batch| u64::try_from(batch.len().saturating_sub(1)).unwrap_or(u64::MAX))
            .fold(0_u64, u64::saturating_add);
        let expected_fallback_count = observed_batches
            .iter()
            .filter(|batch| batch.len() == 1)
            .count();
        prop_assert_eq!(report.generation_advances, expected_fsync_count);
        prop_assert_eq!(report.telemetry.batches, expected_fsync_count);
        prop_assert_eq!(report.telemetry.fsync_count, expected_fsync_count);
        prop_assert_eq!(report.telemetry.writes_coalesced, expected_writes_coalesced);
        prop_assert_eq!(report.telemetry.fsync_saved, expected_fsync_saved);
        prop_assert_eq!(
            report.telemetry.fallback_count,
            u64::try_from(expected_fallback_count).unwrap_or(u64::MAX)
        );
        Ok(())
    }

    #[test]
    fn write_owner_group_commit_batch_failure_resolves_all_followers() -> Result<(), String> {
        let (owner, handle) = WriteOwner::new(4);
        let mut first = handle
            .try_submit(group_commit_test_operation(0))
            .ok_or_else(|| "first request should enqueue".to_owned())?;
        let mut second = handle
            .try_submit(group_commit_test_operation(1))
            .ok_or_else(|| "second request should enqueue".to_owned())?;
        drop(handle);

        let outcome = crate::core::run_cli_future(async {
            let cx = Cx::for_testing();
            owner
                .run_group_commit(&cx, WriteHotPathConfig::enabled(4, 4, 0, 1), |_| {
                    Err(DomainError::Storage {
                        message: "simulated batch rollback".to_owned(),
                        repair: None,
                    })
                })
                .await
        })
        .map_err(|error| error.to_string())?;
        let Outcome::Ok(report) = outcome else {
            return Err(format!(
                "failed batch should resolve and keep owner ok: {outcome:?}"
            ));
        };

        assert_eq!(report.generation_advances, 0);
        assert_eq!(report.telemetry.fsync_count, 1);
        for receiver in [&mut first, &mut second] {
            match receiver.try_recv().map_err(|error| error.to_string())? {
                WriteResult::Failed { error } => {
                    assert!(error.message().contains("simulated batch rollback"));
                }
                other => return Err(format!("expected failed write result, got {other:?}")),
            }
        }
        Ok(())
    }

    #[test]
    fn write_hot_path_config_defaults_are_disabled_and_map_group_commit_budget() {
        let default_config = WriteHotPathConfig::default();
        assert!(!default_config.enabled);
        assert_eq!(
            default_config.queue_capacity,
            DEFAULT_WRITE_HOT_PATH_V2_QUEUE_CAPACITY
        );
        assert_eq!(
            default_config.group_commit_max_rows,
            DEFAULT_WRITE_HOT_PATH_V2_GROUP_COMMIT_MAX_ROWS
        );
        assert_eq!(
            default_config.group_commit_max_us,
            DEFAULT_WRITE_HOT_PATH_V2_GROUP_COMMIT_MAX_US
        );
        assert_eq!(
            default_config.max_inflight_bytes,
            DEFAULT_WRITE_HOT_PATH_V2_MAX_INFLIGHT_BYTES
        );
        assert_eq!(
            default_config.snapshot_shards,
            DEFAULT_WRITE_HOT_PATH_V2_SNAPSHOT_SHARDS
        );

        let enabled = WriteHotPathConfig::enabled(4, 7, 250, 3);
        assert!(enabled.enabled);
        let spool_config = enabled.spool_config();
        assert_eq!(spool_config.max_pending, 4);
        assert_eq!(spool_config.max_batch_size, 7);
        assert_eq!(
            spool_config.max_pending_bytes,
            DEFAULT_WRITE_HOT_PATH_V2_MAX_INFLIGHT_BYTES
        );
        assert_eq!(spool_config.max_queue_age_ms, 1);
    }

    #[test]
    fn write_hot_path_config_resolves_write_config_and_fails_safe() {
        let resolved = WriteHotPathConfig::from_write_config(&WriteConfig {
            group_commit_enabled: Some(true),
            batch_window_ms: Some(2),
            max_batch_size: Some(64),
            max_inflight_bytes: Some(1_048_576),
        });
        assert!(resolved.enabled);
        assert_eq!(resolved.group_commit_max_rows, 64);
        assert_eq!(resolved.group_commit_max_us, 2_000);
        assert_eq!(resolved.max_inflight_bytes, 1_048_576);
        let spool_config = resolved.spool_config();
        assert_eq!(spool_config.max_batch_size, 64);
        assert_eq!(spool_config.max_pending_bytes, 1_048_576);
        assert_eq!(spool_config.max_queue_age_ms, 2);

        let invalid = WriteHotPathConfig::from_write_config(&WriteConfig {
            group_commit_enabled: Some(true),
            batch_window_ms: Some(0),
            max_batch_size: Some(64),
            max_inflight_bytes: Some(1_048_576),
        });
        assert!(!invalid.enabled);
        assert_eq!(
            invalid.group_commit_max_us,
            DEFAULT_WRITE_HOT_PATH_V2_GROUP_COMMIT_MAX_US
        );
    }

    // bd-advertised-defaults-not-read-nh9xk: read from the project file alone,
    // this one-line opt-in had no bounds and resolved to disabled.
    #[test]
    fn write_hot_path_config_takes_built_in_bounds_when_only_the_switch_is_set()
    -> Result<(), String> {
        let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir_all(workspace.path().join(".ee")).map_err(|error| error.to_string())?;
        std::fs::write(
            workspace.path().join(".ee/config.toml"),
            "[write]\ngroup_commit_enabled = true\n",
        )
        .map_err(|error| error.to_string())?;
        let resolved = write_hot_path_config(workspace.path());
        assert!(resolved.enabled);
        assert_eq!(resolved.group_commit_max_rows, 64);
        assert_eq!(resolved.group_commit_max_us, 2_000);
        assert_eq!(resolved.max_inflight_bytes, 4_194_304);
        Ok(())
    }

    #[test]
    fn write_hot_path_queue_try_enqueue_is_nonblocking_and_drains_fifo() -> Result<(), String> {
        let queue = WriteHotPathQueue::new(2);
        let first = queue.try_enqueue("first").map_err(|_| "first refused")?;
        let second = queue.try_enqueue("second").map_err(|_| "second refused")?;
        let rejected = queue
            .try_enqueue("third")
            .expect_err("full hot-path queue must return explicit backpressure");

        assert_eq!(first, 1);
        assert_eq!(second, 2);
        assert_eq!(rejected, "third");
        assert_eq!(queue.len(), 2);

        let batch = queue.drain_group_commit(16);
        assert_eq!(batch.row_count(), 2);
        assert_eq!(
            batch
                .rows
                .iter()
                .map(|entry| (entry.sequence, entry.payload))
                .collect::<Vec<_>>(),
            vec![(1, "first"), (2, "second")]
        );
        assert!(queue.is_empty());
        Ok(())
    }

    #[test]
    fn write_hot_path_queue_accepts_multiple_producers_with_unique_sequences() -> Result<(), String>
    {
        let queue = WriteHotPathQueue::shared(8);
        let first = {
            let queue = Arc::clone(&queue);
            std::thread::spawn(move || queue.try_enqueue("producer-a"))
        };
        let second = {
            let queue = Arc::clone(&queue);
            std::thread::spawn(move || queue.try_enqueue("producer-b"))
        };

        let first_sequence = first
            .join()
            .map_err(|_| "producer-a panicked".to_string())?
            .map_err(|_| "producer-a was refused".to_string())?;
        let second_sequence = second
            .join()
            .map_err(|_| "producer-b panicked".to_string())?
            .map_err(|_| "producer-b was refused".to_string())?;

        assert_ne!(first_sequence, second_sequence);
        let batch = queue.drain_group_commit(8);
        assert_eq!(batch.row_count(), 2);
        assert!(
            batch
                .rows
                .windows(2)
                .all(|window| { window[0].sequence < window[1].sequence })
        );
        Ok(())
    }

    #[test]
    fn write_hot_path_queue_refuses_sequence_exhaustion_without_wrapping() {
        let queue = WriteHotPathQueue::new(2);
        queue
            .next_sequence
            .store(u64::MAX, std::sync::atomic::Ordering::Release);

        assert_eq!(
            queue.try_enqueue("after-exhaustion"),
            Err("after-exhaustion")
        );
        assert!(queue.is_empty());
        assert_eq!(
            queue
                .next_sequence
                .load(std::sync::atomic::Ordering::Acquire),
            u64::MAX
        );
    }

    #[test]
    fn write_hot_path_snapshot_store_keeps_old_reader_arcs_after_publish() -> Result<(), String> {
        let store = WriteHotPathSnapshotStore::new(4);
        store.publish("workspace-a", 1, vec!["before"]);
        let first = store
            .load("workspace-a")
            .ok_or_else(|| "first snapshot missing".to_string())?;

        store.publish("workspace-a", 2, vec!["after"]);
        let second = store
            .load("workspace-a")
            .ok_or_else(|| "second snapshot missing".to_string())?;

        assert_eq!(first.generation, 1);
        assert_eq!(first.value, vec!["before"]);
        assert_eq!(second.generation, 2);
        assert_eq!(second.value, vec!["after"]);
        assert_eq!(std::sync::Arc::strong_count(&first), 1);
        assert_eq!(store.shard_count(), 4);
        Ok(())
    }

    #[test]
    fn write_spool_deduplicates_idempotency_keys() -> Result<(), String> {
        let mut spool = WriteSpool::new(WriteSpoolConfig::default(), 0);
        let first = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Remember, "workspace", "idem-1", 128),
                10,
            )
            .map_err(|error| error.to_string())?;
        let duplicate = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Remember, "workspace", "idem-1", 128),
                11,
            )
            .map_err(|error| error.to_string())?;

        assert_eq!(first.request_id, duplicate.request_id);
        assert!(!first.duplicate);
        assert!(duplicate.duplicate);
        assert_eq!(spool.status(11).queue_depth, 1);
        assert_eq!(spool.recovery_records().len(), 1);
        Ok(())
    }

    #[test]
    fn write_spool_recovery_state_marks_replay_required_and_clean() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;

        mark_write_replay_required(temp.path()).map_err(|error| error.to_string())?;
        assert!(
            workspace_write_replay_required(temp.path()),
            "replay marker should report required"
        );

        mark_write_replay_clean(temp.path()).map_err(|error| error.to_string())?;
        assert!(
            !workspace_write_replay_required(temp.path()),
            "clean marker should clear replay requirement"
        );

        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn windows_recovery_state_sync_treats_error_invalid_function_as_unsupported() {
        let error = io::Error::from_raw_os_error(1);

        assert!(recovery_state_file_sync_is_unsupported(&error));
    }

    #[cfg(not(windows))]
    #[test]
    fn recovery_state_sync_errors_are_not_suppressed_on_non_windows() {
        let error = io::Error::from_raw_os_error(1);

        assert!(!recovery_state_file_sync_is_unsupported(&error));
    }

    #[test]
    fn recovery_state_symlink_scan_accepts_absolute_workspace_roots() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let marker_path = write_spool_recovery_state_path(temp.path());

        assert!(
            !recovery_state_path_has_symlink_component(&marker_path)
                .map_err(|error| error.to_string())?,
            "absolute workspace roots should not fail during prefix/root preflight"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn write_spool_recovery_state_rejects_symlinked_spool_parent() -> Result<(), String> {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let outside = temp.path().join("outside");
        fs::create_dir_all(&outside).map_err(|error| error.to_string())?;
        let ee_dir = temp.path().join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        symlink(&outside, ee_dir.join("write-spool")).map_err(|error| error.to_string())?;

        let error = mark_write_replay_required(temp.path())
            .expect_err("symlinked write-spool parent must be rejected");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(
            !outside.join("recovery-state.json").exists(),
            "recovery marker must not be written through symlinked write-spool parent"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn workspace_write_replay_required_ignores_symlinked_marker_file() -> Result<(), String> {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let spool_dir = temp.path().join(".ee").join("write-spool");
        fs::create_dir_all(&spool_dir).map_err(|error| error.to_string())?;
        let outside_marker = temp.path().join("outside-recovery-state.json");
        fs::write(
            &outside_marker,
            format!(
                "{{\"schema\":\"{WRITE_SPOOL_RECOVERY_STATE_SCHEMA_V1}\",\"state\":\"{WRITE_SPOOL_RECOVERY_STATE_REPLAY_REQUIRED}\"}}\n"
            ),
        )
        .map_err(|error| error.to_string())?;
        symlink(
            &outside_marker,
            write_spool_recovery_state_path(temp.path()),
        )
        .map_err(|error| error.to_string())?;

        assert!(
            !workspace_write_replay_required(temp.path()),
            "status must not trust a symlinked recovery marker file"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn recovery_state_final_read_open_rejects_symlinked_marker_file() -> Result<(), String> {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let spool_dir = temp.path().join(".ee").join("write-spool");
        fs::create_dir_all(&spool_dir).map_err(|error| error.to_string())?;
        let outside_marker = temp.path().join("outside-recovery-state.json");
        fs::write(
            &outside_marker,
            format!(
                "{{\"schema\":\"{WRITE_SPOOL_RECOVERY_STATE_SCHEMA_V1}\",\"state\":\"{WRITE_SPOOL_RECOVERY_STATE_REPLAY_REQUIRED}\"}}\n"
            ),
        )
        .map_err(|error| error.to_string())?;
        let marker_path = write_spool_recovery_state_path(temp.path());
        symlink(&outside_marker, &marker_path).map_err(|error| error.to_string())?;

        let error = open_recovery_state_file_for_read(&marker_path)
            .expect_err("final recovery marker symlink must not be followed");

        assert_ne!(
            error.kind(),
            io::ErrorKind::NotFound,
            "symlink should be rejected by the final open, not treated as missing"
        );
        assert_eq!(
            fs::read_to_string(&outside_marker).map_err(|error| error.to_string())?,
            format!(
                "{{\"schema\":\"{WRITE_SPOOL_RECOVERY_STATE_SCHEMA_V1}\",\"state\":\"{WRITE_SPOOL_RECOVERY_STATE_REPLAY_REQUIRED}\"}}\n"
            ),
            "outside recovery marker target must remain unchanged"
        );
        assert!(
            fs::symlink_metadata(&marker_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_symlink(),
            "rejected recovery marker symlink must remain available for inspection"
        );

        Ok(())
    }

    #[test]
    fn workspace_write_replay_required_ignores_marker_directory() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        fs::create_dir_all(write_spool_recovery_state_path(temp.path()))
            .map_err(|error| error.to_string())?;

        assert!(
            !workspace_write_replay_required(temp.path()),
            "status must not trust a non-regular recovery marker path"
        );

        Ok(())
    }

    #[test]
    fn write_spool_recovery_state_rejects_non_regular_marker_before_temp_write()
    -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let marker_path = write_spool_recovery_state_path(temp.path());
        fs::create_dir_all(&marker_path).map_err(|error| error.to_string())?;
        let mut temp_path = marker_path.clone();
        temp_path.set_extension("tmp");

        let error = mark_write_replay_required(temp.path())
            .expect_err("non-regular recovery marker path should be rejected");

        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(
            error.to_string().contains("not a file"),
            "error should explain the non-file marker path"
        );
        assert!(
            fs::symlink_metadata(&marker_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_dir(),
            "recovery marker path must remain a directory"
        );
        assert!(
            !temp_path.exists(),
            "temp recovery marker must not be written after final path preflight fails"
        );

        Ok(())
    }

    #[test]
    fn write_spool_recovery_state_ignores_legacy_temp_without_truncating() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let marker_path = write_spool_recovery_state_path(temp.path());
        let parent = marker_path
            .parent()
            .ok_or_else(|| "marker parent missing".to_owned())?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let mut temp_path = marker_path.clone();
        temp_path.set_extension("tmp");
        fs::write(&temp_path, "keep me").map_err(|error| error.to_string())?;

        mark_write_replay_required(temp.path()).map_err(|error| error.to_string())?;
        assert_eq!(
            fs::read_to_string(&temp_path).map_err(|error| error.to_string())?,
            "keep me",
            "recovery temp path must not be truncated"
        );
        assert!(
            workspace_write_replay_required(temp.path()),
            "final recovery marker should still be published through a unique temp path"
        );

        Ok(())
    }

    #[test]
    fn write_spool_recovery_state_allows_concurrent_marker_writes() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = std::sync::Arc::new(temp.path().to_path_buf());
        let start = std::sync::Arc::new(std::sync::Barrier::new(16));
        let handles = (0..16)
            .map(|_| {
                let workspace_path = std::sync::Arc::clone(&workspace_path);
                let start = std::sync::Arc::clone(&start);
                std::thread::spawn(move || -> Result<(), String> {
                    start.wait();
                    mark_write_replay_required(&workspace_path).map_err(|error| error.to_string())
                })
            })
            .collect::<Vec<_>>();

        for handle in handles {
            handle
                .join()
                .map_err(|_| "recovery marker writer panicked".to_owned())??;
        }
        assert!(
            workspace_write_replay_required(temp.path()),
            "concurrent marker writers should leave replay-required state"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn publish_recovery_state_rechecks_final_symlink_before_rename() -> Result<(), String> {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let marker_path = write_spool_recovery_state_path(temp.path());
        let parent = marker_path
            .parent()
            .ok_or_else(|| "marker parent missing".to_owned())?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let mut temp_path = marker_path.clone();
        temp_path.set_extension("tmp");
        fs::write(
            &temp_path,
            format!(
                "{{\"schema\":\"{WRITE_SPOOL_RECOVERY_STATE_SCHEMA_V1}\",\"state\":\"{WRITE_SPOOL_RECOVERY_STATE_REPLAY_REQUIRED}\"}}\n"
            ),
        )
        .map_err(|error| error.to_string())?;
        let outside_marker = temp.path().join("outside-recovery-state.json");
        fs::write(&outside_marker, "outside sentinel").map_err(|error| error.to_string())?;
        symlink(&outside_marker, &marker_path).map_err(|error| error.to_string())?;

        let error = publish_recovery_state_temp_file(&marker_path, &temp_path)
            .expect_err("final recovery marker symlink should be rejected");

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            fs::read_to_string(&outside_marker).map_err(|error| error.to_string())?,
            "outside sentinel",
            "outside recovery marker target must not be overwritten"
        );
        assert!(
            fs::symlink_metadata(&temp_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_file(),
            "temp recovery marker must remain available after publish rejection"
        );

        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn publish_recovery_state_rechecks_temp_symlink_before_rename() -> Result<(), String> {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let marker_path = write_spool_recovery_state_path(temp.path());
        let parent = marker_path
            .parent()
            .ok_or_else(|| "marker parent missing".to_owned())?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let mut temp_path = marker_path.clone();
        temp_path.set_extension("tmp");
        let temp_backup = marker_path.with_extension("tmp.backup");
        fs::write(
            &temp_path,
            format!(
                "{{\"schema\":\"{WRITE_SPOOL_RECOVERY_STATE_SCHEMA_V1}\",\"state\":\"{WRITE_SPOOL_RECOVERY_STATE_REPLAY_REQUIRED}\"}}\n"
            ),
        )
        .map_err(|error| error.to_string())?;
        fs::rename(&temp_path, &temp_backup).map_err(|error| error.to_string())?;
        let outside_marker = temp.path().join("outside-recovery-temp.json");
        fs::write(&outside_marker, "outside sentinel").map_err(|error| error.to_string())?;
        symlink(&outside_marker, &temp_path).map_err(|error| error.to_string())?;

        let error = publish_recovery_state_temp_file(&marker_path, &temp_path)
            .expect_err("temp recovery marker symlink should be rejected");

        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            fs::read_to_string(&outside_marker).map_err(|error| error.to_string())?,
            "outside sentinel",
            "outside recovery temp target must not be overwritten"
        );
        assert!(
            fs::symlink_metadata(&temp_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_symlink(),
            "swapped temp recovery marker symlink must remain available"
        );
        assert!(
            !marker_path.exists(),
            "final recovery marker must not be published from symlinked temp path"
        );

        Ok(())
    }

    #[test]
    fn write_spool_recovery_state_ignores_non_regular_legacy_temp_before_write()
    -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let marker_path = write_spool_recovery_state_path(temp.path());
        let parent = marker_path
            .parent()
            .ok_or_else(|| "marker parent missing".to_owned())?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        let mut temp_path = marker_path.clone();
        temp_path.set_extension("tmp");
        fs::create_dir_all(&temp_path).map_err(|error| error.to_string())?;

        mark_write_replay_required(temp.path()).map_err(|error| error.to_string())?;
        assert!(
            fs::symlink_metadata(&temp_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_dir(),
            "legacy recovery temp path must remain a directory"
        );
        assert!(
            workspace_write_replay_required(temp.path()),
            "final recovery marker should still be published through a unique temp path"
        );

        Ok(())
    }

    #[test]
    fn write_spool_batches_eligible_writes_and_isolates_immediate_imports() -> Result<(), String> {
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(8, 4, 4096, 30_000), 0);
        for index in 0..3 {
            spool
                .enqueue(
                    WriteSpoolIntent::new(
                        WriteSpoolIntentKind::Remember,
                        "workspace",
                        format!("remember-{index}"),
                        100,
                    ),
                    index,
                )
                .map_err(|error| error.to_string())?;
        }
        let import = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Import, "workspace", "import-0", 100),
                4,
            )
            .map_err(|error| error.to_string())?;

        let remember_batch = spool
            .next_batch()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "expected remember batch".to_string())?;
        assert_eq!(remember_batch.kind, WriteSpoolIntentKind::Remember);
        assert_eq!(remember_batch.durability, WriteSpoolDurability::Batched);
        assert_eq!(remember_batch.row_count(), 3);
        assert_eq!(remember_batch.audit_row_id, "audit_batch_0000000000000001");
        assert_eq!(remember_batch.job_row_id, "job_batch_0000000000000001");

        let import_batch = spool
            .next_batch()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "expected immediate import batch".to_string())?;
        assert_eq!(import_batch.request_ids, vec![import.request_id]);
        assert_eq!(import_batch.kind, WriteSpoolIntentKind::Import);
        assert_eq!(import_batch.durability, WriteSpoolDurability::Immediate);
        assert_eq!(import_batch.row_count(), 1);
        assert_eq!(spool.status(5).queue_depth, 0);
        Ok(())
    }

    #[test]
    fn write_spool_backpressure_reports_json_contract() -> Result<(), String> {
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(1, 4, 4096, 30_000), 0);
        spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Outcome, "workspace", "outcome-0", 10),
                0,
            )
            .map_err(|error| error.to_string())?;

        let err = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Outcome, "workspace", "outcome-1", 10),
                1,
            )
            .expect_err("second write should hit depth backpressure");
        assert_eq!(err.schema, WRITE_SPOOL_BACKPRESSURE_SCHEMA_V1);
        assert_eq!(err.code, WRITE_SPOOL_BACKPRESSURE_CODE);
        assert_eq!(err.reason, WriteSpoolBackpressureReason::QueueDepth);
        assert_eq!(err.queue_depth, 1);
        assert_eq!(err.repair, "ee daemon status --json");
        assert_eq!(
            err.next,
            "ee support bundle --workspace . --redacted --out <dir> --json"
        );

        let json = serde_json::to_value(&err).map_err(|error| error.to_string())?;
        assert_eq!(json["reason"], "queue_depth");
        assert_eq!(json["oldestQueuedAgeMs"], 1);
        Ok(())
    }

    #[test]
    fn write_spool_refuses_request_id_exhaustion_without_reuse() {
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(8, 4, 4096, 30_000), 0);
        spool.next_request_id = u64::MAX;

        let err = spool
            .enqueue(
                WriteSpoolIntent::new(
                    WriteSpoolIntentKind::Remember,
                    "workspace",
                    "after-exhaustion",
                    10,
                ),
                1,
            )
            .expect_err("exhausted request identifiers must refuse new writes");

        assert_eq!(
            err.reason,
            WriteSpoolBackpressureReason::IdentifierExhausted
        );
        assert_eq!(spool.status(1).queue_depth, 0);
        assert!(spool.recovery_records().is_empty());
        assert_eq!(spool.next_request_id, u64::MAX);
    }

    #[test]
    fn write_spool_refuses_batch_id_exhaustion_without_dequeueing() -> Result<(), String> {
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(8, 4, 4096, 30_000), 0);
        let ticket = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Remember, "workspace", "queued", 10),
                1,
            )
            .map_err(|error| error.to_string())?;
        spool.next_batch_id = u64::MAX;

        let err = spool
            .next_batch()
            .expect_err("exhausted batch identifiers must refuse draining");

        assert_eq!(
            err.reason,
            WriteSpoolBackpressureReason::IdentifierExhausted
        );
        assert_eq!(spool.status(2).queue_depth, 1);
        assert_eq!(
            spool
                .record(ticket.request_id)
                .and_then(|record| record.batch_id),
            None
        );
        assert_eq!(spool.next_batch_id, u64::MAX);
        Ok(())
    }

    #[test]
    fn write_spool_recovery_exhausted_request_id_fails_closed() {
        let recovered = WriteSpool::from_recovery_records(
            WriteSpoolConfig::new(8, 4, 4096, 30_000),
            0,
            vec![WriteSpoolRecord {
                request_id: u64::MAX,
                idempotency_key: "legacy-max-id".to_string(),
                workspace_id: "workspace".to_string(),
                kind: WriteSpoolIntentKind::Remember,
                durability: WriteSpoolDurability::Batched,
                status: WriteSpoolRecordStatus::Committed,
                batch_id: Some(1),
                enqueued_at_ms: 1,
                terminal_at_ms: Some(2),
                payload_bytes: 10,
                audit_subject: "legacy-max-id".to_string(),
                failure: None,
            }],
        );

        let mut spool = recovered;
        let err = spool
            .enqueue(
                WriteSpoolIntent::new(
                    WriteSpoolIntentKind::Remember,
                    "workspace",
                    "after-recovery",
                    10,
                ),
                3,
            )
            .expect_err("recovered max request ID must not be reused");

        assert_eq!(
            err.reason,
            WriteSpoolBackpressureReason::IdentifierExhausted
        );
        assert!(spool.record(u64::MAX).is_some());
        assert!(spool.record(0).is_none());
    }

    #[test]
    fn write_spool_recovery_distinguishes_pending_committed_cancelled_failed() -> Result<(), String>
    {
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(8, 2, 4096, 30_000), 0);
        let pending = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Recorder, "workspace", "pending", 10),
                0,
            )
            .map_err(|error| error.to_string())?;
        let committed = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Remember, "workspace", "committed", 10),
                1,
            )
            .map_err(|error| error.to_string())?;
        let cancelled = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Outcome, "workspace", "cancelled", 10),
                2,
            )
            .map_err(|error| error.to_string())?;
        let failed = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Import, "workspace", "failed", 10),
                3,
            )
            .map_err(|error| error.to_string())?;

        assert!(spool.cancel_pending(cancelled.request_id, 4));

        let first_batch = spool
            .next_batch()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "expected first batch".to_string())?;
        assert_eq!(first_batch.request_ids, vec![pending.request_id]);

        let committed_batch = spool
            .next_batch()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "expected committed batch".to_string())?;
        assert_eq!(committed_batch.request_ids, vec![committed.request_id]);
        assert_eq!(spool.mark_batch_committed(committed_batch.batch_id, 5), 1);

        let failed_batch = spool
            .next_batch()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "expected failed batch".to_string())?;
        assert_eq!(failed_batch.request_ids, vec![failed.request_id]);
        assert_eq!(
            spool.mark_batch_failed(failed_batch.batch_id, 6, "disk full"),
            1
        );

        let recovered = WriteSpool::from_recovery_records(
            WriteSpoolConfig::new(8, 2, 4096, 30_000),
            0,
            spool.recovery_records(),
        );
        assert_eq!(
            recovered.record(pending.request_id).map(|r| r.status),
            Some(WriteSpoolRecordStatus::Pending)
        );
        assert_eq!(
            recovered.record(committed.request_id).map(|r| r.status),
            Some(WriteSpoolRecordStatus::Committed)
        );
        assert_eq!(
            recovered.record(cancelled.request_id).map(|r| r.status),
            Some(WriteSpoolRecordStatus::Cancelled)
        );
        assert_eq!(
            recovered.record(failed.request_id).map(|r| r.status),
            Some(WriteSpoolRecordStatus::Failed)
        );
        assert_eq!(recovered.status(7).queue_depth, 1);
        Ok(())
    }

    #[test]
    fn write_spool_status_reports_metrics_for_support_bundle() -> Result<(), String> {
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(8, 8, 4096, 30_000), 1_000);
        for index in 0..4 {
            spool
                .enqueue(
                    WriteSpoolIntent::new(
                        WriteSpoolIntentKind::Remember,
                        "workspace",
                        format!("metric-{index}"),
                        25,
                    ),
                    1_000 + index,
                )
                .map_err(|error| error.to_string())?;
        }
        let batch = spool
            .next_batch()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "expected metrics batch".to_string())?;
        assert_eq!(spool.mark_batch_committed(batch.batch_id, 2_000), 4);

        let status = spool.status(3_000);
        assert_eq!(status.schema, WRITE_SPOOL_STATUS_SCHEMA_V1);
        assert_eq!(status.queue_depth, 0);
        assert_eq!(status.total_enqueued, 4);
        assert_eq!(status.total_committed, 4);
        assert_eq!(status.total_batches, 1);
        assert_eq!(status.last_batch_size, 4);
        assert_eq!(status.max_batch_size_observed, 4);
        assert_eq!(status.rows_per_sec, 2.0);
        assert_eq!(status.last_failure, None);
        Ok(())
    }

    #[test]
    fn write_spool_lab_runtime_cancellation_is_recoverable() -> Result<(), String> {
        let runtime = asupersync::LabRuntime::new(asupersync::LabConfig::new(42));
        let now_ms = runtime.now().as_nanos() / 1_000_000;
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(4, 2, 1024, 10_000), now_ms);
        let ticket = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Remember, "workspace", "cancel", 32),
                now_ms,
            )
            .map_err(|error| error.to_string())?;
        assert!(spool.cancel_pending(ticket.request_id, now_ms + 1));

        let recovered = WriteSpool::from_recovery_records(
            WriteSpoolConfig::new(4, 2, 1024, 10_000),
            now_ms,
            spool.recovery_records(),
        );
        assert_eq!(
            recovered.record(ticket.request_id).map(|r| r.status),
            Some(WriteSpoolRecordStatus::Cancelled)
        );
        assert_eq!(recovered.status(now_ms + 2).total_cancelled, 1);
        Ok(())
    }

    #[test]
    fn write_spool_lab_runtime_queue_timeout_backpressure() -> Result<(), String> {
        let mut runtime = asupersync::LabRuntime::new(asupersync::LabConfig::new(43));
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(4, 2, 1024, 5), 0);
        spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Recorder, "workspace", "stale", 32),
                0,
            )
            .map_err(|error| error.to_string())?;

        runtime.advance_time(6_000_000);
        let now_ms = runtime.now().as_nanos() / 1_000_000;
        let err = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Recorder, "workspace", "blocked", 32),
                now_ms,
            )
            .expect_err("stale queue should apply timeout backpressure");
        assert_eq!(err.reason, WriteSpoolBackpressureReason::QueueTimeout);
        assert_eq!(err.oldest_queued_age_ms, Some(6));
        Ok(())
    }

    #[test]
    fn write_spool_lab_runtime_pending_bytes_backpressure() -> Result<(), String> {
        let runtime = asupersync::LabRuntime::new(asupersync::LabConfig::new(44));
        let now_ms = runtime.now().as_nanos() / 1_000_000;
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(4, 2, 64, 10_000), now_ms);
        spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Remember, "workspace", "fits", 48),
                now_ms,
            )
            .map_err(|error| error.to_string())?;

        let err = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Remember, "workspace", "too-big", 32),
                now_ms,
            )
            .expect_err("payload budget should apply bytes backpressure");
        assert_eq!(err.reason, WriteSpoolBackpressureReason::PendingBytes);
        assert_eq!(err.pending_bytes, 48);
        assert_eq!(err.max_pending_bytes, 64);
        Ok(())
    }

    #[test]
    fn write_spool_invariant_single_writer_happy() -> Result<(), String> {
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(8, 8, 4096, 30_000), 0);
        let mut request_ids = Vec::new();
        for sequence in 0..3 {
            let ticket = spool
                .enqueue(
                    WriteSpoolIntent::new(
                        WriteSpoolIntentKind::Remember,
                        "workspace",
                        format!("writer-0-seq-{sequence}"),
                        64,
                    ),
                    sequence,
                )
                .map_err(|error| error.to_string())?;
            request_ids.push(ticket.request_id);
        }

        let batch = spool
            .next_batch()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "expected a single writer batch".to_string())?;
        assert_eq!(batch.request_ids, request_ids);
        assert_eq!(batch.audit_row_id, "audit_batch_0000000000000001");
        assert_eq!(spool.mark_batch_committed(batch.batch_id, 10), 3);
        assert_eq!(spool.status(11).queue_depth, 0);
        Ok(())
    }

    #[test]
    fn write_spool_invariant_fsync_failure_propagation_model() -> Result<(), String> {
        let mut spool = WriteSpool::new(WriteSpoolConfig::new(8, 8, 4096, 30_000), 0);
        let ticket = spool
            .enqueue(
                WriteSpoolIntent::new(WriteSpoolIntentKind::Remember, "workspace", "fsync", 64),
                0,
            )
            .map_err(|error| error.to_string())?;

        let batch = spool
            .next_batch()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "expected fsync-failure batch".to_string())?;
        assert_eq!(
            spool.mark_batch_failed(batch.batch_id, 5, "simulated fsync failure"),
            1
        );
        let record = spool
            .record(ticket.request_id)
            .ok_or_else(|| "failed record missing".to_string())?;
        assert_eq!(record.status, WriteSpoolRecordStatus::Failed);
        assert_eq!(record.failure.as_deref(), Some("simulated fsync failure"));
        assert_eq!(spool.status(6).total_failed, 1);
        Ok(())
    }

    #[test]
    fn write_spool_invariant_snapshot_generation_monotone() {
        let mut generation = 0_u64;
        let outcomes = [true, true, false, true, false, true];
        let mut observed = Vec::new();

        for committed in outcomes {
            generation = next_snapshot_generation(generation, committed);
            if committed {
                observed.push(generation);
            }
        }

        assert_eq!(observed, vec![1, 2, 3, 4]);
    }

    #[test]
    fn srr3_fake_runner_emits_sanitized_test_event_line() -> Result<(), String> {
        let schedule = srr3_fake_runner_fsync_schedule();
        let observed = interpret_srr3_write_spool(&schedule);
        let event_line = srr3_fake_runner_event_line(&schedule, &observed);
        let event: serde_json::Value =
            serde_json::from_str(&event_line).map_err(|error| error.to_string())?;

        assert_eq!(event["schema"], "ee.test_event.v1");
        assert_eq!(event["kind"], "note");
        assert_eq!(event["fields"]["firstFailure"], "none");
        assert_eq!(event["fields"]["acceptedCount"], serde_json::json!(2));
        assert_eq!(event["fields"]["rejectedCount"], serde_json::json!(1));
        assert_eq!(event["fields"]["batchCount"], serde_json::json!(2));
        assert!(
            event["fields"]["scheduleHash"]
                .as_str()
                .is_some_and(|value| value.starts_with("blake3:"))
        );
        assert!(
            event["fields"]["auditChainDigest"]
                .as_str()
                .is_some_and(|value| value.starts_with("blake3:"))
        );
        assert!(
            !event_line.contains("workspace") && !event_line.contains("p00"),
            "fake-runner event must expose sanitized hashes/counts, not raw write subjects"
        );
        Ok(())
    }

    #[test]
    fn srr3_fake_runner_rejects_duplicate_sequence_regression() -> Result<(), String> {
        let schedule = srr3_fake_runner_fsync_schedule();
        let mut observed = interpret_srr3_write_spool(&schedule);
        let duplicate = observed
            .durable_rows
            .first()
            .cloned()
            .ok_or_else(|| "expected at least one durable row".to_string())?;
        observed.durable_rows.push(duplicate);

        let event_line = srr3_fake_runner_event_line(&schedule, &observed);
        assert_eq!(
            srr3_fake_runner_first_failure(&event_line)?,
            SRR3_DUPLICATE_SEQUENCE_FAILURE
        );
        Ok(())
    }

    #[test]
    fn srr3_fake_runner_rejects_missing_cancellation_event() -> Result<(), String> {
        let schedule = srr3_fake_runner_cancellation_schedule();
        let mut observed = interpret_srr3_write_spool(&schedule);
        observed.durable_rows.push(Srr3DurableRow {
            request_id: 1,
            producer_id: 0,
            producer_sequence: 0,
            batch_id: 1,
            kind: WriteSpoolIntentKind::Remember,
            payload_bytes: 64,
        });

        let event_line = srr3_fake_runner_event_line(&schedule, &observed);
        assert_eq!(
            srr3_fake_runner_first_failure(&event_line)?,
            WRITE_HOT_PATH_CANCELLED_BEFORE_COMMIT_CODE
        );
        assert!(
            event_line.contains("scheduleHash"),
            "cancellation diagnostic must carry sanitized schedule evidence"
        );
        Ok(())
    }

    #[test]
    fn srr3_fake_runner_rejects_partial_fsync_publication() -> Result<(), String> {
        let schedule = srr3_fake_runner_fsync_schedule();
        let mut observed = interpret_srr3_write_spool(&schedule);
        observed.published_snapshots.push(2);

        let event_line = srr3_fake_runner_event_line(&schedule, &observed);
        assert_eq!(
            srr3_fake_runner_first_failure(&event_line)?,
            WRITE_HOT_PATH_FSYNC_FAILURE_CODE
        );
        assert!(
            event_line.contains("auditChainDigest"),
            "fsync diagnostic must carry sanitized audit-chain evidence"
        );
        Ok(())
    }

    #[test]
    fn srr3_fake_runner_rejects_durable_row_from_failed_fsync_batch() -> Result<(), String> {
        let schedule = srr3_fake_runner_fsync_schedule();
        let mut observed = interpret_srr3_write_spool(&schedule);
        observed.durable_rows.push(Srr3DurableRow {
            request_id: 2,
            producer_id: 1,
            producer_sequence: 0,
            batch_id: 2,
            kind: WriteSpoolIntentKind::Remember,
            payload_bytes: 64,
        });

        let event_line = srr3_fake_runner_event_line(&schedule, &observed);
        assert_eq!(
            srr3_fake_runner_first_failure(&event_line)?,
            WRITE_HOT_PATH_FSYNC_FAILURE_CODE
        );
        assert!(
            event_line.contains("auditChainDigest"),
            "fsync diagnostic must carry sanitized audit-chain evidence"
        );
        Ok(())
    }

    #[test]
    fn srr3_fake_runner_rejects_audit_chain_discontinuity() -> Result<(), String> {
        let schedule = srr3_fake_runner_fsync_schedule();
        let mut observed = interpret_srr3_write_spool(&schedule);
        let first_hash = observed
            .audit_chain_hashes
            .first_mut()
            .ok_or_else(|| "expected at least one audit hash".to_string())?;
        *first_hash = "tampered".to_string();

        let event_line = srr3_fake_runner_event_line(&schedule, &observed);
        assert_eq!(
            srr3_fake_runner_first_failure(&event_line)?,
            SRR3_AUDIT_CHAIN_DISCONTINUITY_FAILURE
        );
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(128))]

        #[test]
        fn write_spool_group_commit_preserves_order_audit_and_snapshot_invariants(
            schedule in prop::collection::vec(scheduled_spool_write_strategy(), 0..64),
        ) {
            assert_write_spool_schedule_invariants(&schedule)?;
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn write_owner_run_group_commit_commits_each_generated_write_once(
            payload_lengths in prop::collection::vec(0_usize..128, 0..32),
            max_rows in 1_usize..=8,
            max_inflight_bytes in 1_usize..512,
        ) {
            assert_run_group_commit_property_case(
                &payload_lengths,
                max_rows,
                max_inflight_bytes,
            )?;
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]

        #[test]
        fn srr3_property_generators_match_reference_interpreter(
            schedule in srr3_property_schedule_strategy(),
        ) {
            let expected = interpret_srr3_reference(&schedule);
            let actual = interpret_srr3_write_spool(&schedule);
            prop_assert_eq!(
                &actual,
                &expected,
                "{}",
                srr3_failure_context(&schedule, &expected, &actual)
            );
            prop_assert!(
                actual.published_snapshots.windows(2).all(|window| window[0] < window[1]),
                "published snapshots must be monotone: {}",
                srr3_failure_context(&schedule, &expected, &actual)
            );
        }
    }
}
