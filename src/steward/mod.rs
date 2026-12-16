//! Steward subsystem for maintenance jobs and lifecycle management.
//!
//! The steward manages background maintenance tasks like index rebuilds,
//! decay sweeps, curation reviews, and health checks. It operates in
//! CLI-first mode without requiring a daemon.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use asupersync::runtime::yield_now::yield_now;
use asupersync::time::sleep as asupersync_sleep;
use asupersync::{CancelReason, Cx, Outcome};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use fnx_classes::Graph;
use fnx_runtime::CompatibilityMode;
#[cfg(unix)]
use rustix::fs::{FlockOperation, flock};
#[cfg(unix)]
use rustix::io::Errno;
use serde_json::{Value as JsonValue, json};

use crate::cache::pack_l2::{PackL2Cache, PackL2CacheOptions};
use crate::config::{ConfigFile, EnvVar, parse_env_bool_flag, read_env_var};
use crate::core::backup::{BackupCreateOptions, BackupCreateReport, create_backup};
use crate::core::curate::{
    CurateDispositionOptions, CurateDispositionReport, run_curation_disposition,
};
use crate::core::graph_telemetry::{CacheEvictEvent, CacheEvictReason, emit_cache_evict};
use crate::core::memory_debt::{MemoryDebtSnapshotOptions, run_memory_debt_snapshot};
use crate::curate::{CandidateSource, CandidateType};
use crate::db::{
    AcquireLockResult, AdvisoryLockId, ApplyMemoryDecayDemotionInput, ApplyMemoryScoreUpdateInput,
    CreateAuditInput, CreateCurationCandidateInput, DbConnection, FeedbackCounts,
    GraphSnapshotPruneCandidate, GraphSnapshotType, StoredAuditEntry, StoredFeedbackEvent,
    StoredMemory, StoredMemoryLink, WalCheckpointMode, audit_actions, feedback_scoring,
    generate_audit_id,
};
use crate::graph::decay::{
    StructuralDecayIndex, StructuralDecayMultiplier, try_compute_structural_decay_index_with_policy,
};
use crate::models::RedactionLevel;
use crate::policy::{
    MEMORY_DECAY_SOURCE, MemoryDecayAction, MemoryDecayEvaluation, MemoryDecayHalfLives,
    MemoryDecaySettings, MemoryDecayThresholds, evaluate_memory_decay_with_settings,
    memory_decay_freshness_score,
};

mod cass_import;
pub use cass_import::validate_cass_import_store;
mod consolidate;
use consolidate::{
    CONSOLIDATION_SIEVE_ALGORITHM, ConsolidationCandidatePlan, ConsolidationCandidateSelection,
    plan_consolidation_candidates,
};
pub mod spec_pack;

pub const SUBSYSTEM: &str = "steward";

/// Schema identifier for job ledger reports.
pub const JOB_LEDGER_SCHEMA_V1: &str = "ee.steward.job_ledger.v1";

/// Schema identifier for individual job records.
pub const JOB_RECORD_SCHEMA_V1: &str = "ee.steward.job.v1";

/// Schema identifier for maintenance job run command payloads.
pub const MAINTENANCE_RUN_SCHEMA_V1: &str = "ee.maintenance.run.v1";

/// Schema identifier for maintenance status command payloads.
pub const MAINTENANCE_STATUS_SCHEMA_V1: &str = "ee.maintenance.status.v1";

/// Schema identifier for maintenance job list command payloads.
pub const MAINTENANCE_JOB_LIST_SCHEMA_V1: &str = "ee.maintenance.job_list.v1";

/// Schema identifier for maintenance job show command payloads.
pub const MAINTENANCE_JOB_SHOW_SCHEMA_V1: &str = "ee.maintenance.job_show.v1";

/// Schema identifier for persisted maintenance job history rows.
pub const MAINTENANCE_JOB_ROW_SCHEMA_V1: &str = "ee.maintenance.job_row.v1";

pub const MAINTENANCE_JOB_LOCK_SCHEMA_V1: &str = "ee.steward.maintenance_job_lock.v1";
pub const MAINTENANCE_JOB_LOCK_BUSY_CODE: &str = "maintenance_job_lock_busy";
pub const GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1: &str = "ee.graph.snapshot_prune.v1";
const GRAPH_SNAPSHOT_PRUNE_DEFAULT_LIMIT: u32 = 10_000;
const GRAPH_SNAPSHOT_PRUNE_RETENTION_DAYS: i64 = 7;
const GRAPH_SNAPSHOT_PRUNE_LOCK_TTL_SECS: u64 = 300;
const GRAPH_SNAPSHOT_PRUNE_LOCK_REASON: &str = "graph snapshot prune";

/// Repair hint of a failed `index_coalesce` run: run the job again. There is
/// no `ee index process` subcommand; `ee job run index_coalesce` is the
/// command that drains the durable index queue.
pub(crate) const INDEX_COALESCE_REPAIR_COMMAND: &str =
    "ee job run index_coalesce --workspace . --json";

static MAINTENANCE_JOB_PROCESS_GATES: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();
static ACTIVE_SPEC_PACK_WORKERS: OnceLock<Mutex<BTreeMap<String, usize>>> = OnceLock::new();

fn active_spec_pack_workers() -> &'static Mutex<BTreeMap<String, usize>> {
    ACTIVE_SPEC_PACK_WORKERS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

struct SpecPackConcurrencyGuard {
    workspace_id: String,
}

impl SpecPackConcurrencyGuard {
    fn acquire(workspace_id: &str) -> Self {
        let mut counts = active_spec_pack_workers()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *counts.entry(workspace_id.to_owned()).or_insert(0) += 1;
        Self {
            workspace_id: workspace_id.to_owned(),
        }
    }
}

impl Drop for SpecPackConcurrencyGuard {
    fn drop(&mut self) {
        let mut counts = active_spec_pack_workers()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = counts.get_mut(&self.workspace_id) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                counts.remove(&self.workspace_id);
            }
        }
    }
}

fn live_spec_pack_qos_snapshot(
    workspace_path: &Path,
    workspace_id: &str,
) -> spec_pack::SpecPackQosSnapshot {
    let active_speculations_for_workspace = active_spec_pack_workers()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(workspace_id)
        .copied()
        .unwrap_or(0);
    let foreground_active = crate::core::context::foreground_context_pack_active(workspace_path);
    spec_pack::SpecPackQosSnapshot {
        foreground_request_id_active: foreground_active,
        read_pool_foreground_pin_held: false,
        qos_foreground_active: foreground_active,
        active_speculations_for_workspace,
    }
}

fn normalized_job_type_token(input: &str) -> String {
    let trimmed = input.trim();
    let mut normalized = String::with_capacity(trimmed.len());
    let mut previous_was_lowercase_or_digit = false;
    let mut previous_was_separator = false;

    for character in trimmed.chars() {
        match character {
            '-' | '.' | '_' => {
                if !normalized.is_empty() && !previous_was_separator {
                    normalized.push('_');
                }
                previous_was_lowercase_or_digit = false;
                previous_was_separator = true;
            }
            character if character.is_ascii_uppercase() => {
                if previous_was_lowercase_or_digit && !previous_was_separator {
                    normalized.push('_');
                }
                normalized.push(character.to_ascii_lowercase());
                previous_was_lowercase_or_digit = false;
                previous_was_separator = false;
            }
            character => {
                normalized.push(character.to_ascii_lowercase());
                previous_was_lowercase_or_digit =
                    character.is_ascii_lowercase() || character.is_ascii_digit();
                previous_was_separator = false;
            }
        }
    }

    normalized
}

struct GraphSnapshotPruneLockOwner<'a> {
    conn: &'a DbConnection,
    lock_ids: Vec<AdvisoryLockId>,
    holder_id: String,
    ttl_secs: u64,
}

struct GraphSnapshotPruneDetailsInput<'a> {
    workspace_id: &'a str,
    graph_type: GraphSnapshotType,
    dry_run: bool,
    retention_days: i64,
    cutoff_timestamp: &'a str,
    candidates: &'a [GraphSnapshotPruneCandidate],
    pruned_count: u64,
    pruned_bytes: u64,
    lock_acquired: bool,
    lock_holder_id: Option<&'a str>,
}

impl Drop for GraphSnapshotPruneLockOwner<'_> {
    fn drop(&mut self) {
        for lock_id in self.lock_ids.iter().rev() {
            if let Err(error) = self.conn.release_advisory_lock(lock_id, &self.holder_id) {
                tracing::warn!(
                    target: "ee::steward",
                    resource_type = lock_id.resource_type(),
                    resource_id = lock_id.resource_id(),
                    holder_id = self.holder_id.as_str(),
                    lock_ttl_secs = self.ttl_secs,
                    error = %error,
                    "graph snapshot prune advisory lock release failed"
                );
            }
        }
    }
}

#[derive(Debug)]
enum GraphSnapshotPruneLockError {
    Busy {
        resource_type: String,
        resource_id: String,
        holder_id: String,
        acquired_at: String,
    },
    Storage {
        resource_type: String,
        resource_id: String,
        message: String,
    },
}

impl GraphSnapshotPruneLockError {
    const fn code(&self) -> &'static str {
        match self {
            Self::Busy { .. } => "graph_snapshot_prune_lock_busy",
            Self::Storage { .. } => "graph_snapshot_prune_lock_failed",
        }
    }

    fn message(&self) -> String {
        match self {
            Self::Busy {
                resource_type,
                resource_id,
                holder_id,
                acquired_at,
            } => format!(
                "Graph snapshot prune lock {resource_type}:{resource_id} is held by {holder_id} since {acquired_at}"
            ),
            Self::Storage {
                resource_type,
                resource_id,
                message,
            } => format!(
                "Failed to acquire graph snapshot prune lock {resource_type}:{resource_id}: {message}"
            ),
        }
    }
}

#[must_use]
pub const fn subsystem_name() -> &'static str {
    SUBSYSTEM
}

fn maintenance_job_process_gates() -> &'static Mutex<BTreeSet<PathBuf>> {
    MAINTENANCE_JOB_PROCESS_GATES.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn try_acquire_maintenance_job_process_gate(
    lock_path: &Path,
) -> Result<PathBuf, MaintenanceJobLockError> {
    let mut active_paths = maintenance_job_process_gates()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let lock_path = lock_path.to_path_buf();
    if !active_paths.insert(lock_path.clone()) {
        return Err(MaintenanceJobLockError::Busy {
            path: lock_path,
            message: "Another maintenance job is already running in this process.".to_owned(),
        });
    }
    Ok(lock_path)
}

fn release_maintenance_job_process_gate(lock_path: &Path) {
    let mut active_paths = maintenance_job_process_gates()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    active_paths.remove(lock_path);
}

/// Process and file guard for one active maintenance job trigger.
#[derive(Debug)]
pub struct MaintenanceJobLock {
    path: PathBuf,
    holder_id: String,
    _file: Option<File>,
    process_gate_path: PathBuf,
}

impl MaintenanceJobLock {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn holder_id(&self) -> &str {
        &self.holder_id
    }
}

impl Drop for MaintenanceJobLock {
    fn drop(&mut self) {
        // Drop the file to release the OS-level flock before releasing the process gate.
        // This prevents another thread from acquiring the process gate and immediately
        // failing the flock attempt because the file was not yet closed.
        self._file.take();
        release_maintenance_job_process_gate(&self.process_gate_path);
    }
}

/// Error returned when the cooperative maintenance job lock cannot be acquired.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MaintenanceJobLockError {
    Busy { path: PathBuf, message: String },
    OpenFailed { path: PathBuf, message: String },
}

impl MaintenanceJobLockError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Busy { .. } => MAINTENANCE_JOB_LOCK_BUSY_CODE,
            Self::OpenFailed { .. } => "maintenance_job_lock_open_failed",
        }
    }

    #[must_use]
    pub const fn severity(&self) -> &'static str {
        match self {
            Self::Busy { .. } => "medium",
            Self::OpenFailed { .. } => "high",
        }
    }

    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Busy { message, .. } | Self::OpenFailed { message, .. } => message,
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Busy { path, .. } | Self::OpenFailed { path, .. } => path,
        }
    }

    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        json!({
            "schema": MAINTENANCE_JOB_LOCK_SCHEMA_V1,
            "code": self.code(),
            "severity": self.severity(),
            "message": self.message(),
            "path": self.path().display().to_string(),
            "repair": "Wait for the active maintenance job to finish, then rerun ee job list --json or ee job run <kind> --json.",
        })
    }
}

/// Try to acquire the cooperative lock for manual and daemon maintenance work.
///
/// The lock file is persistent and unlocked by closing the file descriptor; it
/// is intentionally not deleted after a run.
pub fn try_acquire_maintenance_job_lock(
    workspace_path: &Path,
    holder_id: &str,
) -> Result<MaintenanceJobLock, MaintenanceJobLockError> {
    let lock_path = workspace_path.join(".ee").join("maintenance-job.lock");
    ensure_maintenance_job_lock_path_is_not_symlink(&lock_path)?;
    let process_gate_path = try_acquire_maintenance_job_process_gate(&lock_path)?;

    let Some(parent) = lock_path.parent() else {
        release_maintenance_job_process_gate(&process_gate_path);
        return Err(MaintenanceJobLockError::OpenFailed {
            path: lock_path,
            message: "Could not resolve maintenance job lock parent directory.".to_owned(),
        });
    };
    if let Err(error) = fs::create_dir_all(parent) {
        release_maintenance_job_process_gate(&process_gate_path);
        return Err(MaintenanceJobLockError::OpenFailed {
            path: lock_path.clone(),
            message: format!("Failed to create maintenance job lock directory: {error}"),
        });
    }
    if let Err(error) = ensure_maintenance_job_lock_path_is_not_symlink(&lock_path) {
        release_maintenance_job_process_gate(&process_gate_path);
        return Err(error);
    }
    if let Err(error) = ensure_maintenance_job_lock_path_is_regular_or_missing(&lock_path) {
        release_maintenance_job_process_gate(&process_gate_path);
        return Err(error);
    }
    let file = open_maintenance_job_lock_file(&lock_path).map_err(|error| {
        release_maintenance_job_process_gate(&process_gate_path);
        MaintenanceJobLockError::OpenFailed {
            path: lock_path.clone(),
            message: format!("Failed to open maintenance job lock: {error}"),
        }
    })?;

    #[cfg(unix)]
    if let Err(error) = flock(&file, FlockOperation::NonBlockingLockExclusive) {
        if error == Errno::WOULDBLOCK || error == Errno::AGAIN {
            release_maintenance_job_process_gate(&process_gate_path);
            return Err(MaintenanceJobLockError::Busy {
                path: lock_path,
                message: "Another maintenance job holds the workspace lock.".to_owned(),
            });
        }
        release_maintenance_job_process_gate(&process_gate_path);
        return Err(MaintenanceJobLockError::OpenFailed {
            path: lock_path,
            message: format!("Failed to acquire maintenance job lock: {error}"),
        });
    }

    Ok(MaintenanceJobLock {
        path: lock_path,
        holder_id: holder_id.to_owned(),
        _file: Some(file),
        process_gate_path,
    })
}

fn open_maintenance_job_lock_file(lock_path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    configure_maintenance_job_lock_options(&mut options);
    options.open(lock_path)
}

#[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
fn configure_maintenance_job_lock_options(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;

    options.custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32);
}

#[cfg(not(all(unix, not(any(target_os = "espidf", target_os = "horizon")))))]
fn configure_maintenance_job_lock_options(_options: &mut OpenOptions) {}

fn ensure_maintenance_job_lock_path_is_not_symlink(
    lock_path: &Path,
) -> Result<(), MaintenanceJobLockError> {
    if let Some(symlink_path) = first_existing_symlink_component(lock_path).map_err(|error| {
        MaintenanceJobLockError::OpenFailed {
            path: lock_path.to_path_buf(),
            message: format!(
                "Failed to inspect maintenance job lock path component '{}': {}",
                error.path.display(),
                error.source
            ),
        }
    })? {
        return Err(MaintenanceJobLockError::OpenFailed {
            path: lock_path.to_path_buf(),
            message: format!(
                "Refusing to open maintenance job lock '{}': path traverses symbolic link '{}'",
                lock_path.display(),
                symlink_path.display()
            ),
        });
    }
    Ok(())
}

fn ensure_maintenance_job_lock_path_is_regular_or_missing(
    lock_path: &Path,
) -> Result<(), MaintenanceJobLockError> {
    match fs::symlink_metadata(lock_path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(MaintenanceJobLockError::OpenFailed {
            path: lock_path.to_path_buf(),
            message: format!(
                "Refusing to open maintenance job lock '{}': path is not a regular file",
                lock_path.display()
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
        Err(error) => Err(MaintenanceJobLockError::OpenFailed {
            path: lock_path.to_path_buf(),
            message: format!(
                "Failed to inspect maintenance job lock '{}': {error}",
                lock_path.display()
            ),
        }),
    }
}

#[derive(Debug)]
struct SymlinkComponentInspectionError {
    path: PathBuf,
    source: std::io::Error,
}

fn first_existing_symlink_component(
    path: &Path,
) -> Result<Option<PathBuf>, SymlinkComponentInspectionError> {
    crate::core::path_safety::first_existing_symlink_component(path).map_err(|source| {
        SymlinkComponentInspectionError {
            path: path.to_path_buf(),
            source,
        }
    })
}

// ============================================================================
// EE-200: Job Ledger
// ============================================================================

/// Types of maintenance jobs the steward can execute.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum JobType {
    /// Rebuild search indexes from source of truth.
    IndexRebuild,
    /// Process queued incremental search index jobs.
    IndexCoalesce,
    /// Refresh a bounded selection of CASS sessions and queue their indexes.
    CassImport,
    /// Apply time-based decay to memory confidence.
    DecaySweep,
    /// Persist one memory-debt trend snapshot for curate doctor.
    MemoryDebtSnapshot,
    /// Detect duplicate memories and create consolidation review candidates.
    ConsolidationPass,
    /// Process pending curation candidates.
    CurationReview,
    /// Inspect quarantined harmful feedback rows.
    QuarantineSweep,
    /// Re-screen legacy evidence and recover eligible imported CASS evidence.
    EvidenceRescreen,
    /// Run health checks and generate diagnostics.
    HealthCheck,
    /// Prune derived caches without deleting source-of-truth data.
    CachePruning,
    /// Prune archived graph snapshot derived rows after retention.
    GraphSnapshotPrune,
    /// Compact and optimize storage.
    StorageCompact,
    /// Refresh graph link prediction inputs.
    LinkPredictionRefresh,
    /// Refresh graph centrality metrics.
    CentralityRefresh,
    /// Validate data integrity.
    IntegrityCheck,
    /// Export backup snapshot.
    BackupExport,
    /// Clean up expired or orphaned data.
    GarbageCollection,
    /// Re-warm the ADR 0065 primer cache for the workspace (bd-39tzu.2).
    PrimerRefresh,
    /// Distill journal entries into curation candidates (ADR 0062 §6 /
    /// bd-1pi9m.3).
    JournalDistill,
    /// Explicitly tombstone journal entries older than `[journal].retention_days`
    /// with per-entry audit rows (opt-in only; never scheduled in background;
    /// bd-8ezv3).
    JournalRetention,
    /// Persist audited code-anchor freshness degradations on a bounded page.
    FreshnessSweep,
    /// Refresh the retrieval-affinity accumulation and snapshot
    /// (ADR 0066 §2 / bd-3a1op.2).
    RetrievalAffinityRefresh,
    /// Apply team-confed membership fanout and body-cache repair (T6.1).
    TeamSteward,
    /// Speculatively pre-assemble hot stale context packs into the L2 cache
    /// under QoS admission gates (bd-ynwt9).
    SpecPack,
    /// Custom job type for extensions.
    Custom,
}

impl JobType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IndexRebuild => "index_rebuild",
            Self::IndexCoalesce => "index_coalesce",
            Self::CassImport => "cass_import",
            Self::DecaySweep => "decay_sweep",
            Self::MemoryDebtSnapshot => "memory_debt_snapshot",
            Self::ConsolidationPass => "consolidation_pass",
            Self::CurationReview => "curation_review",
            Self::QuarantineSweep => "quarantine_sweep",
            Self::EvidenceRescreen => "evidence_rescreen",
            Self::HealthCheck => "health_check",
            Self::CachePruning => "cache_pruning",
            Self::GraphSnapshotPrune => "graph_snapshot_prune",
            Self::StorageCompact => "storage_compact",
            Self::LinkPredictionRefresh => "link_prediction_refresh",
            Self::CentralityRefresh => "centrality_refresh",
            Self::IntegrityCheck => "integrity_check",
            Self::BackupExport => "backup_export",
            Self::GarbageCollection => "garbage_collection",
            Self::PrimerRefresh => "primer_refresh",
            Self::JournalDistill => "journal_distill",
            Self::JournalRetention => "journal_retention",
            Self::FreshnessSweep => "freshness_sweep",
            Self::RetrievalAffinityRefresh => "retrieval_affinity_refresh",
            Self::TeamSteward => "team_steward",
            Self::SpecPack => "spec_pack",
            Self::Custom => "custom",
        }
    }

    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::IndexRebuild,
            Self::IndexCoalesce,
            Self::CassImport,
            Self::DecaySweep,
            Self::MemoryDebtSnapshot,
            Self::ConsolidationPass,
            Self::CurationReview,
            Self::QuarantineSweep,
            Self::EvidenceRescreen,
            Self::HealthCheck,
            Self::CachePruning,
            Self::GraphSnapshotPrune,
            Self::StorageCompact,
            Self::LinkPredictionRefresh,
            Self::CentralityRefresh,
            Self::IntegrityCheck,
            Self::BackupExport,
            Self::GarbageCollection,
            Self::JournalDistill,
            Self::JournalRetention,
            Self::FreshnessSweep,
            Self::PrimerRefresh,
            Self::RetrievalAffinityRefresh,
            Self::TeamSteward,
            Self::SpecPack,
            Self::Custom,
        ]
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::IndexRebuild => "Rebuild search indexes from source of truth",
            Self::IndexCoalesce => "Process queued incremental search index jobs",
            Self::CassImport => "Import CASS session history and queue index publication",
            Self::DecaySweep => "Apply time-based decay to memory confidence",
            Self::MemoryDebtSnapshot => "Persist one memory-debt trend snapshot",
            Self::ConsolidationPass => {
                "Detect duplicate memories and create consolidation review candidates"
            }
            Self::CurationReview => "Process pending curation candidates",
            Self::QuarantineSweep => "Inspect quarantined harmful feedback rows",
            Self::EvidenceRescreen => {
                "Re-screen legacy evidence and recover eligible imported CASS evidence"
            }
            Self::HealthCheck => "Run health checks and generate diagnostics",
            Self::CachePruning => "Prune derived caches without deleting source-of-truth data",
            Self::GraphSnapshotPrune => {
                "Prune archived graph snapshot derived rows after retention"
            }
            Self::StorageCompact => "Compact and optimize storage",
            Self::LinkPredictionRefresh => "Refresh graph link prediction inputs",
            Self::CentralityRefresh => "Refresh graph centrality metrics",
            Self::IntegrityCheck => "Validate data integrity",
            Self::BackupExport => "Export backup snapshot",
            Self::GarbageCollection => "Clean up expired or orphaned data",
            Self::PrimerRefresh => "Re-warm the workspace primer cache",
            Self::JournalDistill => {
                "Distill undistilled journal entries into pending curation candidates"
            }
            Self::JournalRetention => {
                "Tombstone journal entries older than [journal].retention_days with per-entry audit rows (explicit opt-in)"
            }
            Self::FreshnessSweep => {
                "Audit changed code-anchor freshness without rewriting memories"
            }
            Self::RetrievalAffinityRefresh => {
                "Accumulate retrieval co-occurrence evidence and refresh the affinity snapshot"
            }
            Self::TeamSteward => {
                "Apply membership fanout and body-cache repair; record whether mesh sync is due"
            }
            Self::SpecPack => {
                "Speculatively pre-assemble hot stale context packs into the L2 cache"
            }
            Self::Custom => "Custom job type",
        }
    }
}

impl fmt::Display for JobType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error when parsing an invalid job type string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseJobTypeError {
    input: String,
}

impl fmt::Display for ParseJobTypeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown job type '{}'", self.input)
    }
}

impl std::error::Error for ParseJobTypeError {}

impl FromStr for JobType {
    type Err = ParseJobTypeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let normalized = normalized_job_type_token(s);
        match normalized.as_str() {
            "index_rebuild" => Ok(Self::IndexRebuild),
            "index_coalesce" => Ok(Self::IndexCoalesce),
            "cass_import" => Ok(Self::CassImport),
            "decay_sweep" => Ok(Self::DecaySweep),
            "memory_debt_snapshot" => Ok(Self::MemoryDebtSnapshot),
            "consolidation_pass" => Ok(Self::ConsolidationPass),
            "curation_review" => Ok(Self::CurationReview),
            "quarantine_sweep" => Ok(Self::QuarantineSweep),
            "evidence_rescreen" => Ok(Self::EvidenceRescreen),
            "health_check" => Ok(Self::HealthCheck),
            "cache_pruning" => Ok(Self::CachePruning),
            "graph_snapshot_prune" => Ok(Self::GraphSnapshotPrune),
            "storage_compact" => Ok(Self::StorageCompact),
            "link_prediction_refresh" => Ok(Self::LinkPredictionRefresh),
            "centrality_refresh" => Ok(Self::CentralityRefresh),
            "integrity_check" => Ok(Self::IntegrityCheck),
            "backup_export" => Ok(Self::BackupExport),
            "garbage_collection" => Ok(Self::GarbageCollection),
            "primer_refresh" => Ok(Self::PrimerRefresh),
            "journal_distill" => Ok(Self::JournalDistill),
            "journal_retention" => Ok(Self::JournalRetention),
            "freshness_sweep" => Ok(Self::FreshnessSweep),
            "retrieval_affinity_refresh" => Ok(Self::RetrievalAffinityRefresh),
            "team_steward" => Ok(Self::TeamSteward),
            "spec_pack" => Ok(Self::SpecPack),
            "custom" => Ok(Self::Custom),
            _ => Err(ParseJobTypeError {
                input: s.to_owned(),
            }),
        }
    }
}

/// Default two-sided CUSUM threshold for regime-change detection.
pub const CUSUM_DEFAULT_THRESHOLD_H: f64 = 5.0;

/// Default two-sided CUSUM slack term.
pub const CUSUM_DEFAULT_SLACK_K: f64 = 0.5;

/// Default variance for a workspace before a learned baseline is available.
pub const CUSUM_DEFAULT_BASELINE_VARIANCE: f64 = 1.0;

/// Minimum observation count before CUSUM baseline estimates are considered calibrated.
pub const CUSUM_BASELINE_MIN_OBSERVATIONS: u64 = 30;

/// Degraded code emitted when a CUSUM baseline has too little evidence.
pub const CUSUM_BASELINE_UNDERPOWERED_CODE: &str = "cusum_baseline_underpowered";

/// Degraded code emitted when CUSUM schedules maintenance after a regime change.
pub const CUSUM_REGIME_CHANGE_DETECTED_CODE: &str = "cusum_regime_change_detected";

/// Maintenance context marker used for event-driven CUSUM scheduling.
pub const CUSUM_REGIME_CHANGE_MAINTENANCE_REASON: &str = "cusum_regime_change";

/// Derived state of a workspace activity regime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegimeState {
    /// No meaningful drift is currently accumulating.
    Steady,
    /// Positive drift is accumulating below the change threshold.
    Ramping,
    /// Negative drift is accumulating below the change threshold.
    Dropping,
    /// A threshold-crossing change was observed on this update.
    Shifting,
}

impl RegimeState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Steady => "steady",
            Self::Ramping => "ramping",
            Self::Dropping => "dropping",
            Self::Shifting => "shifting",
        }
    }
}

impl fmt::Display for RegimeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Direction of a detected CUSUM regime change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegimeDirection {
    /// No threshold-crossing change was detected.
    None,
    /// Activity increased relative to the baseline.
    Increase,
    /// Activity decreased relative to the baseline.
    Decrease,
}

impl RegimeDirection {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Increase => "increase",
            Self::Decrease => "decrease",
        }
    }
}

impl fmt::Display for RegimeDirection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Schema identifier for persisted per-workspace CUSUM detector state.
pub const CUSUM_STATE_SCHEMA_V1: &str = "ee.steward.cusum_state.v1";

const CUSUM_STATE_FILENAME: &str = "cusum_state.json";
const CUSUM_STATE_MAX_FILE_BYTES: u64 = 256 * 1024;
static CUSUM_STATE_WRITE_NONCE: AtomicU64 = AtomicU64::new(0);

/// Per-workspace CUSUM detector state.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct WorkspaceRegimeState {
    /// Accumulator for positive deviations from baseline.
    pub cusum_positive: f64,
    /// Accumulator for negative deviations from baseline.
    pub cusum_negative: f64,
    /// Timestamp for the most recent observation.
    pub last_observation_ts: Option<DateTime<Utc>>,
    /// Value for the most recent observation.
    pub last_observation_value: Option<f64>,
    /// CUSUM threshold `h`.
    pub threshold_h: f64,
    /// CUSUM slack `k`.
    pub slack_k: f64,
    /// Learned baseline mean for the observed signal.
    pub baseline_mean: f64,
    /// Learned baseline variance for the observed signal.
    pub baseline_variance: f64,
    /// Number of threshold-crossing changes emitted so far.
    pub regime_changes_count: u64,
    /// Timestamp for the most recent threshold-crossing change.
    pub last_regime_change_at: Option<DateTime<Utc>>,
}

impl Default for WorkspaceRegimeState {
    fn default() -> Self {
        Self {
            cusum_positive: 0.0,
            cusum_negative: 0.0,
            last_observation_ts: None,
            last_observation_value: None,
            threshold_h: CUSUM_DEFAULT_THRESHOLD_H,
            slack_k: CUSUM_DEFAULT_SLACK_K,
            baseline_mean: 0.0,
            baseline_variance: CUSUM_DEFAULT_BASELINE_VARIANCE,
            regime_changes_count: 0,
            last_regime_change_at: None,
        }
    }
}

impl WorkspaceRegimeState {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_baseline(mut self, mean: f64, variance: f64) -> Self {
        self.baseline_mean = mean;
        self.baseline_variance = variance;
        self
    }

    #[must_use]
    pub fn with_thresholds(mut self, threshold_h: f64, slack_k: f64) -> Self {
        self.threshold_h = threshold_h;
        self.slack_k = slack_k;
        self
    }

    #[must_use]
    pub fn derived_regime_state(&self) -> RegimeState {
        derive_regime_state(self.cusum_positive, self.cusum_negative)
    }
}

/// Result of applying one observation to a CUSUM detector.
#[derive(Clone, Debug, PartialEq)]
pub struct RegimeObservationResult {
    /// State before this observation was applied.
    pub previous_state: RegimeState,
    /// State implied by this observation.
    pub regime_state: RegimeState,
    /// Threshold-crossing direction, or none.
    pub direction: RegimeDirection,
    /// Normalized observation value.
    pub z_score: f64,
    /// Positive CUSUM score after applying this observation, before reset.
    pub cusum_positive: f64,
    /// Negative CUSUM score after applying this observation, before reset.
    pub cusum_negative: f64,
    /// Larger of the two CUSUM scores after applying this observation.
    pub magnitude: f64,
    /// Whether this observation crossed the configured threshold.
    pub regime_change_emitted: bool,
}

impl RegimeObservationResult {
    #[must_use]
    pub fn test_event_json(
        &self,
        workspace_id: &str,
        observation: f64,
        threshold_h: f64,
    ) -> JsonValue {
        json!({
            "schema": "ee.test_event.v1",
            "kind": "cusum",
            "workspace_id": workspace_id,
            "cusum_positive": self.cusum_positive,
            "cusum_negative": self.cusum_negative,
            "observation": observation,
            "z_score": self.z_score,
            "threshold_h": threshold_h,
            "regime_change_emitted": self.regime_change_emitted,
            "direction": self.direction.as_str(),
        })
    }
}

/// Apply one observed activity value to a two-sided CUSUM detector.
///
/// The returned scores describe the observation that was just processed. When
/// a regime change is emitted, the stored accumulators are reset so later
/// observations begin a fresh detection window.
pub fn apply_cusum_observation(
    state: &mut WorkspaceRegimeState,
    observed_at: DateTime<Utc>,
    value: f64,
) -> Result<RegimeObservationResult, String> {
    validate_cusum_state(state, value)?;

    let previous_state = state.derived_regime_state();
    let z_score = (value - state.baseline_mean) / state.baseline_variance.sqrt();
    let cusum_positive = (state.cusum_positive + z_score - state.slack_k).max(0.0);
    let cusum_negative = (state.cusum_negative - z_score - state.slack_k).max(0.0);
    let magnitude = cusum_positive.max(cusum_negative);
    let mut direction = RegimeDirection::None;
    let mut regime_state = derive_regime_state(cusum_positive, cusum_negative);
    let regime_change_emitted = magnitude > state.threshold_h;

    if regime_change_emitted {
        direction = if cusum_positive >= cusum_negative {
            RegimeDirection::Increase
        } else {
            RegimeDirection::Decrease
        };
        regime_state = RegimeState::Shifting;
        state.cusum_positive = 0.0;
        state.cusum_negative = 0.0;
        state.regime_changes_count = state.regime_changes_count.saturating_add(1);
        state.last_regime_change_at = Some(observed_at);
    } else {
        state.cusum_positive = cusum_positive;
        state.cusum_negative = cusum_negative;
    }

    state.last_observation_ts = Some(observed_at);
    state.last_observation_value = Some(value);

    Ok(RegimeObservationResult {
        previous_state,
        regime_state,
        direction,
        z_score,
        cusum_positive,
        cusum_negative,
        magnitude,
        regime_change_emitted,
    })
}

fn validate_cusum_state(state: &WorkspaceRegimeState, value: f64) -> Result<(), String> {
    if !value.is_finite() {
        return Err("CUSUM observation must be finite".to_owned());
    }
    if !state.baseline_mean.is_finite() {
        return Err("CUSUM baseline mean must be finite".to_owned());
    }
    if !state.baseline_variance.is_finite() || state.baseline_variance <= 0.0 {
        return Err("CUSUM baseline variance must be finite and positive".to_owned());
    }
    if !state.threshold_h.is_finite() || state.threshold_h <= 0.0 {
        return Err("CUSUM threshold h must be finite and positive".to_owned());
    }
    if !state.slack_k.is_finite() || state.slack_k < 0.0 {
        return Err("CUSUM slack k must be finite and non-negative".to_owned());
    }
    if !state.cusum_positive.is_finite() || state.cusum_positive < 0.0 {
        return Err("CUSUM positive accumulator must be finite and non-negative".to_owned());
    }
    if !state.cusum_negative.is_finite() || state.cusum_negative < 0.0 {
        return Err("CUSUM negative accumulator must be finite and non-negative".to_owned());
    }
    Ok(())
}

fn derive_regime_state(cusum_positive: f64, cusum_negative: f64) -> RegimeState {
    if cusum_positive <= 0.0 && cusum_negative <= 0.0 {
        RegimeState::Steady
    } else if cusum_positive >= cusum_negative {
        RegimeState::Ramping
    } else {
        RegimeState::Dropping
    }
}

#[must_use]
pub const fn cusum_baseline_is_underpowered(observation_count: u64) -> bool {
    observation_count < CUSUM_BASELINE_MIN_OBSERVATIONS
}

/// Steward jobs scheduled in response to a CUSUM regime-change event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CusumMaintenanceSchedule {
    pub workspace_id: String,
    pub reason: &'static str,
    pub direction: RegimeDirection,
    pub job_ids: Vec<String>,
}

/// Schedule maintenance work after a CUSUM threshold crossing.
///
/// The CUSUM detector is intentionally pure; this adapter is the boundary
/// where a regime-change event enters the steward job ledger.
pub fn schedule_cusum_regime_change_maintenance(
    runner: &mut ManualRunner,
    workspace_id: &str,
    result: &RegimeObservationResult,
) -> Option<CusumMaintenanceSchedule> {
    if !result.regime_change_emitted {
        return None;
    }

    let direction = result.direction.as_str();
    let context = format!(
        "{CUSUM_REGIME_CHANGE_MAINTENANCE_REASON}: workspace={workspace_id} direction={direction} magnitude={:.3}",
        result.magnitude
    );
    let job_ids = [JobType::DecaySweep, JobType::CurationReview]
        .into_iter()
        .map(|job_type| runner.schedule(job_type, JobPriority::High, Some(context.clone())))
        .collect();

    Some(CusumMaintenanceSchedule {
        workspace_id: workspace_id.to_owned(),
        reason: CUSUM_REGIME_CHANGE_MAINTENANCE_REASON,
        direction: result.direction,
        job_ids,
    })
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedWorkspaceCusumState {
    schema: String,
    workspace_id: String,
    observation_count: u64,
    last_activity_counter: Option<u64>,
    running_mean: f64,
    running_m2: f64,
    state: WorkspaceRegimeState,
}

impl PersistedWorkspaceCusumState {
    fn new(workspace_id: &str) -> Self {
        Self {
            schema: CUSUM_STATE_SCHEMA_V1.to_owned(),
            workspace_id: workspace_id.to_owned(),
            observation_count: 0,
            last_activity_counter: None,
            running_mean: 0.0,
            running_m2: 0.0,
            state: WorkspaceRegimeState::new(),
        }
    }
}

fn cusum_state_path_for_database(database_path: &Path) -> Option<PathBuf> {
    database_path
        .parent()
        .map(|parent| parent.join(CUSUM_STATE_FILENAME))
}

fn load_persisted_cusum_state(path: &Path, workspace_id: &str) -> PersistedWorkspaceCusumState {
    if first_existing_symlink_component(path)
        .ok()
        .flatten()
        .is_some()
    {
        return PersistedWorkspaceCusumState::new(workspace_id);
    }
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return PersistedWorkspaceCusumState::new(workspace_id);
    };
    if !metadata.file_type().is_file() || metadata.len() > CUSUM_STATE_MAX_FILE_BYTES {
        return PersistedWorkspaceCusumState::new(workspace_id);
    }
    let Ok(bytes) = fs::read(path) else {
        return PersistedWorkspaceCusumState::new(workspace_id);
    };
    let Ok(parsed) = serde_json::from_slice::<PersistedWorkspaceCusumState>(&bytes) else {
        return PersistedWorkspaceCusumState::new(workspace_id);
    };
    if parsed.schema != CUSUM_STATE_SCHEMA_V1 || parsed.workspace_id != workspace_id {
        return PersistedWorkspaceCusumState::new(workspace_id);
    }
    parsed
}

fn save_persisted_cusum_state(
    path: &Path,
    state: &PersistedWorkspaceCusumState,
) -> Result<(), String> {
    use std::io::Write as _;

    if let Some(symlink) = first_existing_symlink_component(path).map_err(|error| {
        format!(
            "Inspect CUSUM state path '{}': {}",
            path.display(),
            error.source
        )
    })? {
        return Err(format!(
            "Refusing to write CUSUM state '{}': path traverses symlink '{}'",
            path.display(),
            symlink.display()
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| format!("CUSUM state path '{}' has no parent", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("Create CUSUM state dir '{}': {error}", parent.display()))?;
    let encoded =
        serde_json::to_vec(state).map_err(|error| format!("Serialize CUSUM state: {error}"))?;
    let nonce = CUSUM_STATE_WRITE_NONCE.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(".cusum.{}.{}.tmp", std::process::id(), nonce));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|error| {
            format!(
                "Create temporary CUSUM state '{}': {error}",
                temp_path.display()
            )
        })?;
    if let Err(error) = file.write_all(&encoded).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "Write temporary CUSUM state '{}': {error}",
            temp_path.display()
        ));
    }
    drop(file);
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "Commit CUSUM state '{}' -> '{}': {error}",
            temp_path.display(),
            path.display()
        ));
    }
    Ok(())
}

/// Status of a maintenance job.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum JobStatus {
    /// Job is queued but not yet started.
    Pending,
    /// Job is currently executing.
    Running,
    /// Job completed successfully.
    Completed,
    /// Job failed with an error.
    Failed,
    /// Job was cancelled before completion.
    Cancelled,
    /// Job was skipped (preconditions not met).
    Skipped,
}

impl JobStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
        }
    }

    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Skipped
        )
    }

    #[must_use]
    pub const fn is_success(self) -> bool {
        matches!(self, Self::Completed | Self::Skipped)
    }
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error when parsing an invalid job status string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseJobStatusError {
    input: String,
}

impl fmt::Display for ParseJobStatusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown job status '{}'", self.input)
    }
}

impl std::error::Error for ParseJobStatusError {}

impl FromStr for JobStatus {
    type Err = ParseJobStatusError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let normalized = s.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "skipped" => Ok(Self::Skipped),
            _ => Err(ParseJobStatusError {
                input: s.to_owned(),
            }),
        }
    }
}

/// Priority level for job scheduling.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum JobPriority {
    /// Background task, run when idle.
    Low,
    /// Normal priority.
    #[default]
    Normal,
    /// Higher priority, run before normal jobs.
    High,
    /// Critical, run immediately.
    Critical,
}

impl JobPriority {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Normal => "normal",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    #[must_use]
    pub const fn numeric(self) -> u8 {
        match self {
            Self::Low => 1,
            Self::Normal => 2,
            Self::High => 3,
            Self::Critical => 4,
        }
    }
}

impl fmt::Display for JobPriority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single maintenance job record.
#[derive(Clone, Debug)]
pub struct Job {
    /// Unique job identifier.
    pub id: String,
    /// Type of job.
    pub job_type: JobType,
    /// Current status.
    pub status: JobStatus,
    /// Job priority.
    pub priority: JobPriority,
    /// When the job was created/queued.
    pub created_at: String,
    /// When the job started executing.
    pub started_at: Option<String>,
    /// When the job completed (success or failure).
    pub completed_at: Option<String>,
    /// Duration in milliseconds (if completed).
    pub duration_ms: Option<u64>,
    /// Error message (if failed).
    pub error: Option<String>,
    /// Additional context or parameters.
    pub context: Option<String>,
    /// Number of items processed (if applicable).
    pub items_processed: Option<u64>,
}

impl Job {
    /// Create a new pending job.
    #[must_use]
    pub fn new(id: impl Into<String>, job_type: JobType, created_at: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            job_type,
            status: JobStatus::Pending,
            priority: JobPriority::Normal,
            created_at: created_at.into(),
            started_at: None,
            completed_at: None,
            duration_ms: None,
            error: None,
            context: None,
            items_processed: None,
        }
    }

    /// Set job priority.
    #[must_use]
    pub fn with_priority(mut self, priority: JobPriority) -> Self {
        self.priority = priority;
        self
    }

    /// Set job context.
    #[must_use]
    pub fn with_context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }

    /// Mark job as started.
    pub fn start(&mut self, started_at: impl Into<String>) {
        self.status = JobStatus::Running;
        self.started_at = Some(started_at.into());
    }

    /// Mark job as completed successfully.
    pub fn complete(&mut self, completed_at: impl Into<String>, items_processed: Option<u64>) {
        self.status = JobStatus::Completed;
        self.completed_at = Some(completed_at.into());
        self.items_processed = items_processed;
        self.calculate_duration();
    }

    /// Mark job as failed.
    pub fn fail(&mut self, completed_at: impl Into<String>, error: impl Into<String>) {
        self.status = JobStatus::Failed;
        self.completed_at = Some(completed_at.into());
        self.error = Some(error.into());
        self.calculate_duration();
    }

    /// Mark job as cancelled.
    pub fn cancel(&mut self, completed_at: impl Into<String>) {
        self.status = JobStatus::Cancelled;
        self.completed_at = Some(completed_at.into());
        self.calculate_duration();
    }

    /// Mark job as skipped.
    pub fn skip(&mut self, completed_at: impl Into<String>, reason: impl Into<String>) {
        self.status = JobStatus::Skipped;
        self.completed_at = Some(completed_at.into());
        self.context = Some(reason.into());
    }

    fn calculate_duration(&mut self) {
        let (Some(started), Some(completed)) = (&self.started_at, &self.completed_at) else {
            return;
        };

        let Ok(start_dt) = DateTime::parse_from_rfc3339(started) else {
            return;
        };
        let Ok(end_dt) = DateTime::parse_from_rfc3339(completed) else {
            return;
        };

        let duration = end_dt.signed_duration_since(start_dt);
        let millis = duration.num_milliseconds();
        if millis >= 0 {
            self.duration_ms = Some(millis as u64);
        }
    }

    /// Render job as JSON.
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        let mut obj = json!({
            "id": self.id,
            "jobType": self.job_type.as_str(),
            "status": self.status.as_str(),
            "priority": self.priority.as_str(),
            "createdAt": self.created_at,
        });

        if let Some(obj_map) = obj.as_object_mut() {
            if let Some(ref started) = self.started_at {
                obj_map.insert("startedAt".to_string(), json!(started));
            }
            if let Some(ref completed) = self.completed_at {
                obj_map.insert("completedAt".to_string(), json!(completed));
            }
            if let Some(duration) = self.duration_ms {
                obj_map.insert("durationMs".to_string(), json!(duration));
            }
            if let Some(ref error) = self.error {
                obj_map.insert("error".to_string(), json!(error));
            }
            if let Some(ref context) = self.context {
                obj_map.insert("context".to_string(), json!(context));
            }
            if let Some(items) = self.items_processed {
                obj_map.insert("itemsProcessed".to_string(), json!(items));
            }
        }

        obj
    }
}

/// Statistics about jobs in the ledger.
#[derive(Clone, Debug, Default)]
pub struct JobStatistics {
    pub total: u32,
    pub pending: u32,
    pub running: u32,
    pub completed: u32,
    pub failed: u32,
    pub cancelled: u32,
    pub skipped: u32,
}

impl JobStatistics {
    fn add_job(&mut self, job: &Job) {
        self.total += 1;
        match job.status {
            JobStatus::Pending => self.pending += 1,
            JobStatus::Running => self.running += 1,
            JobStatus::Completed => self.completed += 1,
            JobStatus::Failed => self.failed += 1,
            JobStatus::Cancelled => self.cancelled += 1,
            JobStatus::Skipped => self.skipped += 1,
        }
    }
}

/// The job ledger tracks all maintenance jobs.
#[derive(Clone, Debug, Default)]
pub struct JobLedger {
    jobs: BTreeMap<String, Job>,
    next_id: u64,
}

impl JobLedger {
    /// Create an empty ledger.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Generate the next job ID.
    pub fn next_job_id(&mut self) -> String {
        self.next_id += 1;
        format!("job-{:06}", self.next_id)
    }

    /// Add a job to the ledger.
    pub fn add_job(&mut self, job: Job) {
        self.jobs.insert(job.id.clone(), job);
    }

    /// Get a job by ID.
    #[must_use]
    pub fn get_job(&self, id: &str) -> Option<&Job> {
        self.jobs.get(id)
    }

    /// Get a mutable job by ID.
    pub fn get_job_mut(&mut self, id: &str) -> Option<&mut Job> {
        self.jobs.get_mut(id)
    }

    /// List all jobs.
    #[must_use]
    pub fn list_jobs(&self) -> Vec<&Job> {
        self.jobs.values().collect()
    }

    /// List jobs by status.
    #[must_use]
    pub fn list_by_status(&self, status: JobStatus) -> Vec<&Job> {
        self.jobs.values().filter(|j| j.status == status).collect()
    }

    /// List jobs by type.
    #[must_use]
    pub fn list_by_type(&self, job_type: JobType) -> Vec<&Job> {
        self.jobs
            .values()
            .filter(|j| j.job_type == job_type)
            .collect()
    }

    /// Get pending jobs sorted by priority (highest first).
    #[must_use]
    pub fn pending_by_priority(&self) -> Vec<&Job> {
        let mut pending: Vec<_> = self.list_by_status(JobStatus::Pending);
        pending.sort_by_key(|job| Reverse(job.priority.numeric()));
        pending
    }

    /// Count jobs.
    #[must_use]
    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    /// Check if ledger is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Calculate statistics.
    #[must_use]
    pub fn statistics(&self) -> JobStatistics {
        let mut stats = JobStatistics::default();
        for job in self.jobs.values() {
            stats.add_job(job);
        }
        stats
    }

    /// Render ledger as JSON report.
    #[must_use]
    pub fn report_json(&self) -> JsonValue {
        let stats = self.statistics();
        json!({
            "schema": JOB_LEDGER_SCHEMA_V1,
            "command": "steward jobs",
            "statistics": {
                "total": stats.total,
                "pending": stats.pending,
                "running": stats.running,
                "completed": stats.completed,
                "failed": stats.failed,
                "cancelled": stats.cancelled,
                "skipped": stats.skipped,
            },
            "jobs": self.jobs.values().map(Job::data_json).collect::<Vec<_>>(),
        })
    }

    /// Render human-readable summary.
    #[must_use]
    pub fn report_human(&self) -> String {
        let stats = self.statistics();
        let mut out = String::with_capacity(512);

        out.push_str("Job Ledger\n");
        out.push_str("==========\n\n");
        out.push_str(&format!("Total jobs: {}\n", stats.total));
        out.push_str(&format!("  Pending:   {}\n", stats.pending));
        out.push_str(&format!("  Running:   {}\n", stats.running));
        out.push_str(&format!("  Completed: {}\n", stats.completed));
        out.push_str(&format!("  Failed:    {}\n", stats.failed));
        out.push_str(&format!("  Cancelled: {}\n", stats.cancelled));
        out.push_str(&format!("  Skipped:   {}\n\n", stats.skipped));

        if !self.jobs.is_empty() {
            out.push_str("Jobs:\n");
            for job in self.jobs.values() {
                out.push_str(&format!(
                    "  {} [{}] {} ({})\n",
                    job.id,
                    job.status.as_str(),
                    job.job_type.as_str(),
                    job.priority.as_str()
                ));
            }
        }

        out.push_str("\nNext:\n  ee status --json\n");
        out
    }
}

/// Create a new job and add it to the ledger.
pub fn create_job(
    ledger: &mut JobLedger,
    job_type: JobType,
    priority: JobPriority,
    created_at: impl Into<String>,
    context: Option<String>,
) -> String {
    let id = ledger.next_job_id();
    let mut job = Job::new(&id, job_type, created_at).with_priority(priority);
    if let Some(ctx) = context {
        job = job.with_context(ctx);
    }
    ledger.add_job(job);
    id
}

// ============================================================================
// EE-202: Job Budget Model
// ============================================================================

/// Schema identifier for job budget reports.
pub const JOB_BUDGET_SCHEMA_V1: &str = "ee.steward.job_budget.v1";

/// Resource type that can be budgeted.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ResourceType {
    /// Wall-clock time in milliseconds.
    TimeMs,
    /// Number of items to process.
    Items,
    /// Memory usage in bytes.
    MemoryBytes,
    /// CPU time in milliseconds.
    CpuMs,
    /// I/O operations.
    IoOps,
    /// Network bytes transferred.
    NetworkBytes,
}

impl ResourceType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TimeMs => "time_ms",
            Self::Items => "items",
            Self::MemoryBytes => "memory_bytes",
            Self::CpuMs => "cpu_ms",
            Self::IoOps => "io_ops",
            Self::NetworkBytes => "network_bytes",
        }
    }

    #[must_use]
    pub const fn all() -> &'static [Self] {
        &[
            Self::TimeMs,
            Self::Items,
            Self::MemoryBytes,
            Self::CpuMs,
            Self::IoOps,
            Self::NetworkBytes,
        ]
    }

    #[must_use]
    pub const fn unit(self) -> &'static str {
        match self {
            Self::TimeMs | Self::CpuMs => "ms",
            Self::Items | Self::IoOps => "count",
            Self::MemoryBytes | Self::NetworkBytes => "bytes",
        }
    }
}

impl fmt::Display for ResourceType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single resource budget constraint.
#[derive(Clone, Debug)]
pub struct ResourceBudget {
    /// Type of resource being budgeted.
    pub resource: ResourceType,
    /// Maximum allowed value.
    pub limit: u64,
    /// Behavior when limit is exceeded.
    pub on_exceed: BudgetExceedAction,
}

impl ResourceBudget {
    /// Create a new resource budget.
    #[must_use]
    pub const fn new(resource: ResourceType, limit: u64, on_exceed: BudgetExceedAction) -> Self {
        Self {
            resource,
            limit,
            on_exceed,
        }
    }

    /// Create a hard time limit.
    #[must_use]
    pub const fn time_limit_ms(limit: u64) -> Self {
        Self::new(ResourceType::TimeMs, limit, BudgetExceedAction::Cancel)
    }

    /// Create a soft time limit (warn only).
    #[must_use]
    pub const fn time_soft_limit_ms(limit: u64) -> Self {
        Self::new(ResourceType::TimeMs, limit, BudgetExceedAction::Warn)
    }

    /// Create an item count limit.
    #[must_use]
    pub const fn item_limit(limit: u64) -> Self {
        Self::new(ResourceType::Items, limit, BudgetExceedAction::Cancel)
    }

    /// Render as JSON.
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        json!({
            "resource": self.resource.as_str(),
            "limit": self.limit,
            "unit": self.resource.unit(),
            "onExceed": self.on_exceed.as_str(),
        })
    }
}

/// Action to take when a budget limit is exceeded.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum BudgetExceedAction {
    /// Log a warning and continue.
    Warn,
    /// Cancel the job immediately.
    #[default]
    Cancel,
    /// Throttle/slow down execution.
    Throttle,
    /// Checkpoint and pause.
    Checkpoint,
}

impl BudgetExceedAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Warn => "warn",
            Self::Cancel => "cancel",
            Self::Throttle => "throttle",
            Self::Checkpoint => "checkpoint",
        }
    }
}

impl fmt::Display for BudgetExceedAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Current consumption of a resource.
#[derive(Clone, Debug, Default)]
pub struct ResourceConsumption {
    /// Amount consumed.
    pub consumed: u64,
    /// Peak usage (for memory).
    pub peak: u64,
}

impl ResourceConsumption {
    /// Add to consumption.
    pub fn add(&mut self, amount: u64) {
        self.consumed = self.consumed.saturating_add(amount);
        self.peak = self.peak.max(self.consumed);
    }

    /// Check if a limit is exceeded.
    #[must_use]
    pub const fn exceeds(&self, limit: u64) -> bool {
        self.consumed > limit
    }

    /// Calculate percentage of limit used.
    #[must_use]
    pub fn percent_of(&self, limit: u64) -> f64 {
        if limit == 0 {
            if self.consumed == 0 { 0.0 } else { 100.0 }
        } else {
            (self.consumed as f64 / limit as f64) * 100.0
        }
    }
}

/// Budget state for an active job.
#[derive(Clone, Debug)]
pub struct JobBudgetState {
    /// Job ID this budget applies to.
    pub job_id: String,
    /// Budget constraints.
    pub budgets: Vec<ResourceBudget>,
    /// Current consumption per resource type.
    pub consumption: BTreeMap<ResourceType, ResourceConsumption>,
    /// Warnings issued for approaching limits.
    pub warnings: Vec<BudgetWarning>,
    /// When tracking started.
    pub started_at: String,
}

impl JobBudgetState {
    /// Create a new budget state for a job.
    #[must_use]
    pub fn new(job_id: impl Into<String>, started_at: impl Into<String>) -> Self {
        Self {
            job_id: job_id.into(),
            budgets: Vec::new(),
            consumption: BTreeMap::new(),
            warnings: Vec::new(),
            started_at: started_at.into(),
        }
    }

    /// Add a budget constraint.
    pub fn add_budget(&mut self, budget: ResourceBudget) {
        self.budgets.push(budget);
    }

    /// Record consumption of a resource.
    pub fn record(&mut self, resource: ResourceType, amount: u64) {
        self.consumption.entry(resource).or_default().add(amount);
    }

    /// Complete wall-clock accounting without charging time already recorded
    /// at a handler's cooperative checkpoints a second time.
    fn record_elapsed(&mut self, elapsed: Duration) {
        let recorded = self
            .consumption
            .get(&ResourceType::TimeMs)
            .map_or(0, |consumption| consumption.consumed);
        self.record(
            ResourceType::TimeMs,
            millis_to_u64(elapsed).saturating_sub(recorded),
        );
    }

    /// Check all budgets and return any exceeded actions.
    #[must_use]
    pub fn check_budgets(&self) -> Vec<BudgetViolation> {
        let mut violations = Vec::new();

        for budget in &self.budgets {
            if let Some(consumption) = self.consumption.get(&budget.resource) {
                if consumption.exceeds(budget.limit) {
                    violations.push(BudgetViolation {
                        resource: budget.resource,
                        limit: budget.limit,
                        consumed: consumption.consumed,
                        action: budget.on_exceed,
                    });
                }
            }
        }

        violations
    }

    /// Check if any hard limit is exceeded (requires cancellation).
    #[must_use]
    pub fn should_cancel(&self) -> bool {
        self.check_budgets()
            .iter()
            .any(|v| v.action == BudgetExceedAction::Cancel)
    }

    /// Get remaining budget for a resource (None if no budget).
    #[must_use]
    pub fn remaining(&self, resource: ResourceType) -> Option<u64> {
        self.budgets
            .iter()
            .find(|b| b.resource == resource)
            .map(|b| {
                let consumed = self.consumption.get(&resource).map_or(0, |c| c.consumed);
                b.limit.saturating_sub(consumed)
            })
    }

    /// Generate a summary report.
    #[must_use]
    pub fn summary(&self) -> BudgetSummary {
        let mut resources = Vec::new();

        for budget in &self.budgets {
            let consumption = self
                .consumption
                .get(&budget.resource)
                .cloned()
                .unwrap_or_default();

            resources.push(ResourceSummary {
                resource: budget.resource,
                limit: budget.limit,
                consumed: consumption.consumed,
                remaining: budget.limit.saturating_sub(consumption.consumed),
                percent_used: consumption.percent_of(budget.limit),
                exceeded: consumption.exceeds(budget.limit),
            });
        }

        BudgetSummary {
            job_id: self.job_id.clone(),
            started_at: self.started_at.clone(),
            resources,
            violations: self.check_budgets(),
            warning_count: self.warnings.len(),
        }
    }

    /// Render as JSON.
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        let summary = self.summary();
        json!({
            "schema": JOB_BUDGET_SCHEMA_V1,
            "jobId": summary.job_id,
            "startedAt": summary.started_at,
            "resources": summary.resources.iter().map(|r| json!({
                "resource": r.resource.as_str(),
                "limit": r.limit,
                "consumed": r.consumed,
                "remaining": r.remaining,
                "percentUsed": format!("{:.1}", r.percent_used),
                "exceeded": r.exceeded,
            })).collect::<Vec<_>>(),
            "violations": summary.violations.iter().map(|v| json!({
                "resource": v.resource.as_str(),
                "limit": v.limit,
                "consumed": v.consumed,
                "action": v.action.as_str(),
            })).collect::<Vec<_>>(),
            "warningCount": summary.warning_count,
        })
    }
}

/// A budget violation record.
#[derive(Clone, Debug)]
pub struct BudgetViolation {
    /// Resource that exceeded budget.
    pub resource: ResourceType,
    /// The limit that was set.
    pub limit: u64,
    /// Amount actually consumed.
    pub consumed: u64,
    /// Action to take.
    pub action: BudgetExceedAction,
}

/// A warning issued when approaching a limit.
#[derive(Clone, Debug)]
pub struct BudgetWarning {
    /// Resource approaching limit.
    pub resource: ResourceType,
    /// Threshold that triggered warning (percentage).
    pub threshold_percent: u8,
    /// When the warning was issued.
    pub issued_at: String,
}

/// Summary of budget usage for a resource.
#[derive(Clone, Debug)]
pub struct ResourceSummary {
    pub resource: ResourceType,
    pub limit: u64,
    pub consumed: u64,
    pub remaining: u64,
    pub percent_used: f64,
    pub exceeded: bool,
}

/// Summary of all budget usage for a job.
#[derive(Clone, Debug)]
pub struct BudgetSummary {
    pub job_id: String,
    pub started_at: String,
    pub resources: Vec<ResourceSummary>,
    pub violations: Vec<BudgetViolation>,
    pub warning_count: usize,
}

impl BudgetSummary {
    /// Check if any budget was exceeded.
    #[must_use]
    pub fn has_violations(&self) -> bool {
        !self.violations.is_empty()
    }

    /// Human-readable report.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut out = String::with_capacity(512);

        out.push_str(&format!("Budget Summary: {}\n", self.job_id));
        out.push_str(&format!("Started: {}\n\n", self.started_at));

        if self.resources.is_empty() {
            out.push_str("No budgets configured.\n");
        } else {
            out.push_str("Resources:\n");
            for r in &self.resources {
                let status = if r.exceeded { "EXCEEDED" } else { "ok" };
                out.push_str(&format!(
                    "  {}: {}/{} ({:.1}%) [{}]\n",
                    r.resource.as_str(),
                    r.consumed,
                    r.limit,
                    r.percent_used,
                    status
                ));
            }
        }

        if !self.violations.is_empty() {
            out.push_str("\nViolations:\n");
            for v in &self.violations {
                out.push_str(&format!(
                    "  {} exceeded: {}/{} -> {}\n",
                    v.resource.as_str(),
                    v.consumed,
                    v.limit,
                    v.action.as_str()
                ));
            }
        }

        out
    }
}

/// Default budgets for different job types.
#[must_use]
pub fn default_budgets_for_job_type(job_type: JobType) -> Vec<ResourceBudget> {
    match job_type {
        JobType::IndexRebuild => vec![
            ResourceBudget::time_limit_ms(300_000), // 5 minutes
            ResourceBudget::item_limit(100_000),
        ],
        JobType::IndexCoalesce => vec![
            ResourceBudget::time_limit_ms(120_000), // 2 minutes
            ResourceBudget::item_limit(10_000),
        ],
        JobType::CassImport => vec![
            ResourceBudget::time_limit_ms(120_000),
            ResourceBudget::item_limit(10),
        ],
        JobType::DecaySweep => vec![
            ResourceBudget::time_limit_ms(60_000), // 1 minute
            ResourceBudget::item_limit(10_000),
        ],
        JobType::MemoryDebtSnapshot => vec![
            ResourceBudget::time_limit_ms(30_000), // 30 seconds
            ResourceBudget::item_limit(500),
        ],
        JobType::ConsolidationPass => vec![
            ResourceBudget::time_limit_ms(120_000), // 2 minutes
            ResourceBudget::item_limit(10_000),
        ],
        JobType::CurationReview => vec![
            ResourceBudget::time_limit_ms(120_000), // 2 minutes
            ResourceBudget::item_limit(100),
        ],
        JobType::QuarantineSweep => vec![
            ResourceBudget::time_limit_ms(60_000), // 1 minute
            ResourceBudget::item_limit(10_000),
        ],
        JobType::EvidenceRescreen => vec![
            ResourceBudget::time_limit_ms(60_000), // 1 minute
            ResourceBudget::item_limit(500),
        ],
        JobType::HealthCheck => vec![
            ResourceBudget::time_soft_limit_ms(10_000), // 10 seconds soft
        ],
        JobType::PrimerRefresh => vec![
            ResourceBudget::time_limit_ms(30_000), // 30 seconds
            ResourceBudget::item_limit(8),
        ],
        JobType::RetrievalAffinityRefresh => vec![
            ResourceBudget::time_limit_ms(60_000), // 1 minute
            ResourceBudget::item_limit(1_024),
        ],
        JobType::TeamSteward => vec![
            ResourceBudget::time_limit_ms(15_000),
            ResourceBudget::item_limit(1),
        ],
        JobType::SpecPack => vec![
            ResourceBudget::time_limit_ms(15_000),
            ResourceBudget::item_limit(4),
        ],
        JobType::CachePruning => vec![
            ResourceBudget::time_limit_ms(60_000), // 1 minute
            ResourceBudget::item_limit(10_000),
        ],
        JobType::GraphSnapshotPrune => vec![
            ResourceBudget::time_limit_ms(60_000), // 1 minute
            ResourceBudget::item_limit(10_000),
        ],
        JobType::StorageCompact => vec![
            ResourceBudget::time_limit_ms(600_000), // 10 minutes
        ],
        JobType::LinkPredictionRefresh => vec![
            ResourceBudget::time_limit_ms(180_000), // 3 minutes
            ResourceBudget::item_limit(100_000),
        ],
        JobType::CentralityRefresh => vec![
            ResourceBudget::time_limit_ms(180_000), // 3 minutes
            ResourceBudget::item_limit(100_000),
        ],
        JobType::IntegrityCheck => vec![
            ResourceBudget::time_limit_ms(300_000), // 5 minutes
        ],
        JobType::BackupExport => vec![
            ResourceBudget::time_limit_ms(600_000), // 10 minutes
        ],
        JobType::GarbageCollection => vec![
            ResourceBudget::time_limit_ms(60_000), // 1 minute
            ResourceBudget::item_limit(1000),
        ],
        JobType::JournalDistill => vec![
            ResourceBudget::time_limit_ms(60_000), // 1 minute
            ResourceBudget::item_limit(4096),      // distill scan cap
        ],
        JobType::JournalRetention => vec![
            ResourceBudget::time_limit_ms(60_000), // 1 minute
            ResourceBudget::item_limit(4096),      // retention scan cap
        ],
        JobType::FreshnessSweep => vec![
            ResourceBudget::time_limit_ms(30_000),
            ResourceBudget::item_limit(500),
        ],
        JobType::Custom => vec![
            ResourceBudget::time_soft_limit_ms(60_000), // 1 minute soft default
        ],
    }
}

/// Create a budget state for a job with default budgets.
#[must_use]
pub fn create_job_budget(
    job_id: impl Into<String>,
    job_type: JobType,
    started_at: impl Into<String>,
) -> JobBudgetState {
    let mut state = JobBudgetState::new(job_id, started_at);
    for budget in default_budgets_for_job_type(job_type) {
        state.add_budget(budget);
    }
    state
}

/// Create a custom budget state.
#[must_use]
pub fn create_custom_budget(
    job_id: impl Into<String>,
    started_at: impl Into<String>,
    budgets: Vec<ResourceBudget>,
) -> JobBudgetState {
    let mut state = JobBudgetState::new(job_id, started_at);
    for budget in budgets {
        state.add_budget(budget);
    }
    state
}

// ============================================================================
// EE-206: Score Decay Job
// ============================================================================

/// Schema identifier for score decay job reports.
pub const SCORE_DECAY_JOB_SCHEMA_V1: &str = "ee.steward.score_decay.v1";

/// Schema identifier for steward-managed graph centrality refresh reports.
pub const GRAPH_CENTRALITY_JOB_SCHEMA_V1: &str = "ee.steward.graph_centrality_refresh.v1";

const GRAPH_CENTRALITY_ERROR_SCHEMA_V1: &str = "ee.steward.graph_centrality_refresh.error.v1";

/// Default age after which a memory becomes eligible for time-based decay.
pub const DEFAULT_SCORE_DECAY_STALE_AFTER_DAYS: u32 = 30;

/// Default interval for each staleness decay step.
pub const DEFAULT_SCORE_DECAY_INTERVAL_DAYS: u32 = 30;

/// Default minimum confidence delta before a score update is persisted.
pub const DEFAULT_SCORE_DECAY_MIN_DELTA: f32 = 0.0001;

/// Options for the explicit score decay maintenance job.
#[derive(Clone, Debug)]
pub struct ScoreDecayJobOptions {
    pub workspace_id: String,
    pub as_of: Option<String>,
    pub item_limit: Option<u32>,
    pub stale_after_days: u32,
    pub decay_interval_days: u32,
    pub min_delta: f32,
    pub include_decay_actions: bool,
    pub structural_decay: bool,
    pub decay_thresholds: MemoryDecayThresholds,
    pub decay_half_lives: MemoryDecayHalfLives,
    /// `[graph.curate]` tuning for the structural protection index.
    pub structural_decay_policy: crate::graph::decay::StructuralDecayPolicy,
    pub dry_run: bool,
    pub actor: Option<String>,
    pub cancellation_flag: Option<Arc<AtomicBool>>,
    pub cancellation_cx: Option<Cx>,
}

impl ScoreDecayJobOptions {
    #[must_use]
    pub fn new(workspace_id: impl Into<String>) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            as_of: None,
            item_limit: None,
            stale_after_days: DEFAULT_SCORE_DECAY_STALE_AFTER_DAYS,
            decay_interval_days: DEFAULT_SCORE_DECAY_INTERVAL_DAYS,
            min_delta: DEFAULT_SCORE_DECAY_MIN_DELTA,
            include_decay_actions: false,
            structural_decay: true,
            decay_thresholds: MemoryDecayThresholds::default(),
            decay_half_lives: MemoryDecayHalfLives::default(),
            structural_decay_policy: crate::graph::decay::StructuralDecayPolicy::default(),
            dry_run: false,
            actor: None,
            cancellation_flag: None,
            cancellation_cx: None,
        }
    }

    #[must_use]
    pub fn with_cancellation_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.cancellation_flag = Some(flag);
        self
    }

    #[must_use]
    pub fn with_cancellation_cx(mut self, cx: &Cx) -> Self {
        self.cancellation_cx = Some(cx.clone());
        self
    }
}

/// One memory score considered by the decay job.
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreDecayMemoryChange {
    pub memory_id: String,
    pub old_confidence: f32,
    pub new_confidence: f32,
    pub delta: f32,
    pub age_days: u32,
    pub stale_periods: u32,
    pub freshness: f32,
    pub lifecycle_score: f32,
    pub utility: f32,
    pub half_life_days: f32,
    pub decay_action: MemoryDecayAction,
    pub old_level: String,
    pub new_level: String,
    pub old_importance: f32,
    pub new_importance: f32,
    pub demote_threshold: f32,
    pub forget_threshold: f32,
    pub feedback_total_count: u32,
    pub feedback_event_ids: Vec<String>,
    pub structural_adjustment: Option<ScoreDecayStructuralAdjustment>,
    pub applied: bool,
    pub audit_id: Option<String>,
    pub lifecycle_audit_id: Option<String>,
}

/// Structural multiplier applied to one memory's age-based decay.
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreDecayStructuralAdjustment {
    pub memory_id: String,
    pub onion_layer: Option<usize>,
    pub max_layer: usize,
    pub is_articulation_point: bool,
    pub base_decay: f32,
    pub structural_multiplier: f32,
    pub adjusted_decay: f32,
    pub rationale: String,
}

impl ScoreDecayStructuralAdjustment {
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        json!({
            "memoryId": self.memory_id,
            "onionLayer": self.onion_layer,
            "maxLayer": self.max_layer,
            "isArticulationPoint": self.is_articulation_point,
            "baseDecay": score_json(self.base_decay),
            "structuralMultiplier": score_json(self.structural_multiplier),
            "adjustedDecay": score_json(self.adjusted_decay),
            "rationale": self.rationale,
        })
    }
}

impl ScoreDecayMemoryChange {
    #[must_use]
    pub fn confidence_changed(&self, min_delta: f32) -> bool {
        self.delta.abs() >= min_delta
    }

    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        let mut value = json!({
            "memoryId": self.memory_id,
            "oldConfidence": score_json(self.old_confidence),
            "newConfidence": score_json(self.new_confidence),
            "delta": score_json(self.delta),
            "ageDays": self.age_days,
            "stalePeriods": self.stale_periods,
            "freshness": score_json(self.freshness),
            "lifecycleScore": score_json(self.lifecycle_score),
            "utility": score_json(self.utility),
            "halfLifeDays": score_json(self.half_life_days),
            "decayAction": self.decay_action.as_str(),
            "oldLevel": self.old_level,
            "newLevel": self.new_level,
            "oldImportance": score_json(self.old_importance),
            "newImportance": score_json(self.new_importance),
            "demoteThreshold": score_json(self.demote_threshold),
            "forgetThreshold": score_json(self.forget_threshold),
            "feedbackTotalCount": self.feedback_total_count,
            "feedbackEventIds": self.feedback_event_ids,
            "applied": self.applied,
            "auditId": self.audit_id,
            "lifecycleAuditId": self.lifecycle_audit_id,
        });
        if let Some(adjustment) = &self.structural_adjustment {
            value["structuralAdjustment"] = adjustment.data_json();
        }
        value
    }
}

/// Report produced by the score decay job.
#[derive(Clone, Debug, PartialEq)]
pub struct ScoreDecayJobReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub workspace_id: String,
    pub as_of: String,
    pub dry_run: bool,
    pub durable_mutation: bool,
    pub scanned_count: usize,
    pub changed_count: usize,
    pub applied_count: usize,
    pub skipped_count: usize,
    pub demoted_count: usize,
    pub tombstoned_count: usize,
    pub stale_after_days: u32,
    pub decay_interval_days: u32,
    pub min_delta: f32,
    pub include_decay_actions: bool,
    pub structural_decay: bool,
    pub decay_thresholds: MemoryDecayThresholds,
    pub decay_half_lives: MemoryDecayHalfLives,
    pub changes: Vec<ScoreDecayMemoryChange>,
}

impl ScoreDecayJobReport {
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        let structural_adjustments = self
            .changes
            .iter()
            .filter_map(|change| change.structural_adjustment.as_ref())
            .map(ScoreDecayStructuralAdjustment::data_json)
            .collect::<Vec<_>>();
        let mut decay = json!({
            "schema": MEMORY_DECAY_SOURCE,
            "enabled": self.include_decay_actions,
            "memoriesDemoted": self.demoted_count,
            "memoriesTombstoned": self.tombstoned_count,
            "halfLivesApplied": self.include_decay_actions,
            "halfLifeDays": {
                "working": score_json(self.decay_half_lives.working),
                "episodicEvent": score_json(self.decay_half_lives.episodic_event),
                "episodicFailure": score_json(self.decay_half_lives.episodic_failure),
                "semanticFact": score_json(self.decay_half_lives.semantic_fact),
                "proceduralRule": score_json(self.decay_half_lives.procedural_rule),
                "default": score_json(self.decay_half_lives.default),
            },
            "thresholdDemote": score_json(self.decay_thresholds.demote),
            "thresholdForget": score_json(self.decay_thresholds.forget),
            "dryRun": self.dry_run,
        });
        if self.include_decay_actions && self.structural_decay {
            decay["structuralDecayEnabled"] = json!(true);
            decay["structuralAdjustments"] = JsonValue::Array(structural_adjustments);
        }

        json!({
            "schema": self.schema,
            "command": self.command,
            "workspaceId": self.workspace_id,
            "asOf": self.as_of,
            "dryRun": self.dry_run,
            "durableMutation": self.durable_mutation,
            "policy": {
                "staleAfterDays": self.stale_after_days,
                "decayIntervalDays": self.decay_interval_days,
                "minDelta": score_json(self.min_delta),
            },
            "decay": decay,
            "summary": {
                "scannedCount": self.scanned_count,
                "changedCount": self.changed_count,
                "appliedCount": self.applied_count,
                "skippedCount": self.skipped_count,
                "demotedCount": self.demoted_count,
                "tombstonedCount": self.tombstoned_count,
            },
            "changes": self
                .changes
                .iter()
                .map(ScoreDecayMemoryChange::data_json)
                .collect::<Vec<_>>(),
        })
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = String::new();
        output.push_str("Score Decay Job\n");
        output.push_str("================\n\n");
        output.push_str(&format!("Workspace: {}\n", self.workspace_id));
        output.push_str(&format!("As of:     {}\n", self.as_of));
        output.push_str(&format!("Dry run:   {}\n\n", self.dry_run));
        output.push_str("Summary:\n");
        output.push_str(&format!("  Scanned: {}\n", self.scanned_count));
        output.push_str(&format!("  Changed: {}\n", self.changed_count));
        output.push_str(&format!("  Applied: {}\n", self.applied_count));
        output.push_str(&format!("  Skipped: {}\n", self.skipped_count));
        output.push_str(&format!("  Demoted: {}\n", self.demoted_count));
        output.push_str(&format!("  Tombstoned: {}\n", self.tombstoned_count));
        if !self.changes.is_empty() {
            output.push_str("\nChanges:\n");
            for change in &self.changes {
                output.push_str(&format!(
                    "  {}: {:.4} -> {:.4} ({:.4})\n",
                    change.memory_id, change.old_confidence, change.new_confidence, change.delta
                ));
            }
        }
        output
    }
}

/// Run the explicit score decay maintenance job over active memories.
///
/// The job is report-only in dry-run mode. In mutating mode it applies bounded
/// confidence decreases and records an audit entry for each changed memory.
/// Feedback events that contributed to an applied decrease are marked applied in
/// the same transaction so rerunning the job is idempotent for those signals.
pub fn run_score_decay_job(
    conn: &DbConnection,
    options: &ScoreDecayJobOptions,
) -> Result<ScoreDecayJobReport, String> {
    run_score_decay_job_with_structural_index(conn, options, |graph| {
        try_compute_structural_decay_index_with_policy(graph, options.structural_decay_policy)
    })
}

fn run_score_decay_job_with_structural_index(
    conn: &DbConnection,
    options: &ScoreDecayJobOptions,
    build_structural_index: impl FnOnce(&Graph) -> crate::graph::GraphResult<StructuralDecayIndex>,
) -> Result<ScoreDecayJobReport, String> {
    validate_score_decay_options(options)?;
    score_decay_check_cancelled(options)?;
    let as_of = options
        .as_of
        .clone()
        .unwrap_or_else(|| Utc::now().to_rfc3339());
    let as_of_timestamp = parse_score_decay_timestamp(&as_of, "as_of")?;
    score_decay_check_cancelled(options)?;

    // Capture before the planning reads. A topology change during the scan
    // must invalidate structural decisions just like one made after it.
    let mut structural_generation = score_decay_structural_generation(conn, options)
        .map_err(|error| format!("Failed to read score decay source generation: {error}"))?;
    let mut memories = conn
        .list_memories(&options.workspace_id, None, false)
        .map_err(|error| format!("Failed to list memories for score decay: {error}"))?;
    score_decay_check_cancelled(options)?;
    // The item budget limits mutations, not the graph that protects them.
    // Omitting a bridge's unselected neighbors can turn a safe limited sweep
    // into a demotion or tombstone that a full sweep would refuse.
    let structural_memory_ids = if options.include_decay_actions && options.structural_decay {
        memories.iter().map(|memory| memory.id.clone()).collect()
    } else {
        BTreeSet::new()
    };
    if let Some(limit) = options.item_limit {
        memories.truncate(
            usize::try_from(limit)
                .map_err(|_| "Score decay item limit exceeds platform usize".to_owned())?,
        );
    }
    let access_times = if options.include_decay_actions {
        latest_memory_access_timestamps(conn, &options.workspace_id)?
    } else {
        BTreeMap::new()
    };
    let structural_adjustments =
        if options.include_decay_actions && options.structural_decay && !memories.is_empty() {
            structural_decay_adjustments(
                conn,
                &structural_memory_ids,
                &memories,
                &access_times,
                &as_of_timestamp,
                options,
                build_structural_index,
            )?
        } else {
            BTreeMap::new()
        };

    let all_feedback_events = conn
        .list_feedback_events(&options.workspace_id)
        .map_err(|error| format!("Failed to list feedback events: {error}"))?;
    score_decay_check_cancelled(options)?;
    let mut feedback_by_memory: std::collections::HashMap<String, Vec<StoredFeedbackEvent>> =
        std::collections::HashMap::new();
    for event in all_feedback_events {
        score_decay_check_cancelled(options)?;
        if event.target_type == "memory" && event.applied_at.is_none() {
            feedback_by_memory
                .entry(event.target_id.clone())
                .or_default()
                .push(event);
        }
    }

    let mut scanned_count = 0usize;
    let mut changes = Vec::new();
    let empty_feedback = Vec::new();
    let mut structural_plan_invalidated = false;

    for memory in memories {
        score_decay_check_cancelled(options)?;
        scanned_count = scanned_count.saturating_add(1);
        if structural_plan_invalidated {
            continue;
        }
        let feedback_events = feedback_by_memory
            .get(&memory.id)
            .unwrap_or(&empty_feedback);
        let feedback_counts = feedback_counts_from_events(feedback_events);
        let Some(mut change) = score_decay_change_for_memory(
            &memory,
            &feedback_counts,
            feedback_events,
            &as_of_timestamp,
            access_times.get(&memory.id).copied(),
            structural_adjustments.get(&memory.id).cloned(),
            options,
        )?
        else {
            continue;
        };

        if !options.dry_run {
            let snapshot = ScoreDecayMemorySnapshot {
                memory: &memory,
                feedback_events,
                last_accessed_at: access_times.get(&memory.id).copied(),
                structural_generation,
            };
            let Some((applied_change, generation)) =
                apply_score_decay_change(conn, &snapshot, change, options, &as_of)?
            else {
                continue;
            };
            change = applied_change;
            // A tombstone removes a live vertex and can delete derived links.
            // Recompute the remaining structural proposals in the next sweep;
            // carrying the new generation alone cannot validate the old graph.
            structural_plan_invalidated = generation.is_some()
                && change.decay_action == MemoryDecayAction::Tombstone
                && change.lifecycle_audit_id.is_some();
            structural_generation = generation;
        }

        changes.push(change);
    }

    let applied_count = changes.iter().filter(|change| change.applied).count();
    let demoted_count = changes
        .iter()
        .filter(|change| change.decay_action == MemoryDecayAction::Demote)
        .count();
    let tombstoned_count = changes
        .iter()
        .filter(|change| change.decay_action == MemoryDecayAction::Tombstone)
        .count();
    let changed_count = changes.len();
    let skipped_count = scanned_count.saturating_sub(changed_count);

    Ok(ScoreDecayJobReport {
        schema: SCORE_DECAY_JOB_SCHEMA_V1,
        command: "steward score-decay",
        workspace_id: options.workspace_id.clone(),
        as_of,
        dry_run: options.dry_run,
        durable_mutation: applied_count > 0,
        scanned_count,
        changed_count,
        applied_count,
        skipped_count,
        demoted_count,
        tombstoned_count,
        stale_after_days: options.stale_after_days,
        decay_interval_days: options.decay_interval_days,
        min_delta: options.min_delta,
        include_decay_actions: options.include_decay_actions,
        structural_decay: options.structural_decay,
        decay_thresholds: options.decay_thresholds,
        decay_half_lives: options.decay_half_lives,
        changes,
    })
}

struct ScoreDecayMemorySnapshot<'a> {
    memory: &'a StoredMemory,
    feedback_events: &'a [StoredFeedbackEvent],
    last_accessed_at: Option<DateTime<Utc>>,
    structural_generation: Option<u64>,
}

fn score_decay_structural_generation(
    conn: &DbConnection,
    options: &ScoreDecayJobOptions,
) -> crate::db::Result<Option<u64>> {
    if !options.include_decay_actions || !options.structural_decay || options.dry_run {
        return Ok(None);
    }
    conn.get_workspace_generation(&options.workspace_id)?
        .map(Some)
        .ok_or_else(|| crate::db::DbError::MalformedRow {
            operation: crate::db::DbOperation::Query,
            message: "Structural score decay requires a workspace source generation".to_owned(),
        })
}

/// Revalidate one proposal and commit all of its effects together. Planning is
/// deliberately outside the writer fence; a changed input defers this memory
/// to the next sweep instead of overwriting newer learning or recent use.
fn apply_score_decay_change(
    conn: &DbConnection,
    snapshot: &ScoreDecayMemorySnapshot<'_>,
    mut change: ScoreDecayMemoryChange,
    options: &ScoreDecayJobOptions,
    as_of: &str,
) -> Result<Option<(ScoreDecayMemoryChange, Option<u64>)>, String> {
    score_decay_check_cancelled(options)?;
    let applied = conn.with_transaction(|| {
        score_decay_write_checkpoint(options)?;
        let memory = snapshot.memory;
        if conn.get_memory(&memory.id)?.as_ref() != Some(memory)
            || conn.get_memory_superseded_at(&memory.id)?.is_some()
            || score_decay_structural_generation(conn, options)? != snapshot.structural_generation
        {
            return Ok(None);
        }
        let current_feedback: Vec<_> = conn
            .list_feedback_events_for_target("memory", &memory.id)?
            .into_iter()
            .filter(|event| {
                event.workspace_id == options.workspace_id && event.applied_at.is_none()
            })
            .collect();
        if current_feedback != snapshot.feedback_events {
            return Ok(None);
        }
        if options.include_decay_actions {
            let last_accessed_at = conn
                .memory_access_audit_timestamps(&options.workspace_id, &memory.id)?
                .iter()
                .filter_map(|timestamp| {
                    parse_score_decay_timestamp(timestamp, "audit.timestamp").ok()
                })
                .max();
            if last_accessed_at != snapshot.last_accessed_at {
                return Ok(None);
            }
        }
        score_decay_write_checkpoint(options)?;
        if change.confidence_changed(options.min_delta) {
            change.audit_id = conn.apply_memory_score_update_audited_in_txn(
                &memory.id,
                &ApplyMemoryScoreUpdateInput {
                    workspace_id: options.workspace_id.clone(),
                    confidence: change.new_confidence,
                    utility: memory.utility,
                    importance: memory.importance,
                    updated_at: as_of.to_owned(),
                    actor: options.actor.clone(),
                    details: score_decay_audit_details(&change, as_of),
                    feedback_event_ids: change.feedback_event_ids.clone(),
                },
            )?;
        }
        score_decay_write_checkpoint(options)?;
        if options.include_decay_actions {
            apply_decay_lifecycle_action(conn, memory, &mut change, options, as_of)?;
        }
        score_decay_write_checkpoint(options)?;
        change.applied = change.audit_id.is_some() || change.lifecycle_audit_id.is_some();
        // Read inside the transaction: reading after COMMIT could absorb a
        // competing write and reauthorize plans made against older topology.
        let generation = score_decay_structural_generation(conn, options)?;
        score_decay_write_checkpoint(options)?;
        Ok(Some((change, generation)))
    });
    let applied = applied.map_err(|error| {
        if matches!(
            &error,
            crate::db::DbError::SqlModel { source, .. }
                if matches!(source.as_ref(), sqlmodel_core::Error::Cancelled)
        ) {
            SCORE_DECAY_CANCELLED_MESSAGE.to_owned()
        } else {
            format!(
                "Failed to apply score decay for memory {}: {error}",
                snapshot.memory.id
            )
        }
    })?;
    if let Some((change, _)) = &applied {
        if change.lifecycle_audit_id.is_some() {
            tracing::info!(
                target: "ee::learn::decay",
                memory_id = %change.memory_id,
                freshness = change.freshness,
                confidence = change.new_confidence,
                utility = snapshot.memory.utility,
                action = change.decay_action.as_str(),
                "memory lifecycle decay committed"
            );
        }
    } else {
        tracing::debug!(
            target: "ee::learn::decay",
            memory_id = %snapshot.memory.id,
            "skipped score decay because its source snapshot changed"
        );
    }
    Ok(applied)
}

fn score_decay_write_checkpoint(options: &ScoreDecayJobOptions) -> crate::db::Result<()> {
    score_decay_check_cancelled(options).map_err(|_| crate::db::DbError::SqlModel {
        operation: crate::db::DbOperation::Execute,
        source: Box::new(sqlmodel_core::Error::Cancelled),
    })
}

const SCORE_DECAY_CANCELLED_MESSAGE: &str = "Daemon shutdown requested during score decay";

fn score_decay_check_cancelled(options: &ScoreDecayJobOptions) -> Result<(), String> {
    if options
        .cancellation_flag
        .as_ref()
        .is_some_and(|flag| flag.load(Ordering::SeqCst))
        || options
            .cancellation_cx
            .as_ref()
            .is_some_and(Cx::is_cancel_requested)
    {
        return Err(SCORE_DECAY_CANCELLED_MESSAGE.to_owned());
    }
    Ok(())
}

fn score_decay_was_cancelled(message: &str) -> bool {
    message == SCORE_DECAY_CANCELLED_MESSAGE
}

fn validate_score_decay_options(options: &ScoreDecayJobOptions) -> Result<(), String> {
    if options.workspace_id.trim().is_empty() {
        return Err("Score decay workspace_id must not be empty".to_owned());
    }
    if options.decay_interval_days == 0 {
        return Err("Score decay interval must be at least one day".to_owned());
    }
    if !options.min_delta.is_finite() || options.min_delta < 0.0 {
        return Err("Score decay min_delta must be a finite non-negative number".to_owned());
    }
    if !options.decay_half_lives.is_valid() {
        return Err("Score decay half-lives must be finite positive numbers".to_owned());
    }
    Ok(())
}

fn structural_decay_adjustments(
    conn: &DbConnection,
    memory_ids: &BTreeSet<String>,
    memories: &[StoredMemory],
    access_times: &BTreeMap<String, DateTime<Utc>>,
    as_of: &DateTime<Utc>,
    options: &ScoreDecayJobOptions,
    build_structural_index: impl FnOnce(&Graph) -> crate::graph::GraphResult<StructuralDecayIndex>,
) -> Result<BTreeMap<String, ScoreDecayStructuralAdjustment>, String> {
    let links = conn
        .list_all_memory_links(None)
        .map_err(|error| format!("Failed to list memory links for structural decay: {error}"))?;
    score_decay_check_cancelled(options)?;
    let graph = structural_decay_graph(memory_ids, &links);
    // FNX onion layers and articulation points describe the whole graph.
    // Reuse one successful analysis instead of cloning and analyzing it for
    // every memory, and authorize no lifecycle changes on timeout or failure.
    let structural_index = build_structural_index(&graph);
    score_decay_check_cancelled(options)?;
    let structural_index = structural_index
        .map_err(|error| format!("Failed to compute structural decay protection: {error}"))?;
    let mut adjustments = BTreeMap::new();
    for memory in memories {
        score_decay_check_cancelled(options)?;
        let reference =
            memory_decay_reference_time(memory, access_times.get(&memory.id).copied(), as_of)?;
        let half_life_days = f64::from(
            options
                .decay_half_lives
                .for_memory(&memory.level, &memory.kind),
        );
        let age_days =
            as_of.signed_duration_since(reference).num_seconds().max(0) as f64 / 86_400.0;
        let base_decay = 1.0 - memory_decay_freshness_score(age_days, half_life_days);
        let structural = structural_index.adjustment(&memory.id);
        adjustments.insert(
            memory.id.clone(),
            score_decay_structural_adjustment(&memory.id, base_decay, structural),
        );
    }
    Ok(adjustments)
}

fn structural_decay_graph(memory_ids: &BTreeSet<String>, links: &[StoredMemoryLink]) -> Graph {
    let mut graph = Graph::new(CompatibilityMode::Strict);
    for memory_id in memory_ids {
        graph.add_node(memory_id);
    }
    for link in links {
        if !crate::graph::memory_link_mesh_metadata_visible(link.metadata_json.as_deref()) {
            continue;
        }
        if !memory_ids.contains(&link.src_memory_id) || !memory_ids.contains(&link.dst_memory_id) {
            continue;
        }
        graph.add_node(&link.src_memory_id);
        graph.add_node(&link.dst_memory_id);
        let _ = graph
            .extend_edges_unrecorded([(link.src_memory_id.as_str(), link.dst_memory_id.as_str())]);
    }
    graph
}

fn score_decay_structural_adjustment(
    memory_id: &str,
    base_decay: f32,
    structural: StructuralDecayMultiplier,
) -> ScoreDecayStructuralAdjustment {
    let structural_multiplier = round_score(structural.structural_multiplier as f32);
    let adjusted_decay = round_score((base_decay * structural_multiplier).clamp(0.0, 1.0));
    ScoreDecayStructuralAdjustment {
        memory_id: memory_id.to_owned(),
        onion_layer: structural.onion_layer,
        max_layer: structural.max_layer,
        is_articulation_point: structural.is_articulation_point,
        base_decay: round_score(base_decay),
        structural_multiplier,
        adjusted_decay,
        rationale: structural.rationale,
    }
}

fn structurally_adjusted_reference_time(
    reference: DateTime<Utc>,
    as_of: DateTime<Utc>,
    adjustment: &ScoreDecayStructuralAdjustment,
) -> Result<DateTime<Utc>, String> {
    let age_seconds = as_of.signed_duration_since(reference).num_seconds().max(0);
    let adjusted_seconds = (age_seconds as f64 * f64::from(adjustment.structural_multiplier))
        .round()
        .clamp(0.0, i64::MAX as f64) as i64;
    as_of
        .checked_sub_signed(ChronoDuration::seconds(adjusted_seconds))
        .ok_or_else(|| "Structural decay adjusted timestamp is out of range".to_owned())
}

fn score_decay_change_for_memory(
    memory: &StoredMemory,
    feedback_counts: &FeedbackCounts,
    feedback_events: &[StoredFeedbackEvent],
    as_of: &DateTime<Utc>,
    last_accessed_at: Option<DateTime<Utc>>,
    structural_adjustment: Option<ScoreDecayStructuralAdjustment>,
    options: &ScoreDecayJobOptions,
) -> Result<Option<ScoreDecayMemoryChange>, String> {
    let age_days = score_age_days(&memory.updated_at, as_of)?;
    let stale_periods = score_decay_stale_periods(age_days, options);
    let new_confidence =
        decayed_confidence(memory.confidence, feedback_counts, age_days, stale_periods);
    let old_confidence = round_score(memory.confidence);
    let new_confidence = round_score(new_confidence);
    let delta = round_score(new_confidence - old_confidence);
    let decay_evaluation = if options.include_decay_actions {
        let reference = memory_decay_reference_time(memory, last_accessed_at, as_of)?;
        let reference = structural_adjustment
            .as_ref()
            .map_or(Ok(reference), |adjustment| {
                structurally_adjusted_reference_time(reference, *as_of, adjustment)
            })?;
        evaluate_memory_decay_with_settings(
            memory,
            reference,
            *as_of,
            MemoryDecaySettings {
                thresholds: options.decay_thresholds,
                half_lives: options.decay_half_lives,
            },
        )
    } else {
        MemoryDecayEvaluation {
            action: MemoryDecayAction::Preserve,
            freshness: 1.0,
            lifecycle_score: round_score(memory.confidence * memory.utility),
            half_life_days: 0.0,
            age_days,
            previous_level: memory.level.clone(),
            new_level: memory.level.clone(),
            previous_importance: round_score(memory.importance),
            new_importance: round_score(memory.importance),
            demote_threshold: options.decay_thresholds.demote,
            forget_threshold: options.decay_thresholds.forget,
        }
    };

    if delta.abs() < options.min_delta && decay_evaluation.action == MemoryDecayAction::Preserve {
        return Ok(None);
    }

    Ok(Some(ScoreDecayMemoryChange {
        memory_id: memory.id.clone(),
        old_confidence,
        new_confidence,
        delta,
        age_days,
        stale_periods,
        freshness: decay_evaluation.freshness,
        lifecycle_score: decay_evaluation.lifecycle_score,
        utility: round_score(memory.utility),
        half_life_days: decay_evaluation.half_life_days,
        decay_action: decay_evaluation.action,
        old_level: decay_evaluation.previous_level,
        new_level: decay_evaluation.new_level,
        old_importance: decay_evaluation.previous_importance,
        new_importance: decay_evaluation.new_importance,
        demote_threshold: decay_evaluation.demote_threshold,
        forget_threshold: decay_evaluation.forget_threshold,
        feedback_total_count: feedback_counts.total_count(),
        feedback_event_ids: feedback_events
            .iter()
            .filter(|event| score_decay_consumes_feedback_event(event))
            .map(|event| event.id.clone())
            .collect::<Vec<_>>(),
        structural_adjustment,
        applied: false,
        audit_id: None,
        lifecycle_audit_id: None,
    }))
}

fn latest_memory_access_timestamps(
    conn: &DbConnection,
    workspace_id: &str,
) -> Result<BTreeMap<String, DateTime<Utc>>, String> {
    let entries = conn
        .list_audit_entries(Some(workspace_id), None)
        .map_err(|error| format!("Failed to list memory access audit rows: {error}"))?;
    Ok(memory_access_timestamp_map(&entries))
}

fn memory_access_timestamp_map(entries: &[StoredAuditEntry]) -> BTreeMap<String, DateTime<Utc>> {
    let mut timestamps = BTreeMap::new();
    for entry in entries {
        if !is_memory_access_audit_action(&entry.action) {
            continue;
        }
        if entry.target_type.as_deref() != Some("memory") {
            continue;
        }
        let Some(memory_id) = entry.target_id.as_deref() else {
            continue;
        };
        let Some(timestamp) = parse_score_decay_timestamp(&entry.timestamp, "audit.timestamp").ok()
        else {
            continue;
        };
        timestamps
            .entry(memory_id.to_owned())
            .and_modify(|existing| {
                if timestamp > *existing {
                    *existing = timestamp;
                }
            })
            .or_insert(timestamp);
    }
    timestamps
}

fn is_memory_access_audit_action(action: &str) -> bool {
    matches!(
        action,
        audit_actions::SEARCH_RETURNED_MEM
            | audit_actions::PACK_INCLUDED_MEM
            | audit_actions::MEMORY_SHOW
            | audit_actions::WHY_INSPECTED
    )
}

fn memory_decay_reference_time(
    memory: &StoredMemory,
    last_accessed_at: Option<DateTime<Utc>>,
    as_of: &DateTime<Utc>,
) -> Result<DateTime<Utc>, String> {
    let updated_at = parse_score_decay_timestamp(&memory.updated_at, "memory.updated_at")?;
    let created_at = parse_score_decay_timestamp(&memory.created_at, "memory.created_at")?;
    let reference = [Some(updated_at), Some(created_at), last_accessed_at]
        .into_iter()
        .flatten()
        .max()
        .unwrap_or(*as_of);
    Ok(reference.min(*as_of))
}

fn apply_decay_lifecycle_action(
    conn: &DbConnection,
    memory: &StoredMemory,
    change: &mut ScoreDecayMemoryChange,
    options: &ScoreDecayJobOptions,
    as_of: &str,
) -> crate::db::Result<()> {
    let details = decay_lifecycle_audit_details(change, as_of);
    match change.decay_action {
        MemoryDecayAction::Preserve => Ok(()),
        MemoryDecayAction::Demote => {
            change.lifecycle_audit_id = conn.apply_memory_decay_demotion_audited_in_txn(
                &memory.id,
                &ApplyMemoryDecayDemotionInput {
                    workspace_id: options.workspace_id.clone(),
                    level: change.new_level.clone(),
                    importance: change.new_importance,
                    updated_at: as_of.to_owned(),
                    actor: options.actor.clone(),
                    details,
                },
            )?;
            Ok(())
        }
        MemoryDecayAction::Tombstone => {
            change.lifecycle_audit_id = conn.tombstone_memory_decay_audited_in_txn(
                &memory.id,
                &options.workspace_id,
                options.actor.as_deref(),
                &details,
            )?;
            Ok(())
        }
    }
}

fn decayed_confidence(
    current_confidence: f32,
    feedback_counts: &FeedbackCounts,
    age_days: u32,
    stale_periods: u32,
) -> f32 {
    let stale_factor = feedback_scoring::STALENESS_DECAY_RATE
        .powi(i32::try_from(stale_periods).unwrap_or(i32::MAX));
    let raw_time_decayed = current_confidence * stale_factor;
    let time_decayed = if raw_time_decayed.is_nan() {
        feedback_scoring::CONFIDENCE_FLOOR
    } else {
        raw_time_decayed.clamp(
            feedback_scoring::CONFIDENCE_FLOOR,
            feedback_scoring::CONFIDENCE_CEILING,
        )
    };
    let adjusted = feedback_counts
        .apply_to_confidence_at_age(time_decayed, age_days)
        .min(current_confidence);
    if adjusted.is_nan() {
        feedback_scoring::CONFIDENCE_FLOOR
    } else {
        adjusted.clamp(
            feedback_scoring::CONFIDENCE_FLOOR,
            feedback_scoring::CONFIDENCE_CEILING,
        )
    }
}

fn score_decay_stale_periods(age_days: u32, options: &ScoreDecayJobOptions) -> u32 {
    if age_days < options.stale_after_days {
        return 0;
    }
    age_days
        .saturating_sub(options.stale_after_days)
        .checked_div(options.decay_interval_days)
        .unwrap_or(0)
        .saturating_add(1)
}

fn score_age_days(updated_at: &str, as_of: &DateTime<Utc>) -> Result<u32, String> {
    let updated_at = parse_score_decay_timestamp(updated_at, "memory.updated_at")?;
    let seconds = as_of.signed_duration_since(updated_at).num_seconds().max(0);
    u32::try_from(seconds / 86_400)
        .map_err(|_| "Score decay age exceeds supported u32 day range".to_owned())
}

fn parse_score_decay_timestamp(raw: &str, field: &str) -> Result<DateTime<Utc>, String> {
    DateTime::parse_from_rfc3339(raw)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|error| format!("Invalid score decay {field} timestamp: {error}"))
}

fn feedback_counts_from_events(events: &[StoredFeedbackEvent]) -> FeedbackCounts {
    let mut counts = FeedbackCounts::default();
    for event in events {
        match event.signal.as_str() {
            "positive" | "helpful" | "confirmation" => {
                counts.positive_weight += event.weight;
                counts.positive_count = counts.positive_count.saturating_add(1);
            }
            "negative" | "harmful" | "contradiction" | "inaccurate" => {
                counts.negative_weight += event.weight;
                counts.negative_count = counts.negative_count.saturating_add(1);
            }
            "stale" | "outdated" => {
                counts.decay_weight += event.weight;
                counts.decay_count = counts.decay_count.saturating_add(1);
            }
            _ => {
                counts.neutral_weight += event.weight;
                counts.neutral_count = counts.neutral_count.saturating_add(1);
            }
        }
    }
    counts
}

fn score_decay_consumes_feedback_event(event: &StoredFeedbackEvent) -> bool {
    matches!(
        event.signal.as_str(),
        "negative" | "harmful" | "contradiction" | "inaccurate" | "stale" | "outdated"
    )
}

fn score_decay_audit_details(change: &ScoreDecayMemoryChange, as_of: &str) -> String {
    json!({
        "schema": "ee.audit.memory_score_decay.v1",
        "command": "steward score-decay",
        "memoryId": change.memory_id,
        "asOf": as_of,
        "oldConfidence": score_json(change.old_confidence),
        "newConfidence": score_json(change.new_confidence),
        "delta": score_json(change.delta),
        "ageDays": change.age_days,
        "stalePeriods": change.stale_periods,
        "feedbackTotalCount": change.feedback_total_count,
        "feedbackEventIds": change.feedback_event_ids,
    })
    .to_string()
}

fn decay_lifecycle_audit_details(change: &ScoreDecayMemoryChange, as_of: &str) -> String {
    json!({
        "schema": "ee.audit.memory_decay_lifecycle.v1",
        "command": "steward score-decay",
        "memoryId": change.memory_id,
        "asOf": as_of,
        "action": change.decay_action.as_str(),
        "reason": if change.decay_action == MemoryDecayAction::Tombstone {
            "auto_forgetting"
        } else {
            "auto_decay_demotion"
        },
        "previousLevel": change.old_level,
        "newLevel": change.new_level,
        "previousImportance": score_json(change.old_importance),
        "newImportance": score_json(change.new_importance),
        "freshness": score_json(change.freshness),
        "confidence": score_json(change.new_confidence),
        "utility": score_json(change.utility),
        "lifecycleScore": score_json(change.lifecycle_score),
        "halfLifeDays": score_json(change.half_life_days),
        "ageDays": change.age_days,
        "demoteThreshold": score_json(change.demote_threshold),
        "forgetThreshold": score_json(change.forget_threshold),
    })
    .to_string()
}

fn round_score(value: f32) -> f32 {
    if value.is_finite() {
        (value * 1_000_000.0).round() / 1_000_000.0
    } else {
        feedback_scoring::CONFIDENCE_FLOOR
    }
}

fn score_json(value: f32) -> JsonValue {
    serde_json::Number::from_f64(f64::from(round_score(value)))
        .map_or(JsonValue::Null, JsonValue::Number)
}

// ============================================================================
// EE-203: Manual Steward Runner
// ============================================================================

/// Schema identifier for runner reports.
pub const RUNNER_REPORT_SCHEMA_V1: &str = "ee.steward.runner_report.v1";

/// Outcome of running a job.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RunOutcome {
    /// Job completed successfully.
    Success,
    /// Job failed with an error.
    Failed,
    /// Job was cancelled (budget exceeded or manual).
    Cancelled,
    /// Job was skipped (preconditions not met).
    Skipped,
    /// Job timed out.
    TimedOut,
}

impl RunOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Skipped => "skipped",
            Self::TimedOut => "timed_out",
        }
    }

    #[must_use]
    pub const fn is_success(self) -> bool {
        matches!(self, Self::Success | Self::Skipped)
    }
}

impl fmt::Display for RunOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

type JobWorkResult = (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>);

/// Options for the manual runner.
#[derive(Clone, Debug, Default)]
pub struct RunnerOptions {
    /// Maximum time budget in milliseconds (overrides job default).
    pub time_limit_ms: Option<u64>,
    /// Maximum items to process (overrides job default).
    pub item_limit: Option<u64>,
    /// Resume a freshness sweep after the last examined memory ID.
    pub after_memory: Option<String>,
    /// Snapshot family for archived-row pruning; defaults to memory links.
    pub graph_snapshot_prune_type: Option<GraphSnapshotType>,
    /// Workspace path used to resolve the default database and workspace row.
    pub workspace_path: Option<PathBuf>,
    /// Explicit database path for maintenance handlers.
    pub database_path: Option<PathBuf>,
    /// Explicit search index directory for index maintenance handlers.
    pub index_dir: Option<PathBuf>,
    /// Explicit workspace ID for handlers that need durable workspace scope.
    pub workspace_id: Option<String>,
    /// Deterministic timestamp used by maintenance handlers that support it.
    pub as_of: Option<String>,
    /// Actor recorded on durable maintenance audit rows.
    pub actor: Option<String>,
    /// Whether to perform a dry run (report what would happen).
    pub dry_run: bool,
    /// Whether decay_sweep should apply lifecycle demotion/tombstone decisions.
    pub include_decay_actions: bool,
    /// Whether decay_sweep should adjust lifecycle decay by graph structure.
    pub structural_decay: bool,
    /// Resolved decay settings from defaults and workspace config.
    pub decay_settings: MemoryDecaySettings,
    /// Whether to continue on non-fatal errors.
    pub continue_on_error: bool,
    /// Verbose diagnostics.
    pub verbose: bool,
    /// Cooperative cancellation flag shared with daemon shutdown.
    pub cancellation_flag: Option<Arc<AtomicBool>>,
    /// Cooperative Asupersync cancellation source shared with foreground daemon work.
    pub cancellation_cx: Option<Cx>,
    /// Optional runtime configuration override for speculative pack pre-assembly.
    pub spec_pack_config: Option<spec_pack::SpecPackConfig>,
    /// Optional QoS lane snapshot override for speculative pack admission checks.
    pub spec_pack_qos_override: Option<spec_pack::SpecPackQosSnapshot>,
}

impl RunnerOptions {
    #[must_use]
    pub fn new() -> Self {
        Self {
            structural_decay: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_time_limit(mut self, ms: u64) -> Self {
        self.time_limit_ms = Some(ms);
        self
    }

    #[must_use]
    pub fn with_item_limit(mut self, limit: u64) -> Self {
        self.item_limit = Some(limit);
        self
    }

    #[must_use]
    pub fn with_after_memory(mut self, memory_id: impl Into<String>) -> Self {
        self.after_memory = Some(memory_id.into());
        self
    }

    #[must_use]
    pub fn with_graph_snapshot_prune_type(mut self, graph_type: GraphSnapshotType) -> Self {
        self.graph_snapshot_prune_type = Some(graph_type);
        self
    }

    #[must_use]
    pub fn with_cancellation_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.cancellation_flag = Some(flag);
        self
    }

    #[must_use]
    pub fn with_cancellation_cx(mut self, cx: &Cx) -> Self {
        self.cancellation_cx = Some(cx.clone());
        self
    }

    #[must_use]
    pub fn with_workspace_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.workspace_path = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_database_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.database_path = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_index_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.index_dir = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_workspace_id(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    #[must_use]
    pub fn with_as_of(mut self, as_of: impl Into<String>) -> Self {
        self.as_of = Some(as_of.into());
        self
    }

    #[must_use]
    pub fn with_actor(mut self, actor: impl Into<String>) -> Self {
        self.actor = Some(actor.into());
        self
    }

    #[must_use]
    pub fn with_dry_run(mut self, dry_run: bool) -> Self {
        self.dry_run = dry_run;
        self
    }

    #[must_use]
    pub fn with_include_decay_actions(mut self, include_decay_actions: bool) -> Self {
        self.include_decay_actions = include_decay_actions;
        self
    }

    #[must_use]
    pub fn with_structural_decay(mut self, structural_decay: bool) -> Self {
        self.structural_decay = structural_decay;
        self
    }

    #[must_use]
    pub fn with_decay_settings(mut self, decay_settings: MemoryDecaySettings) -> Self {
        self.decay_settings = decay_settings;
        self
    }

    #[must_use]
    pub fn with_verbose(mut self, verbose: bool) -> Self {
        self.verbose = verbose;
        self
    }

    #[must_use]
    pub fn with_spec_pack_config(mut self, config: spec_pack::SpecPackConfig) -> Self {
        self.spec_pack_config = Some(config);
        self
    }

    #[must_use]
    pub fn with_spec_pack_qos_override(mut self, qos: spec_pack::SpecPackQosSnapshot) -> Self {
        self.spec_pack_qos_override = Some(qos);
        self
    }
}

/// Result of running a single job.
#[derive(Clone, Debug)]
pub struct JobRunResult {
    /// Job that was run.
    pub job_id: String,
    /// Job type.
    pub job_type: JobType,
    /// Outcome of the run.
    pub outcome: RunOutcome,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// Items processed (if applicable).
    pub items_processed: Option<u64>,
    /// Error message (if failed).
    pub error: Option<String>,
    /// Budget state at completion.
    pub budget_summary: Option<BudgetSummary>,
    /// Real handler details, when a maintenance handler ran or abstained.
    pub details: Option<JsonValue>,
    /// Whether this was a dry run.
    pub dry_run: bool,
}

impl JobRunResult {
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        let mut obj = json!({
            "jobId": self.job_id,
            "jobType": self.job_type.as_str(),
            "outcome": self.outcome.as_str(),
            "durationMs": self.duration_ms,
            "dryRun": self.dry_run,
        });

        if let Some(obj_map) = obj.as_object_mut() {
            if let Some(items) = self.items_processed {
                obj_map.insert("itemsProcessed".to_string(), json!(items));
            }
            if let Some(ref error) = self.error {
                obj_map.insert("error".to_string(), json!(error));
            }
            if let Some(ref summary) = self.budget_summary {
                obj_map.insert(
                    "budgetUsed".to_string(),
                    json!({
                        "violations": summary.violations.len(),
                        "warningCount": summary.warning_count,
                    }),
                );
            }
            if let Some(ref details) = self.details {
                obj_map.insert("details".to_string(), details.clone());
            }
        }

        obj
    }
}

/// Report from running multiple jobs.
#[derive(Clone, Debug)]
pub struct RunnerReport {
    /// Results for each job run.
    pub results: Vec<JobRunResult>,
    /// Total duration in milliseconds.
    pub total_duration_ms: u64,
    /// Jobs that succeeded.
    pub succeeded: u32,
    /// Jobs that failed.
    pub failed: u32,
    /// Jobs that were skipped.
    pub skipped: u32,
    /// Whether the run was cancelled.
    pub was_cancelled: bool,
    /// When the run started.
    pub started_at: String,
    /// When the run completed.
    pub completed_at: String,
}

impl RunnerReport {
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        json!({
            "schema": RUNNER_REPORT_SCHEMA_V1,
            "command": "steward run",
            "startedAt": self.started_at,
            "completedAt": self.completed_at,
            "totalDurationMs": self.total_duration_ms,
            "summary": {
                "total": self.results.len(),
                "succeeded": self.succeeded,
                "failed": self.failed,
                "skipped": self.skipped,
                "wasCancelled": self.was_cancelled,
            },
            "results": self.results.iter().map(JobRunResult::data_json).collect::<Vec<_>>(),
        })
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut out = String::with_capacity(512);

        out.push_str("Steward Run Report\n");
        out.push_str("==================\n\n");
        out.push_str(&format!("Started:   {}\n", self.started_at));
        out.push_str(&format!("Completed: {}\n", self.completed_at));
        out.push_str(&format!("Duration:  {} ms\n\n", self.total_duration_ms));

        out.push_str("Summary:\n");
        out.push_str(&format!("  Total:     {}\n", self.results.len()));
        out.push_str(&format!("  Succeeded: {}\n", self.succeeded));
        out.push_str(&format!("  Failed:    {}\n", self.failed));
        out.push_str(&format!("  Skipped:   {}\n", self.skipped));

        if self.was_cancelled {
            out.push_str("\n[Run was cancelled]\n");
        }

        if !self.results.is_empty() {
            out.push_str("\nJobs:\n");
            for result in &self.results {
                let status = result.outcome.as_str();
                let duration = result.duration_ms;
                out.push_str(&format!(
                    "  {} [{}] {} ({} ms)\n",
                    result.job_id, status, result.job_type, duration
                ));
                if let Some(ref error) = result.error {
                    out.push_str(&format!("    Error: {error}\n"));
                }
            }
        }

        out.push_str("\nNext:\n  ee status --json\n");
        out
    }

    #[must_use]
    pub fn all_succeeded(&self) -> bool {
        self.failed == 0 && !self.was_cancelled
    }
}

/// The manual steward runner executes jobs synchronously in CLI mode.
#[derive(Clone, Debug)]
pub struct ManualRunner {
    options: RunnerOptions,
    ledger: JobLedger,
}

impl ManualRunner {
    /// Create a new manual runner.
    #[must_use]
    pub fn new(options: RunnerOptions) -> Self {
        Self {
            options,
            ledger: JobLedger::new(),
        }
    }

    /// Create a runner with an existing ledger.
    #[must_use]
    pub fn with_ledger(options: RunnerOptions, ledger: JobLedger) -> Self {
        Self { options, ledger }
    }

    /// Get the runner options.
    #[must_use]
    pub fn options(&self) -> &RunnerOptions {
        &self.options
    }

    /// The database path jobs on this runner open: the explicit database
    /// path, else `<workspace>/.ee/ee.db`, else `None` when neither is set.
    #[must_use]
    pub fn database_path(&self) -> Option<PathBuf> {
        self.resolve_database_path()
    }

    /// Get the job ledger.
    #[must_use]
    pub fn ledger(&self) -> &JobLedger {
        &self.ledger
    }

    /// Get a mutable reference to the ledger.
    pub fn ledger_mut(&mut self) -> &mut JobLedger {
        &mut self.ledger
    }

    fn cancellation_requested(&self) -> bool {
        self.options
            .cancellation_flag
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
            || self
                .options
                .cancellation_cx
                .as_ref()
                .is_some_and(Cx::is_cancel_requested)
    }

    fn index_admission_cancellation_reason(&self) -> Option<CancelReason> {
        if let Some(parent) = &self.options.cancellation_cx {
            if parent.checkpoint().is_err() || parent.is_cancel_requested() {
                return Some(parent.cancel_reason().unwrap_or_else(|| {
                    crate::core::outcome::attributed_cancel_reason(
                        parent,
                        asupersync::CancelKind::ParentCancelled,
                        "maintenance parent cancelled without a recorded reason",
                    )
                }));
            }
        }
        None
    }

    fn index_operation_control(
        &self,
        budget: &JobBudgetState,
        default_timeout: Duration,
    ) -> crate::core::index::IndexOperationControl {
        let consumed = budget
            .consumption
            .get(&ResourceType::TimeMs)
            .map_or(0, |resource| resource.consumed);
        let timeout = budget
            .budgets
            .iter()
            .filter(|limit| {
                limit.resource == ResourceType::TimeMs
                    && limit.on_exceed == BudgetExceedAction::Cancel
            })
            .map(|limit| Duration::from_millis(limit.limit.saturating_sub(consumed)))
            .min()
            .unwrap_or(default_timeout)
            .min(default_timeout);
        crate::core::index::IndexOperationControl::new(
            timeout,
            self.options.cancellation_flag.clone(),
            self.options.cancellation_cx.clone(),
        )
    }

    /// Schedule a job for execution.
    pub fn schedule(
        &mut self,
        job_type: JobType,
        priority: JobPriority,
        context: Option<String>,
    ) -> String {
        let timestamp = chrono::Utc::now().to_rfc3339();
        create_job(&mut self.ledger, job_type, priority, timestamp, context)
    }

    /// Explicit limits replace configured limits, which replace per-job defaults.
    /// Keep `add_budget` additive for callers that need several independent
    /// constraints, such as a soft warning followed by a hard time limit.
    fn create_run_budget(
        &self,
        job_id: &str,
        job_type: JobType,
        now: &str,
    ) -> Result<JobBudgetState, crate::core::config_surface::ConfigSurfaceError> {
        let time_limit_ms = match self.options.time_limit_ms {
            Some(limit) => Some(limit),
            None => self
                .options
                .workspace_path
                .as_deref()
                .map(crate::core::config_surface::resolve_job_budget_ms)
                .transpose()?
                .flatten(),
        };
        let mut budget = create_job_budget(job_id, job_type, now);
        budget.budgets.retain(|limit| match limit.resource {
            ResourceType::TimeMs => time_limit_ms.is_none(),
            ResourceType::Items => self.options.item_limit.is_none(),
            _ => true,
        });
        if let Some(time_limit) = time_limit_ms {
            budget.add_budget(ResourceBudget::time_limit_ms(time_limit));
        }
        if let Some(item_limit) = self.options.item_limit {
            budget.add_budget(ResourceBudget::item_limit(item_limit));
        }
        Ok(budget)
    }

    /// Run a single job by ID.
    pub fn run_job(&mut self, job_id: &str, now: &str) -> Option<JobRunResult> {
        let cancellation_requested = self.cancellation_requested();
        let job = self.ledger.get_job_mut(job_id)?;
        let job_type = job.job_type;

        if job.status.is_terminal() {
            return Some(JobRunResult {
                job_id: job_id.to_owned(),
                job_type,
                outcome: RunOutcome::Skipped,
                duration_ms: 0,
                items_processed: None,
                error: Some("Job already completed".to_owned()),
                budget_summary: None,
                details: None,
                dry_run: self.options.dry_run,
            });
        }
        // A real index/import parent reason reaches the executor's typed gate
        // before store validation. A flag alone has no runtime attribution at
        // admission, so preserve its existing generic shutdown report.
        if cancellation_requested
            && !(matches!(
                job_type,
                JobType::IndexRebuild | JobType::IndexCoalesce | JobType::CassImport
            ) && self
                .options
                .cancellation_cx
                .as_ref()
                .is_some_and(|parent| parent.checkpoint().is_err() || parent.is_cancel_requested()))
        {
            job.start(now);
            let completion_time = chrono::Utc::now().to_rfc3339();
            job.cancel(&completion_time);
            return Some(JobRunResult {
                job_id: job_id.to_owned(),
                job_type,
                outcome: RunOutcome::Cancelled,
                duration_ms: job.duration_ms.unwrap_or(0),
                items_processed: Some(0),
                error: Some("Daemon shutdown requested before maintenance job".to_owned()),
                budget_summary: None,
                details: Some(json!({
                    "schema": "ee.steward.job_cancelled.v1",
                    "jobType": job_type.as_str(),
                    "reason": "daemon_shutdown",
                    "durableMutation": false,
                })),
                dry_run: self.options.dry_run,
            });
        }

        job.start(now);

        let mut budget = match self.create_run_budget(job_id, job_type, now) {
            Ok(budget) => budget,
            Err(error) => {
                let message = error.to_string();
                let completion_time = chrono::Utc::now().to_rfc3339();
                let job = self.ledger.get_job_mut(job_id)?;
                job.fail(&completion_time, &message);
                return Some(JobRunResult {
                    job_id: job_id.to_owned(),
                    job_type,
                    outcome: RunOutcome::Failed,
                    duration_ms: job.duration_ms.unwrap_or(0),
                    items_processed: Some(0),
                    error: Some(message),
                    budget_summary: None,
                    details: None,
                    dry_run: self.options.dry_run,
                });
            }
        };

        let work_started = Instant::now();
        let (outcome, items, error, details) = self.execute_job_work(job_type, &mut budget);
        // Every handler contributes truthful wall-clock usage, including jobs
        // with only coarse checkpoints. A completed atomic write keeps its
        // successful outcome even if its summary records a budget overrun.
        budget.record_elapsed(work_started.elapsed());

        let completion_time = chrono::Utc::now().to_rfc3339();
        let job = self.ledger.get_job_mut(job_id)?;

        match outcome {
            RunOutcome::Success => job.complete(&completion_time, items),
            RunOutcome::Failed => job.fail(
                &completion_time,
                error.as_deref().unwrap_or("unknown error"),
            ),
            RunOutcome::Cancelled => job.cancel(&completion_time),
            RunOutcome::Skipped => {
                job.skip(&completion_time, error.as_deref().unwrap_or("skipped"))
            }
            RunOutcome::TimedOut => job.fail(&completion_time, "timed out"),
        }
        let duration_ms = job.duration_ms.unwrap_or(0);

        // ADR 0065 §3: re-warm the primer cache after maintenance that
        // mutates memory state, so the next session start is a cache hit.
        if outcome == RunOutcome::Success
            && matches!(job_type, JobType::DecaySweep | JobType::CurationReview)
        {
            self.schedule(
                JobType::PrimerRefresh,
                JobPriority::Low,
                Some(format!("chained after {}", job_type.as_str())),
            );
        }
        if outcome == RunOutcome::Success && job_type == JobType::DecaySweep {
            self.schedule(
                JobType::MemoryDebtSnapshot,
                JobPriority::Low,
                Some(format!("chained after {}", job_type.as_str())),
            );
        }

        Some(JobRunResult {
            job_id: job_id.to_owned(),
            job_type,
            outcome,
            duration_ms,
            items_processed: items,
            error,
            budget_summary: Some(budget.summary()),
            details,
            dry_run: self.options.dry_run,
        })
    }

    fn execute_job_work(
        &mut self,
        job_type: JobType,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        if matches!(job_type, JobType::IndexRebuild | JobType::IndexCoalesce) {
            if let Some(reason) = self.index_admission_cancellation_reason() {
                let control =
                    crate::core::index::IndexOperationControl::new(Duration::ZERO, None, None);
                return steward_index_cancelled(
                    job_type,
                    reason,
                    self.options.dry_run,
                    &control,
                    "admission",
                );
            }
        }
        if job_type != JobType::CassImport && self.cancellation_requested() {
            return (
                RunOutcome::Cancelled,
                Some(0),
                Some("Daemon shutdown requested before maintenance job".to_owned()),
                Some(json!({
                    "schema": "ee.steward.job_cancelled.v1",
                    "jobType": job_type.as_str(),
                    "reason": "daemon_shutdown",
                    "durableMutation": false,
                })),
            );
        }
        match job_type {
            JobType::IndexRebuild => self.execute_index_rebuild(budget),
            JobType::IndexCoalesce => self.execute_index_coalesce(budget),
            JobType::CassImport => self.execute_cass_import(budget),
            JobType::DecaySweep => self.execute_decay_sweep(budget),
            JobType::MemoryDebtSnapshot => self.execute_memory_debt_snapshot(budget),
            JobType::ConsolidationPass => self.execute_consolidation_pass(budget),
            JobType::CurationReview => self.execute_curation_review(budget),
            JobType::QuarantineSweep => self.execute_quarantine_sweep(budget),
            JobType::EvidenceRescreen => self.execute_evidence_rescreen(budget),
            JobType::HealthCheck => self.execute_health_check(budget),
            JobType::CachePruning => self.execute_cache_pruning(budget),
            JobType::GraphSnapshotPrune => self.execute_graph_snapshot_prune(budget),
            JobType::StorageCompact => self.execute_storage_compact(budget),
            JobType::LinkPredictionRefresh => self.execute_graph_centrality_refresh(budget),
            JobType::CentralityRefresh => self.execute_graph_centrality_refresh(budget),
            JobType::IntegrityCheck => self.execute_integrity_check(budget),
            JobType::BackupExport => self.execute_backup_export(budget),
            JobType::GarbageCollection => self.execute_garbage_collection(budget),
            JobType::PrimerRefresh => self.execute_primer_refresh(budget),
            JobType::JournalDistill => self.execute_journal_distill(budget),
            JobType::JournalRetention => self.execute_journal_retention(budget),
            JobType::FreshnessSweep => self.execute_freshness_sweep(budget),
            JobType::RetrievalAffinityRefresh => self.execute_retrieval_affinity_refresh(budget),
            JobType::TeamSteward => self.execute_team_steward(budget),
            JobType::SpecPack => self.execute_spec_pack(budget),
            JobType::Custom => self.execute_custom_job(),
        }
    }

    fn execute_index_rebuild(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let Some(database_path) = self.resolve_database_path() else {
            let message = "Index rebuild requires a database path or workspace path with .ee/ee.db"
                .to_owned();
            return steward_job_failure(
                "ee.steward.index_rebuild.error.v1",
                "index_rebuild_database_unresolved",
                message,
                self.options.dry_run,
                None,
                "ee init --workspace .",
            );
        };
        if !database_path.exists() {
            let message = format!(
                "Index rebuild database does not exist: {}",
                database_path.display()
            );
            return steward_job_failure(
                "ee.steward.index_rebuild.error.v1",
                "index_rebuild_database_missing",
                message,
                self.options.dry_run,
                Some(&database_path),
                "ee init --workspace .",
            );
        }

        let started = Instant::now();
        let workspace_path = self.normalized_workspace_path();
        let rebuild_request = crate::core::index::pending_index_rebuild_request(&workspace_path);
        let mut preflight_options = crate::core::index::IndexRebuildOptions {
            workspace_path: workspace_path.clone(),
            database_path: Some(database_path.clone()),
            index_dir: self.options.index_dir.clone(),
            dry_run: true,
        };
        let preflight_control =
            self.index_operation_control(budget, crate::core::index::index_rebuild_timeout());
        let preflight_result =
            crate::core::index::rebuild_index_controlled(&preflight_options, &preflight_control);
        let preflight_elapsed_ms = millis_to_u64(started.elapsed());
        budget.record(ResourceType::TimeMs, preflight_elapsed_ms);
        let preflight = match preflight_result {
            Ok(report) => report,
            Err(crate::core::index::IndexRebuildError::Cancelled(reason)) => {
                return steward_index_cancelled(
                    JobType::IndexRebuild,
                    reason,
                    self.options.dry_run,
                    &preflight_control,
                    "preflight",
                );
            }
            Err(error) => {
                let message = format!("Index rebuild preflight failed: {error}");
                return steward_job_failure(
                    "ee.steward.index_rebuild.error.v1",
                    "index_rebuild_preflight_failed",
                    message,
                    true,
                    Some(&database_path),
                    "ee doctor --json",
                );
            }
        };

        let planned_documents = u64::from(preflight.documents_total);
        budget.record(ResourceType::Items, planned_documents);

        if budget_cancels_before_mutation(budget) {
            let timed_out = budget_times_out_before_mutation(budget);
            return (
                if timed_out {
                    RunOutcome::TimedOut
                } else {
                    RunOutcome::Cancelled
                },
                Some(planned_documents),
                Some(
                    if timed_out {
                        "Timed out before durable index rebuild"
                    } else {
                        "Budget exceeded before durable index rebuild"
                    }
                    .to_owned(),
                ),
                Some(index_rebuild_job_details(
                    &database_path,
                    &preflight,
                    None,
                    self.options.dry_run,
                    false,
                )),
            );
        }

        if self.options.dry_run {
            return (
                RunOutcome::Success,
                Some(planned_documents),
                None,
                Some(index_rebuild_job_details(
                    &database_path,
                    &preflight,
                    None,
                    true,
                    false,
                )),
            );
        }

        preflight_options.dry_run = false;
        let processing_started_ms = millis_to_u64(started.elapsed());
        budget.record(
            ResourceType::TimeMs,
            processing_started_ms.saturating_sub(preflight_elapsed_ms),
        );
        let control =
            self.index_operation_control(budget, crate::core::index::index_rebuild_timeout());
        let processed = crate::core::index::rebuild_index_controlled(&preflight_options, &control);
        budget.record(
            ResourceType::TimeMs,
            millis_to_u64(started.elapsed()).saturating_sub(processing_started_ms),
        );
        let report = match processed {
            Ok(report) => report,
            Err(crate::core::index::IndexRebuildError::Cancelled(reason)) => {
                return steward_index_cancelled(
                    JobType::IndexRebuild,
                    reason,
                    false,
                    &control,
                    "processing",
                );
            }
            Err(error) => {
                let message = format!("Index rebuild failed: {error}");
                return steward_job_failure(
                    "ee.steward.index_rebuild.error.v1",
                    "index_rebuild_failed",
                    message,
                    false,
                    Some(&database_path),
                    "ee index rebuild --workspace . --json",
                );
            }
        };
        let durable_mutation = matches!(
            report.status,
            crate::core::index::IndexRebuildStatus::Success
        );
        // Close the auto-rebuild loop: a pending request recorded by the
        // context lexical-fallback path is satisfied only by a rebuild that
        // actually published (bd-auto-index-rebuild-on-fallback-x35vi). A
        // failed or empty rebuild deliberately leaves the request pending so
        // the next tick retries and `requestCount` keeps accumulating as
        // evidence. Marking never fails the job — the rebuild itself is the
        // durable outcome, and a state-dir problem must not turn a successful
        // rebuild into a reported failure. The marker carries no store/index
        // identity, so publishing an explicitly selected alternate destination
        // must not acknowledge the default workspace's outstanding repair.
        // A request recorded during this operation belongs to a later attempt;
        // acknowledge only the exact request observed before source capture.
        if durable_mutation
            && rebuilt_default_workspace_index(&workspace_path, &database_path, &report.index_dir)
            && let Some(request) = rebuild_request.as_ref()
        {
            if let Err(reason) = crate::core::index::mark_index_rebuild_request_satisfied_matching(
                &workspace_path,
                &chrono::Utc::now().to_rfc3339(),
                Some(request),
            ) {
                tracing::debug!(
                    target: "ee::steward::index_rebuild",
                    reason = %reason,
                    "index rebuild could not mark its pending request satisfied"
                );
            }
        }
        let outcome = if matches!(
            report.status,
            crate::core::index::IndexRebuildStatus::Success
                | crate::core::index::IndexRebuildStatus::NoDocuments
        ) {
            RunOutcome::Success
        } else {
            RunOutcome::Failed
        };
        let error = if outcome == RunOutcome::Failed {
            Some(format!(
                "Index rebuild ended with status {}",
                report.status.as_str()
            ))
        } else {
            None
        };

        (
            outcome,
            Some(u64::from(report.documents_total)),
            error,
            Some(index_rebuild_job_details(
                &database_path,
                &preflight,
                Some(&report),
                false,
                durable_mutation,
            )),
        )
    }

    fn execute_index_coalesce(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let Some(database_path) = self.resolve_database_path() else {
            let message =
                "Index coalesce requires a database path or workspace path with .ee/ee.db"
                    .to_owned();
            return steward_job_failure(
                "ee.steward.index_coalesce.error.v1",
                "index_coalesce_database_unresolved",
                message,
                self.options.dry_run,
                None,
                "ee init --workspace .",
            );
        };
        if !database_path.exists() {
            let message = format!(
                "Index coalesce database does not exist: {}",
                database_path.display()
            );
            return steward_job_failure(
                "ee.steward.index_coalesce.error.v1",
                "index_coalesce_database_missing",
                message,
                self.options.dry_run,
                Some(&database_path),
                "ee init --workspace .",
            );
        }

        let started = Instant::now();
        let workspace_path = self.normalized_workspace_path();
        let job_limit = match self
            .options
            .item_limit
            .or_else(|| budget.remaining(ResourceType::Items))
        {
            Some(limit) => match u32::try_from(limit) {
                Ok(limit) => Some(limit),
                Err(_) => {
                    let message = "Index coalesce job limit exceeds u32".to_owned();
                    return steward_job_failure(
                        "ee.steward.index_coalesce.error.v1",
                        "index_coalesce_job_limit_too_large",
                        message,
                        self.options.dry_run,
                        Some(&database_path),
                        "Use a smaller --item-limit.",
                    );
                }
            },
            None => None,
        };
        let mut options = crate::core::index::IndexProcessingOptions {
            workspace_path,
            database_path: Some(database_path.clone()),
            index_dir: self.options.index_dir.clone(),
            dry_run: true,
            job_limit,
        };
        let preflight_control = self.index_operation_control(budget, Duration::from_secs(300));
        let preflight_result = crate::core::index::process_index_jobs_coalesced_controlled(
            &options,
            &preflight_control,
        );
        let preflight_elapsed_ms = millis_to_u64(started.elapsed());
        budget.record(ResourceType::TimeMs, preflight_elapsed_ms);
        let preflight = match preflight_result {
            Ok(report) => report,
            Err(crate::core::index::IndexRebuildError::Cancelled(reason)) => {
                return steward_index_cancelled(
                    JobType::IndexCoalesce,
                    reason,
                    self.options.dry_run,
                    &preflight_control,
                    "preflight",
                );
            }
            Err(error) => {
                let message = format!("Index coalesce preflight failed: {error}");
                return steward_job_failure(
                    "ee.steward.index_coalesce.error.v1",
                    "index_coalesce_preflight_failed",
                    message,
                    true,
                    Some(&database_path),
                    "ee doctor --json",
                );
            }
        };

        budget.record(ResourceType::Items, u64::from(preflight.pending_jobs));

        if budget_cancels_before_mutation(budget) {
            let timed_out = budget_times_out_before_mutation(budget);
            return (
                if timed_out {
                    RunOutcome::TimedOut
                } else {
                    RunOutcome::Cancelled
                },
                Some(u64::from(preflight.pending_jobs)),
                Some(
                    if timed_out {
                        "Timed out before durable index job processing"
                    } else {
                        "Budget exceeded before durable index job processing"
                    }
                    .to_owned(),
                ),
                Some(index_coalesce_job_details(
                    &preflight,
                    None,
                    self.options.dry_run,
                    false,
                )),
            );
        }

        if self.options.dry_run {
            return (
                RunOutcome::Success,
                Some(u64::from(preflight.pending_jobs)),
                None,
                Some(index_coalesce_job_details(&preflight, None, true, false)),
            );
        }

        let qos_decision = qos_throttle_decision_for_steward_job(
            &self.normalized_workspace_path(),
            JobType::IndexCoalesce,
            budget,
            preflight.pending_jobs,
            crate::core::qos::QosThrottleCheckpoint::BeforeExpensivePhase,
            false,
            current_epoch_millis(),
        );
        if let Some(adjusted) = qos_decision.adjusted_item_budget {
            options.job_limit = Some(adjusted);
        }

        options.dry_run = false;
        let processing_started_ms = millis_to_u64(started.elapsed());
        budget.record(
            ResourceType::TimeMs,
            processing_started_ms.saturating_sub(preflight_elapsed_ms),
        );
        let control = self.index_operation_control(budget, Duration::from_secs(300));
        let processed =
            crate::core::index::process_index_jobs_coalesced_controlled(&options, &control);
        budget.record(
            ResourceType::TimeMs,
            millis_to_u64(started.elapsed()).saturating_sub(processing_started_ms),
        );
        let report = match processed {
            Ok(report) => report,
            Err(crate::core::index::IndexRebuildError::Cancelled(reason)) => {
                return steward_index_cancelled(
                    JobType::IndexCoalesce,
                    reason,
                    false,
                    &control,
                    "processing",
                );
            }
            Err(error) => {
                let message = format!("Index coalesce failed: {error}");
                let repair = if self.options.database_path.is_some()
                    || self.options.index_dir.is_some()
                {
                    let quote = |path: &Path| {
                        format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"))
                    };
                    format!(
                        "ee job run index_coalesce --workspace {} --database {} --index-dir {} --json",
                        quote(&options.workspace_path),
                        quote(&preflight.database_path),
                        quote(&preflight.index_dir),
                    )
                } else {
                    INDEX_COALESCE_REPAIR_COMMAND.to_owned()
                };
                let mut failure = steward_job_failure(
                    "ee.steward.index_coalesce.error.v1",
                    "index_coalesce_failed",
                    message,
                    false,
                    Some(&database_path),
                    &repair,
                );
                if let Some(details) = failure.3.as_mut() {
                    details["durableMutation"] = json!(control.queued_jobs_changed());
                    details["queuedJobsChanged"] = json!(control.queued_jobs_changed());
                    details["indexPublished"] = json!(false);
                }
                return failure;
            }
        };
        let outcome = if matches!(
            report.status,
            crate::core::index::IndexProcessingStatus::Success
                | crate::core::index::IndexProcessingStatus::NoPendingJobs
        ) {
            RunOutcome::Success
        } else {
            RunOutcome::Failed
        };
        let error = if outcome == RunOutcome::Failed {
            Some(format!(
                "Index coalesce ended with status {}",
                report.status.as_str()
            ))
        } else {
            None
        };

        (
            outcome,
            Some(u64::from(report.processed_jobs)),
            error,
            Some(with_qos_throttle_detail(
                index_coalesce_job_details(
                    &preflight,
                    Some(&report),
                    false,
                    report.durable_mutation() || control.queued_jobs_changed(),
                ),
                &qos_decision,
            )),
        )
    }

    /// Re-warm the primer cache (ADR 0065 §3) so the next session start is
    /// a byte-identical cache hit. Bounded: warms the default budget for
    /// both formats; honors dry-run by skipping (the job is purely a cache
    /// write). Failures degrade to a failed job, never a panic.
    fn execute_retrieval_affinity_refresh(
        &self,
        _budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        if self.options.dry_run {
            return (
                RunOutcome::Skipped,
                None,
                Some(
                    "retrieval-affinity refresh writes accumulation rows; skipped in dry-run"
                        .to_owned(),
                ),
                Some(json!({
                    "schema": "ee.steward.retrieval_affinity_refresh.v1",
                    "status": "skipped_dry_run",
                })),
            );
        }
        let Some(database_path) = self.resolve_database_path() else {
            return (
                RunOutcome::Failed,
                None,
                Some("Retrieval-affinity refresh requires a database path or workspace path with .ee/ee.db".to_owned()),
                None,
            );
        };
        if !database_path.exists() {
            return (
                RunOutcome::Failed,
                None,
                Some(format!(
                    "Retrieval-affinity refresh database does not exist: {}",
                    database_path.display()
                )),
                None,
            );
        }
        let connection = match DbConnection::open_file(&database_path) {
            Ok(connection) => connection,
            Err(error) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(format!("Failed to open affinity database: {error}")),
                    None,
                );
            }
        };
        if let Err(error) = connection.migrate() {
            return (
                RunOutcome::Failed,
                None,
                Some(format!("Retrieval-affinity migration failed: {error}")),
                None,
            );
        }
        let workspace_path = self.normalized_workspace_path();
        let requested = crate::core::workspace::stable_workspace_id(&workspace_path);
        let workspace_id = match crate::core::workspace::select_existing_workspace_row(
            &connection,
            &requested,
            &[workspace_path.as_path()],
        ) {
            Ok(Some(workspace)) => workspace.id,
            Ok(None) => {
                return (
                    RunOutcome::Skipped,
                    None,
                    Some("workspace is not registered; nothing to accumulate".to_owned()),
                    None,
                );
            }
            Err(error) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(format!(
                        "Affinity workspace lookup failed: {}",
                        error.message()
                    )),
                    None,
                );
            }
        };
        let now = Utc::now().to_rfc3339();
        let accumulation = match crate::core::retrieval_affinity::accumulate_retrieval_affinity(
            &connection,
            &workspace_id,
            &now,
        ) {
            Ok(report) => report,
            Err(message) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(format!("Affinity accumulation failed: {message}")),
                    None,
                );
            }
        };
        let materialization =
            match crate::core::retrieval_affinity::materialize_retrieval_affinity_snapshot(
                &connection,
                &workspace_id,
                0,
                crate::core::retrieval_affinity::AFFINITY_HALF_LIFE_DAYS_DEFAULT,
            ) {
                Ok(outcome) => outcome,
                Err(message) => {
                    return (
                        RunOutcome::Failed,
                        None,
                        Some(format!("Affinity materialization failed: {message}")),
                        None,
                    );
                }
            };
        let consumed = accumulation.pack_records_consumed + accumulation.search_rows_consumed;
        let details = match &materialization {
            crate::core::retrieval_affinity::AffinityMaterialization::Cold => json!({
                "schema": "ee.steward.retrieval_affinity_refresh.v1",
                "status": "cold",
                "degradedCode": crate::core::retrieval_affinity::RETRIEVAL_AFFINITY_COLD_CODE,
                "packRecordsConsumed": accumulation.pack_records_consumed,
                "searchRowsConsumed": accumulation.search_rows_consumed,
                "pairsUpdated": accumulation.pairs_updated,
                "morePending": accumulation.more_pending,
            }),
            crate::core::retrieval_affinity::AffinityMaterialization::Persisted {
                snapshot_id,
                snapshot_version,
                node_count,
                edge_count,
                content_hash,
            } => json!({
                "schema": "ee.steward.retrieval_affinity_refresh.v1",
                "status": "refreshed",
                "snapshotId": snapshot_id,
                "snapshotVersion": snapshot_version,
                "nodeCount": node_count,
                "edgeCount": edge_count,
                "contentHash": content_hash,
                "packRecordsConsumed": accumulation.pack_records_consumed,
                "searchRowsConsumed": accumulation.search_rows_consumed,
                "pairsUpdated": accumulation.pairs_updated,
                "morePending": accumulation.more_pending,
            }),
        };
        (RunOutcome::Success, Some(consumed), None, Some(details))
    }

    fn execute_primer_refresh(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        if self.options.dry_run {
            return (
                RunOutcome::Skipped,
                None,
                Some("primer refresh is a cache write; skipped in dry-run".to_owned()),
                Some(json!({
                    "schema": "ee.steward.primer_refresh.v1",
                    "status": "skipped_dry_run",
                })),
            );
        }
        let Some(database_path) = self.resolve_database_path() else {
            let message =
                "Primer refresh requires a database path or workspace path with .ee/ee.db"
                    .to_owned();
            return (RunOutcome::Failed, None, Some(message), None);
        };
        if !database_path.exists() {
            let message = format!(
                "Primer refresh database does not exist: {}",
                database_path.display()
            );
            return (RunOutcome::Failed, None, Some(message), None);
        }
        let connection = match DbConnection::open_file(&database_path) {
            Ok(connection) => connection,
            Err(error) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(format!("Failed to open primer database: {error}")),
                    None,
                );
            }
        };
        if let Err(error) = connection.migrate() {
            return (
                RunOutcome::Failed,
                None,
                Some(format!("Primer refresh migration failed: {error}")),
                None,
            );
        }
        let workspace_path = self.normalized_workspace_path();
        let requested = crate::core::workspace::stable_workspace_id(&workspace_path);
        let workspace_id = match crate::core::workspace::select_existing_workspace_row(
            &connection,
            &requested,
            &[workspace_path.as_path()],
        ) {
            Ok(Some(workspace)) => workspace.id,
            Ok(None) => {
                return (
                    RunOutcome::Skipped,
                    None,
                    Some("workspace is not registered; nothing to warm".to_owned()),
                    None,
                );
            }
            Err(error) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(format!(
                        "Primer refresh workspace lookup failed: {}",
                        error.message()
                    )),
                    None,
                );
            }
        };
        let mut warmed: u64 = 0;
        for format in [
            crate::core::primer::PrimerFormat::Markdown,
            crate::core::primer::PrimerFormat::Json,
        ] {
            if budget.should_cancel() {
                return (
                    RunOutcome::Cancelled,
                    Some(warmed),
                    Some("primer refresh cancelled by job budget".to_owned()),
                    None,
                );
            }
            let settings =
                crate::core::primer::primer_settings_from_workspace(&workspace_path, format, None);
            match crate::core::primer::run_primer(&connection, &workspace_id, &settings, true) {
                Ok(_) => warmed += 1,
                Err(error) => {
                    return (
                        RunOutcome::Failed,
                        Some(warmed),
                        Some(format!("Primer refresh assembly failed: {error}")),
                        None,
                    );
                }
            }
        }
        (
            RunOutcome::Success,
            Some(warmed),
            None,
            Some(json!({
                "schema": "ee.steward.primer_refresh.v1",
                "status": "warmed",
                "formatsWarmed": warmed,
            })),
        )
    }

    /// Bounded journal distillation (ADR 0062 §6 / bd-1pi9m.3): the same
    /// deterministic pipeline as `ee journal distill`, run under the job
    /// ledger and budget. A read-only preview pass records consumption
    /// first; the durable apply phase only runs when the budget allows
    /// it, and the job respects `[journal] enabled` exactly like the CLI.
    fn execute_journal_distill(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let Some(database_path) = self.resolve_database_path() else {
            let message =
                "Journal distill requires a database path or workspace path with .ee/ee.db"
                    .to_owned();
            return (RunOutcome::Failed, None, Some(message), None);
        };
        if !database_path.exists() {
            let message = format!(
                "Journal distill database does not exist: {}",
                database_path.display()
            );
            return (RunOutcome::Failed, None, Some(message), None);
        }
        let workspace_path = self.normalized_workspace_path();
        if !crate::core::journal::journal_capture_enabled(&workspace_path) {
            return (
                RunOutcome::Skipped,
                None,
                Some(
                    "journal capture is disabled by config ([journal] enabled = false)".to_owned(),
                ),
                Some(json!({
                    "schema": "ee.steward.journal_distill.v1",
                    "status": "skipped_journal_disabled",
                })),
            );
        }

        let started = Instant::now();
        let distill_options = |apply: bool| crate::core::journal::JournalDistillOptions {
            workspace_path: workspace_path.as_path(),
            database_path: Some(database_path.as_path()),
            session_key: None,
            agent_name: None,
            since: None,
            apply,
        };
        let job_details = |report: &crate::core::journal::JournalDistillReport, status: &str| {
            json!({
                "schema": "ee.steward.journal_distill.v1",
                "status": status,
                "scannedCount": report.scanned_count,
                "proposalCount": report.proposals.len(),
                "abstentionCount": report.abstentions.len(),
                "candidateIds": report
                    .applied
                    .as_ref()
                    .map(|applied| applied.candidate_ids.clone())
                    .unwrap_or_default(),
                "auditIds": report
                    .applied
                    .as_ref()
                    .map(|applied| applied.audit_ids.clone())
                    .unwrap_or_default(),
            })
        };

        // Read-only preview pass: scan + draft proposals, record budget
        // consumption, and decide before any durable write (mirrors the
        // index-rebuild preflight pattern).
        let preview = match crate::core::journal::distill_journal_entries(&distill_options(false)) {
            Ok(report) => report,
            Err(error) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(format!("Journal distill preview failed: {error}")),
                    None,
                );
            }
        };
        let scanned = preview.scanned_count as u64;
        budget.record(ResourceType::Items, scanned);
        budget.record(ResourceType::TimeMs, millis_to_u64(started.elapsed()));

        if budget_cancels_before_mutation(budget) {
            return (
                RunOutcome::Cancelled,
                Some(scanned),
                Some("Budget exceeded before durable journal distillation".to_owned()),
                Some(job_details(&preview, "previewed")),
            );
        }
        if self.options.dry_run {
            return (
                RunOutcome::Success,
                Some(scanned),
                None,
                Some(job_details(&preview, "previewed")),
            );
        }

        match crate::core::journal::distill_journal_entries(&distill_options(true)) {
            Ok(report) => (
                RunOutcome::Success,
                Some(report.scanned_count as u64),
                None,
                Some(job_details(&report, "applied")),
            ),
            Err(error) => (
                RunOutcome::Failed,
                Some(scanned),
                Some(format!("Journal distill apply failed: {error}")),
                None,
            ),
        }
    }

    /// Explicit opt-in `[journal].retention_days` enforcement (bd-8ezv3):
    /// tombstones journal entries strictly older than the configured retention
    /// window in one transaction with one `journal.retention.tombstone` audit
    /// row per entry. Never deletes rows, never runs as a background default.
    fn execute_journal_retention(&self, budget: &mut JobBudgetState) -> JobWorkResult {
        let Some(database_path) = self.resolve_database_path() else {
            let message =
                "Journal retention requires a database path or workspace path with .ee/ee.db"
                    .to_owned();
            return steward_job_failure(
                "ee.steward.journal_retention.error.v1",
                "journal_retention_database_unresolved",
                message,
                self.options.dry_run,
                None,
                "ee init --workspace .",
            );
        };
        if !database_path.exists() {
            let message = format!(
                "Journal retention database does not exist: {}",
                database_path.display()
            );
            return steward_job_failure(
                "ee.steward.journal_retention.error.v1",
                "journal_retention_database_missing",
                message,
                self.options.dry_run,
                Some(&database_path),
                "ee init --workspace .",
            );
        }

        let workspace_path = self.normalized_workspace_path();
        let started = Instant::now();
        let scan_limit = budget
            .remaining(ResourceType::Items)
            .and_then(|remaining| usize::try_from(remaining).ok())
            .map(|remaining| remaining.min(crate::core::journal::JOURNAL_RETENTION_DEFAULT_LIMIT))
            .unwrap_or(crate::core::journal::JOURNAL_RETENTION_DEFAULT_LIMIT);
        let as_of = Utc::now();
        let retention_options = |dry_run: bool| crate::core::journal::JournalRetentionOptions {
            workspace_path: workspace_path.as_path(),
            database_path: Some(database_path.as_path()),
            dry_run,
            limit: Some(scan_limit),
            as_of: Some(as_of),
            actor: Some("ee maintenance run journal_retention"),
        };
        let job_details = |report: &crate::core::journal::JournalRetentionReport, status: &str| {
            json!({
                "schema": "ee.steward.journal_retention.v1",
                "status": status,
                "dryRun": report.dry_run,
                "durableMutation": report.tombstoned_count > 0,
                "retentionDays": report.retention_days,
                "cutoff": &report.cutoff,
                "scannedCount": report.scanned_count,
                "eligibleCount": report.eligible_count,
                "tombstonedCount": report.tombstoned_count,
                "skippedUnparseableTimestampCount": report.skipped_unparseable_timestamp_count,
                "eligibleEntryIds": &report.eligible_entry_ids,
                "tombstonedEntryIds": &report.tombstoned_entry_ids,
                "auditIds": &report.audit_ids,
            })
        };

        let preview = match crate::core::journal::run_journal_retention(&retention_options(true)) {
            Ok(report) => report,
            Err(error) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(format!("Journal retention preview failed: {error}")),
                    None,
                );
            }
        };
        let scanned = preview.scanned_count as u64;
        budget.record(ResourceType::Items, scanned);
        budget.record(ResourceType::TimeMs, millis_to_u64(started.elapsed()));

        if budget_cancels_before_mutation(budget) {
            return (
                RunOutcome::Cancelled,
                Some(scanned),
                Some("Budget exceeded before durable journal retention".to_owned()),
                Some(job_details(&preview, "previewed")),
            );
        }
        if self.options.dry_run {
            return (
                RunOutcome::Success,
                Some(scanned),
                None,
                Some(job_details(&preview, "previewed")),
            );
        }

        match crate::core::journal::run_journal_retention(&retention_options(false)) {
            Ok(report) => (
                RunOutcome::Success,
                Some(report.tombstoned_count as u64),
                None,
                Some(job_details(&report, "applied")),
            ),
            Err(error) => (
                RunOutcome::Failed,
                Some(scanned),
                Some(format!("Journal retention apply failed: {error}")),
                None,
            ),
        }
    }

    fn execute_freshness_sweep(&self, budget: &mut JobBudgetState) -> JobWorkResult {
        let Some(database_path) = self.resolve_database_path() else {
            return (
                RunOutcome::Failed,
                None,
                Some("Freshness sweep requires an initialized workspace store.".to_owned()),
                None,
            );
        };
        let workspace_path = self.normalized_workspace_path();
        let started = Instant::now();
        let time_limit = budget.remaining(ResourceType::TimeMs).unwrap_or(30_000);
        let limit = usize::try_from(budget.remaining(ResourceType::Items).unwrap_or(500))
            .unwrap_or(usize::MAX);
        let stop =
            || self.cancellation_requested() || millis_to_u64(started.elapsed()) >= time_limit;
        if limit == 0 || stop() {
            return (
                RunOutcome::Cancelled,
                Some(0),
                Some("Freshness sweep budget exhausted before inspection.".to_owned()),
                Some(json!({"durableMutation": false})),
            );
        }
        let result = crate::core::memory_drift::sweep_memory_freshness(
            &crate::core::memory_drift::FreshnessSweepOptions {
                workspace_path: &workspace_path,
                database_path: &database_path,
                after_memory: self.options.after_memory.as_deref(),
                limit,
                apply: !self.options.dry_run,
                actor: self.options.actor.as_deref(),
            },
            stop,
        );
        budget.record(ResourceType::TimeMs, millis_to_u64(started.elapsed()));
        match result {
            Ok(Some(report)) => {
                let scanned = report["scannedMemoryCount"].as_u64().unwrap_or(0);
                budget.record(ResourceType::Items, scanned);
                (RunOutcome::Success, Some(scanned), None, Some(report))
            }
            Ok(None) => (
                RunOutcome::Cancelled,
                Some(0),
                Some("Freshness sweep cancelled; no transitions committed.".to_owned()),
                Some(json!({"durableMutation": false})),
            ),
            Err(error) => (
                RunOutcome::Failed,
                Some(0),
                Some(error.to_string()),
                Some(json!({"durableMutation": false})),
            ),
        }
    }

    fn execute_decay_sweep(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let Some(database_path) = self.resolve_database_path() else {
            let message =
                "Decay sweep requires a database path or workspace path with .ee/ee.db".to_owned();
            return (
                RunOutcome::Failed,
                None,
                Some(message.clone()),
                Some(json!({
                    "schema": "ee.steward.decay_sweep.error.v1",
                    "code": "decay_sweep_database_unresolved",
                    "severity": "medium",
                    "message": message,
                    "repair": "ee init --workspace .",
                })),
            );
        };

        let started = std::time::Instant::now();
        if !database_path.exists() {
            let message = format!(
                "Decay sweep database does not exist: {}",
                database_path.display()
            );
            return (
                RunOutcome::Failed,
                None,
                Some(message.clone()),
                Some(json!({
                    "schema": "ee.steward.decay_sweep.error.v1",
                    "code": "decay_sweep_database_missing",
                    "severity": "medium",
                    "databasePath": database_path.display().to_string(),
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                    "message": message,
                    "repair": "ee init --workspace .",
                })),
            );
        }

        let connection = match if self.options.dry_run {
            DbConnection::open_schema_only(&database_path)
        } else {
            DbConnection::open_file(&database_path)
        } {
            Ok(connection) => connection,
            Err(error) => {
                let message = format!(
                    "Failed to open maintenance database {}: {error}",
                    database_path.display()
                );
                return (
                    RunOutcome::Failed,
                    None,
                    Some(message.clone()),
                    Some(json!({
                        "schema": "ee.steward.decay_sweep.error.v1",
                        "code": "decay_sweep_database_open_failed",
                        "severity": "high",
                        "databasePath": database_path.display().to_string(),
                        "message": message,
                        "repair": "ee init --workspace .",
                    })),
                );
            }
        };
        if !self.options.dry_run {
            if let Err(error) = connection.migrate() {
                let message = format!("Failed to migrate maintenance database: {error}");
                return (
                    RunOutcome::Failed,
                    None,
                    Some(message.clone()),
                    Some(json!({
                        "schema": "ee.steward.decay_sweep.error.v1",
                        "code": "decay_sweep_migration_failed",
                        "severity": "high",
                        "databasePath": database_path.display().to_string(),
                        "message": message,
                        "repair": "ee doctor --json",
                    })),
                );
            }
        }

        let workspace_id = match self.resolve_workspace_id(&connection) {
            Ok(workspace_id) => workspace_id,
            Err(message) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(message.clone()),
                    Some(json!({
                        "schema": "ee.steward.decay_sweep.error.v1",
                        "code": "decay_sweep_workspace_unresolved",
                        "severity": "medium",
                        "databasePath": database_path.display().to_string(),
                        "message": message,
                        "repair": "ee remember --workspace . --json",
                    })),
                );
            }
        };

        let item_limit = match self.options.item_limit {
            Some(limit) => match u32::try_from(limit) {
                Ok(limit) => Some(limit),
                Err(_) => {
                    let message = "Decay sweep item limit exceeds u32".to_owned();
                    return (
                        RunOutcome::Failed,
                        None,
                        Some(message.clone()),
                        Some(json!({
                            "schema": "ee.steward.decay_sweep.error.v1",
                            "code": "decay_sweep_item_limit_too_large",
                            "severity": "medium",
                            "message": message,
                        })),
                    );
                }
            },
            None => None,
        };

        let mut options = ScoreDecayJobOptions::new(workspace_id);
        options.as_of = self.options.as_of.clone();
        options.item_limit = item_limit;
        options.dry_run = self.options.dry_run;
        options.include_decay_actions = self.options.include_decay_actions;
        options.structural_decay = self.options.structural_decay;
        options.decay_thresholds = self.options.decay_settings.thresholds;
        options.decay_half_lives = self.options.decay_settings.half_lives;
        if let Some(workspace_path) = self.options.workspace_path.as_deref() {
            options.structural_decay_policy =
                crate::core::curate::workspace_structural_decay_policy(workspace_path);
        }
        options.actor = self
            .options
            .actor
            .clone()
            .or_else(|| Some("ee-steward".to_owned()));
        options.cancellation_flag = self.options.cancellation_flag.clone();
        options.cancellation_cx = self.options.cancellation_cx.clone();

        let mut preflight_options = options.clone();
        preflight_options.dry_run = true;
        let preflight_report = match run_score_decay_job(&connection, &preflight_options) {
            Ok(report) => report,
            Err(message) if score_decay_was_cancelled(&message) => {
                return (
                    RunOutcome::Cancelled,
                    Some(0),
                    Some(message.clone()),
                    Some(json!({
                        "schema": "ee.steward.decay_sweep.cancelled.v1",
                        "jobType": JobType::DecaySweep.as_str(),
                        "reason": "daemon_shutdown",
                        "durableMutation": false,
                        "message": message,
                    })),
                );
            }
            Err(message) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(message.clone()),
                    Some(json!({
                        "schema": "ee.steward.decay_sweep.error.v1",
                        "code": "decay_sweep_handler_failed",
                        "severity": "high",
                        "message": message,
                    })),
                );
            }
        };
        if self.cancellation_requested() {
            return (
                RunOutcome::Cancelled,
                Some(usize_to_u64(preflight_report.scanned_count)),
                Some("Daemon shutdown requested before durable decay mutations".to_owned()),
                Some(preflight_report.data_json()),
            );
        }

        let scanned_count = usize_to_u64(preflight_report.scanned_count);
        budget.record(ResourceType::Items, scanned_count);
        let preflight_elapsed_ms = millis_to_u64(started.elapsed());
        budget.record(ResourceType::TimeMs, preflight_elapsed_ms);

        if budget_times_out_before_mutation(budget) {
            return (
                RunOutcome::TimedOut,
                Some(scanned_count),
                Some("Timed out before durable decay mutations".to_owned()),
                Some(preflight_report.data_json()),
            );
        }

        if budget_cancels_before_mutation(budget) {
            return (
                RunOutcome::Cancelled,
                Some(scanned_count),
                Some("Budget exceeded before durable decay mutations".to_owned()),
                Some(preflight_report.data_json()),
            );
        }

        if options.dry_run {
            return (
                RunOutcome::Success,
                Some(scanned_count),
                None,
                Some(preflight_report.data_json()),
            );
        }
        if self.cancellation_requested() {
            return (
                RunOutcome::Cancelled,
                Some(scanned_count),
                Some("Daemon shutdown requested before durable decay mutations".to_owned()),
                Some(preflight_report.data_json()),
            );
        }

        let report = match run_score_decay_job(&connection, &options) {
            Ok(report) => report,
            Err(message) if score_decay_was_cancelled(&message) => {
                return (
                    RunOutcome::Cancelled,
                    Some(scanned_count),
                    Some(message.clone()),
                    Some(json!({
                        "schema": "ee.steward.decay_sweep.cancelled.v1",
                        "jobType": JobType::DecaySweep.as_str(),
                        "reason": "daemon_shutdown",
                        "durableMutation": true,
                        "message": message,
                    })),
                );
            }
            Err(message) => {
                return (
                    RunOutcome::Failed,
                    None,
                    Some(message.clone()),
                    Some(json!({
                        "schema": "ee.steward.decay_sweep.error.v1",
                        "code": "decay_sweep_handler_failed",
                        "severity": "high",
                        "message": message,
                    })),
                );
            }
        };
        let total_elapsed_ms = millis_to_u64(started.elapsed());
        budget.record(
            ResourceType::TimeMs,
            total_elapsed_ms.saturating_sub(preflight_elapsed_ms),
        );

        (
            RunOutcome::Success,
            Some(scanned_count),
            None,
            Some(report.data_json()),
        )
    }

    fn execute_memory_debt_snapshot(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let Some(database_path) = self.resolve_database_path() else {
            let message =
                "Memory debt snapshot requires a database path or workspace path with .ee/ee.db"
                    .to_owned();
            return (
                RunOutcome::Failed,
                None,
                Some(message.clone()),
                Some(json!({
                    "schema": "ee.steward.memory_debt_snapshot.error.v1",
                    "code": "memory_debt_snapshot_database_unresolved",
                    "severity": "medium",
                    "message": message,
                    "repair": "ee init --workspace .",
                })),
            );
        };
        if !database_path.exists() {
            let message = format!(
                "Memory debt snapshot database does not exist: {}",
                database_path.display()
            );
            return (
                RunOutcome::Failed,
                None,
                Some(message.clone()),
                Some(json!({
                    "schema": "ee.steward.memory_debt_snapshot.error.v1",
                    "code": "memory_debt_snapshot_database_missing",
                    "severity": "medium",
                    "databasePath": database_path.display().to_string(),
                    "message": message,
                    "repair": "ee init --workspace .",
                })),
            );
        }
        let item_limit = match self.options.item_limit {
            Some(limit) => match u32::try_from(limit) {
                Ok(limit) => Some(limit),
                Err(_) => {
                    let message = "Memory debt snapshot item limit exceeds u32".to_owned();
                    return (
                        RunOutcome::Failed,
                        None,
                        Some(message.clone()),
                        Some(json!({
                            "schema": "ee.steward.memory_debt_snapshot.error.v1",
                            "code": "memory_debt_snapshot_item_limit_too_large",
                            "severity": "medium",
                            "message": message,
                        })),
                    );
                }
            },
            None => None,
        };
        if budget.should_cancel() {
            return (
                RunOutcome::Cancelled,
                Some(0),
                Some("memory debt snapshot cancelled by job budget".to_owned()),
                Some(json!({
                    "schema": "ee.steward.memory_debt_snapshot.cancelled.v1",
                    "jobType": JobType::MemoryDebtSnapshot.as_str(),
                    "durableMutation": false,
                })),
            );
        }
        let workspace_path = self.normalized_workspace_path();
        let report = match run_memory_debt_snapshot(&MemoryDebtSnapshotOptions {
            workspace_path: workspace_path.as_path(),
            database_path: Some(database_path.as_path()),
            now_rfc3339: self.options.as_of.as_deref(),
            dry_run: self.options.dry_run,
            limit: item_limit,
        }) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Memory debt snapshot failed: {error}");
                return (
                    RunOutcome::Failed,
                    None,
                    Some(message.clone()),
                    Some(json!({
                        "schema": "ee.steward.memory_debt_snapshot.error.v1",
                        "code": "memory_debt_snapshot_failed",
                        "severity": "high",
                        "message": message,
                        "repair": "ee curate doctor --workspace . --json",
                    })),
                );
            }
        };
        let items = report.item_count as u64;
        budget.record(ResourceType::Items, items);
        (
            RunOutcome::Success,
            Some(items),
            None,
            Some(report.data_json()),
        )
    }

    /// The `[graph.memory]` caps and `EE_GRAPH_MEMORY_*` overrides, as
    /// `ee graph centrality-refresh` applies them. Without a workspace path
    /// only the environment overrides apply.
    fn graph_memory_budget_policy(&self) -> crate::core::graph_memory_budget::MemoryBudgetPolicy {
        use crate::core::graph_memory_budget::{
            MemoryBudgetEnv, MemoryBudgetPolicy, workspace_memory_budget_policy,
        };

        self.options.workspace_path.as_deref().map_or_else(
            || MemoryBudgetPolicy::from_config(&Default::default(), MemoryBudgetEnv::current()),
            workspace_memory_budget_policy,
        )
    }

    fn execute_graph_centrality_refresh(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let Some(database_path) = self.resolve_database_path() else {
            let message = "Graph centrality refresh requires a database path or workspace path with .ee/ee.db".to_owned();
            return graph_centrality_failure(
                "graph_centrality_database_unresolved",
                message,
                self.options.dry_run,
                None,
            );
        };

        if self.options.dry_run && !database_path.exists() {
            let message = format!(
                "Dry-run graph centrality database does not exist: {}",
                database_path.display()
            );
            return graph_centrality_failure(
                "graph_centrality_database_missing",
                message,
                true,
                Some(&database_path),
            );
        }

        let started = Instant::now();
        let connection = match if self.options.dry_run {
            DbConnection::open_schema_only(&database_path)
        } else {
            DbConnection::open_file(&database_path)
        } {
            Ok(connection) => connection,
            Err(error) => {
                let message = format!(
                    "Failed to open graph centrality database {}: {error}",
                    database_path.display()
                );
                return graph_centrality_failure(
                    "graph_centrality_database_open_failed",
                    message,
                    self.options.dry_run,
                    Some(&database_path),
                );
            }
        };

        if !self.options.dry_run {
            if let Err(error) = connection.migrate() {
                let message = format!("Failed to migrate graph centrality database: {error}");
                return graph_centrality_failure(
                    "graph_centrality_migration_failed",
                    message,
                    false,
                    Some(&database_path),
                );
            }
        }

        let workspace_id = match self.resolve_workspace_id(&connection) {
            Ok(workspace_id) => workspace_id,
            Err(message) => {
                return graph_centrality_failure(
                    "graph_centrality_workspace_unresolved",
                    message,
                    self.options.dry_run,
                    Some(&database_path),
                );
            }
        };
        let link_limit = match self.graph_link_limit() {
            Ok(link_limit) => link_limit,
            Err(message) => {
                return graph_centrality_failure(
                    "graph_centrality_link_limit_too_large",
                    message,
                    self.options.dry_run,
                    Some(&database_path),
                );
            }
        };

        let mut refresh_options = crate::graph::CentralityRefreshOptions {
            dry_run: true,
            min_weight: None,
            min_confidence: None,
            link_limit,
            memory_budget_policy: self.graph_memory_budget_policy(),
            cooperative: false,
        };
        let preflight = match crate::graph::refresh_graph_snapshot(
            &connection,
            &workspace_id,
            &refresh_options,
        ) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Graph centrality dry-run preflight failed: {error}");
                return graph_centrality_failure(
                    "graph_centrality_preflight_failed",
                    message,
                    true,
                    Some(&database_path),
                );
            }
        };

        let preflight_edge_count = usize_to_u64(preflight.centrality.edge_count);
        budget.record(ResourceType::Items, preflight_edge_count);
        let preflight_elapsed_ms = millis_to_u64(started.elapsed());
        budget.record(ResourceType::TimeMs, preflight_elapsed_ms);

        if budget_cancels_before_mutation(budget) {
            return (
                RunOutcome::Cancelled,
                Some(preflight_edge_count),
                Some("Budget exceeded before durable graph snapshot mutation".to_owned()),
                Some(graph_centrality_job_details(
                    &workspace_id,
                    &preflight,
                    None,
                    self.options.dry_run,
                    false,
                )),
            );
        }

        if self.options.dry_run {
            return (
                RunOutcome::Success,
                Some(preflight_edge_count),
                None,
                Some(graph_centrality_job_details(
                    &workspace_id,
                    &preflight,
                    None,
                    self.options.dry_run,
                    false,
                )),
            );
        }

        let qos_decision = qos_throttle_decision_for_steward_job(
            &self.normalized_workspace_path(),
            JobType::CentralityRefresh,
            budget,
            u32::try_from(preflight.centrality.edge_count).unwrap_or(u32::MAX),
            crate::core::qos::QosThrottleCheckpoint::BeforeExpensivePhase,
            false,
            current_epoch_millis(),
        );
        if let Some(adjusted) = qos_decision.adjusted_item_budget {
            refresh_options.link_limit = Some(adjusted);
        }

        refresh_options.dry_run = false;
        let report = match crate::graph::refresh_graph_snapshot(
            &connection,
            &workspace_id,
            &refresh_options,
        ) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Graph centrality refresh failed: {error}");
                return graph_centrality_failure(
                    "graph_centrality_refresh_failed",
                    message,
                    false,
                    Some(&database_path),
                );
            }
        };
        let total_elapsed_ms = millis_to_u64(started.elapsed());
        budget.record(
            ResourceType::TimeMs,
            total_elapsed_ms.saturating_sub(preflight_elapsed_ms),
        );
        let durable_mutation = report.snapshot.is_some();

        (
            RunOutcome::Success,
            Some(usize_to_u64(report.centrality.edge_count)),
            None,
            Some(with_qos_throttle_detail(
                graph_centrality_job_details(
                    &workspace_id,
                    &preflight,
                    Some(&report),
                    self.options.dry_run,
                    durable_mutation,
                ),
                &qos_decision,
            )),
        )
    }

    fn execute_consolidation_pass(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let opened = match self.open_workspace_database_for_job(
            "ee.steward.consolidation_pass.error.v1",
            "consolidation_pass",
            "ee init --workspace .",
        ) {
            Ok(opened) => opened,
            Err(result) => return result,
        };

        let (memories, metadata) = match opened
            .connection
            .consolidation_memory_snapshot(&opened.workspace_id)
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let message =
                    format!("Failed to read memories and metadata for consolidation: {error}");
                return steward_job_failure(
                    "ee.steward.consolidation_pass.error.v1",
                    "consolidation_pass_memory_query_failed",
                    message,
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };

        let selection_started = Instant::now();
        let selection = plan_consolidation_candidates(
            &opened.workspace_id,
            &memories,
            &metadata,
            self.options.item_limit,
        );
        let selection_elapsed_ms = millis_to_u64(selection_started.elapsed());
        tracing::info!(
            workspace_id = %opened.workspace_id,
            request_id = "consolidation_pass",
            bead_id = "bd-3usjw.45",
            surface = "sieve_streaming_consolidator",
            phase = "response",
            elapsed_ms = selection_elapsed_ms,
            degraded_codes = ?Vec::<&'static str>::new(),
            considered_candidates = selection.considered_candidates,
            selected_candidates = selection.candidates.len(),
            objective_value = selection.objective_value,
            "sieve streaming consolidation candidate selection completed"
        );
        budget.record(ResourceType::Items, usize_to_u64(memories.len()));
        budget.record(ResourceType::TimeMs, 0);

        if budget_cancels_before_mutation(budget) {
            return (
                RunOutcome::Cancelled,
                Some(usize_to_u64(memories.len())),
                Some("Budget exceeded before durable consolidation candidates".to_owned()),
                Some(consolidation_pass_details(
                    &opened,
                    &selection,
                    0,
                    0,
                    self.options.dry_run,
                    false,
                )),
            );
        }

        if self.options.dry_run {
            return (
                RunOutcome::Success,
                Some(usize_to_u64(selection.candidates.len())),
                None,
                Some(consolidation_pass_details(
                    &opened, &selection, 0, 0, true, false,
                )),
            );
        }

        let mut inserted = 0_u64;
        let mut already_pending = 0_u64;
        let candidate_type = CandidateType::Consolidate.as_str();
        let source_type = CandidateSource::RuleEngine.as_str();
        for candidate in &selection.candidates {
            let existing = match opened.connection.list_curation_candidates(
                &opened.workspace_id,
                Some(candidate_type),
                Some("pending"),
                Some(&candidate.target_memory_id),
            ) {
                Ok(existing) => existing,
                Err(error) => {
                    let message =
                        format!("Failed to inspect pending consolidation candidates: {error}");
                    return steward_job_failure(
                        "ee.steward.consolidation_pass.error.v1",
                        "consolidation_pass_candidate_query_failed",
                        message,
                        false,
                        Some(&opened.database_path),
                        "ee doctor --json",
                    );
                }
            };
            if !existing.is_empty() {
                already_pending = already_pending.saturating_add(1);
                continue;
            }

            if let Some(message) =
                maybe_inject_consolidation_pass_failure("before_candidate_insert", candidate)
            {
                return steward_job_failure(
                    "ee.steward.consolidation_pass.error.v1",
                    "consolidation_pass_candidate_insert_failed",
                    message,
                    false,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
            let input = CreateCurationCandidateInput {
                workspace_id: opened.workspace_id.clone(),
                candidate_type: candidate_type.to_owned(),
                target_memory_id: Some(candidate.target_memory_id.clone()),
                proposed_content: Some(candidate.proposed_content.clone()),
                proposed_confidence: Some(candidate.proposed_confidence),
                proposed_trust_class: None,
                source_type: source_type.to_owned(),
                source_id: Some(candidate.source_memory_id.clone()),
                reason: candidate.reason.clone(),
                confidence: 0.82,
                status: Some("pending".to_owned()),
                created_at: self.options.as_of.clone(),
                ttl_expires_at: None,
                derivation_source_refs_json: None,
                derivation_metadata_json: None,
            };
            let audit_id = generate_audit_id();
            let audit_details = consolidation_candidate_create_audit_details(
                &opened.workspace_id,
                candidate,
                source_type,
            );
            if let Err(error) = opened.connection.with_transaction(|| {
                opened
                    .connection
                    .insert_curation_candidate(&candidate.candidate_id, &input)?;
                opened.connection.insert_audit(
                    &audit_id,
                    &CreateAuditInput {
                        workspace_id: Some(opened.workspace_id.clone()),
                        actor: Some("ee-steward".to_owned()),
                        action: audit_actions::CURATION_CANDIDATE_CREATE.to_owned(),
                        target_type: Some("curation_candidate".to_owned()),
                        target_id: Some(candidate.candidate_id.clone()),
                        details: Some(audit_details),
                    },
                )
            }) {
                let message = format!(
                    "Failed to insert consolidation candidate {}: {error}",
                    candidate.candidate_id
                );
                return steward_job_failure(
                    "ee.steward.consolidation_pass.error.v1",
                    "consolidation_pass_candidate_insert_failed",
                    message,
                    false,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
            if let Some(message) =
                maybe_inject_consolidation_pass_failure("after_candidate_insert", candidate)
            {
                return steward_job_failure(
                    "ee.steward.consolidation_pass.error.v1",
                    "consolidation_pass_candidate_insert_failed",
                    message,
                    false,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
            inserted = inserted.saturating_add(1);
        }

        (
            RunOutcome::Success,
            Some(usize_to_u64(selection.candidates.len())),
            None,
            Some(consolidation_pass_details(
                &opened,
                &selection,
                inserted,
                already_pending,
                false,
                inserted > 0,
            )),
        )
    }

    fn execute_curation_review(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let workspace_path = self.normalized_workspace_path();
        let actor = self
            .options
            .actor
            .as_deref()
            .unwrap_or("ee-steward-manual-runner");
        let preview = match run_curation_disposition(&CurateDispositionOptions {
            workspace_path: &workspace_path,
            database_path: self.options.database_path.as_deref(),
            actor: Some(actor),
            apply: false,
            structural_decay: self.options.structural_decay,
            now_rfc3339: self.options.as_of.as_deref(),
        }) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Failed to run curation disposition: {error}");
                return steward_job_failure(
                    "ee.steward.curation_review.error.v1",
                    "curation_review_disposition_failed",
                    message,
                    self.options.dry_run,
                    self.options.database_path.as_deref(),
                    "ee curate disposition --json",
                );
            }
        };
        let item_count = usize_to_u64(preview.summary.total_candidates);
        budget.record(ResourceType::Items, item_count);

        if budget_times_out_before_mutation(budget) {
            return (
                RunOutcome::TimedOut,
                Some(item_count),
                Some("Timed out before curation disposition".to_owned()),
                Some(curation_review_job_details(
                    &preview,
                    self.options.dry_run,
                    false,
                    false,
                    true,
                )),
            );
        }

        if budget_cancels_before_mutation(budget) {
            return (
                RunOutcome::Cancelled,
                Some(item_count),
                Some("Budget exceeded before curation disposition".to_owned()),
                Some(curation_review_job_details(
                    &preview,
                    self.options.dry_run,
                    false,
                    true,
                    false,
                )),
            );
        }

        if self.options.dry_run {
            return (
                RunOutcome::Success,
                Some(item_count),
                None,
                Some(curation_review_job_details(
                    &preview, true, false, false, false,
                )),
            );
        }

        let report = match run_curation_disposition(&CurateDispositionOptions {
            workspace_path: &workspace_path,
            database_path: self.options.database_path.as_deref(),
            actor: Some(actor),
            apply: true,
            structural_decay: self.options.structural_decay,
            now_rfc3339: self.options.as_of.as_deref(),
        }) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Failed to run curation disposition: {error}");
                return steward_job_failure(
                    "ee.steward.curation_review.error.v1",
                    "curation_review_disposition_failed",
                    message,
                    self.options.dry_run,
                    self.options.database_path.as_deref(),
                    "ee curate disposition --json",
                );
            }
        };

        (
            RunOutcome::Success,
            Some(item_count),
            None,
            Some(curation_review_job_details(
                &report,
                false,
                report.durable_mutation,
                false,
                false,
            )),
        )
    }

    fn execute_quarantine_sweep(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let opened = match self.open_workspace_database_for_job(
            "ee.steward.quarantine_sweep.error.v1",
            "quarantine_sweep",
            "ee outcome quarantine list --json",
        ) {
            Ok(opened) => opened,
            Err(result) => return result,
        };
        let pending = match opened
            .connection
            .list_feedback_quarantine(&opened.workspace_id, Some("pending"))
        {
            Ok(rows) => rows,
            Err(error) => {
                let message = format!("Failed to list pending feedback quarantine rows: {error}");
                return steward_job_failure(
                    "ee.steward.quarantine_sweep.error.v1",
                    "quarantine_sweep_query_failed",
                    message,
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        budget.record(ResourceType::Items, usize_to_u64(pending.len()));

        let mut by_source = BTreeMap::<String, u64>::new();
        for row in &pending {
            *by_source.entry(row.source_id.clone()).or_default() += 1;
        }

        (
            RunOutcome::Success,
            Some(usize_to_u64(pending.len())),
            None,
            Some(json!({
                "schema": "ee.steward.quarantine_sweep.v1",
                "jobType": JobType::QuarantineSweep.as_str(),
                "workspaceId": opened.workspace_id,
                "databasePath": opened.database_path.display().to_string(),
                "pendingRows": pending.len(),
                "pendingBySource": by_source,
                "rowIds": pending
                    .iter()
                    .map(|row| row.id.as_str())
                    .collect::<Vec<_>>(),
                "dryRun": self.options.dry_run,
                "durableMutation": false,
            })),
        )
    }

    fn execute_evidence_rescreen(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let opened = match self.open_workspace_database_for_job(
            "ee.steward.evidence_rescreen.error.v1",
            "evidence_rescreen",
            "ee migrate run --workspace . --json",
        ) {
            Ok(opened) => opened,
            Err(result) => return result,
        };
        let max_limit = u64::from(crate::db::EVIDENCE_SECURITY_RESCREEN_MAX_BATCH);
        let requested_limit = self.options.item_limit.unwrap_or(max_limit);
        if requested_limit == 0 || requested_limit > max_limit {
            let message = format!(
                "Evidence rescreen item limit must be between 1 and {max_limit}; got \
                 {requested_limit}"
            );
            return steward_job_failure(
                "ee.steward.evidence_rescreen.error.v1",
                "evidence_rescreen_item_limit_invalid",
                message,
                self.options.dry_run,
                Some(&opened.database_path),
                "ee job run evidence_rescreen --item-limit 500 --dry-run --json",
            );
        }
        let limit = match u32::try_from(requested_limit) {
            Ok(limit) => limit,
            Err(_) => {
                return steward_job_failure(
                    "ee.steward.evidence_rescreen.error.v1",
                    "evidence_rescreen_item_limit_invalid",
                    "Evidence rescreen item limit does not fit the supported range.".to_owned(),
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee job run evidence_rescreen --item-limit 500 --dry-run --json",
                );
            }
        };
        let required_schema_version = crate::db::V127_EVIDENCE_ADMISSION_VERDICTS.version();
        let observed_schema_version = match opened.connection.schema_version() {
            Ok(Some(version)) => version,
            Ok(None) => 0,
            Err(error) => {
                return steward_job_failure(
                    "ee.steward.evidence_rescreen.error.v1",
                    "evidence_rescreen_schema_inspection_failed",
                    format!("Failed to inspect the evidence database schema: {error}"),
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee migrate run --workspace . --json",
                );
            }
        };
        if observed_schema_version < required_schema_version {
            return steward_job_failure(
                "ee.steward.evidence_rescreen.error.v1",
                "evidence_rescreen_migration_required",
                format!(
                    "Evidence rescreen requires database schema V{required_schema_version} or \
                     newer; found V{observed_schema_version}"
                ),
                self.options.dry_run,
                Some(&opened.database_path),
                "ee migrate run --workspace . --json",
            );
        }

        // Preview never creates a replacement key or a lock-file sibling.
        // Resolve the root from the trusted runner workspace, never from
        // evidence metadata or a stored source path.
        let source_keys_dir =
            crate::policy::store_auth::workspace_keys_dir(&self.normalized_workspace_path());
        let source_key = crate::policy::store_auth::StoreAuthRoot::open(&source_keys_dir).ok();
        let details = |report: &crate::db::EvidenceSecurityRescreenReport, status: &str| {
            let mut value = serde_json::to_value(report).unwrap_or_else(|error| {
                json!({
                    "schema": "ee.evidence.security_rescreen.serialization_failed.v1",
                    "message": error.to_string(),
                })
            });
            if let Some(object) = value.as_object_mut() {
                object.insert(
                    "jobType".to_owned(),
                    JsonValue::String(JobType::EvidenceRescreen.as_str().to_owned()),
                );
                object.insert("status".to_owned(), JsonValue::String(status.to_owned()));
                object.insert(
                    "databasePath".to_owned(),
                    JsonValue::String(opened.database_path.display().to_string()),
                );
                let retryable_key_failures = report
                    .items
                    .iter()
                    .filter(|item| {
                        item.reason_codes
                            .iter()
                            .any(|reason| reason == "source_commitment_key_unavailable")
                    })
                    .count();
                if retryable_key_failures > 0 {
                    object.insert(
                        "retryableKeyFailures".to_owned(),
                        json!(retryable_key_failures),
                    );
                    object.insert(
                        "repair".to_owned(),
                        JsonValue::String(
                            "Recover the original protected authentication keys with ee backup keys import, then rerun evidence_rescreen. Ordinary data backups do not contain these keys; a new key cannot authenticate historical source bytes."
                                .to_owned(),
                        ),
                    );
                }
                object.insert(
                    "nextCommand".to_owned(),
                    JsonValue::String(if report.pending_after > 0 {
                        "ee job run evidence_rescreen --workspace . --json".to_owned()
                    } else if report.index_rebuild_required || report.durable_mutation {
                        // A receipt-only final batch may follow an earlier
                        // promotion. Conservatively rebuild after a completed,
                        // nonempty apply; the report's flag stays batch-local.
                        "ee index rebuild --workspace . --json".to_owned()
                    } else {
                        "ee index status --workspace . --json".to_owned()
                    }),
                );
            }
            value
        };

        let started = Instant::now();
        let preview = match opened
            .connection
            .rescreen_evidence_for_workspace_with_source_key(
                &opened.workspace_id,
                limit,
                false,
                self.options.actor.as_deref(),
                source_key.as_ref(),
            ) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Failed to preview evidence rescreen: {error}");
                return steward_job_failure(
                    "ee.steward.evidence_rescreen.error.v1",
                    "evidence_rescreen_preview_failed",
                    message,
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee migrate run --workspace . --json",
                );
            }
        };
        budget.record(ResourceType::Items, preview.selected);
        budget.record(ResourceType::TimeMs, millis_to_u64(started.elapsed()));

        if self.cancellation_requested() || budget_cancels_before_mutation(budget) {
            return (
                RunOutcome::Cancelled,
                Some(preview.selected),
                Some("Evidence rescreen cancelled before durable mutation".to_owned()),
                Some(details(&preview, "previewed")),
            );
        }
        if self.options.dry_run {
            return (
                RunOutcome::Success,
                Some(preview.selected),
                None,
                Some(details(&preview, "previewed")),
            );
        }

        let apply_started = Instant::now();
        // Re-read the live verification window under its shared lock. Rotation
        // must not evict a key between authentication and the admission write.
        // Missing/unusable keys remain retryable and are never replaced here.
        let source_key_guard =
            crate::policy::store_auth::StoreAuthRoot::open_read_locked(&source_keys_dir).ok();
        let applied = match opened
            .connection
            .rescreen_evidence_for_workspace_with_source_key(
                &opened.workspace_id,
                limit,
                true,
                Some(self.options.actor.as_deref().unwrap_or("ee-maintenance")),
                source_key_guard.as_deref(),
            ) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Failed to apply evidence rescreen: {error}");
                return steward_job_failure(
                    "ee.steward.evidence_rescreen.error.v1",
                    "evidence_rescreen_apply_failed",
                    message,
                    false,
                    Some(&opened.database_path),
                    "ee job run evidence_rescreen --workspace . --dry-run --json",
                );
            }
        };
        budget.record(ResourceType::TimeMs, millis_to_u64(apply_started.elapsed()));

        (
            RunOutcome::Success,
            // Retained decisions write receipts and advance the sweep too;
            // the detailed report separately counts source-row updates.
            Some(applied.selected),
            None,
            Some(details(&applied, "applied")),
        )
    }

    fn execute_health_check(
        &mut self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let started = Instant::now();
        if self.cancellation_requested() {
            return (
                RunOutcome::Cancelled,
                Some(0),
                Some("Daemon shutdown requested before health check".to_owned()),
                Some(json!({
                    "schema": "ee.steward.health_check.v1",
                    "jobType": JobType::HealthCheck.as_str(),
                    "storageStatus": "cancelled",
                    "checks": [],
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                })),
            );
        }
        if let Some(result) =
            budget_stop_before_mutation(JobType::HealthCheck, budget, 0, self.options.dry_run)
        {
            return result;
        }
        let Some(database_path) = self.resolve_database_path() else {
            return (
                RunOutcome::Success,
                Some(0),
                None,
                Some(json!({
                    "schema": "ee.steward.health_check.v1",
                    "jobType": JobType::HealthCheck.as_str(),
                    "storageStatus": "unresolved",
                    "workspace": self.normalized_workspace_path().display().to_string(),
                    "checks": [],
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                })),
            );
        };
        if !database_path.exists() {
            return (
                RunOutcome::Success,
                Some(0),
                None,
                Some(json!({
                    "schema": "ee.steward.health_check.v1",
                    "jobType": JobType::HealthCheck.as_str(),
                    "storageStatus": "missing",
                    "databasePath": database_path.display().to_string(),
                    "checks": [],
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                })),
            );
        }
        let connection = match DbConnection::open_file(&database_path) {
            Ok(connection) => connection,
            Err(error) => {
                let message = format!("Failed to open health-check database: {error}");
                return steward_job_failure(
                    "ee.steward.health_check.error.v1",
                    "health_check_database_open_failed",
                    message,
                    self.options.dry_run,
                    Some(&database_path),
                    "ee doctor --json",
                );
            }
        };
        if self.cancellation_requested() {
            return (
                RunOutcome::Cancelled,
                Some(0),
                Some("Daemon shutdown requested during health check".to_owned()),
                Some(json!({
                    "schema": "ee.steward.health_check.v1",
                    "jobType": JobType::HealthCheck.as_str(),
                    "storageStatus": "cancelled",
                    "databasePath": database_path.display().to_string(),
                    "checks": [],
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                })),
            );
        }
        let workspaces = match connection.list_workspaces() {
            Ok(workspaces) => workspaces,
            Err(error) => {
                let message = format!("Failed to inspect workspace rows: {error}");
                return steward_job_failure(
                    "ee.steward.health_check.error.v1",
                    "health_check_workspace_query_failed",
                    message,
                    self.options.dry_run,
                    Some(&database_path),
                    "ee doctor --json",
                );
            }
        };
        budget.record(ResourceType::TimeMs, millis_to_u64(started.elapsed()));
        if self.cancellation_requested() {
            return (
                RunOutcome::Cancelled,
                Some(usize_to_u64(workspaces.len())),
                Some("Daemon shutdown requested after health check inspection".to_owned()),
                Some(json!({
                    "schema": "ee.steward.health_check.v1",
                    "jobType": JobType::HealthCheck.as_str(),
                    "storageStatus": "cancelled",
                    "databasePath": database_path.display().to_string(),
                    "workspaceRows": workspaces.len(),
                    "checks": [],
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                })),
            );
        }

        if let Some(result) = budget_stop_before_mutation(
            JobType::HealthCheck,
            budget,
            usize_to_u64(workspaces.len()),
            self.options.dry_run,
        ) {
            return result;
        }
        let (cusum_json, cusum_degraded) =
            self.evaluate_health_check_cusum(&connection, &database_path, &workspaces);
        let mut checks = vec![
            json!({
                "name": "database_open",
                "status": "ok"
            }),
            json!({
                "name": "workspace_rows",
                "status": "ok",
                "count": workspaces.len()
            }),
        ];
        if let Some(ref cusum) = cusum_json {
            checks.push(json!({
                "name": "cusum_regime_detector",
                "status": cusum["regimeState"],
                "observationCount": cusum["observationCount"],
                "baselineUnderpowered": cusum["baselineUnderpowered"],
                "regimeChangeEmitted": cusum["regimeChangeEmitted"],
            }));
        }
        let mut details = json!({
            "schema": "ee.steward.health_check.v1",
            "jobType": JobType::HealthCheck.as_str(),
            "storageStatus": "ready",
            "databasePath": database_path.display().to_string(),
            "workspaceRows": workspaces.len(),
            "checks": checks,
            "degraded": cusum_degraded,
            "dryRun": self.options.dry_run,
            "durableMutation": false,
        });
        if let Some(cusum) = cusum_json
            && let Some(obj) = details.as_object_mut()
        {
            obj.insert("cusum".to_owned(), cusum);
        }
        (
            RunOutcome::Success,
            Some(usize_to_u64(workspaces.len())),
            None,
            Some(details),
        )
    }

    fn evaluate_health_check_cusum(
        &mut self,
        connection: &DbConnection,
        database_path: &Path,
        workspaces: &[crate::db::StoredWorkspace],
    ) -> (Option<JsonValue>, Vec<JsonValue>) {
        if workspaces.is_empty() {
            return (None, Vec::new());
        }
        let workspace_path = self.normalized_workspace_path();
        let requested = crate::core::workspace::stable_workspace_id(&workspace_path);
        let target_workspace_id = match crate::core::workspace::select_existing_workspace_row(
            connection,
            &requested,
            &[workspace_path.as_path()],
        ) {
            Ok(Some(workspace)) => workspace.id,
            _ => workspaces[0].id.clone(),
        };
        let state_path = cusum_state_path_for_database(database_path);
        let mut persisted = state_path.as_deref().map_or_else(
            || PersistedWorkspaceCusumState::new(&target_workspace_id),
            |path| load_persisted_cusum_state(path, &target_workspace_id),
        );
        let current_counter = connection
            .get_workspace_generation(&target_workspace_id)
            .ok()
            .flatten()
            .unwrap_or(0);
        let observation = persisted.last_activity_counter.map_or(0.0, |previous| {
            current_counter.saturating_sub(previous) as f64
        });
        persisted.last_activity_counter = Some(current_counter);

        let observed_at = self
            .options
            .as_of
            .as_deref()
            .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
            .map_or_else(Utc::now, |dt| dt.with_timezone(&Utc));

        let was_underpowered = cusum_baseline_is_underpowered(persisted.observation_count);
        persisted.observation_count = persisted.observation_count.saturating_add(1);
        if was_underpowered {
            let count = persisted.observation_count as f64;
            let delta = observation - persisted.running_mean;
            persisted.running_mean += delta / count;
            let delta2 = observation - persisted.running_mean;
            persisted.running_m2 += delta * delta2;
            persisted.state.baseline_mean = persisted.running_mean;
            let sample_variance = if persisted.observation_count > 1 {
                persisted.running_m2 / (count - 1.0)
            } else {
                CUSUM_DEFAULT_BASELINE_VARIANCE
            };
            persisted.state.baseline_variance =
                sample_variance.max(CUSUM_DEFAULT_BASELINE_VARIANCE);
        }

        let observation_result =
            match apply_cusum_observation(&mut persisted.state, observed_at, observation) {
                Ok(result) => result,
                Err(error) => {
                    tracing::debug!(
                        target: "ee::steward",
                        workspace_id = %target_workspace_id,
                        %error,
                        "CUSUM observation skipped due to invalid state"
                    );
                    return (None, Vec::new());
                }
            };

        let baseline_underpowered = cusum_baseline_is_underpowered(persisted.observation_count);
        let mut degraded = Vec::new();
        let mut scheduled_job_ids = Vec::new();
        if baseline_underpowered {
            degraded.push(json!({
                "code": CUSUM_BASELINE_UNDERPOWERED_CODE,
                "severity": "info",
                "message": format!(
                    "CUSUM baseline for workspace {target_workspace_id} is underpowered ({}/{} observations); regime-change maintenance scheduling remains conservative.",
                    persisted.observation_count, CUSUM_BASELINE_MIN_OBSERVATIONS
                ),
                "repair": format!(
                    "Collect at least {} observations across maintenance ticks before relying on automated CUSUM regime-change triggers.",
                    CUSUM_BASELINE_MIN_OBSERVATIONS
                ),
            }));
        } else if observation_result.regime_change_emitted {
            if let Some(schedule) = schedule_cusum_regime_change_maintenance(
                self,
                &target_workspace_id,
                &observation_result,
            ) {
                scheduled_job_ids = schedule.job_ids;
            }
            degraded.push(json!({
                "code": CUSUM_REGIME_CHANGE_DETECTED_CODE,
                "severity": "warning",
                "message": format!(
                    "CUSUM regime change detected for workspace {target_workspace_id} (direction={}, magnitude={:.3} > {:.3}); event-driven maintenance scheduled ({}).",
                    observation_result.direction.as_str(),
                    observation_result.magnitude,
                    persisted.state.threshold_h,
                    if scheduled_job_ids.is_empty() {
                        "decay_sweep, curation_review".to_owned()
                    } else {
                        scheduled_job_ids.join(", ")
                    }
                ),
            }));
        }

        if !self.options.dry_run
            && let Some(path) = state_path.as_deref()
            && let Err(error) = save_persisted_cusum_state(path, &persisted)
        {
            tracing::debug!(
                target: "ee::steward",
                path = %path.display(),
                %error,
                "failed to persist CUSUM workspace state"
            );
        }

        let summary = json!({
            "schema": CUSUM_STATE_SCHEMA_V1,
            "workspaceId": target_workspace_id,
            "observationCount": persisted.observation_count,
            "minObservations": CUSUM_BASELINE_MIN_OBSERVATIONS,
            "baselineUnderpowered": baseline_underpowered,
            "observation": observation,
            "zScore": observation_result.z_score,
            "cusumPositive": observation_result.cusum_positive,
            "cusumNegative": observation_result.cusum_negative,
            "thresholdH": persisted.state.threshold_h,
            "slackK": persisted.state.slack_k,
            "baselineMean": persisted.state.baseline_mean,
            "baselineVariance": persisted.state.baseline_variance,
            "regimeState": observation_result.regime_state.as_str(),
            "direction": observation_result.direction.as_str(),
            "regimeChangeEmitted": !baseline_underpowered && observation_result.regime_change_emitted,
            "scheduledJobIds": scheduled_job_ids,
        });
        (Some(summary), degraded)
    }

    fn execute_cache_pruning(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let workspace_path = self.normalized_workspace_path();
        let workspace_id = self.resolve_pack_l2_workspace_id(&workspace_path);
        let Some(cache) = (match steward_pack_l2_cache(&workspace_path, &workspace_id) {
            Ok(cache) => cache,
            Err(message) => {
                return steward_job_failure(
                    "ee.steward.cache_pruning.error.v1",
                    "cache_pruning_config_failed",
                    message,
                    self.options.dry_run,
                    None,
                    "ee config show --json",
                );
            }
        }) else {
            return (
                RunOutcome::Skipped,
                Some(0),
                Some("L2 pack cache is disabled by config or environment".to_owned()),
                Some(json!({
                    "schema": "ee.steward.cache_pruning.v1",
                    "jobType": JobType::CachePruning.as_str(),
                    "workspace": workspace_path.display().to_string(),
                    "workspaceId": workspace_id,
                    "cacheEnabled": false,
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                })),
            );
        };

        if self.options.dry_run || budget_cancels_before_mutation(budget) {
            let exists = cache.root().exists();
            return (
                if budget_cancels_before_mutation(budget) {
                    RunOutcome::Cancelled
                } else {
                    RunOutcome::Success
                },
                Some(0),
                if budget_cancels_before_mutation(budget) {
                    Some("Budget exceeded before cache pruning".to_owned())
                } else {
                    None
                },
                Some(json!({
                    "schema": "ee.steward.cache_pruning.v1",
                    "jobType": JobType::CachePruning.as_str(),
                    "workspace": workspace_path.display().to_string(),
                    "workspaceId": workspace_id,
                    "cacheEnabled": true,
                    "cachePath": cache.root().display().to_string(),
                    "cacheExists": exists,
                    "maxBytes": cache.options().max_bytes,
                    "maxEntryBytes": cache.options().max_entry_bytes,
                    "maxAgeSeconds": cache.options().max_age.as_secs(),
                    "filesDeleted": 0,
                    "bytesFreed": 0,
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                    "cancelledBeforeMutation": budget_cancels_before_mutation(budget),
                })),
            );
        }

        let report = match cache.evict_best_effort() {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Failed to prune L2 pack cache: {error}");
                return steward_job_failure(
                    "ee.steward.cache_pruning.error.v1",
                    "cache_pruning_evict_failed",
                    message,
                    false,
                    None,
                    "ee doctor --json",
                );
            }
        };
        budget.record(
            ResourceType::Items,
            report.removed.saturating_add(report.skipped),
        );
        if report.removed > 0 {
            emit_cache_evict(CacheEvictEvent {
                reason: CacheEvictReason::OperatorRequest,
                count: u32::try_from(report.removed).unwrap_or(u32::MAX),
            });
        }

        (
            RunOutcome::Success,
            Some(report.removed.saturating_add(report.skipped)),
            None,
            Some(json!({
                "schema": "ee.steward.cache_pruning.v1",
                "jobType": JobType::CachePruning.as_str(),
                "workspace": workspace_path.display().to_string(),
                "workspaceId": workspace_id,
                "cacheEnabled": true,
                "cachePath": cache.root().display().to_string(),
                "cacheExists": cache.root().exists(),
                "maxBytes": cache.options().max_bytes,
                "maxEntryBytes": cache.options().max_entry_bytes,
                "maxAgeSeconds": cache.options().max_age.as_secs(),
                "filesDeleted": report.removed,
                "filesSkipped": report.skipped,
                "bytesBefore": report.bytes_before,
                "bytesAfter": report.bytes_after,
                "bytesFreed": report.bytes_removed,
                "durableMutation": report.removed > 0,
                "dryRun": self.options.dry_run,
            })),
        )
    }

    fn execute_graph_snapshot_prune(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let started = Instant::now();
        let graph_type = self
            .options
            .graph_snapshot_prune_type
            .unwrap_or(GraphSnapshotType::MemoryLinks);
        if !matches!(
            graph_type,
            GraphSnapshotType::MemoryLinks
                | GraphSnapshotType::CausalEvidence
                | GraphSnapshotType::RevisionDag
                | GraphSnapshotType::RuleProvenance
                | GraphSnapshotType::ContradictionSubgraph
        ) {
            return steward_job_failure(
                GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1,
                "graph_snapshot_prune_type_unsupported",
                format!("Graph snapshot pruning does not support {graph_type}"),
                self.options.dry_run,
                self.options.database_path.as_deref(),
                "See ee maintenance graph-snapshot-prune --help for supported --graph values.",
            );
        }
        let limit = match graph_snapshot_prune_limit(self.options.item_limit) {
            Ok(limit) => limit,
            Err(message) => {
                return steward_job_failure(
                    GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1,
                    "graph_snapshot_prune_limit_too_large",
                    message,
                    self.options.dry_run,
                    self.options.database_path.as_deref(),
                    "Use the default batch size or a smaller --item-limit.",
                );
            }
        };
        let opened = match self.open_workspace_database_for_job(
            GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1,
            "graph_snapshot_prune",
            "ee maintenance graph-snapshot-prune --workspace . --dry-run --json",
        ) {
            Ok(opened) => opened,
            Err(result) => return result,
        };
        let lock_owner = if self.options.dry_run {
            None
        } else {
            match acquire_graph_snapshot_prune_lock_owner(
                &opened.connection,
                &opened.workspace_id,
                graph_type,
            ) {
                Ok(owner) => Some(owner),
                Err(error) => {
                    return steward_job_failure(
                        GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1,
                        error.code(),
                        error.message(),
                        false,
                        Some(&opened.database_path),
                        "Retry after the current graph snapshot refresh or prune operation exits.",
                    );
                }
            }
        };
        let retention_days = GRAPH_SNAPSHOT_PRUNE_RETENTION_DAYS;
        let cutoff_timestamp = (Utc::now() - ChronoDuration::days(retention_days))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let candidates = match opened
            .connection
            .list_archived_graph_snapshot_prune_candidates(
                &opened.workspace_id,
                graph_type,
                &cutoff_timestamp,
                limit,
            ) {
            Ok(candidates) => candidates,
            Err(error) => {
                let message = format!("Failed to list graph snapshot prune candidates: {error}");
                return steward_job_failure(
                    GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1,
                    "graph_snapshot_prune_candidate_query_failed",
                    message,
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        let candidate_count = usize_to_u64(candidates.len());
        budget.record(ResourceType::Items, candidate_count);
        let details = |pruned_count, pruned_bytes| {
            Self::graph_snapshot_prune_details(GraphSnapshotPruneDetailsInput {
                workspace_id: &opened.workspace_id,
                graph_type,
                dry_run: self.options.dry_run,
                retention_days,
                cutoff_timestamp: &cutoff_timestamp,
                candidates: &candidates,
                pruned_count,
                pruned_bytes,
                lock_acquired: lock_owner.is_some(),
                lock_holder_id: lock_owner.as_ref().map(|owner| owner.holder_id.as_str()),
            })
        };
        // Listing snapshots and inspecting their cache entries can consume
        // the entire budget. Check again after the last read, before DELETE.
        let mut checkpoint = || {
            budget.record_elapsed(started.elapsed());
            let (outcome, message) = if self.cancellation_requested() {
                (RunOutcome::Cancelled, "Shutdown requested")
            } else if budget_times_out_before_mutation(budget) {
                (RunOutcome::TimedOut, "Time budget exhausted")
            } else if budget_cancels_before_mutation(budget) {
                (RunOutcome::Cancelled, "Resource budget exhausted")
            } else {
                return None;
            };
            Some((
                outcome,
                Some(candidate_count),
                Some(format!("{message} before graph snapshot pruning")),
                Some(details(0, 0)),
            ))
        };
        if let Some(stop) = checkpoint() {
            return stop;
        }
        let (pruned_count, evicted) = if self.options.dry_run || candidates.is_empty() {
            (0, 0)
        } else {
            let mut stopped = None;
            match opened.connection.prune_archived_graph_snapshots(
                &opened.workspace_id,
                graph_type,
                &cutoff_timestamp,
                &candidates,
                || {
                    stopped = checkpoint();
                    stopped.is_none()
                },
            ) {
                Ok(Some(counts)) => counts,
                Ok(None) => {
                    if let Some(stop) = stopped {
                        return stop;
                    }
                    return steward_job_failure(
                        GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1,
                        "graph_snapshot_prune_batch_changed",
                        "The archived snapshots changed after selection. No snapshots were pruned."
                            .to_owned(),
                        false,
                        Some(&opened.database_path),
                        "Rerun the dry run to inspect the current batch.",
                    );
                }
                Err(error) => {
                    let message = format!("Failed to prune archived graph snapshots: {error}");
                    return steward_job_failure(
                        GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1,
                        "graph_snapshot_prune_delete_failed",
                        message,
                        false,
                        Some(&opened.database_path),
                        "ee doctor --json",
                    );
                }
            }
        };
        if evicted > 0 {
            emit_cache_evict(CacheEvictEvent {
                reason: CacheEvictReason::OperatorRequest,
                count: u32::try_from(evicted).unwrap_or(u32::MAX),
            });
        }
        let pruned_bytes = candidates
            .iter()
            .take(usize::try_from(pruned_count).unwrap_or(usize::MAX))
            .fold(0_u64, |total, candidate| {
                total.saturating_add(candidate.metrics_bytes)
            });

        (
            RunOutcome::Success,
            Some(candidate_count),
            None,
            Some(details(pruned_count, pruned_bytes)),
        )
    }

    fn graph_snapshot_prune_details(input: GraphSnapshotPruneDetailsInput<'_>) -> JsonValue {
        let candidate_bytes = input.candidates.iter().fold(0_u64, |total, candidate| {
            total.saturating_add(candidate.metrics_bytes)
        });
        let candidates_json = input
            .candidates
            .iter()
            .map(|candidate| {
                json!({
                    "snapshotId": candidate.id.as_str(),
                    "snapshotVersion": candidate.snapshot_version,
                    "createdAt": candidate.created_at.as_str(),
                    "metricsBytes": candidate.metrics_bytes,
                    "contentHash": candidate.content_hash.as_str(),
                })
            })
            .collect::<Vec<_>>();
        let lock = json!({
            "resourceType": "graph_snapshot_prune",
            "resourceId": format!("{}:{}", input.workspace_id, input.graph_type.as_str()),
            "ttlSeconds": GRAPH_SNAPSHOT_PRUNE_LOCK_TTL_SECS,
            "acquired": input.lock_acquired,
            "holderId": input.lock_holder_id,
        });
        json!({
            "schema": GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1,
            "command": "maintenance graph-snapshot-prune",
            "workspaceId": input.workspace_id,
            "graphType": input.graph_type.as_str(),
            "dryRun": input.dry_run,
            "retentionDays": input.retention_days,
            "cutoffTimestamp": input.cutoff_timestamp,
            "candidateCount": input.candidates.len(),
            "prunedCount": input.pruned_count,
            "candidateBytes": candidate_bytes,
            "prunedBytes": input.pruned_bytes,
            "oldestRetainedAt": null,
            "candidates": candidates_json,
            "lock": lock,
            "degraded": [],
        })
    }

    fn execute_storage_compact(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let opened = match self.open_workspace_database_for_job(
            "ee.steward.storage_compact.error.v1",
            "storage_compact",
            "ee doctor --json",
        ) {
            Ok(opened) => opened,
            Err(result) => return result,
        };
        let page_size_before = match opened.connection.page_size() {
            Ok(value) => value,
            Err(error) => {
                let message = format!("Failed to inspect database before storage compact: {error}");
                return steward_job_failure(
                    "ee.steward.storage_compact.error.v1",
                    "storage_compact_preflight_failed",
                    message,
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        let page_count_before = match opened.connection.page_count() {
            Ok(value) => value,
            Err(error) => {
                let message =
                    format!("Failed to inspect database page count before compact: {error}");
                return steward_job_failure(
                    "ee.steward.storage_compact.error.v1",
                    "storage_compact_preflight_failed",
                    message,
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        let wal_before = match opened.connection.wal_status() {
            Ok(value) => value,
            Err(error) => {
                let message = format!("Failed to inspect WAL before storage compact: {error}");
                return steward_job_failure(
                    "ee.steward.storage_compact.error.v1",
                    "storage_compact_preflight_failed",
                    message,
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        budget.record(ResourceType::Items, page_count_before);
        let bytes_before = page_count_before.saturating_mul(u64::from(page_size_before));

        if self.options.dry_run || budget_cancels_before_mutation(budget) {
            return (
                if budget_cancels_before_mutation(budget) {
                    RunOutcome::Cancelled
                } else {
                    RunOutcome::Success
                },
                Some(page_count_before),
                if budget_cancels_before_mutation(budget) {
                    Some("Budget exceeded before storage compaction".to_owned())
                } else {
                    None
                },
                Some(json!({
                    "schema": "ee.steward.storage_compact.v1",
                    "jobType": JobType::StorageCompact.as_str(),
                    "workspaceId": opened.workspace_id,
                    "databasePath": opened.database_path.display().to_string(),
                    "operation": "vacuum_optimize_checkpoint",
                    "pageSize": page_size_before,
                    "pageCountBefore": page_count_before,
                    "bytesBefore": bytes_before,
                    "walBefore": {
                        "bytes": wal_before.bytes,
                        "frames": wal_before.frames,
                        "pageSize": wal_before.page_size,
                    },
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                    "cancelledBeforeMutation": budget_cancels_before_mutation(budget),
                })),
            );
        }

        let checkpoint = match opened
            .connection
            .wal_checkpoint(WalCheckpointMode::Truncate)
        {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Failed to checkpoint WAL before storage compact: {error}");
                return steward_job_failure(
                    "ee.steward.storage_compact.error.v1",
                    "storage_compact_checkpoint_failed",
                    message,
                    false,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        if let Err(error) = opened.connection.optimize_storage() {
            let message = format!("Failed to run PRAGMA optimize before storage compact: {error}");
            return steward_job_failure(
                "ee.steward.storage_compact.error.v1",
                "storage_compact_optimize_failed",
                message,
                false,
                Some(&opened.database_path),
                "ee doctor --json",
            );
        }
        if let Err(error) = opened.connection.vacuum_storage() {
            let message = format!("Failed to run VACUUM during storage compact: {error}");
            return steward_job_failure(
                "ee.steward.storage_compact.error.v1",
                "storage_compact_vacuum_failed",
                message,
                false,
                Some(&opened.database_path),
                "ee doctor --json",
            );
        }
        let page_size_after = match opened.connection.page_size() {
            Ok(value) => value,
            Err(error) => {
                let message = format!("Failed to inspect page size after storage compact: {error}");
                return steward_job_failure(
                    "ee.steward.storage_compact.error.v1",
                    "storage_compact_postflight_failed",
                    message,
                    false,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        let page_count_after = match opened.connection.page_count() {
            Ok(value) => value,
            Err(error) => {
                let message =
                    format!("Failed to inspect page count after storage compact: {error}");
                return steward_job_failure(
                    "ee.steward.storage_compact.error.v1",
                    "storage_compact_postflight_failed",
                    message,
                    false,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        let wal_after = match opened.connection.wal_status() {
            Ok(value) => value,
            Err(error) => {
                let message = format!("Failed to inspect WAL after storage compact: {error}");
                return steward_job_failure(
                    "ee.steward.storage_compact.error.v1",
                    "storage_compact_postflight_failed",
                    message,
                    false,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        let bytes_after = page_count_after.saturating_mul(u64::from(page_size_after));

        (
            RunOutcome::Success,
            Some(page_count_before),
            None,
            Some(json!({
                "schema": "ee.steward.storage_compact.v1",
                "jobType": JobType::StorageCompact.as_str(),
                "workspaceId": opened.workspace_id,
                "databasePath": opened.database_path.display().to_string(),
                "operation": "vacuum_optimize_checkpoint",
                "pageSizeBefore": page_size_before,
                "pageSizeAfter": page_size_after,
                "pageCountBefore": page_count_before,
                "pageCountAfter": page_count_after,
                "bytesBefore": bytes_before,
                "bytesAfter": bytes_after,
                "bytesFreedEstimate": bytes_before.saturating_sub(bytes_after),
                "walCheckpoint": {
                    "mode": checkpoint.mode.as_str(),
                    "busy": checkpoint.busy,
                    "logFrames": checkpoint.log_frames,
                    "checkpointedFrames": checkpoint.checkpointed_frames,
                    "bytesBefore": checkpoint.before.bytes,
                    "bytesAfter": checkpoint.after.bytes,
                },
                "walBefore": {
                    "bytes": wal_before.bytes,
                    "frames": wal_before.frames,
                    "pageSize": wal_before.page_size,
                },
                "walAfter": {
                    "bytes": wal_after.bytes,
                    "frames": wal_after.frames,
                    "pageSize": wal_after.page_size,
                },
                "durableMutation": true,
                "dryRun": self.options.dry_run,
            })),
        )
    }

    fn execute_integrity_check(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let started = Instant::now();
        if let Some(result) =
            budget_stop_before_mutation(JobType::IntegrityCheck, budget, 0, self.options.dry_run)
        {
            return result;
        }
        let opened = match self.open_workspace_database_for_job(
            "ee.steward.integrity_check.error.v1",
            "integrity_check",
            "ee doctor --json",
        ) {
            Ok(opened) => opened,
            Err(result) => return result,
        };
        let opened_elapsed_ms = millis_to_u64(started.elapsed());
        budget.record(ResourceType::TimeMs, opened_elapsed_ms);
        if let Some(result) =
            budget_stop_before_mutation(JobType::IntegrityCheck, budget, 0, self.options.dry_run)
        {
            return result;
        }
        let report = match opened.connection.integrity_report() {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Failed to run database integrity report: {error}");
                return steward_job_failure(
                    "ee.steward.integrity_check.error.v1",
                    "integrity_check_report_failed",
                    message,
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        let issue_count = usize_to_u64(report.integrity_check.issues.len())
            .saturating_add(usize_to_u64(report.foreign_key_check.violations.len()))
            .saturating_add(u64::from(report.reference_check.issue_count))
            .saturating_add(u64::from(report.needs_migration));
        budget.record(ResourceType::Items, issue_count);
        budget.record(
            ResourceType::TimeMs,
            millis_to_u64(started.elapsed()).saturating_sub(opened_elapsed_ms),
        );
        if let Some(result) = budget_stop_before_mutation(
            JobType::IntegrityCheck,
            budget,
            issue_count,
            self.options.dry_run,
        ) {
            return result;
        }
        let reference_issues = report
            .reference_check
            .issues
            .iter()
            .map(|issue| {
                json!({
                    "scope": issue.scope.as_str(),
                    "code": issue.code.as_str(),
                    "ownerId": issue.owner_id,
                    "referencedId": issue.referenced_id,
                    "expected": issue.expected,
                    "actual": issue.actual,
                    "detail": issue.detail,
                })
            })
            .collect::<Vec<_>>();
        let foreign_key_violations = report
            .foreign_key_check
            .violations
            .iter()
            .map(|violation| {
                json!({
                    "table": violation.table,
                    "rowid": violation.rowid,
                    "parent": violation.parent,
                    "fkid": violation.fkid,
                })
            })
            .collect::<Vec<_>>();
        let healthy = report.is_healthy();

        (
            if healthy {
                RunOutcome::Success
            } else {
                RunOutcome::Failed
            },
            Some(issue_count),
            if healthy {
                None
            } else {
                Some(format!(
                    "Database integrity check found {issue_count} issue(s)"
                ))
            },
            Some(json!({
                "schema": "ee.steward.integrity_check.v1",
                "jobType": JobType::IntegrityCheck.as_str(),
                "workspaceId": opened.workspace_id,
                "databasePath": opened.database_path.display().to_string(),
                "healthy": healthy,
                "issueCount": issue_count,
                "schemaVersion": report.schema_version,
                "needsMigration": report.needs_migration,
                "sqliteIntegrity": {
                    "passed": report.integrity_check.passed,
                    "issues": report.integrity_check.issues,
                },
                "foreignKeys": {
                    "passed": report.foreign_key_check.passed,
                    "violations": foreign_key_violations,
                },
                "references": {
                    "passed": report.reference_check.is_clean(),
                    "issueCount": report.reference_check.issue_count,
                    "issues": reference_issues,
                },
                "dryRun": self.options.dry_run,
                "durableMutation": false,
            })),
        )
    }

    fn execute_backup_export(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let started = Instant::now();
        if let Some(result) =
            budget_stop_before_mutation(JobType::BackupExport, budget, 0, self.options.dry_run)
        {
            return result;
        }
        let workspace_path = self.normalized_workspace_path();
        let preflight = match create_backup(&BackupCreateOptions {
            workspace_path: workspace_path.clone(),
            database_path: self.options.database_path.clone(),
            output_dir: None,
            label: Some("steward-backup-export".to_owned()),
            redaction_level: RedactionLevel::Standard,
            include_derived: true,
            include_graph_cache: true,
            dry_run: true,
        }) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Failed to inspect steward backup export: {error}");
                return steward_job_failure(
                    "ee.steward.backup_export.error.v1",
                    "backup_export_preflight_failed",
                    message,
                    self.options.dry_run,
                    self.options.database_path.as_deref(),
                    "ee backup create --workspace . --dry-run --json",
                );
            }
        };
        budget.record(ResourceType::Items, preflight.total_records);
        let preflight_elapsed_ms = millis_to_u64(started.elapsed());
        budget.record(ResourceType::TimeMs, preflight_elapsed_ms);

        if budget_cancels_before_mutation(budget) {
            return (
                if budget_times_out_before_mutation(budget) {
                    RunOutcome::TimedOut
                } else {
                    RunOutcome::Cancelled
                },
                Some(preflight.total_records),
                Some("Budget exceeded before backup export".to_owned()),
                Some(backup_export_job_details(
                    &workspace_path,
                    &preflight,
                    self.options.dry_run,
                    false,
                    true,
                )),
            );
        }

        if self.options.dry_run {
            return (
                RunOutcome::Success,
                Some(preflight.total_records),
                None,
                Some(backup_export_job_details(
                    &workspace_path,
                    &preflight,
                    true,
                    false,
                    false,
                )),
            );
        }

        let report = match create_backup(&BackupCreateOptions {
            workspace_path: workspace_path.clone(),
            database_path: self.options.database_path.clone(),
            output_dir: None,
            label: Some("steward-backup-export".to_owned()),
            redaction_level: RedactionLevel::Standard,
            include_derived: true,
            include_graph_cache: true,
            dry_run: false,
        }) {
            Ok(report) => report,
            Err(error) => {
                let message = format!("Failed to create steward backup export: {error}");
                return steward_job_failure(
                    "ee.steward.backup_export.error.v1",
                    "backup_export_create_failed",
                    message,
                    self.options.dry_run,
                    self.options.database_path.as_deref(),
                    "ee backup create --workspace . --json",
                );
            }
        };
        // Backup publication is atomic. Record any overrun after publication
        // instead of interrupting an in-flight write or reporting a missing
        // artifact after one has durably completed.
        budget.record(
            ResourceType::TimeMs,
            millis_to_u64(started.elapsed()).saturating_sub(preflight_elapsed_ms),
        );
        (
            RunOutcome::Success,
            Some(preflight.total_records),
            None,
            Some(backup_export_job_details(
                &workspace_path,
                &report,
                false,
                !report.dry_run,
                false,
            )),
        )
    }

    fn execute_garbage_collection(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let opened = match self.open_workspace_database_for_job(
            "ee.steward.garbage_collection.error.v1",
            "garbage_collection",
            "ee doctor --json",
        ) {
            Ok(opened) => opened,
            Err(result) => return result,
        };
        let memories = match opened
            .connection
            .list_memories(&opened.workspace_id, None, true)
        {
            Ok(memories) => memories,
            Err(error) => {
                let message = format!("Failed to list memories for garbage collection: {error}");
                return steward_job_failure(
                    "ee.steward.garbage_collection.error.v1",
                    "garbage_collection_memory_query_failed",
                    message,
                    self.options.dry_run,
                    Some(&opened.database_path),
                    "ee doctor --json",
                );
            }
        };
        let scan_limit = self
            .options
            .item_limit
            .and_then(|limit| usize::try_from(limit).ok())
            .unwrap_or(memories.len())
            .min(memories.len());
        let planned_scan_count = usize_to_u64(scan_limit);
        budget.record(ResourceType::Items, planned_scan_count);
        if self.options.dry_run || budget_cancels_before_mutation(budget) {
            return (
                if budget_cancels_before_mutation(budget) {
                    RunOutcome::Cancelled
                } else {
                    RunOutcome::Success
                },
                Some(planned_scan_count),
                if budget_cancels_before_mutation(budget) {
                    Some("Budget exceeded before garbage collection".to_owned())
                } else {
                    None
                },
                Some(json!({
                    "schema": "ee.steward.garbage_collection.v1",
                    "jobType": JobType::GarbageCollection.as_str(),
                    "workspaceId": opened.workspace_id,
                    "databasePath": opened.database_path.display().to_string(),
                    "memoryRowsScanned": planned_scan_count,
                    "memoryRowsAvailable": memories.len(),
                    "itemsCollected": 0,
                    "autoMemoryLinksCollected": 0,
                    "staleGraphResultsEvicted": 0,
                    "graphTypesChecked": steward_gc_graph_types()
                        .iter()
                        .map(|graph_type| graph_type.as_str())
                        .collect::<Vec<_>>(),
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                    "cancelledBeforeMutation": budget_cancels_before_mutation(budget),
                })),
            );
        }

        let mut removed_link_ids = Vec::new();
        for memory in memories.iter().take(scan_limit) {
            let removed = match opened
                .connection
                .garbage_collect_auto_memory_links_for_memory(&memory.id)
            {
                Ok(removed) => removed,
                Err(error) => {
                    let message = format!(
                        "Failed to collect auto memory links for {}: {error}",
                        memory.id
                    );
                    return steward_job_failure(
                        "ee.steward.garbage_collection.error.v1",
                        "garbage_collection_auto_link_failed",
                        message,
                        false,
                        Some(&opened.database_path),
                        "ee doctor --json",
                    );
                }
            };
            removed_link_ids.extend(removed.into_iter().map(|link| link.id));
        }
        let mut graph_evictions = BTreeMap::new();
        let mut stale_graph_results_evicted = 0_u64;
        for graph_type in steward_gc_graph_types() {
            let evicted = match opened
                .connection
                .evict_stale_graph_algorithm_results(&opened.workspace_id, *graph_type)
            {
                Ok(evicted) => evicted,
                Err(error) => {
                    let message = format!(
                        "Failed to evict stale {} graph algorithm results: {error}",
                        graph_type.as_str()
                    );
                    return steward_job_failure(
                        "ee.steward.garbage_collection.error.v1",
                        "garbage_collection_graph_result_failed",
                        message,
                        false,
                        Some(&opened.database_path),
                        "ee doctor --json",
                    );
                }
            };
            graph_evictions.insert(graph_type.as_str(), evicted);
            stale_graph_results_evicted = stale_graph_results_evicted.saturating_add(evicted);
        }
        if stale_graph_results_evicted > 0 {
            emit_cache_evict(CacheEvictEvent {
                reason: CacheEvictReason::OperatorRequest,
                count: u32::try_from(stale_graph_results_evicted).unwrap_or(u32::MAX),
            });
        }
        let auto_memory_links_collected = usize_to_u64(removed_link_ids.len());
        let items_collected =
            auto_memory_links_collected.saturating_add(stale_graph_results_evicted);
        (
            RunOutcome::Success,
            Some(planned_scan_count),
            None,
            Some(json!({
                "schema": "ee.steward.garbage_collection.v1",
                "jobType": JobType::GarbageCollection.as_str(),
                "workspaceId": opened.workspace_id,
                "databasePath": opened.database_path.display().to_string(),
                "memoryRowsScanned": planned_scan_count,
                "memoryRowsAvailable": memories.len(),
                "itemsCollected": items_collected,
                "autoMemoryLinksCollected": auto_memory_links_collected,
                "removedAutoMemoryLinkIds": removed_link_ids.iter().take(25).collect::<Vec<_>>(),
                "removedAutoMemoryLinkIdsTruncated": removed_link_ids.len() > 25,
                "staleGraphResultsEvicted": stale_graph_results_evicted,
                "graphResultEvictions": graph_evictions,
                "durableMutation": items_collected > 0,
                "dryRun": self.options.dry_run,
            })),
        )
    }

    fn execute_spec_pack(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let started = Instant::now();
        let workspace_path = self.normalized_workspace_path();
        let Some(database_path) = self.resolve_database_path() else {
            let message =
                "Speculative pack pre-assembly requires a workspace or database path".to_owned();
            return steward_job_failure(
                "ee.steward.spec_pack.error.v1",
                "spec_pack_database_unresolved",
                message,
                self.options.dry_run,
                None,
                "ee init --workspace .",
            );
        };
        if !database_path.exists() {
            return (
                RunOutcome::Skipped,
                Some(0),
                Some(format!(
                    "Workspace database does not exist: {}",
                    database_path.display()
                )),
                Some(json!({
                    "schema": "ee.steward.spec_pack.v1",
                    "jobType": JobType::SpecPack.as_str(),
                    "status": "skipped_missing_store",
                    "assembledCount": 0,
                    "degradedCodes": [spec_pack::SPEC_PACK_RING_EMPTY_CODE],
                    "telemetryEvents": [],
                    "sideEffectFree": true,
                    "durableMutation": false,
                })),
            );
        }

        let (workspace_id, ring_path) = match crate::core::context::spec_pack_ring_path(
            &workspace_path,
            Some(&database_path),
        ) {
            Ok(Some(resolved)) => resolved,
            Ok(None) => {
                return (
                    RunOutcome::Skipped,
                    Some(0),
                    Some("L2 pack cache is disabled; speculative pre-assembly skipped".to_owned()),
                    Some(json!({
                        "schema": "ee.steward.spec_pack.v1",
                        "jobType": JobType::SpecPack.as_str(),
                        "status": "skipped_l2_disabled",
                        "assembledCount": 0,
                        "degradedCodes": [],
                        "telemetryEvents": [],
                        "sideEffectFree": true,
                        "durableMutation": false,
                    })),
                );
            }
            Err(error) => {
                return steward_job_failure(
                    "ee.steward.spec_pack.error.v1",
                    "spec_pack_ring_unresolved",
                    error,
                    self.options.dry_run,
                    Some(&database_path),
                    "ee doctor --json",
                );
            }
        };

        let durable_ring = match spec_pack::load_durable_spec_pack_ring(&ring_path) {
            Ok(ring) => ring,
            Err(error) => {
                return steward_job_failure(
                    "ee.steward.spec_pack.error.v1",
                    "spec_pack_ring_read_failed",
                    error,
                    self.options.dry_run,
                    Some(&database_path),
                    "ee doctor --json",
                );
            }
        };

        let config = self.options.spec_pack_config.clone().unwrap_or_default();
        if durable_ring.is_empty() {
            return (
                RunOutcome::Skipped,
                Some(0),
                Some("No recorded recent pack queries to pre-assemble".to_owned()),
                Some(json!({
                    "schema": "ee.steward.spec_pack.v1",
                    "jobType": JobType::SpecPack.as_str(),
                    "status": "ring_empty",
                    "ringEntries": 0,
                    "assembledCount": 0,
                    "degradedCodes": [spec_pack::SPEC_PACK_RING_EMPTY_CODE],
                    "telemetryEvents": [],
                    "sideEffectFree": true,
                    "durableMutation": false,
                })),
            );
        }

        let mut ring = spec_pack::RecentQueryRing::new(
            config.effective_ring_capacity(),
            config.ring_token_capacity,
        );
        let mut entries_by_hash = BTreeMap::new();
        for entry in durable_ring.entries {
            let hash = entry.observation.shape.query_shape_hash();
            ring.record(entry.observation.clone());
            entries_by_hash.insert(hash, entry);
        }
        let ring_entries = ring.len();

        let mut candidates = Vec::with_capacity(ring_entries);
        let mut fresh_skipped_count = 0u64;
        for observation in ring.entries_newest_first() {
            let hash = observation.shape.query_shape_hash();
            let Some(entry) = entries_by_hash.get(&hash) else {
                continue;
            };
            let freshness = crate::core::context::probe_spec_pack_entry_freshness(
                &workspace_path,
                Some(&database_path),
                entry,
            );
            if freshness == spec_pack::SpecPackCacheFreshness::Fresh {
                fresh_skipped_count = fresh_skipped_count.saturating_add(1);
            }
            candidates.push(spec_pack::SpecPackCandidate::new(observation, freshness));
        }

        let effective_top_k = self
            .options
            .item_limit
            .and_then(|limit| usize::try_from(limit).ok())
            .map_or_else(
                || config.effective_top_k(),
                |limit| limit.min(config.effective_top_k()).max(1),
            );
        let selected = spec_pack::select_spec_pack_candidates(candidates, effective_top_k);
        if selected.is_empty() {
            return (
                RunOutcome::Success,
                Some(0),
                None,
                Some(json!({
                    "schema": "ee.steward.spec_pack.v1",
                    "jobType": JobType::SpecPack.as_str(),
                    "status": "all_fresh",
                    "ringEntries": ring_entries,
                    "freshSkippedCount": fresh_skipped_count,
                    "selectedCount": 0,
                    "assembledCount": 0,
                    "degradedCodes": [],
                    "telemetryEvents": [],
                    "sideEffectFree": true,
                    "durableMutation": false,
                })),
            );
        }

        let current_qos = || {
            self.options
                .spec_pack_qos_override
                .unwrap_or_else(|| live_spec_pack_qos_snapshot(&workspace_path, &workspace_id))
        };
        let admission_qos = current_qos();
        let admission_verdict = spec_pack::admit_spec_pack_candidate(&config, admission_qos);
        let mut telemetry_events = Vec::new();
        let mut degraded_codes: BTreeSet<&'static str> = BTreeSet::new();
        let ts_now = || {
            self.options
                .as_of
                .clone()
                .unwrap_or_else(|| Utc::now().to_rfc3339())
        };

        if admission_verdict != spec_pack::SpecPackAdmissionVerdict::Admitted {
            if let Some(first_selected) = selected.first()
                && let Some(entry) = entries_by_hash.get(&first_selected.query_shape_hash)
            {
                let event = spec_pack::SpecPackTelemetryEvent::admission(
                    ts_now(),
                    &entry.observation.shape,
                    admission_qos,
                    admission_verdict,
                );
                degraded_codes.extend(event.degraded_codes.iter().copied());
                telemetry_events.push(event);
            } else if let Some(code) = admission_verdict.degraded_code() {
                degraded_codes.insert(code);
            }
            return (
                RunOutcome::Skipped,
                Some(0),
                Some(format!(
                    "Speculative pack admission denied ({:?})",
                    admission_verdict
                )),
                Some(json!({
                    "schema": "ee.steward.spec_pack.v1",
                    "jobType": JobType::SpecPack.as_str(),
                    "status": "admission_denied",
                    "admissionVerdict": admission_verdict,
                    "ringEntries": ring_entries,
                    "freshSkippedCount": fresh_skipped_count,
                    "selectedCount": selected.len(),
                    "assembledCount": 0,
                    "degradedCodes": degraded_codes.into_iter().collect::<Vec<_>>(),
                    "telemetryEvents": telemetry_events,
                    "sideEffectFree": true,
                    "durableMutation": false,
                })),
            );
        }

        if self.options.dry_run {
            for candidate in &selected {
                if let Some(entry) = entries_by_hash.get(&candidate.query_shape_hash) {
                    telemetry_events.push(spec_pack::SpecPackTelemetryEvent::admission(
                        ts_now(),
                        &entry.observation.shape,
                        admission_qos,
                        admission_verdict,
                    ));
                }
            }
            return (
                RunOutcome::Success,
                Some(0),
                None,
                Some(json!({
                    "schema": "ee.steward.spec_pack.v1",
                    "jobType": JobType::SpecPack.as_str(),
                    "status": "dry_run",
                    "admissionVerdict": admission_verdict,
                    "ringEntries": ring_entries,
                    "freshSkippedCount": fresh_skipped_count,
                    "selectedCount": selected.len(),
                    "assembledCount": 0,
                    "dryRun": true,
                    "degradedCodes": [],
                    "telemetryEvents": telemetry_events,
                    "sideEffectFree": true,
                    "durableMutation": false,
                })),
            );
        }

        let mut assembled_count = 0u64;
        let mut aborted_count = 0u64;
        let ttl_seconds = config.effective_ttl_seconds();
        let remaining_deadline = self.options.time_limit_ms.map(Duration::from_millis);

        for candidate in &selected {
            let Some(entry) = entries_by_hash.get(&candidate.query_shape_hash).cloned() else {
                continue;
            };
            let shape = &entry.observation.shape;
            let live_qos = current_qos();

            if self.cancellation_requested() || budget.should_cancel() {
                aborted_count = aborted_count.saturating_add(1);
                telemetry_events.push(
                    spec_pack::SpecPackTelemetryEvent::for_phase(
                        ts_now(),
                        spec_pack::SpecPackPhase::Abort,
                        shape,
                        live_qos,
                        admission_verdict,
                    )
                    .with_abort_reason(spec_pack::SpecPackAbortReason::Shutdown),
                );
                break;
            }

            let live_verdict = spec_pack::admit_spec_pack_candidate(&config, live_qos);
            if live_verdict != spec_pack::SpecPackAdmissionVerdict::Admitted {
                aborted_count = aborted_count.saturating_add(1);
                let abort_event = spec_pack::SpecPackTelemetryEvent::for_phase(
                    ts_now(),
                    spec_pack::SpecPackPhase::Abort,
                    shape,
                    live_qos,
                    live_verdict,
                )
                .with_abort_reason(spec_pack::SpecPackAbortReason::ForegroundRequestArrived);
                degraded_codes.extend(abort_event.degraded_codes.iter().copied());
                telemetry_events.push(abort_event);
                break;
            }

            let prep_pack_id = format!(
                "pack_prep_{}",
                candidate
                    .query_shape_hash
                    .strip_prefix("blake3:")
                    .unwrap_or(&candidate.query_shape_hash)
                    .chars()
                    .take(32)
                    .collect::<String>()
            );
            telemetry_events.push(
                spec_pack::SpecPackTelemetryEvent::for_phase(
                    ts_now(),
                    spec_pack::SpecPackPhase::Prepare,
                    shape,
                    live_qos,
                    admission_verdict,
                )
                .with_surface_pack_id(prep_pack_id.clone())
                .with_ttl_seconds(ttl_seconds),
            );

            let candidate_started = Instant::now();
            let _concurrency_guard = SpecPackConcurrencyGuard::acquire(&workspace_id);
            let run_result = crate::core::context::run_speculative_context_pack(
                &workspace_path,
                &entry.request,
                self.options.cancellation_flag.as_deref(),
                remaining_deadline,
            );
            drop(_concurrency_guard);
            let candidate_elapsed_ms = millis_to_u64(candidate_started.elapsed());
            budget.record(ResourceType::TimeMs, candidate_elapsed_ms);

            match run_result {
                Ok(outcome) => {
                    let surface_pack_id = outcome
                        .pack_hash
                        .as_deref()
                        .map(|hash| {
                            format!(
                                "pack_spec_{}",
                                hash.strip_prefix("blake3:")
                                    .unwrap_or(hash)
                                    .chars()
                                    .take(64)
                                    .collect::<String>()
                            )
                        })
                        .unwrap_or(prep_pack_id);
                    telemetry_events.push(
                        spec_pack::SpecPackTelemetryEvent::for_phase(
                            ts_now(),
                            spec_pack::SpecPackPhase::Run,
                            shape,
                            live_qos,
                            admission_verdict,
                        )
                        .with_surface_pack_id(surface_pack_id.clone())
                        .with_ttl_seconds(ttl_seconds)
                        .with_tokens_used(outcome.tokens_used)
                        .with_elapsed_ms(candidate_elapsed_ms),
                    );
                    if let Some(ref stored_key) = outcome.stored_l2_key {
                        if !outcome.l2_cache_hit {
                            assembled_count = assembled_count.saturating_add(1);
                            budget.record(ResourceType::Items, 1);
                            telemetry_events.push(
                                spec_pack::SpecPackTelemetryEvent::for_phase(
                                    ts_now(),
                                    spec_pack::SpecPackPhase::Store,
                                    shape,
                                    live_qos,
                                    admission_verdict,
                                )
                                .with_surface_pack_id(surface_pack_id)
                                .with_ttl_seconds(ttl_seconds)
                                .with_tokens_used(outcome.tokens_used)
                                .with_elapsed_ms(candidate_elapsed_ms),
                            );
                        }
                        let mut refreshed = entry;
                        refreshed.request.last_database_generation = outcome.database_generation;
                        refreshed.request.last_index_generation = outcome.index_generation;
                        refreshed.request.last_graph_generation = outcome.graph_generation;
                        refreshed.request.last_personalization_generation =
                            outcome.personalization_generation;
                        refreshed.request.last_l2_key = Some(stored_key.clone());
                        let _ = spec_pack::record_durable_spec_pack_entry(
                            &ring_path, refreshed, &config,
                        );
                    }
                }
                Err(
                    crate::core::context::ContextPackError::Cancelled(_)
                    | crate::core::context::ContextPackError::DeadlineExceeded(_),
                ) => {
                    aborted_count = aborted_count.saturating_add(1);
                    telemetry_events.push(
                        spec_pack::SpecPackTelemetryEvent::for_phase(
                            ts_now(),
                            spec_pack::SpecPackPhase::Abort,
                            shape,
                            live_qos,
                            admission_verdict,
                        )
                        .with_abort_reason(spec_pack::SpecPackAbortReason::Shutdown)
                        .with_elapsed_ms(candidate_elapsed_ms),
                    );
                    break;
                }
                Err(error) => {
                    aborted_count = aborted_count.saturating_add(1);
                    tracing::debug!(
                        target: "ee::steward",
                        event = "spec_pack_candidate_failed",
                        query_shape_hash = %candidate.query_shape_hash,
                        error = %error,
                    );
                }
            }
        }

        let total_elapsed_ms = millis_to_u64(started.elapsed());
        let outcome = if self.cancellation_requested() && assembled_count == 0 {
            RunOutcome::Cancelled
        } else {
            RunOutcome::Success
        };
        (
            outcome,
            Some(assembled_count),
            None,
            Some(json!({
                "schema": "ee.steward.spec_pack.v1",
                "jobType": JobType::SpecPack.as_str(),
                "status": if assembled_count > 0 { "warmed" } else { "completed" },
                "admissionVerdict": admission_verdict,
                "ringEntries": ring_entries,
                "freshSkippedCount": fresh_skipped_count,
                "selectedCount": selected.len(),
                "assembledCount": assembled_count,
                "abortedCount": aborted_count,
                "elapsedMs": total_elapsed_ms,
                "degradedCodes": degraded_codes.into_iter().collect::<Vec<_>>(),
                "telemetryEvents": telemetry_events,
                "sideEffectFree": true,
                "durableMutation": false,
            })),
        )
    }

    fn execute_custom_job(&self) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        (
            RunOutcome::Skipped,
            Some(0),
            Some("Custom steward jobs require an explicit extension handler.".to_owned()),
            Some(json!({
                "schema": "ee.steward.custom_job.v1",
                "jobType": JobType::Custom.as_str(),
                "outcome": "skipped",
                "durableMutation": false,
            })),
        )
    }

    fn execute_team_steward(
        &self,
        budget: &mut JobBudgetState,
    ) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
        let started = Instant::now();
        let workspace_path = self.normalized_workspace_path();
        let Some(database_path) = self.resolve_database_path() else {
            return (
                RunOutcome::Success,
                Some(0),
                None,
                Some(json!({
                    "schema": "ee.steward.team_steward.v1",
                    "jobType": JobType::TeamSteward.as_str(),
                    "storageStatus": "unresolved",
                    "wouldSync": false,
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                })),
            );
        };
        if !database_path.exists() {
            return (
                RunOutcome::Success,
                Some(0),
                None,
                Some(json!({
                    "schema": "ee.steward.team_steward.v1",
                    "jobType": JobType::TeamSteward.as_str(),
                    "storageStatus": "missing",
                    "wouldSync": false,
                    "dryRun": self.options.dry_run,
                    "durableMutation": false,
                })),
            );
        }
        let connection = match DbConnection::open_file(&database_path) {
            Ok(connection) => connection,
            Err(error) => {
                return (
                    RunOutcome::Failed,
                    Some(0),
                    Some(format!("Failed to open team store: {error}")),
                    Some(json!({
                        "schema": "ee.steward.team_steward.v1",
                        "jobType": JobType::TeamSteward.as_str(),
                        "storageStatus": "error",
                        "wouldSync": false,
                        "dryRun": self.options.dry_run,
                        "durableMutation": false,
                    })),
                );
            }
        };
        let plan = match if self.options.dry_run {
            crate::mesh::team::plan_team_steward_once(&connection)
        } else {
            crate::mesh::team::execute_team_steward_once(&connection, Some(&workspace_path))
        } {
            Ok(plan) => plan,
            Err(error) => {
                return (
                    RunOutcome::Success,
                    Some(0),
                    None,
                    Some(json!({
                        "schema": "ee.steward.team_steward.v1",
                        "jobType": JobType::TeamSteward.as_str(),
                        "storageStatus": "no_team",
                        "message": error.to_string(),
                        "wouldSync": false,
                        "dryRun": self.options.dry_run,
                        "durableMutation": false,
                    })),
                );
            }
        };
        let mut sync_contacted = false;
        let mut sync_error = None;
        if !self.options.dry_run && plan.ran_sync {
            match crate::mesh::foreground_cli::run_mesh_sync_once_from_paths(
                &workspace_path,
                &database_path,
            ) {
                Ok(report) => sync_contacted = report.contacted_peers,
                Err(error) => sync_error = Some(error),
            }
        }
        budget.record(ResourceType::Items, 1);
        budget.record(ResourceType::TimeMs, millis_to_u64(started.elapsed()));
        (
            RunOutcome::Success,
            Some(1),
            None,
            Some(json!({
                "schema": "ee.steward.team_steward.v1",
                "jobType": JobType::TeamSteward.as_str(),
                "storageStatus": "ready",
                "teamId": plan.team_id,
                "outcome": plan.outcome,
                "reason": plan.reason,
                "wouldSync": plan.ran_sync,
                "syncAttempted": !self.options.dry_run && plan.ran_sync,
                "syncContacted": sync_contacted,
                "syncError": sync_error,
                "paused": plan.paused,
                "activeMemberCount": plan.active_member_count,
                "workspace": workspace_path.display().to_string(),
                "dryRun": self.options.dry_run,
                "durableMutation": !self.options.dry_run
                    && (plan.applied_additions > 0 || plan.applied_removals > 0),
                "appliedAdditions": plan.applied_additions,
                "appliedRemovals": plan.applied_removals,
                "stalledCursors": plan.stalled_cursors,
            })),
        )
    }

    fn resolve_database_path(&self) -> Option<PathBuf> {
        self.options.database_path.clone().or_else(|| {
            self.options.workspace_path.as_ref().and_then(|workspace| {
                let normalized = normalize_runner_workspace_path(workspace);
                crate::core::config_surface::resolve_workspace_database_path(&normalized, None).ok()
            })
        })
    }

    fn resolve_workspace_id(&self, connection: &DbConnection) -> Result<String, String> {
        if let Some(workspace_id) = self.options.workspace_id.as_ref() {
            return Ok(workspace_id.clone());
        }

        if let Some(workspace_path) = self.options.workspace_path.as_ref() {
            let workspace_path = normalize_runner_workspace_path(workspace_path);
            let requested = crate::core::workspace::stable_workspace_id(&workspace_path);
            return crate::core::workspace::bound_workspace_id_or_hash(
                connection,
                &requested,
                &[workspace_path.as_path()],
            )
            .map_err(|error| {
                format!(
                    "Failed to query workspace path {}: {}",
                    workspace_path.display(),
                    error.message()
                )
            });
        }

        let workspaces = connection
            .list_workspaces()
            .map_err(|error| format!("Failed to list workspaces: {error}"))?;
        if let [workspace] = workspaces.as_slice() {
            return Ok(workspace.id.clone());
        }

        Err("Could not resolve a unique workspace row for decay sweep".to_owned())
    }

    fn resolve_pack_l2_workspace_id(&self, workspace_path: &Path) -> String {
        if let Some(workspace_id) = self.options.workspace_id.as_ref() {
            return workspace_id.clone();
        }

        if let Some(database_path) = self.resolve_database_path().filter(|path| path.exists()) {
            if let Ok(connection) = DbConnection::open_file(&database_path) {
                let requested = crate::core::workspace::stable_workspace_id(workspace_path);
                if let Ok(workspace_id) = crate::core::workspace::bound_workspace_id_or_hash(
                    &connection,
                    &requested,
                    &[workspace_path],
                ) {
                    return workspace_id;
                }
            }
        }

        crate::core::workspace::stable_workspace_id(workspace_path)
    }

    fn graph_link_limit(&self) -> Result<Option<u32>, String> {
        match self.options.item_limit {
            Some(limit) => u32::try_from(limit)
                .map(Some)
                .map_err(|_| "Graph centrality link limit exceeds u32".to_owned()),
            None => Ok(None),
        }
    }

    fn normalized_workspace_path(&self) -> PathBuf {
        self.options.workspace_path.as_ref().map_or_else(
            || normalize_runner_workspace_path(Path::new(".")),
            |workspace| normalize_runner_workspace_path(workspace),
        )
    }

    fn open_workspace_database_for_job(
        &self,
        schema: &'static str,
        code_prefix: &'static str,
        repair: &'static str,
    ) -> Result<OpenedWorkspaceDatabase, JobWorkResult> {
        let Some(database_path) = self.resolve_database_path() else {
            let message = format!(
                "{} requires a database path or workspace path with .ee/ee.db",
                code_prefix
            );
            return Err(steward_job_failure(
                schema,
                &format!("{code_prefix}_database_unresolved"),
                message,
                self.options.dry_run,
                None,
                repair,
            ));
        };
        if self.options.dry_run && !database_path.exists() {
            let message = format!(
                "Dry-run {} database does not exist: {}",
                code_prefix,
                database_path.display()
            );
            return Err(steward_job_failure(
                schema,
                &format!("{code_prefix}_database_missing"),
                message,
                true,
                Some(&database_path),
                "ee init --workspace .",
            ));
        }

        let connection = match if self.options.dry_run {
            DbConnection::open_schema_only(&database_path)
        } else {
            DbConnection::open_file(&database_path)
        } {
            Ok(connection) => connection,
            Err(error) => {
                let message = format!(
                    "Failed to open {} database {}: {error}",
                    code_prefix,
                    database_path.display()
                );
                return Err(steward_job_failure(
                    schema,
                    &format!("{code_prefix}_database_open_failed"),
                    message,
                    self.options.dry_run,
                    Some(&database_path),
                    "ee init --workspace .",
                ));
            }
        };
        if !self.options.dry_run {
            if let Err(error) = connection.migrate() {
                let message = format!("Failed to migrate {code_prefix} database: {error}");
                return Err(steward_job_failure(
                    schema,
                    &format!("{code_prefix}_migration_failed"),
                    message,
                    false,
                    Some(&database_path),
                    "ee doctor --json",
                ));
            }
        }

        let workspace_id = match self.resolve_workspace_id(&connection) {
            Ok(workspace_id) => workspace_id,
            Err(message) => {
                return Err(steward_job_failure(
                    schema,
                    &format!("{code_prefix}_workspace_unresolved"),
                    message,
                    self.options.dry_run,
                    Some(&database_path),
                    repair,
                ));
            }
        };

        Ok(OpenedWorkspaceDatabase {
            connection,
            database_path,
            workspace_id,
        })
    }

    /// Run all pending jobs in priority order.
    pub fn run_pending(&mut self) -> RunnerReport {
        let started_at = chrono::Utc::now().to_rfc3339();
        let mut results = Vec::new();
        let mut succeeded = 0u32;
        let mut failed = 0u32;
        let mut skipped = 0u32;
        let mut was_cancelled = false;

        let pending_ids: Vec<String> = self
            .ledger
            .pending_by_priority()
            .iter()
            .map(|j| j.id.clone())
            .collect();

        for job_id in pending_ids {
            let now = chrono::Utc::now().to_rfc3339();
            if let Some(result) = self.run_job(&job_id, &now) {
                match result.outcome {
                    RunOutcome::Success => succeeded += 1,
                    RunOutcome::Failed | RunOutcome::TimedOut => failed += 1,
                    RunOutcome::Skipped => skipped += 1,
                    RunOutcome::Cancelled => {
                        was_cancelled = true;
                        failed += 1;
                    }
                }

                let should_stop = result.outcome == RunOutcome::Cancelled
                    || (result.outcome == RunOutcome::Failed && !self.options.continue_on_error);

                results.push(result);

                if should_stop {
                    break;
                }
            }
        }

        let completed_at = chrono::Utc::now().to_rfc3339();
        let total_duration_ms: u64 = results.iter().map(|r| r.duration_ms).sum();

        RunnerReport {
            results,
            total_duration_ms,
            succeeded,
            failed,
            skipped,
            was_cancelled,
            started_at,
            completed_at,
        }
    }

    /// Run a specific job type.
    pub fn run_job_type(&mut self, job_type: JobType, context: Option<String>) -> JobRunResult {
        let job_id = self.ledger.next_job_id();
        self.run_job_type_with_id(job_id, job_type, context)
    }

    /// Run a specific job type under a caller-chosen job ID.
    ///
    /// [`Self::run_job_type`] numbers jobs from this runner's ledger, so every
    /// new runner starts again at `job-000001`. Callers that keep results
    /// beyond one runner, such as the CLI job history, pass an ID that is
    /// unique across runs instead.
    pub fn run_job_type_with_id(
        &mut self,
        job_id: impl Into<String>,
        job_type: JobType,
        context: Option<String>,
    ) -> JobRunResult {
        let job_id = job_id.into();
        let timestamp = chrono::Utc::now().to_rfc3339();
        let mut job = Job::new(&job_id, job_type, &timestamp).with_priority(JobPriority::Normal);
        if let Some(context) = context {
            job = job.with_context(context);
        }
        self.ledger.add_job(job);
        self.run_job(&job_id, &timestamp).unwrap_or(JobRunResult {
            job_id,
            job_type,
            outcome: RunOutcome::Failed,
            duration_ms: 0,
            items_processed: None,
            error: Some("Failed to execute job".to_owned()),
            budget_summary: None,
            details: None,
            dry_run: self.options.dry_run,
        })
    }
}

/// A workspace-level repair marker refers to its default database and index.
/// Compare resolved identities only after publication has applied its normal
/// path checks. Explicit arguments naming those same defaults still qualify.
fn rebuilt_default_workspace_index(
    workspace_path: &Path,
    database_path: &Path,
    index_dir: &Path,
) -> bool {
    let store = workspace_path.join(".ee");
    [
        (database_path, store.join("ee.db")),
        (index_dir, store.join("index")),
    ]
    .into_iter()
    .all(|(published, expected)| {
        fs::canonicalize(published)
            .ok()
            .zip(fs::canonicalize(expected).ok())
            .is_some_and(|(published, expected)| published == expected)
    })
}

fn normalize_runner_workspace_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    absolute.canonicalize().unwrap_or(absolute)
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

fn usize_to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn millis_to_u64(elapsed: std::time::Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

fn budget_cancels_before_mutation(budget: &JobBudgetState) -> bool {
    budget.should_cancel()
        || budget
            .budgets
            .iter()
            .any(|limit| limit.on_exceed == BudgetExceedAction::Cancel && limit.limit == 0)
}

fn budget_times_out_before_mutation(budget: &JobBudgetState) -> bool {
    budget.check_budgets().iter().any(|violation| {
        violation.resource == ResourceType::TimeMs && violation.action == BudgetExceedAction::Cancel
    }) || budget.budgets.iter().any(|limit| {
        limit.resource == ResourceType::TimeMs
            && limit.on_exceed == BudgetExceedAction::Cancel
            && limit.limit == 0
    })
}

fn budget_stop_before_mutation(
    job_type: JobType,
    budget: &JobBudgetState,
    items_processed: u64,
    dry_run: bool,
) -> Option<JobWorkResult> {
    if !budget_cancels_before_mutation(budget) {
        return None;
    }
    let timed_out = budget_times_out_before_mutation(budget);
    Some((
        if timed_out {
            RunOutcome::TimedOut
        } else {
            RunOutcome::Cancelled
        },
        Some(items_processed),
        Some(format!("Budget exhausted during {}", job_type.as_str())),
        Some(json!({
            "schema": "ee.steward.job_cancelled.v1",
            "jobType": job_type.as_str(),
            "reason": if timed_out { "time_budget" } else { "resource_budget" },
            "durableMutation": false,
            "dryRun": dry_run,
        })),
    ))
}

fn curation_review_job_details(
    report: &CurateDispositionReport,
    runner_dry_run: bool,
    durable_mutation: bool,
    cancelled_before_mutation: bool,
    timed_out_before_mutation: bool,
) -> JsonValue {
    let report_json = serde_json::to_value(report).unwrap_or_else(|error| {
        json!({
            "schema": "ee.curate.disposition.serialization_failed.v1",
            "message": error.to_string(),
        })
    });
    let mut details = json!({
        "schema": "ee.steward.curation_review.v1",
        "jobType": JobType::CurationReview.as_str(),
        "workspaceId": report.workspace_id.as_str(),
        "workspacePath": report.workspace_path.as_str(),
        "databasePath": report.database_path.as_str(),
        "command": report.command,
        "summary": &report.summary,
        "degraded": &report.degraded,
        "nextAction": report.next_action.as_str(),
        "report": report_json,
        "dryRun": runner_dry_run,
        "durableMutation": durable_mutation,
    });

    if let Some(object) = details.as_object_mut() {
        if cancelled_before_mutation {
            object.insert("cancelledBeforeMutation".to_owned(), JsonValue::Bool(true));
        }
        if timed_out_before_mutation {
            object.insert("timedOutBeforeMutation".to_owned(), JsonValue::Bool(true));
        }
    }

    details
}

fn backup_export_job_details(
    workspace_path: &Path,
    report: &BackupCreateReport,
    runner_dry_run: bool,
    durable_mutation: bool,
    cancelled_before_mutation: bool,
) -> JsonValue {
    let backup_json = report.data_json();
    let mut details = json!({
        "schema": "ee.steward.backup_export.v1",
        "jobType": JobType::BackupExport.as_str(),
        "workspacePath": workspace_path.display().to_string(),
        "workspaceId": report.workspace_id.as_str(),
        "databasePath": report.database_path.as_str(),
        "backupPath": report.backup_path.as_str(),
        "manifestPath": report.manifest_path.as_str(),
        "recordsPath": report.records_path.as_str(),
        "operation": "backup_create",
        "status": report.status.as_str(),
        "totalRecords": report.total_records,
        "verificationStatus": report.verification_status.as_str(),
        "backup": backup_json,
        "durableMutation": durable_mutation,
        "dryRun": runner_dry_run,
    });

    if cancelled_before_mutation {
        if let Some(object) = details.as_object_mut() {
            object.insert("cancelledBeforeMutation".to_owned(), JsonValue::Bool(true));
        }
    }

    details
}

fn qos_throttle_decision_for_steward_job(
    workspace_path: &Path,
    job_type: JobType,
    budget: &JobBudgetState,
    planned_items: u32,
    checkpoint: crate::core::qos::QosThrottleCheckpoint,
    may_yield: bool,
    now_epoch_ms: u64,
) -> crate::core::qos::QosBackgroundThrottleDecision {
    let workspace_identity = workspace_path.to_string_lossy();
    let summary = crate::core::qos::summarize_qos_lane_registry(
        workspace_path,
        &workspace_identity,
        now_epoch_ms,
    );
    let remaining_item_budget = budget
        .remaining(ResourceType::Items)
        .and_then(|remaining| u32::try_from(remaining).ok())
        .map_or(planned_items, |remaining| remaining.min(planned_items));
    let minimum_item_budget = if planned_items == 0 { 0 } else { 1 };

    crate::core::qos::decide_background_throttle(
        &summary,
        crate::core::qos::QosBackgroundThrottleInput {
            lane: qos_lane_for_steward_job(job_type),
            checkpoint,
            remaining_item_budget,
            minimum_item_budget,
            may_yield,
        },
    )
}

const fn qos_lane_for_steward_job(job_type: JobType) -> crate::core::qos::QosLane {
    match job_type {
        JobType::HealthCheck => crate::core::qos::QosLane::BackgroundDerived,
        _ => crate::core::qos::QosLane::MaintenanceSteward,
    }
}

fn with_qos_throttle_detail(
    mut details: JsonValue,
    decision: &crate::core::qos::QosBackgroundThrottleDecision,
) -> JsonValue {
    if decision.behavior_changed() {
        if let Some(object) = details.as_object_mut() {
            object.insert("qosThrottle".to_owned(), json!(decision));
        }
    }
    details
}

fn current_epoch_millis() -> u64 {
    u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0)
}

struct OpenedWorkspaceDatabase {
    connection: DbConnection,
    database_path: PathBuf,
    workspace_id: String,
}

fn steward_gc_graph_types() -> &'static [GraphSnapshotType] {
    &[
        GraphSnapshotType::MemoryLinks,
        GraphSnapshotType::SessionGraph,
        GraphSnapshotType::ProcedureGraph,
        GraphSnapshotType::EvidenceGraph,
        GraphSnapshotType::Composite,
        GraphSnapshotType::CausalEvidence,
        GraphSnapshotType::RevisionDag,
        GraphSnapshotType::RuleProvenance,
        GraphSnapshotType::ContradictionSubgraph,
    ]
}

fn steward_pack_l2_cache(
    workspace_path: &Path,
    workspace_id: &str,
) -> Result<Option<PackL2Cache>, String> {
    let Some(config) = steward_pack_l2_config(workspace_path)? else {
        return Ok(None);
    };
    let root = if config.root.as_os_str().is_empty() {
        steward_pack_l2_default_root()
    } else {
        config.root
    };
    let workspace_root = root.join(steward_pack_l2_workspace_component(workspace_id));
    Ok(Some(PackL2Cache::new(
        workspace_root,
        PackL2CacheOptions::new(config.max_bytes, config.max_age)
            .with_max_entry_bytes(config.max_entry_bytes),
    )))
}

struct StewardPackL2Config {
    root: PathBuf,
    max_bytes: u64,
    max_entry_bytes: u64,
    max_age: Duration,
}

fn steward_pack_l2_config(workspace_path: &Path) -> Result<Option<StewardPackL2Config>, String> {
    let project = steward_workspace_config(workspace_path, "steward cache pruning")?;
    let project_l2 = project.as_ref().map(|config| &config.cache.pack_l2);
    let disabled_by_env = steward_read_env_bool(EnvVar::L2PackCacheDisable).unwrap_or(false);
    let enabled = !disabled_by_env && project_l2.and_then(|config| config.enabled).unwrap_or(true);
    if !enabled {
        return Ok(None);
    }

    let root = read_env_var(EnvVar::L2PackCacheDir)
        .map(PathBuf::from)
        .or_else(|| project_l2.and_then(|config| config.directory.clone()))
        .unwrap_or_default();
    let max_bytes = steward_read_env_u64(EnvVar::L2PackCacheBytes)
        .or_else(|| project_l2.and_then(|config| config.max_bytes))
        .unwrap_or(crate::cache::pack_l2::DEFAULT_MAX_BYTES);
    let max_age_days = project_l2
        .and_then(|config| config.max_age_days)
        .unwrap_or(30);

    Ok(Some(StewardPackL2Config {
        root,
        max_bytes,
        max_entry_bytes: crate::cache::pack_l2::DEFAULT_MAX_ENTRY_BYTES,
        max_age: Duration::from_secs(max_age_days.saturating_mul(24 * 60 * 60)),
    }))
}

fn steward_workspace_config(
    workspace_path: &Path,
    surface: &str,
) -> Result<Option<ConfigFile>, String> {
    let Some(contents) =
        crate::config::read_workspace_config_contents(workspace_path).map_err(|error| {
            format!(
                "{surface} skipped because workspace config could not be read under {}: {error}",
                workspace_path.display()
            )
        })?
    else {
        return Ok(None);
    };
    ConfigFile::parse(&contents)
        .map_err(|error| {
            format!(
                "{surface} skipped because workspace config under {} could not be parsed: {error}",
                workspace_path.display()
            )
        })
        .map(Some)
}

fn steward_pack_l2_default_root() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        let shm = Path::new("/dev/shm");
        if shm.is_dir() {
            shm.join("ee").join("pack-l2")
        } else {
            std::env::temp_dir().join("ee").join("pack-l2")
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::env::temp_dir().join("ee").join("pack-l2")
    }
}

fn steward_pack_l2_workspace_component(workspace_id: &str) -> String {
    workspace_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn steward_read_env_u64(var: EnvVar) -> Option<u64> {
    read_env_var(var).and_then(|raw| raw.parse::<u64>().ok())
}

fn steward_read_env_bool(var: EnvVar) -> Option<bool> {
    read_env_var(var).and_then(|raw| parse_env_bool_flag(&raw))
}

pub(crate) fn graph_snapshot_prune_limit(requested: Option<u64>) -> Result<u32, String> {
    let Some(limit) = requested else {
        return Ok(GRAPH_SNAPSHOT_PRUNE_DEFAULT_LIMIT);
    };
    u32::try_from(limit)
        .ok()
        .filter(|limit| *limit <= GRAPH_SNAPSHOT_PRUNE_DEFAULT_LIMIT)
        .ok_or_else(|| {
            format!(
                "Graph snapshot prune --item-limit exceeds {GRAPH_SNAPSHOT_PRUNE_DEFAULT_LIMIT}"
            )
        })
}

fn graph_snapshot_prune_holder_id() -> String {
    let nonce = Utc::now().timestamp_nanos_opt().map_or_else(
        || Utc::now().timestamp_micros().to_string(),
        |value| value.to_string(),
    );
    format!("ee-graph-snapshot-prune-{}-{nonce}", std::process::id())
}

fn graph_snapshot_prune_lock_id(
    workspace_id: &str,
    graph_type: GraphSnapshotType,
) -> AdvisoryLockId {
    AdvisoryLockId::new(
        "graph_snapshot_prune",
        format!("{workspace_id}:{}", graph_type.as_str()),
    )
}

fn graph_snapshot_refresh_lock_id(
    workspace_id: &str,
    graph_type: GraphSnapshotType,
) -> AdvisoryLockId {
    AdvisoryLockId::new(
        "graph_snapshot",
        format!("{workspace_id}:{}", graph_type.as_str()),
    )
}

fn acquire_graph_snapshot_prune_lock_owner<'a>(
    conn: &'a DbConnection,
    workspace_id: &str,
    graph_type: GraphSnapshotType,
) -> Result<GraphSnapshotPruneLockOwner<'a>, GraphSnapshotPruneLockError> {
    if let Err(error) = conn.ensure_advisory_locks_table() {
        return Err(GraphSnapshotPruneLockError::Storage {
            resource_type: "graph_snapshot_prune".to_owned(),
            resource_id: format!("{workspace_id}:{}", graph_type.as_str()),
            message: error.to_string(),
        });
    }

    let holder_id = graph_snapshot_prune_holder_id();
    let mut owner = GraphSnapshotPruneLockOwner {
        conn,
        lock_ids: Vec::new(),
        holder_id,
        ttl_secs: GRAPH_SNAPSHOT_PRUNE_LOCK_TTL_SECS,
    };

    for lock_id in [
        graph_snapshot_prune_lock_id(workspace_id, graph_type),
        graph_snapshot_refresh_lock_id(workspace_id, graph_type),
    ] {
        match conn.acquire_advisory_lock(
            &lock_id,
            &owner.holder_id,
            Some(GRAPH_SNAPSHOT_PRUNE_LOCK_TTL_SECS),
            Some(GRAPH_SNAPSHOT_PRUNE_LOCK_REASON),
        ) {
            Ok(AcquireLockResult::Acquired(_)) | Ok(AcquireLockResult::Expired { .. }) => {
                owner.lock_ids.push(lock_id);
            }
            Ok(AcquireLockResult::AlreadyHeld {
                holder_id,
                acquired_at,
            }) => {
                return Err(GraphSnapshotPruneLockError::Busy {
                    resource_type: lock_id.resource_type().to_owned(),
                    resource_id: lock_id.resource_id().to_owned(),
                    holder_id,
                    acquired_at,
                });
            }
            Err(error) => {
                return Err(GraphSnapshotPruneLockError::Storage {
                    resource_type: lock_id.resource_type().to_owned(),
                    resource_id: lock_id.resource_id().to_owned(),
                    message: error.to_string(),
                });
            }
        }
    }

    Ok(owner)
}

fn steward_index_cancelled(
    job_type: JobType,
    reason: CancelReason,
    dry_run: bool,
    control: &crate::core::index::IndexOperationControl,
    phase: &str,
) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
    let timed_out = reason.chain().any(|cause| {
        matches!(
            cause.kind,
            asupersync::CancelKind::Deadline | asupersync::CancelKind::Timeout
        )
    });
    let message = format!("Index maintenance {phase} cancelled: {reason}");
    let queued_jobs_changed = control.queued_jobs_changed();
    (
        if timed_out {
            RunOutcome::TimedOut
        } else {
            RunOutcome::Cancelled
        },
        Some(0),
        Some(message.clone()),
        Some(json!({
            "schema": "ee.steward.index_cancelled.v1",
            "jobType": job_type.as_str(),
            "phase": phase,
            "cancelReason": reason,
            "dryRun": dry_run,
            "indexPublished": false,
            "queuedJobsChanged": queued_jobs_changed,
            "durableMutation": queued_jobs_changed,
            "message": message,
        })),
    )
}

fn steward_job_failure(
    schema: &'static str,
    code: &str,
    message: String,
    dry_run: bool,
    database_path: Option<&Path>,
    repair: &str,
) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
    (
        RunOutcome::Failed,
        None,
        Some(message.clone()),
        Some(json!({
            "schema": schema,
            "code": code,
            "databasePath": database_path.map(|path| path.display().to_string()),
            "dryRun": dry_run,
            "durableMutation": false,
            "message": message,
            "repair": repair,
        })),
    )
}

fn index_rebuild_job_details(
    database_path: &Path,
    preflight: &crate::core::index::IndexRebuildReport,
    report: Option<&crate::core::index::IndexRebuildReport>,
    dry_run: bool,
    durable_mutation: bool,
) -> JsonValue {
    json!({
        "schema": "ee.steward.index_rebuild.v1",
        "jobType": JobType::IndexRebuild.as_str(),
        "databasePath": database_path.display().to_string(),
        "preflight": preflight.data_json(),
        "result": report.map(crate::core::index::IndexRebuildReport::data_json),
        "dryRun": dry_run,
        "durableMutation": durable_mutation,
    })
}

fn index_coalesce_job_details(
    preflight: &crate::core::index::IndexProcessingReport,
    report: Option<&crate::core::index::IndexProcessingReport>,
    dry_run: bool,
    durable_mutation: bool,
) -> JsonValue {
    json!({
        "schema": "ee.steward.index_coalesce.v1",
        "jobType": JobType::IndexCoalesce.as_str(),
        "preflight": preflight.data_json(),
        "result": report.map(crate::core::index::IndexProcessingReport::data_json),
        "dryRun": dry_run,
        "durableMutation": durable_mutation,
    })
}

/// Append-only creation-audit payload for a steward consolidation candidate,
/// mirroring the `ee.audit.curation_candidate_create.v1` shape every other
/// candidate producer writes, plus the selector provenance fields.
fn consolidation_candidate_create_audit_details(
    workspace_id: &str,
    candidate: &ConsolidationCandidatePlan,
    source_type: &str,
) -> String {
    serde_json::json!({
        "schema": "ee.audit.curation_candidate_create.v1",
        "candidateId": candidate.candidate_id.as_str(),
        "candidateType": "consolidate",
        "proposalSource": "steward.consolidation_pass",
        "workspaceId": workspace_id,
        "targetMemoryId": candidate.target_memory_id.as_str(),
        "sourceType": source_type,
        "sourceId": candidate.source_memory_id.as_str(),
        "confidence": 0.82,
        "reason": candidate.reason.as_str(),
        "algorithm": CONSOLIDATION_SIEVE_ALGORITHM,
        "objectiveScore": candidate.objective_score,
    })
    .to_string()
}

#[cfg(test)]
thread_local! {
    static CONSOLIDATION_PASS_FAIL_PHASE: std::cell::RefCell<Option<&'static str>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn set_consolidation_pass_fail_phase(phase: Option<&'static str>) {
    CONSOLIDATION_PASS_FAIL_PHASE.with(|slot| *slot.borrow_mut() = phase);
}

/// Failure injection around the durable consolidation-candidate insert.
/// Returns the synthetic failure message when the armed phase matches;
/// a no-op outside `cfg(test)`.
fn maybe_inject_consolidation_pass_failure(
    phase: &'static str,
    candidate: &ConsolidationCandidatePlan,
) -> Option<String> {
    #[cfg(not(test))]
    let _ = (phase, candidate);
    #[cfg(test)]
    {
        let armed = CONSOLIDATION_PASS_FAIL_PHASE
            .with(|slot| (*slot.borrow()).filter(|armed_phase| *armed_phase == phase));
        if armed.is_some() {
            return Some(format!(
                "Injected consolidation_pass failure at phase {phase} for candidate {}.",
                candidate.candidate_id
            ));
        }
    }
    None
}

fn consolidation_pass_details(
    opened: &OpenedWorkspaceDatabase,
    selection: &ConsolidationCandidateSelection,
    inserted: u64,
    already_pending: u64,
    dry_run: bool,
    durable_mutation: bool,
) -> JsonValue {
    json!({
        "schema": "ee.steward.consolidation_pass.v1",
        "jobType": JobType::ConsolidationPass.as_str(),
        "workspaceId": opened.workspace_id,
        "databasePath": opened.database_path.display().to_string(),
        "plannedCandidates": selection.candidates.len(),
        "selector": {
            "algorithm": CONSOLIDATION_SIEVE_ALGORITHM,
            "consideredCandidates": selection.considered_candidates,
            "selectedCandidates": selection.candidates.len(),
            "maxCandidates": selection.max_candidates,
            "objectiveValue": selection.objective_value,
        },
        "insertedCandidates": inserted,
        "alreadyPendingCandidates": already_pending,
        "candidateIds": selection.candidates
            .iter()
            .map(|candidate| candidate.candidate_id.as_str())
            .collect::<Vec<_>>(),
        "dryRun": dry_run,
        "durableMutation": durable_mutation,
    })
}

fn graph_centrality_failure(
    code: &'static str,
    message: String,
    dry_run: bool,
    database_path: Option<&Path>,
) -> (RunOutcome, Option<u64>, Option<String>, Option<JsonValue>) {
    (
        RunOutcome::Failed,
        None,
        Some(message.clone()),
        Some(graph_centrality_error_details(
            code,
            message,
            dry_run,
            database_path,
        )),
    )
}

fn graph_centrality_error_details(
    code: &'static str,
    message: String,
    dry_run: bool,
    database_path: Option<&Path>,
) -> JsonValue {
    let mut details = json!({
        "schema": GRAPH_CENTRALITY_ERROR_SCHEMA_V1,
        "code": code,
        "command": "steward graph-centrality-refresh",
        "dryRun": dry_run,
        "durableMutation": false,
        "message": message,
        "repair": "ee init --workspace . && ee daemon --foreground --once --job centrality_refresh --dry-run --json",
    });
    if let (Some(object), Some(path)) = (details.as_object_mut(), database_path) {
        object.insert(
            "databasePath".to_owned(),
            JsonValue::String(path.display().to_string()),
        );
    }
    details
}

fn graph_centrality_job_details(
    workspace_id: &str,
    preflight: &crate::graph::GraphRefreshJobReport,
    result: Option<&crate::graph::GraphRefreshJobReport>,
    dry_run: bool,
    durable_mutation: bool,
) -> JsonValue {
    json!({
        "schema": GRAPH_CENTRALITY_JOB_SCHEMA_V1,
        "command": "steward graph-centrality-refresh",
        "workspaceId": workspace_id,
        "dryRun": dry_run,
        "durableMutation": durable_mutation,
        "sideEffectClass": if durable_mutation { "derived_graph_snapshot" } else { "report_only" },
        "preflight": preflight.data_json(),
        "result": result.map(crate::graph::GraphRefreshJobReport::data_json),
    })
}

// ============================================================================
// EE-207: Foreground Daemon Mode
// ============================================================================

/// Schema identifier for foreground daemon reports.
pub const DAEMON_FOREGROUND_SCHEMA_V1: &str = "ee.steward.daemon_foreground.v1";

/// Default number of daemon ticks for bounded foreground runs.
pub const DEFAULT_DAEMON_FOREGROUND_TICK_LIMIT: u32 = 1;

/// Default delay between foreground daemon ticks.
pub const DEFAULT_DAEMON_FOREGROUND_INTERVAL_MS: u64 = 1_000;

/// Maximum number of reports retained by a bounded foreground daemon run.
pub const MAX_DAEMON_FOREGROUND_TICK_LIMIT: u32 = 1_000;

/// Maximum delay between foreground daemon ticks.
pub const MAX_DAEMON_FOREGROUND_INTERVAL_MS: u64 = 60_000;

const DAEMON_FOREGROUND_SLEEP_SLICE_MS: u64 = 250;

/// Options for running the optional daemon in the foreground.
#[derive(Clone, Debug)]
pub struct DaemonForegroundOptions {
    pub workspace: String,
    pub tick_limit: u32,
    pub interval_ms: u64,
    pub dry_run: bool,
    pub job_types: Vec<JobType>,
    pub runner_options: RunnerOptions,
}

impl DaemonForegroundOptions {
    #[must_use]
    pub fn new(workspace: impl Into<String>) -> Self {
        Self {
            workspace: workspace.into(),
            tick_limit: DEFAULT_DAEMON_FOREGROUND_TICK_LIMIT,
            interval_ms: DEFAULT_DAEMON_FOREGROUND_INTERVAL_MS,
            dry_run: false,
            job_types: vec![JobType::DecaySweep],
            runner_options: RunnerOptions::new(),
        }
    }
}

/// One foreground daemon scheduler tick.
#[derive(Clone, Debug)]
pub struct DaemonForegroundTick {
    pub tick: u32,
    pub started_at: String,
    pub completed_at: String,
    pub report: RunnerReport,
}

impl DaemonForegroundTick {
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        json!({
            "tick": self.tick,
            "startedAt": self.started_at,
            "completedAt": self.completed_at,
            "runner": self.report.data_json(),
        })
    }
}

/// Report from a bounded foreground daemon run.
#[derive(Clone, Debug)]
pub struct DaemonForegroundReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub mode: &'static str,
    pub workspace: String,
    pub daemonized: bool,
    pub supervisor: &'static str,
    pub started_at: String,
    pub completed_at: String,
    pub tick_limit: u32,
    pub interval_ms: u64,
    pub dry_run: bool,
    pub job_types: Vec<JobType>,
    pub ticks: Vec<DaemonForegroundTick>,
}

impl DaemonForegroundReport {
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        let mut degraded = Vec::new();
        let mut seen_codes = BTreeSet::new();
        for tick in &self.ticks {
            for result in &tick.report.results {
                if let Some(entries) = result
                    .details
                    .as_ref()
                    .and_then(|details| details.get("degraded"))
                    .and_then(JsonValue::as_array)
                {
                    for entry in entries {
                        if let Some(code) = entry.get("code").and_then(JsonValue::as_str)
                            && seen_codes.insert(code.to_owned())
                        {
                            degraded.push(entry.clone());
                        }
                    }
                }
            }
        }
        json!({
            "schema": self.schema,
            "command": self.command,
            "mode": self.mode,
            "workspace": self.workspace,
            "daemonized": self.daemonized,
            "supervisor": self.supervisor,
            "startedAt": self.started_at,
            "completedAt": self.completed_at,
            "requestedTickLimit": self.tick_limit,
            "intervalMs": self.interval_ms,
            "dryRun": self.dry_run,
            "jobTypes": self
                .job_types
                .iter()
                .map(|job_type| job_type.as_str())
                .collect::<Vec<_>>(),
            "summary": {
                "tickCount": self.ticks.len(),
                "jobsRun": self.jobs_run(),
                "succeeded": self.succeeded_count(),
                "failed": self.failed_count(),
                "skipped": self.skipped_count(),
                "wasCancelled": self.was_cancelled(),
            },
            "ticks": self
                .ticks
                .iter()
                .map(DaemonForegroundTick::data_json)
                .collect::<Vec<_>>(),
            "degraded": degraded,
        })
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = String::new();
        output.push_str("ee daemon foreground\n");
        output.push_str("====================\n\n");
        output.push_str(&format!("Workspace:  {}\n", self.workspace));
        output.push_str(&format!("Started:    {}\n", self.started_at));
        output.push_str(&format!("Completed:  {}\n", self.completed_at));
        output.push_str(&format!("Ticks:      {}\n", self.ticks.len()));
        output.push_str(&format!("Jobs run:   {}\n", self.jobs_run()));
        output.push_str(&format!("Succeeded:  {}\n", self.succeeded_count()));
        output.push_str(&format!("Failed:     {}\n", self.failed_count()));
        output.push_str(&format!("Skipped:    {}\n", self.skipped_count()));
        output.push_str(&format!("Dry run:    {}\n", self.dry_run));
        output.push_str("\nMode:\n  Foreground, bounded, current process.\n");
        output.push_str("\nNext:\n  ee daemon --foreground --once --json\n");
        output
    }

    #[must_use]
    pub fn jobs_run(&self) -> usize {
        self.ticks
            .iter()
            .map(|tick| tick.report.results.len())
            .sum()
    }

    #[must_use]
    pub fn succeeded_count(&self) -> u32 {
        self.ticks.iter().map(|tick| tick.report.succeeded).sum()
    }

    #[must_use]
    pub fn failed_count(&self) -> u32 {
        self.ticks.iter().map(|tick| tick.report.failed).sum()
    }

    #[must_use]
    pub fn skipped_count(&self) -> u32 {
        self.ticks.iter().map(|tick| tick.report.skipped).sum()
    }

    #[must_use]
    pub fn was_cancelled(&self) -> bool {
        self.ticks.iter().any(|tick| tick.report.was_cancelled)
    }
}

/// Run a bounded foreground daemon loop in the current process through the
/// production Asupersync runtime.
pub fn run_daemon_foreground(
    options: &DaemonForegroundOptions,
) -> Result<DaemonForegroundReport, String> {
    let runtime = crate::core::build_cli_runtime()
        .map_err(|error| format!("Failed to build Asupersync daemon runtime: {error}"))?;
    let task_options = options.clone();
    let join = runtime
        .handle()
        .try_spawn(async move {
            let Some(cx) = Cx::current() else {
                return Outcome::Err(
                    "Asupersync daemon task started without an ambient Cx".to_owned(),
                );
            };
            run_daemon_foreground_supervised(&cx, &task_options).await
        })
        .map_err(|error| format!("Failed to spawn Asupersync daemon supervisor: {error}"))?;
    match runtime.block_on(join) {
        Outcome::Ok(report) => Ok(report),
        Outcome::Err(message) => Err(message),
        Outcome::Cancelled(reason) => Err(format!(
            "Daemon supervisor cancelled: {}",
            crate::core::outcome::cancel_message(&reason)
        )),
        Outcome::Panicked(payload) => Err(format!("Daemon supervisor panicked: {payload}")),
    }
}

/// Run a bounded foreground daemon loop under an explicit Asupersync context.
///
/// The loop is intentionally foreground-only, but each tick is checkpointed so
/// LabRuntime and production cancellation propagate before scheduling and
/// before every durable maintenance handler.
pub async fn run_daemon_foreground_supervised(
    cx: &Cx,
    options: &DaemonForegroundOptions,
) -> Outcome<DaemonForegroundReport, String> {
    if let Err(message) = validate_daemon_foreground_options(options) {
        return Outcome::Err(message);
    }

    if let Some(cancelled) = daemon_checkpoint(cx) {
        return cancelled;
    }
    let tick_capacity = match usize::try_from(options.tick_limit) {
        Ok(capacity) => capacity,
        Err(_) => {
            return Outcome::Err(
                "Daemon foreground tick limit does not fit this platform".to_owned(),
            );
        }
    };
    let started_at = chrono::Utc::now().to_rfc3339();
    let mut ticks = Vec::with_capacity(tick_capacity);

    for tick in 1..=options.tick_limit {
        if let Some(cancelled) = daemon_checkpoint(cx) {
            return cancelled;
        }
        let tick_started_at = chrono::Utc::now().to_rfc3339();
        let mut runner_options = options.runner_options.clone();
        runner_options.dry_run = options.dry_run;
        runner_options = runner_options.with_cancellation_cx(cx);
        if runner_options.workspace_path.is_none() {
            runner_options.workspace_path = Some(PathBuf::from(&options.workspace));
        }
        let mut runner = ManualRunner::new(runner_options);

        for job_type in &options.job_types {
            runner.schedule(
                *job_type,
                JobPriority::Normal,
                Some(format!("daemon foreground tick {tick}")),
            );
        }

        if let Some(cancelled) = daemon_checkpoint(cx) {
            return cancelled;
        }
        let report = runner.run_pending();
        if let Some(cancelled) = daemon_checkpoint(cx) {
            return cancelled;
        }
        ticks.push(DaemonForegroundTick {
            tick,
            started_at: tick_started_at,
            completed_at: report.completed_at.clone(),
            report,
        });

        if tick < options.tick_limit {
            if let Some(cancelled) = sleep_daemon_foreground_interval(cx, options.interval_ms).await
            {
                return cancelled;
            }
        }
    }

    Outcome::Ok(DaemonForegroundReport {
        schema: DAEMON_FOREGROUND_SCHEMA_V1,
        command: "daemon",
        mode: "foreground",
        workspace: options.workspace.clone(),
        daemonized: false,
        supervisor: "asupersync_foreground",
        started_at,
        completed_at: chrono::Utc::now().to_rfc3339(),
        tick_limit: options.tick_limit,
        interval_ms: options.interval_ms,
        dry_run: options.dry_run,
        job_types: options.job_types.clone(),
        ticks,
    })
}

fn daemon_checkpoint<T>(cx: &Cx) -> Option<Outcome<T, String>> {
    if cx.checkpoint().is_ok() {
        return None;
    }
    Some(Outcome::Cancelled(
        cx.cancel_reason()
            .unwrap_or_else(CancelReason::parent_cancelled),
    ))
}

fn validate_daemon_foreground_options(options: &DaemonForegroundOptions) -> Result<(), String> {
    if options.workspace.trim().is_empty() {
        return Err("Daemon workspace must not be empty".to_owned());
    }
    if options.tick_limit == 0 {
        return Err("Daemon foreground tick limit must be at least one".to_owned());
    }
    if options.tick_limit > MAX_DAEMON_FOREGROUND_TICK_LIMIT {
        return Err(format!(
            "Daemon foreground tick limit must be no greater than {MAX_DAEMON_FOREGROUND_TICK_LIMIT}"
        ));
    }
    if options.interval_ms > MAX_DAEMON_FOREGROUND_INTERVAL_MS {
        return Err(format!(
            "Daemon foreground interval must be no greater than {MAX_DAEMON_FOREGROUND_INTERVAL_MS} ms"
        ));
    }
    if options.job_types.is_empty() {
        return Err("Daemon foreground mode requires at least one steward job type".to_owned());
    }
    Ok(())
}

async fn sleep_daemon_foreground_interval(
    cx: &Cx,
    interval_ms: u64,
) -> Option<Outcome<DaemonForegroundReport, String>> {
    if let Some(cancelled) = daemon_checkpoint(cx) {
        return Some(cancelled);
    }
    if interval_ms == 0 {
        yield_now().await;
        return daemon_checkpoint(cx);
    }

    let mut remaining_ms = interval_ms;
    while remaining_ms > 0 {
        if let Some(cancelled) = daemon_checkpoint(cx) {
            return Some(cancelled);
        }
        let slice_ms = remaining_ms.min(DAEMON_FOREGROUND_SLEEP_SLICE_MS);
        asupersync_sleep(cx.now(), Duration::from_millis(slice_ms)).await;
        remaining_ms = remaining_ms.saturating_sub(slice_ms);
    }

    daemon_checkpoint(cx)
}

/// Cadence between background scheduler ticks. One minute is a reasonable
/// default: short enough to stay fresh, long enough to amortize runtime
/// construction overhead across many idle workspaces.
pub const BACKGROUND_SCHEDULER_INTERVAL_MS: u64 = 60_000;

/// Polling fallback for callers that set the shutdown flag without unparking
/// the scheduler thread. The daemon handle also unparks it for prompt shutdown.
#[cfg_attr(not(test), expect(dead_code, reason = "replaced by durable_scheduler"))]
const BACKGROUND_SCHEDULER_SLEEP_SLICE_MS: u64 = 500;

/// Job types run by the background scheduler on every tick. These are the
/// low-overhead jobs safe to run unattended inside the daemon process.
#[cfg_attr(not(test), expect(dead_code, reason = "replaced by durable_scheduler"))]
const BACKGROUND_SCHEDULER_JOB_TYPES: &[JobType] = &[
    JobType::DecaySweep,
    JobType::HealthCheck,
    JobType::TeamSteward,
];

/// Job types for one background tick, given the workspace's current state.
///
/// [`BACKGROUND_SCHEDULER_JOB_TYPES`] is the unconditional low-overhead set.
/// `IndexRebuild` is deliberately NOT in it — a full rebuild is the most
/// expensive steward job and running it on every tick would make the daemon
/// unfit to leave running.
///
/// It is added only when the workspace carries a pending index-rebuild request
/// (`bd-auto-index-rebuild-on-fallback-x35vi`). Context assembly records that
/// request when it degrades to lexical fallback because the index is missing or
/// broken, so this is the consumer that closes the loop: pack degrades → marker
/// → next tick rebuilds → [`crate::core::index::mark_index_rebuild_request_satisfied`]
/// clears it → subsequent packs are served semantically.
///
/// Otherwise a bounded, read-only queue probe schedules `IndexCoalesce` when
/// the addressed workspace has pending or retryable document jobs. Deferred
/// writes and interrupted publications can therefore recover on the next tick
/// without a foreground reader. The processor checks live publisher ownership
/// before re-arming running jobs; this probe never claims or retries anything.
/// An explicit rebuild takes precedence, avoiding two publications in one tick.
/// An unreadable queue is reported and retried on a later tick; it never
/// authorizes a rebuild or adopts another workspace's jobs.
#[cfg_attr(not(test), expect(dead_code, reason = "replaced by durable_scheduler"))]
fn background_scheduler_job_types(workspace: &str) -> Vec<JobType> {
    let mut job_types = BACKGROUND_SCHEDULER_JOB_TYPES.to_vec();
    if crate::core::index::pending_index_rebuild_request(Path::new(workspace)).is_some() {
        job_types.push(JobType::IndexRebuild);
    } else {
        match background_index_jobs_need_processing(Path::new(workspace)) {
            Ok(true) => job_types.push(JobType::IndexCoalesce),
            Ok(false) => {}
            Err(error) => tracing::warn!(
                target: "ee::steward",
                %error,
                "Background index queue inspection failed; retrying on the next tick"
            ),
        }
    }
    job_types
}

#[cfg_attr(not(test), expect(dead_code, reason = "replaced by durable_scheduler"))]
fn background_index_jobs_need_processing(workspace: &Path) -> Result<bool, String> {
    let workspace = normalize_runner_workspace_path(workspace);
    let database_path =
        crate::core::config_surface::resolve_workspace_database_path(&workspace, None)
            .map_err(|error| format!("Failed to resolve background index store path: {error}"))?;
    match fs::symlink_metadata(&database_path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("Failed to inspect background index store: {error}")),
        Ok(_) => {}
    }
    let connection = DbConnection::open_file_read_only(&database_path)
        .map_err(|error| format!("Failed to open background index store: {error}"))?;
    let workspace =
        crate::core::workspace::addressed_workspace_row(&connection, &workspace, &database_path)
            .map_err(|error| error.message().to_owned())?;
    let Some(workspace) = workspace else {
        return Ok(false);
    };
    connection
        .query(
            "SELECT id FROM search_index_jobs WHERE workspace_id = ?1 AND status IN ('pending', 'running', 'failed', 'cancelled') LIMIT 1",
            &[sqlmodel_core::Value::Text(workspace.id)],
        )
        .map(|jobs| !jobs.is_empty())
        .map_err(|error| format!("Failed to inspect pending background index jobs: {error}"))
}

#[cfg_attr(not(test), expect(dead_code, reason = "replaced by durable_scheduler"))]
fn background_scheduler_tick_options(
    workspace: &str,
    shutdown: Arc<AtomicBool>,
) -> DaemonForegroundOptions {
    DaemonForegroundOptions {
        workspace: workspace.to_owned(),
        tick_limit: 1,
        interval_ms: 0,
        dry_run: false,
        job_types: background_scheduler_job_types(workspace),
        runner_options: RunnerOptions {
            // These maintenance jobs are independent. A failed team sync or
            // decay sweep must not starve queued index work on every tick.
            // run_pending still stops unconditionally on cancellation.
            continue_on_error: true,
            ..RunnerOptions::new().with_cancellation_flag(shutdown)
        },
    }
}

/// Run the steward scheduler indefinitely on a background cadence.
///
/// Called by the daemon server when it starts for a bound workspace.
/// Exits only when `shutdown` is set — the `Arc<AtomicBool>` is the same
/// signal used by [`crate::daemon::server::DaemonServerHandle::shutdown`].
///
/// The scheduler sleeps FIRST, then ticks (sleep-tick pattern). This ensures
/// that a daemon that starts and stops within the interval never executes a
/// steward job. The daemon handle wakes the idle thread when shutting down;
/// an active tick observes the same flag through its runner cancellation checks.
///
/// Each tick builds a fresh Asupersync runtime, runs the configured steward
/// jobs with `tick_limit = 1`. Per-tick errors are swallowed: the scheduler
/// is best-effort and must not crash the daemon over a transient DB open
/// failure. The steward's own job rows record per-tick outcomes.
#[cfg_attr(not(test), expect(dead_code, reason = "replaced by durable_scheduler"))]
pub fn run_daemon_background_scheduler(workspace: &str, shutdown: Arc<AtomicBool>) {
    loop {
        // Wait first so short-lived daemon processes never run a steward tick.
        let deadline = Instant::now() + Duration::from_millis(BACKGROUND_SCHEDULER_INTERVAL_MS);
        if !wait_for_background_scheduler_tick(&shutdown, deadline) {
            break;
        }

        let options = background_scheduler_tick_options(workspace, Arc::clone(&shutdown));
        let _ = run_daemon_foreground(&options);
    }
}

#[cfg_attr(not(test), expect(dead_code, reason = "replaced by durable_scheduler"))]
fn wait_for_background_scheduler_tick(shutdown: &AtomicBool, deadline: Instant) -> bool {
    loop {
        if shutdown.load(Ordering::Acquire) {
            return false;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        // Unpark before park leaves a token, so shutdown cannot lose its wake
        // between the flag check and this wait. Spurious wakes recheck both.
        std::thread::park_timeout(
            remaining.min(Duration::from_millis(BACKGROUND_SCHEDULER_SLEEP_SLICE_MS)),
        );
    }
}

// ============================================================================
// EE-244: Job Diagnostic Output
// ============================================================================

/// Schema identifier for job diagnostic reports.
pub const JOB_DIAGNOSTIC_SCHEMA_V1: &str = "ee.steward.job_diagnostic.v1";

/// Diagnostic severity level.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum DiagnosticSeverity {
    /// Informational observation.
    Info,
    /// Warning that may need attention.
    Warning,
    /// Error requiring action.
    Error,
}

impl DiagnosticSeverity {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

impl fmt::Display for DiagnosticSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single diagnostic observation about a job.
#[derive(Clone, Debug)]
pub struct JobDiagnostic {
    /// Diagnostic code for machine consumption.
    pub code: String,
    /// Severity level.
    pub severity: DiagnosticSeverity,
    /// Human-readable message.
    pub message: String,
    /// Suggested action to resolve (if applicable).
    pub suggestion: Option<String>,
    /// Related job ID (if specific to a job).
    pub job_id: Option<String>,
}

impl JobDiagnostic {
    /// Create a new diagnostic.
    #[must_use]
    pub fn new(
        code: impl Into<String>,
        severity: DiagnosticSeverity,
        message: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            severity,
            message: message.into(),
            suggestion: None,
            job_id: None,
        }
    }

    /// Add a suggestion.
    #[must_use]
    pub fn with_suggestion(mut self, suggestion: impl Into<String>) -> Self {
        self.suggestion = Some(suggestion.into());
        self
    }

    /// Associate with a job.
    #[must_use]
    pub fn for_job(mut self, job_id: impl Into<String>) -> Self {
        self.job_id = Some(job_id.into());
        self
    }

    /// Render as JSON value.
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        let mut obj = json!({
            "code": self.code,
            "severity": self.severity.as_str(),
            "message": self.message,
        });
        if let Some(obj_map) = obj.as_object_mut() {
            if let Some(ref suggestion) = self.suggestion {
                obj_map.insert("suggestion".to_string(), json!(suggestion));
            }
            if let Some(ref job_id) = self.job_id {
                obj_map.insert("jobId".to_string(), json!(job_id));
            }
        }
        obj
    }
}

/// Diagnostic report for jobs in the ledger.
#[derive(Clone, Debug)]
pub struct JobDiagnosticReport {
    /// Schema identifier.
    pub schema: &'static str,
    /// List of diagnostics.
    pub diagnostics: Vec<JobDiagnostic>,
    /// Overall health status.
    pub health: HealthStatus,
    /// Summary statistics.
    pub summary: DiagnosticSummary,
}

/// Health status of the job system.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HealthStatus {
    /// All good, no issues.
    Healthy,
    /// Minor issues, mostly operational.
    Degraded,
    /// Significant issues requiring attention.
    Unhealthy,
}

impl HealthStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Unhealthy => "unhealthy",
        }
    }
}

impl fmt::Display for HealthStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Summary of diagnostic findings.
#[derive(Clone, Debug, Default)]
pub struct DiagnosticSummary {
    /// Number of info-level diagnostics.
    pub info_count: u32,
    /// Number of warnings.
    pub warning_count: u32,
    /// Number of errors.
    pub error_count: u32,
    /// Total jobs analyzed.
    pub jobs_analyzed: u32,
    /// Jobs with issues.
    pub jobs_with_issues: u32,
}

impl JobDiagnosticReport {
    /// Create a new diagnostic report.
    #[must_use]
    pub fn new(diagnostics: Vec<JobDiagnostic>) -> Self {
        let mut summary = DiagnosticSummary::default();
        let mut jobs_with_issues = std::collections::HashSet::new();

        for diag in &diagnostics {
            match diag.severity {
                DiagnosticSeverity::Info => summary.info_count += 1,
                DiagnosticSeverity::Warning => summary.warning_count += 1,
                DiagnosticSeverity::Error => summary.error_count += 1,
            }
            if let Some(ref job_id) = diag.job_id {
                if diag.severity != DiagnosticSeverity::Info {
                    jobs_with_issues.insert(job_id.clone());
                }
            }
        }
        summary.jobs_with_issues = usize_to_u32(jobs_with_issues.len());

        let health = if summary.error_count > 0 {
            HealthStatus::Unhealthy
        } else if summary.warning_count > 0 {
            HealthStatus::Degraded
        } else {
            HealthStatus::Healthy
        };

        Self {
            schema: JOB_DIAGNOSTIC_SCHEMA_V1,
            diagnostics,
            health,
            summary,
        }
    }

    /// Render as JSON.
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        json!({
            "schema": self.schema,
            "command": "steward diag",
            "health": self.health.as_str(),
            "summary": {
                "infoCount": self.summary.info_count,
                "warningCount": self.summary.warning_count,
                "errorCount": self.summary.error_count,
                "jobsAnalyzed": self.summary.jobs_analyzed,
                "jobsWithIssues": self.summary.jobs_with_issues,
            },
            "diagnostics": self.diagnostics.iter().map(JobDiagnostic::data_json).collect::<Vec<_>>(),
        })
    }

    /// Render as human-readable string.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut out = String::with_capacity(512);

        out.push_str("Job Diagnostics\n");
        out.push_str("===============\n\n");
        out.push_str(&format!("Health: {}\n\n", self.health));
        out.push_str("Summary:\n");
        out.push_str(&format!("  Info:     {}\n", self.summary.info_count));
        out.push_str(&format!("  Warnings: {}\n", self.summary.warning_count));
        out.push_str(&format!("  Errors:   {}\n\n", self.summary.error_count));

        if !self.diagnostics.is_empty() {
            out.push_str("Findings:\n");
            for diag in &self.diagnostics {
                let prefix = match diag.severity {
                    DiagnosticSeverity::Info => "  [INFO]",
                    DiagnosticSeverity::Warning => "  [WARN]",
                    DiagnosticSeverity::Error => "  [ERR!]",
                };
                out.push_str(&format!("{} {}: {}\n", prefix, diag.code, diag.message));
                if let Some(ref suggestion) = diag.suggestion {
                    out.push_str(&format!("         -> {suggestion}\n"));
                }
            }
        }

        out.push_str("\nNext:\n  ee doctor --fix-plan --json\n");
        out
    }
}

/// Generate diagnostics for a job ledger.
#[must_use]
pub fn diagnose_ledger(ledger: &JobLedger) -> JobDiagnosticReport {
    let mut diagnostics = Vec::new();
    let stats = ledger.statistics();

    // Check for stuck running jobs
    for job in ledger.list_by_status(JobStatus::Running) {
        diagnostics.push(
            JobDiagnostic::new(
                "STEWARD_JOB_RUNNING",
                DiagnosticSeverity::Warning,
                format!("Job {} is still running", job.id),
            )
            .with_suggestion("Check if the job is progressing or needs cancellation")
            .for_job(&job.id),
        );
    }

    // Check for failed jobs
    for job in ledger.list_by_status(JobStatus::Failed) {
        let msg = job.error.as_deref().unwrap_or("Unknown error");
        diagnostics.push(
            JobDiagnostic::new(
                "STEWARD_JOB_FAILED",
                DiagnosticSeverity::Error,
                format!("Job {} failed: {}", job.id, msg),
            )
            .with_suggestion("Review error, then inspect the next daemon tick with `ee daemon --once --dry-run --json`")
            .for_job(&job.id),
        );
    }

    // Check for cancelled jobs
    for job in ledger.list_by_status(JobStatus::Cancelled) {
        diagnostics.push(
            JobDiagnostic::new(
                "STEWARD_JOB_CANCELLED",
                DiagnosticSeverity::Warning,
                format!("Job {} was cancelled before completion", job.id),
            )
            .with_suggestion("Review cancellation cause, then retry the job if work remains")
            .for_job(&job.id),
        );
    }

    // Check for high pending count
    if stats.pending > 10 {
        diagnostics.push(
            JobDiagnostic::new(
                "STEWARD_HIGH_PENDING",
                DiagnosticSeverity::Warning,
                format!(
                    "{} jobs pending - backlog may need attention",
                    stats.pending
                ),
            )
            .with_suggestion("Run `ee daemon --once --dry-run --json` to inspect pending jobs"),
        );
    }

    // Check for empty ledger
    if stats.total == 0 {
        diagnostics.push(JobDiagnostic::new(
            "STEWARD_LEDGER_EMPTY",
            DiagnosticSeverity::Info,
            "No jobs in ledger",
        ));
    }

    // Overall health observation
    let success_rate = if stats.total > 0 {
        (stats.completed as f64 / stats.total as f64) * 100.0
    } else {
        100.0
    };

    if success_rate < 80.0 && stats.total >= 5 {
        diagnostics.push(
            JobDiagnostic::new(
                "STEWARD_LOW_SUCCESS_RATE",
                DiagnosticSeverity::Warning,
                format!("Job success rate is {:.1}%", success_rate),
            )
            .with_suggestion("Investigate failed jobs to improve reliability"),
        );
    }

    let mut report = JobDiagnosticReport::new(diagnostics);
    report.summary.jobs_analyzed = stats.total;
    report
}

/// Generate diagnostics for a single job.
#[must_use]
pub fn diagnose_job(job: &Job) -> Vec<JobDiagnostic> {
    let mut diagnostics = Vec::new();

    match job.status {
        JobStatus::Failed => {
            let msg = job.error.as_deref().unwrap_or("Unknown error");
            diagnostics.push(
                JobDiagnostic::new(
                    "JOB_FAILED",
                    DiagnosticSeverity::Error,
                    format!("Job failed: {msg}"),
                )
                .for_job(&job.id),
            );
        }
        JobStatus::Running => {
            diagnostics.push(
                JobDiagnostic::new(
                    "JOB_RUNNING",
                    DiagnosticSeverity::Info,
                    "Job is currently running",
                )
                .for_job(&job.id),
            );
        }
        JobStatus::Cancelled => {
            diagnostics.push(
                JobDiagnostic::new(
                    "JOB_CANCELLED",
                    DiagnosticSeverity::Warning,
                    "Job was cancelled",
                )
                .for_job(&job.id),
            );
        }
        _ => {}
    }

    // Check for long duration
    if let Some(duration) = job.duration_ms {
        if duration > 60_000 {
            diagnostics.push(
                JobDiagnostic::new(
                    "JOB_SLOW",
                    DiagnosticSeverity::Info,
                    format!("Job took {}ms (over 1 minute)", duration),
                )
                .for_job(&job.id),
            );
        }
    }

    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::graph_telemetry::CACHE_EVICT_EVENT;
    use crate::db::{
        CreateFeedbackEventInput, CreateGraphAlgorithmResultInput, CreateGraphSnapshotInput,
        CreateMemoryInput, CreateMemoryLinkInput, CreateWorkspaceInput, DbConnection,
        GraphSnapshotStatus, MemoryLinkRelation, MemoryLinkSource, audit_actions,
    };
    use crate::graph::decay::compute_structural_decay_adjustment;
    use asupersync::runtime::JoinError;
    use asupersync::{Budget, CancelReason, Cx, LabConfig, LabRuntime, Outcome};
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{Arc, Mutex as StdMutex};
    use tracing::subscriber::with_default;
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::{Context, SubscriberExt};
    use tracing_subscriber::registry::Registry;

    type TestResult = Result<(), String>;

    const SCORE_WORKSPACE_ID: &str = "wsp_00000000000000000000009900";
    const SCORE_MEMORY_A: &str = "mem_00000000000000000000009901";
    const SCORE_MEMORY_B: &str = "mem_00000000000000000000009902";

    fn ensure<T: std::fmt::Debug + PartialEq>(actual: T, expected: T, ctx: &str) -> TestResult {
        if actual == expected {
            Ok(())
        } else {
            Err(format!("{ctx}: expected {expected:?}, got {actual:?}"))
        }
    }

    #[test]
    fn background_scheduler_runs_index_rebuild_only_on_request_x35vi() -> TestResult {
        // The daemon must stay cheap to leave running: a full index rebuild is
        // the most expensive steward job, so it is scheduled only when the
        // context lexical-fallback path has recorded a pending request
        // (bd-auto-index-rebuild-on-fallback-x35vi).
        let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = workspace.path().to_string_lossy().into_owned();

        let idle = background_scheduler_job_types(&workspace_path);
        ensure(
            idle,
            BACKGROUND_SCHEDULER_JOB_TYPES.to_vec(),
            "an idle workspace keeps the base low-overhead job set",
        )?;

        crate::core::index::record_index_rebuild_request(
            workspace.path(),
            crate::core::index::IndexRebuildTrigger::IndexMissing,
            "context_lexical_fallback",
            "2026-09-16T04:00:00Z",
            crate::core::index::DEFAULT_INDEX_REBUILD_REQUEST_COOLDOWN_SECS,
        );
        let requested = background_scheduler_job_types(&workspace_path);
        ensure(
            requested.contains(&JobType::IndexRebuild),
            true,
            "a pending request schedules the rebuild job",
        )?;
        ensure(
            requested.len(),
            BACKGROUND_SCHEDULER_JOB_TYPES.len() + 1,
            "the rebuild job is added, not substituted",
        )?;

        // Once a rebuild has published, the request stops scheduling work —
        // otherwise the daemon would rebuild on every tick forever.
        crate::core::index::mark_index_rebuild_request_satisfied(
            workspace.path(),
            "2026-09-16T04:30:00Z",
        )
        .map_err(|error| error.to_string())?;
        ensure(
            background_scheduler_job_types(&workspace_path),
            BACKGROUND_SCHEDULER_JOB_TYPES.to_vec(),
            "a satisfied request stops scheduling rebuilds",
        )?;

        // A corrupt marker must never conscript the daemon into rebuild loops.
        std::fs::write(
            workspace
                .path()
                .join(".ee")
                .join("index-rebuild-request.json"),
            b"{not json",
        )
        .map_err(|error| error.to_string())?;
        ensure(
            background_scheduler_job_types(&workspace_path),
            BACKGROUND_SCHEDULER_JOB_TYPES.to_vec(),
            "a corrupt marker keeps the base job set",
        )
    }

    struct BackgroundIndexFixture {
        _temporary: tempfile::TempDir,
        workspace: PathBuf,
        database: PathBuf,
        workspace_id: String,
    }

    impl BackgroundIndexFixture {
        fn new() -> Result<Self, String> {
            let temporary = tempfile::tempdir().map_err(|error| error.to_string())?;
            let workspace = temporary
                .path()
                .canonicalize()
                .map_err(|error| error.to_string())?;
            fs::create_dir_all(workspace.join(".ee")).map_err(|error| error.to_string())?;
            let database = workspace.join(".ee/ee.db");
            // Deliberately not path-derived: restored/rebound stores retain
            // their durable workspace identity at a new filesystem address.
            let workspace_id =
                crate::models::WorkspaceId::from_uuid(uuid::Uuid::now_v7()).to_string();
            let connection = DbConnection::open_file(&database).map_err(|e| e.to_string())?;
            connection.migrate().map_err(|e| e.to_string())?;
            connection
                .insert_workspace(
                    &workspace_id,
                    &CreateWorkspaceInput {
                        path: workspace.to_string_lossy().into_owned(),
                        name: Some("background-index".to_owned()),
                    },
                )
                .map_err(|e| e.to_string())?;
            connection.close().map_err(|e| e.to_string())?;
            Ok(Self {
                _temporary: temporary,
                workspace,
                database,
                workspace_id,
            })
        }

        /// `job_id` must satisfy the schema's CHECK: `sidx_` plus exactly 26
        /// characters (31 in all), as product code mints them.
        fn queue(&self, job_id: &str, workspace_id: &str) -> TestResult {
            let connection = DbConnection::open_file(&self.database).map_err(|e| e.to_string())?;
            connection
                .insert_search_index_job(
                    job_id,
                    &crate::db::CreateSearchIndexJobInput {
                        workspace_id: workspace_id.to_owned(),
                        job_type: crate::db::SearchIndexJobType::FullRebuild,
                        document_source: None,
                        document_id: None,
                        documents_total: 0,
                    },
                )
                .map_err(|e| e.to_string())?;
            connection.close().map_err(|e| e.to_string())
        }

        fn scheduled(&self) -> Vec<JobType> {
            background_scheduler_job_types(&self.workspace.to_string_lossy())
        }

        fn jobs(&self) -> Result<Vec<crate::db::StoredSearchIndexJob>, String> {
            let connection =
                DbConnection::open_file_read_only(&self.database).map_err(|e| e.to_string())?;
            let jobs = connection
                .list_search_index_jobs(&self.workspace_id, None)
                .map_err(|e| e.to_string())?;
            connection.close().map_err(|e| e.to_string())?;
            Ok(jobs)
        }

        fn index_files(&self) -> Result<BTreeMap<PathBuf, Vec<u8>>, String> {
            let index = self.workspace.join(".ee/index");
            let mut files = BTreeMap::new();
            let mut pending = vec![index.clone()];
            while let Some(directory) = pending.pop() {
                for entry in fs::read_dir(directory).map_err(|e| e.to_string())? {
                    let entry = entry.map_err(|e| e.to_string())?;
                    let kind = entry.file_type().map_err(|e| e.to_string())?;
                    if kind.is_dir() {
                        pending.push(entry.path());
                    } else {
                        assert!(kind.is_file(), "index fixture must contain regular files");
                        files.insert(
                            entry
                                .path()
                                .strip_prefix(&index)
                                .map_err(|e| e.to_string())?
                                .to_path_buf(),
                            fs::read(entry.path()).map_err(|e| e.to_string())?,
                        );
                    }
                }
            }
            Ok(files)
        }

        fn seed_feedback_repair(&self, memory_count: usize) -> TestResult {
            let connection = DbConnection::open_file(&self.database).map_err(|e| e.to_string())?;
            let mut memories = Vec::new();
            for number in 0..memory_count {
                let id = crate::models::MemoryId::from_uuid(uuid::Uuid::now_v7()).to_string();
                connection
                    .insert_memory(
                        &id,
                        &CreateMemoryInput {
                            workspace_id: self.workspace_id.clone(),
                            level: "semantic".to_owned(),
                            kind: "fact".to_owned(),
                            content: format!("Cancellation recovery memory {number}."),
                            workflow_id: None,
                            confidence: 0.5,
                            utility: 0.5,
                            importance: 0.5,
                            provenance_uri: Some("manual://index-cancellation-test".to_owned()),
                            trust_class: "human_explicit".to_owned(),
                            trust_subclass: None,
                            tags: Vec::new(),
                            valid_from: None,
                            valid_to: None,
                        },
                    )
                    .map_err(|e| e.to_string())?;
                memories.push(id);
            }
            connection.close().map_err(|e| e.to_string())?;
            let baseline =
                crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
                    workspace_path: self.workspace.clone(),
                    database_path: Some(self.database.clone()),
                    index_dir: None,
                    dry_run: false,
                })
                .map_err(|e| e.to_string())?;
            assert_eq!(
                baseline.status,
                crate::core::index::IndexRebuildStatus::Success
            );
            if memory_count > 1 {
                // Supported legacy v2 digests lack embedding-input reuse
                // proofs. Two feedback updates must take the full-build
                // fallback there; modern v3 metadata changes reuse vectors.
                let digest_path = self.workspace.join(".ee/index/doc_digests.json");
                let mut digests: JsonValue =
                    serde_json::from_slice(&fs::read(&digest_path).map_err(|e| e.to_string())?)
                        .map_err(|e| e.to_string())?;
                assert_eq!(digests["schema"], "ee.index.doc_digests.v3");
                digests["schema"] = json!("ee.index.doc_digests.v2");
                let removed = digests
                    .as_object_mut()
                    .ok_or_else(|| "index digests are not an object".to_owned())?
                    .remove("embeddingInputs");
                assert!(removed.is_some(), "v3 baseline must prove input reuse");
                fs::write(
                    digest_path,
                    serde_json::to_vec(&digests).map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())?;
            }
            for (number, memory) in memories.into_iter().enumerate() {
                let feedback = crate::core::outcome::record_outcome(
                    &crate::core::outcome::OutcomeRecordOptions {
                        database_path: &self.database,
                        target_type: "memory".to_owned(),
                        target_id: memory,
                        workspace_id: Some(self.workspace_id.clone()),
                        signal: "helpful".to_owned(),
                        weight: None,
                        source_type: "outcome_observed".to_owned(),
                        source_id: None,
                        reason: None,
                        evidence_json: None,
                        session_id: None,
                        event_id: Some(format!("fb_{number:026}")),
                        actor: Some("index-cancellation-test".to_owned()),
                        agent_name: None,
                        dry_run: false,
                        harmful_per_source_per_hour:
                            crate::core::outcome::DEFAULT_HARMFUL_PER_SOURCE_PER_HOUR,
                        harmful_burst_window_seconds:
                            crate::core::outcome::DEFAULT_HARMFUL_BURST_WINDOW_SECONDS,
                        prompt_injection_guard: true,
                    },
                )
                .map_err(|e| e.to_string())?;
                assert_eq!(
                    feedback.status,
                    crate::core::outcome::OutcomeRecordStatus::Recorded
                );
            }
            let jobs = self.jobs()?;
            assert_eq!(jobs.len(), memory_count);
            assert!(
                jobs.iter().all(|job| job.status == "pending"
                    && job.document_source.as_deref() == Some("memory"))
            );
            Ok(())
        }
    }

    #[test]
    fn background_index_rebuild_preserves_request_for_custom_database_or_index() -> TestResult {
        for custom_database in [false, true] {
            let fixture = BackgroundIndexFixture::new()?;
            let _embedder =
                crate::core::index::install_test_hash_workspace_embedder(&fixture.workspace_id);
            let memory_id = crate::models::MemoryId::from_uuid(uuid::Uuid::now_v7()).to_string();
            let memory = CreateMemoryInput {
                workspace_id: fixture.workspace_id.clone(),
                level: "semantic".to_owned(),
                kind: "fact".to_owned(),
                content: "The requested workspace index needs its own publication.".to_owned(),
                workflow_id: None,
                confidence: 0.8,
                utility: 0.5,
                importance: 0.5,
                provenance_uri: Some("manual://index-request-destination".to_owned()),
                trust_class: "human_explicit".to_owned(),
                trust_subclass: None,
                tags: Vec::new(),
                valid_from: None,
                valid_to: None,
            };
            let connection =
                DbConnection::open_file(&fixture.database).map_err(|e| e.to_string())?;
            connection
                .insert_memory(&memory_id, &memory)
                .map_err(|e| e.to_string())?;
            connection.close().map_err(|e| e.to_string())?;

            let default_index = fixture.workspace.join(".ee/index");
            let (selected_database, selected_index) = if custom_database {
                let database = fixture.workspace.join("alternate-store/ee.db");
                fs::create_dir_all(database.parent().ok_or("alternate store parent missing")?)
                    .map_err(|e| e.to_string())?;
                let connection = DbConnection::open_file(&database).map_err(|e| e.to_string())?;
                connection.migrate().map_err(|e| e.to_string())?;
                connection
                    .insert_workspace(
                        &fixture.workspace_id,
                        &CreateWorkspaceInput {
                            path: fixture.workspace.to_string_lossy().into_owned(),
                            name: Some("alternate repair source".to_owned()),
                        },
                    )
                    .map_err(|e| e.to_string())?;
                connection
                    .insert_memory(&memory_id, &memory)
                    .map_err(|e| e.to_string())?;
                connection.close().map_err(|e| e.to_string())?;
                (database, default_index.clone())
            } else {
                (
                    fixture.database.clone(),
                    fixture.workspace.join("selected-index"),
                )
            };
            crate::core::index::record_index_rebuild_request(
                &fixture.workspace,
                crate::core::index::IndexRebuildTrigger::IndexMissing,
                "context_lexical_fallback",
                "2026-10-28T12:00:00Z",
                crate::core::index::DEFAULT_INDEX_REBUILD_REQUEST_COOLDOWN_SECS,
            );
            let pending = crate::core::index::pending_index_rebuild_request(&fixture.workspace)
                .ok_or("workspace repair request was not recorded")?;
            let mut custom = ManualRunner::new(
                RunnerOptions::new()
                    .with_workspace_path(&fixture.workspace)
                    .with_database_path(&selected_database)
                    .with_index_dir(&selected_index),
            );
            let result = custom.run_job_type(JobType::IndexRebuild, None);
            assert_eq!(result.outcome, RunOutcome::Success, "{result:?}");
            let details = result.details.ok_or("custom rebuild details missing")?;
            assert_eq!(
                details["databasePath"],
                selected_database.display().to_string()
            );
            assert_eq!(
                details["result"]["index_dir"],
                selected_index.display().to_string()
            );
            assert_eq!(details["durableMutation"], true);
            let selected_status =
                crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                    workspace_path: fixture.workspace.clone(),
                    database_path: Some(selected_database),
                    index_dir: Some(selected_index),
                })
                .map_err(|e| e.to_string())?;
            assert_eq!(
                selected_status.health,
                crate::core::index::IndexHealth::Ready
            );
            assert_eq!(
                selected_status.index_generation,
                selected_status.db_generation
            );
            assert_eq!(
                crate::core::index::pending_index_rebuild_request(&fixture.workspace),
                Some(pending),
                "an alternate database or index must not clear the workspace repair request"
            );
            assert!(fixture.scheduled().contains(&JobType::IndexRebuild));
            if !custom_database {
                assert!(!default_index.exists());
            }

            let mut defaults = RunnerOptions::new().with_workspace_path(&fixture.workspace);
            if custom_database {
                // Lexically different explicit defaults have the same identity
                // as omitted overrides once the safe publication has completed.
                defaults = defaults
                    .with_database_path(fixture.workspace.join(".ee/./ee.db"))
                    .with_index_dir(fixture.workspace.join(".ee/./index"));
            }
            let mut defaults = ManualRunner::new(defaults);
            let result = defaults.run_job_type(JobType::IndexRebuild, None);
            assert_eq!(result.outcome, RunOutcome::Success, "{result:?}");
            assert!(
                crate::core::index::pending_index_rebuild_request(&fixture.workspace).is_none(),
                "publication to the actual defaults must satisfy their pending request"
            );
            let status =
                crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                    workspace_path: fixture.workspace.clone(),
                    database_path: None,
                    index_dir: None,
                })
                .map_err(|e| e.to_string())?;
            assert_eq!(status.health, crate::core::index::IndexHealth::Ready);
            assert_eq!(status.index_generation, status.db_generation);
            assert!(!fixture.scheduled().contains(&JobType::IndexRebuild));
        }
        Ok(())
    }

    #[test]
    fn background_index_rebuild_preserves_newer_request_during_publication() -> TestResult {
        for initially_pending in [false, true] {
            let fixture = BackgroundIndexFixture::new()?;
            let _embedder =
                crate::core::index::install_test_hash_workspace_embedder(&fixture.workspace_id);
            let connection =
                DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
            connection
                .insert_memory(
                    &crate::models::MemoryId::from_uuid(uuid::Uuid::now_v7()).to_string(),
                    &CreateMemoryInput {
                        workspace_id: fixture.workspace_id.clone(),
                        level: "semantic".to_owned(),
                        kind: "fact".to_owned(),
                        content: "A newer index repair request needs its own acknowledgement."
                            .to_owned(),
                        workflow_id: None,
                        confidence: 0.8,
                        utility: 0.5,
                        importance: 0.5,
                        provenance_uri: Some("manual://index-request-race".to_owned()),
                        trust_class: "human_explicit".to_owned(),
                        trust_subclass: None,
                        tags: Vec::new(),
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
            if initially_pending {
                assert!(
                    crate::core::index::record_index_rebuild_request(
                        &fixture.workspace,
                        crate::core::index::IndexRebuildTrigger::IndexMissing,
                        "initial_request",
                        "2026-10-30T12:00:00Z",
                        0,
                    )
                    .was_recorded()
                );
            }
            let workspace = fixture.workspace.clone();
            crate::core::index::install_after_index_publish_hook(move |_| {
                // Publication is already durable, but the steward has not yet
                // acknowledged its captured request. A fresh observation in
                // this interval must remain pending even if no request existed
                // when the rebuild started.
                assert!(
                    crate::core::index::record_index_rebuild_request(
                        &workspace,
                        crate::core::index::IndexRebuildTrigger::IndexError,
                        "newer_request_after_publication",
                        "2026-10-30T12:01:00Z",
                        0,
                    )
                    .was_recorded()
                );
            });
            let mut runner =
                ManualRunner::new(RunnerOptions::new().with_workspace_path(&fixture.workspace));
            let result = runner.run_job_type(JobType::IndexRebuild, None);
            assert_eq!(result.outcome, RunOutcome::Success, "{result:?}");
            let pending = crate::core::index::pending_index_rebuild_request(&fixture.workspace)
                .ok_or("rebuild consumed a newer repair request")?;
            assert_eq!(pending.requested_at, "2026-10-30T12:01:00Z");
            assert_eq!(pending.degraded_code, "newer_request_after_publication");
            assert_eq!(pending.request_count, if initially_pending { 2 } else { 1 });
            assert!(fixture.scheduled().contains(&JobType::IndexRebuild));

            // A subsequent attempt captures and satisfies that exact request.
            let result = runner.run_job_type(JobType::IndexRebuild, None);
            assert_eq!(result.outcome, RunOutcome::Success, "{result:?}");
            assert!(
                crate::core::index::pending_index_rebuild_request(&fixture.workspace).is_none()
            );
            assert!(!fixture.scheduled().contains(&JobType::IndexRebuild));
            let recorded = crate::core::index::read_index_rebuild_request(&fixture.workspace)?
                .ok_or("request history disappeared after acknowledgement")?;
            let mut expected = pending;
            expected.satisfied_at.clone_from(&recorded.satisfied_at);
            assert!(recorded.satisfied_at.is_some());
            assert_eq!(recorded, expected);
        }
        Ok(())
    }

    #[test]
    fn background_index_queue_probe_is_idle_and_does_not_initialize_or_write() -> TestResult {
        let missing = tempfile::tempdir().map_err(|error| error.to_string())?;
        assert!(!background_index_jobs_need_processing(missing.path())?);
        assert!(!missing.path().join(".ee").exists());

        let fixture = BackgroundIndexFixture::new()?;
        let before = fs::read(&fixture.database).map_err(|error| error.to_string())?;
        let files = || -> Result<BTreeSet<_>, String> {
            fs::read_dir(fixture.workspace.join(".ee"))
                .map_err(|error| error.to_string())?
                .map(|entry| {
                    entry
                        .map(|entry| entry.file_name())
                        .map_err(|error| error.to_string())
                })
                .collect()
        };
        let before_files = files()?;
        assert_eq!(fixture.scheduled(), BACKGROUND_SCHEDULER_JOB_TYPES);
        assert_eq!(fixture.scheduled(), BACKGROUND_SCHEDULER_JOB_TYPES);
        assert_eq!(
            fs::read(&fixture.database).map_err(|e| e.to_string())?,
            before
        );
        assert_eq!(
            files()?,
            before_files,
            "probing must not create store assets"
        );
        Ok(())
    }

    #[test]
    fn background_index_queue_uses_stored_workspace_and_explicit_rebuild_precedence() -> TestResult
    {
        let fixture = BackgroundIndexFixture::new()?;
        assert_ne!(
            fixture.workspace_id,
            crate::core::workspace::stable_workspace_id(&fixture.workspace)
        );
        let foreign_id = crate::models::WorkspaceId::from_uuid(uuid::Uuid::now_v7()).to_string();
        let connection = DbConnection::open_file(&fixture.database).map_err(|e| e.to_string())?;
        connection
            .insert_workspace(
                &foreign_id,
                &CreateWorkspaceInput {
                    path: fixture
                        .workspace
                        .join("other-workspace")
                        .to_string_lossy()
                        .into_owned(),
                    name: None,
                },
            )
            .map_err(|e| e.to_string())?;
        connection.close().map_err(|e| e.to_string())?;
        fixture.queue("sidx_background_foreign00000000", &foreign_id)?;
        assert_eq!(fixture.scheduled(), BACKGROUND_SCHEDULER_JOB_TYPES);
        fixture.queue("sidx_background_owned0000000000", &fixture.workspace_id)?;
        let scheduled = fixture.scheduled();
        assert!(scheduled.contains(&JobType::IndexCoalesce));
        assert!(!scheduled.contains(&JobType::IndexRebuild));
        assert_eq!(scheduled.len(), BACKGROUND_SCHEDULER_JOB_TYPES.len() + 1);

        crate::core::index::record_index_rebuild_request(
            &fixture.workspace,
            crate::core::index::IndexRebuildTrigger::IndexMissing,
            "context_lexical_fallback",
            "2026-09-25T12:00:00Z",
            crate::core::index::DEFAULT_INDEX_REBUILD_REQUEST_COOLDOWN_SECS,
        );
        let scheduled = fixture.scheduled();
        assert!(scheduled.contains(&JobType::IndexRebuild));
        assert!(!scheduled.contains(&JobType::IndexCoalesce));
        crate::core::index::mark_index_rebuild_request_satisfied(
            &fixture.workspace,
            "2026-09-25T12:01:00Z",
        )?;
        assert!(fixture.scheduled().contains(&JobType::IndexCoalesce));
        let connection =
            DbConnection::open_file_read_only(&fixture.database).map_err(|e| e.to_string())?;
        for (id, workspace_id) in [
            ("sidx_background_owned0000000000", &fixture.workspace_id),
            ("sidx_background_foreign00000000", &foreign_id),
        ] {
            let job = connection
                .get_search_index_job(id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "queued job disappeared during scheduling".to_owned())?;
            assert_eq!(&job.workspace_id, workspace_id);
            assert_eq!(job.status, "pending");
            assert!(job.started_at.is_none());
        }
        Ok(())
    }

    #[test]
    fn background_index_queue_does_not_reschedule_completed_history() -> TestResult {
        let fixture = BackgroundIndexFixture::new()?;
        fixture.queue("sidx_background_done00000000000", &fixture.workspace_id)?;
        let connection = DbConnection::open_file(&fixture.database).map_err(|e| e.to_string())?;
        assert!(
            connection
                .start_search_index_job("sidx_background_done00000000000")
                .map_err(|e| e.to_string())?
        );
        assert!(
            connection
                .complete_search_index_job("sidx_background_done00000000000", 0)
                .map_err(|e| e.to_string())?
        );
        let before = connection
            .list_search_index_jobs(&fixture.workspace_id, None)
            .map_err(|e| e.to_string())?;
        connection.close().map_err(|e| e.to_string())?;
        assert_eq!(fixture.scheduled(), BACKGROUND_SCHEDULER_JOB_TYPES);
        let connection =
            DbConnection::open_file_read_only(&fixture.database).map_err(|e| e.to_string())?;
        assert_eq!(
            connection
                .list_search_index_jobs(&fixture.workspace_id, None)
                .map_err(|e| e.to_string())?,
            before
        );
        Ok(())
    }

    #[test]
    fn background_index_coalesce_preflight_obeys_remaining_item_budget() -> TestResult {
        let fixture = BackgroundIndexFixture::new()?;
        fixture.queue("sidx_background_budget_one00000", &fixture.workspace_id)?;
        fixture.queue("sidx_background_budget_two00000", &fixture.workspace_id)?;
        let runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(&fixture.workspace)
                .with_dry_run(true),
        );
        let mut budget = JobBudgetState::new("budgeted-index", "2026-09-25T12:00:00Z");
        budget.add_budget(ResourceBudget::item_limit(2));
        budget.record(ResourceType::Items, 1);
        let (outcome, items, error, details) = runner.execute_index_coalesce(&mut budget);
        assert_eq!(outcome, RunOutcome::Success, "{error:?}");
        assert_eq!(items, Some(1));
        assert_eq!(budget.remaining(ResourceType::Items), Some(0));
        let details = details.ok_or_else(|| "missing index preflight details".to_owned())?;
        assert_eq!(details["preflight"]["pending_jobs"], 1);
        assert_eq!(details["preflight"]["job_limit"], 1);
        assert_eq!(details["durableMutation"], false);
        assert!(details["result"].is_null());
        let connection =
            DbConnection::open_file_read_only(&fixture.database).map_err(|e| e.to_string())?;
        let pending = connection
            .list_pending_search_index_jobs(&fixture.workspace_id, None)
            .map_err(|e| e.to_string())?;
        assert_eq!(pending.len(), 2);
        assert!(pending.iter().all(|job| job.started_at.is_none()));
        assert!(!fixture.workspace.join(".ee/index").exists());
        Ok(())
    }

    #[test]
    fn background_index_coalesce_checks_shutdown_before_preflight_or_claiming() -> TestResult {
        let fixture = BackgroundIndexFixture::new()?;
        fixture.queue("sidx_background_shutdown0000000", &fixture.workspace_id)?;
        let shutdown = Arc::new(AtomicBool::new(true));
        let runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(&fixture.workspace)
                .with_cancellation_flag(shutdown),
        );
        let mut budget = JobBudgetState::new("cancelled-index", "2026-09-25T12:00:00Z");
        budget.add_budget(ResourceBudget::item_limit(1));
        // Exercise the handler's own checkpoint independently of run_job's
        // earlier check. Cancelled read-only planning must not claim a job.
        let (outcome, items, error, details) = runner.execute_index_coalesce(&mut budget);
        assert_eq!(outcome, RunOutcome::Cancelled);
        assert_eq!(items, Some(0));
        assert!(
            error
                .as_deref()
                .is_some_and(|message| message.contains("Daemon shutdown"))
        );
        let details = details.ok_or_else(|| "missing cancellation details".to_owned())?;
        assert_eq!(details["phase"], "preflight");
        assert_eq!(details["durableMutation"], false);
        assert_eq!(details["queuedJobsChanged"], false);
        let connection =
            DbConnection::open_file_read_only(&fixture.database).map_err(|e| e.to_string())?;
        let pending = connection
            .list_pending_search_index_jobs(&fixture.workspace_id, None)
            .map_err(|e| e.to_string())?;
        assert_eq!(pending.len(), 1);
        assert!(pending[0].started_at.is_none());
        assert!(!fixture.workspace.join(".ee/index").exists());
        Ok(())
    }

    #[test]
    fn background_index_coalesce_cancellation_preserves_generation_and_retries() -> TestResult {
        // Modern input-reuse metadata uses streamed delta; the legacy v2
        // fixture cannot reuse vectors and exceeds its full-build ceiling.
        for memory_count in [1, 2] {
            for parent_cancellation in [false, true] {
                let fixture = BackgroundIndexFixture::new()?;
                let _embedder =
                    crate::core::index::install_test_hash_workspace_embedder(&fixture.workspace_id);
                fixture.seed_feedback_repair(memory_count)?;
                let before = fixture.index_files()?;
                let job_ids = fixture
                    .jobs()?
                    .into_iter()
                    .map(|job| job.id)
                    .collect::<BTreeSet<_>>();
                let shutdown = Arc::new(AtomicBool::new(false));
                let parent = Cx::for_testing();
                let expected_reason =
                    CancelReason::user("cancel feedback repair before publication");
                let mut options = RunnerOptions::new().with_workspace_path(&fixture.workspace);
                if parent_cancellation {
                    options = options.with_cancellation_cx(&parent);
                } else {
                    options = options.with_cancellation_flag(Arc::clone(&shutdown));
                }
                let parent_for_hook = parent.clone();
                let reason_for_hook = expected_reason.clone();
                let shutdown_for_hook = Arc::clone(&shutdown);
                crate::core::index::install_before_index_publish_hook(move |cx| {
                    let remaining = cx
                        .remaining_budget()
                        .deadline
                        .expect("bounded maintenance Cx");
                    assert!(
                        remaining <= Duration::from_secs(60),
                        "remaining runner budget was lost"
                    );
                    if parent_cancellation {
                        parent_for_hook.set_cancel_reason(reason_for_hook);
                    } else {
                        shutdown_for_hook.store(true, Ordering::SeqCst);
                    }
                });
                let runner = ManualRunner::new(options);
                let mut budget = JobBudgetState::new("feedback-cancel", "2026-10-30T00:00:00Z");
                budget.add_budget(ResourceBudget::time_soft_limit_ms(1));
                budget.add_budget(ResourceBudget::time_limit_ms(120_000));
                budget.record(ResourceType::TimeMs, 60_000);
                let (outcome, _, error, details) = runner.execute_index_coalesce(&mut budget);
                assert_eq!(outcome, RunOutcome::Cancelled, "{error:?}");
                let details =
                    details.ok_or_else(|| "missing active cancellation details".to_owned())?;
                assert_eq!(details["phase"], "processing");
                assert_eq!(details["indexPublished"], false);
                assert_eq!(details["queuedJobsChanged"], true);
                assert_eq!(details["durableMutation"], true);
                if parent_cancellation {
                    assert_eq!(
                        details["cancelReason"],
                        serde_json::to_value(&expected_reason).map_err(|e| e.to_string())?
                    );
                }
                assert_eq!(fixture.index_files()?, before);
                let cancelled = fixture.jobs()?;
                assert_eq!(
                    cancelled
                        .iter()
                        .map(|job| job.id.clone())
                        .collect::<BTreeSet<_>>(),
                    job_ids
                );
                assert!(
                    cancelled
                        .iter()
                        .all(|job| job.status == "cancelled" && job.started_at.is_some())
                );
                assert!(fixture.scheduled().contains(&JobType::IndexCoalesce));

                let after_commit = Arc::new(AtomicBool::new(false));
                let after_commit_hook = Arc::clone(&after_commit);
                crate::core::index::install_after_index_publish_hook(move |_| {
                    after_commit_hook.store(true, Ordering::SeqCst);
                });
                let mut retry = ManualRunner::new(
                    RunnerOptions::new()
                        .with_workspace_path(&fixture.workspace)
                        .with_cancellation_flag(Arc::clone(&after_commit)),
                );
                let repaired = retry.run_job_type(JobType::IndexCoalesce, None);
                assert!(
                    after_commit.load(Ordering::SeqCst),
                    "postpublication seam was not reached"
                );
                assert_eq!(repaired.outcome, RunOutcome::Success, "{repaired:?}");
                assert_eq!(repaired.items_processed, Some(memory_count as u64));
                let details = repaired
                    .details
                    .ok_or_else(|| "missing retry details".to_owned())?;
                let reports = details["result"]["jobs"]
                    .as_array()
                    .ok_or_else(|| "missing completed job reports".to_owned())?;
                assert_eq!(reports.len(), memory_count);
                assert!(reports.iter().all(|job| {
                    job["processing_mode"]
                        .as_str()
                        .is_some_and(|mode| mode.ends_with("_staged_delta") == (memory_count == 1))
                }));
                let completed = fixture.jobs()?;
                assert_eq!(
                    completed
                        .iter()
                        .map(|job| job.id.clone())
                        .collect::<BTreeSet<_>>(),
                    job_ids
                );
                assert!(completed.iter().all(|job| job.status == "completed"));
                let status =
                    crate::core::index::get_index_status(&crate::core::index::IndexStatusOptions {
                        workspace_path: fixture.workspace.clone(),
                        database_path: Some(fixture.database.clone()),
                        index_dir: None,
                    })
                    .map_err(|e| e.to_string())?;
                assert_eq!(
                    status.health,
                    crate::core::index::IndexHealth::Ready,
                    "{status:?}"
                );
                assert_eq!(status.index_generation, status.db_generation);
                assert_ne!(fixture.index_files()?, before);
            }
        }
        Ok(())
    }

    #[test]
    fn background_index_coalesce_admission_preserves_cancellation_before_store_validation()
    -> TestResult {
        let temporary = tempfile::tempdir().map_err(|e| e.to_string())?;
        let missing_workspace = temporary.path().join("missing-workspace");
        for job_type in [JobType::IndexCoalesce, JobType::IndexRebuild] {
            for (parent_reason, expected_outcome) in [
                (
                    Some(CancelReason::deadline().with_message("parent deadline expired")),
                    RunOutcome::TimedOut,
                ),
                (
                    Some(CancelReason::timeout().with_message("parent timeout expired")),
                    RunOutcome::TimedOut,
                ),
                (
                    Some(CancelReason::shutdown().with_message("parent shutdown requested")),
                    RunOutcome::Cancelled,
                ),
                (
                    Some(CancelReason::parent_cancelled().with_cause(CancelReason::deadline())),
                    RunOutcome::TimedOut,
                ),
                (None, RunOutcome::Cancelled),
            ] {
                for through_ledger in [false, true] {
                    let parent = Cx::for_testing();
                    let mut options = RunnerOptions::new()
                        .with_workspace_path(&missing_workspace)
                        .with_cancellation_flag(Arc::new(AtomicBool::new(true)));
                    if let Some(reason) = &parent_reason {
                        parent.set_cancel_reason(reason.clone());
                        options = options.with_cancellation_cx(&parent);
                    }
                    let mut runner = ManualRunner::new(options);
                    let (outcome, items, error, details) = if through_ledger {
                        let result = runner.run_job_type(job_type, None);
                        let stored = runner
                            .ledger()
                            .get_job(&result.job_id)
                            .ok_or_else(|| "cancelled admission lost its job record".to_owned())?;
                        assert_eq!(
                            stored.status,
                            if expected_outcome == RunOutcome::TimedOut {
                                JobStatus::Failed
                            } else {
                                JobStatus::Cancelled
                            }
                        );
                        (
                            result.outcome,
                            result.items_processed,
                            result.error,
                            result.details,
                        )
                    } else {
                        let mut budget =
                            JobBudgetState::new("cancelled-admission", "2026-10-30T00:00:00Z");
                        let result = runner.execute_job_work(job_type, &mut budget);
                        assert!(budget.consumption.is_empty());
                        result
                    };
                    assert_eq!(outcome, expected_outcome, "{error:?}");
                    assert_eq!(items, Some(0));
                    let details =
                        details.ok_or_else(|| "missing typed admission details".to_owned())?;
                    if let Some(reason) = &parent_reason {
                        assert_eq!(details["phase"], "admission");
                        assert_eq!(
                            details["cancelReason"],
                            serde_json::to_value(reason).map_err(|e| e.to_string())?
                        );
                        assert_eq!(details["indexPublished"], false);
                        assert_eq!(details["queuedJobsChanged"], false);
                    } else {
                        assert_eq!(details["schema"], "ee.steward.job_cancelled.v1");
                        assert_eq!(details["reason"], "daemon_shutdown");
                        assert!(details["cancelReason"].is_null());
                    }
                    assert_eq!(details["durableMutation"], false);
                    assert!(!missing_workspace.exists());
                }
            }
        }
        assert_eq!(
            fs::read_dir(temporary.path())
                .map_err(|e| e.to_string())?
                .count(),
            0
        );
        Ok(())
    }

    #[test]
    fn background_index_coalesce_zero_remaining_time_preserves_queue() -> TestResult {
        let fixture = BackgroundIndexFixture::new()?;
        fixture.queue("sidx_background_deadline0000000", &fixture.workspace_id)?;
        let before = fixture.jobs()?;
        for job_type in [JobType::IndexCoalesce, JobType::IndexRebuild] {
            let mut runner = ManualRunner::new(
                RunnerOptions::new()
                    .with_workspace_path(&fixture.workspace)
                    .with_time_limit(0),
            );
            let result = runner.run_job_type(job_type, None);
            assert_eq!(result.outcome, RunOutcome::TimedOut, "{result:?}");
            let details = result
                .details
                .ok_or_else(|| "missing timeout details".to_owned())?;
            assert_eq!(details["phase"], "preflight");
            assert_eq!(details["indexPublished"], false);
            assert_eq!(details["queuedJobsChanged"], false);
            assert_eq!(details["durableMutation"], false);
            assert_eq!(fixture.jobs()?, before);
            assert!(!fixture.workspace.join(".ee/index").exists());
        }
        Ok(())
    }

    #[test]
    fn background_index_rebuild_cancellation_preserves_generation() -> TestResult {
        let fixture = BackgroundIndexFixture::new()?;
        let _embedder =
            crate::core::index::install_test_hash_workspace_embedder(&fixture.workspace_id);
        fixture.seed_feedback_repair(1)?;
        let before = fixture.index_files()?;
        let jobs = fixture.jobs()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let hook_flag = Arc::clone(&shutdown);
        crate::core::index::install_before_index_publish_hook(move |_| {
            hook_flag.store(true, Ordering::SeqCst);
        });
        let mut runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(&fixture.workspace)
                .with_cancellation_flag(shutdown),
        );
        let result = runner.run_job_type(JobType::IndexRebuild, None);
        assert_eq!(result.outcome, RunOutcome::Cancelled, "{result:?}");
        let details = result
            .details
            .ok_or_else(|| "missing rebuild cancellation details".to_owned())?;
        assert_eq!(details["phase"], "processing");
        assert_eq!(details["indexPublished"], false);
        assert_eq!(details["queuedJobsChanged"], false);
        assert_eq!(fixture.index_files()?, before);
        assert_eq!(fixture.jobs()?, jobs);
        let mut retry =
            ManualRunner::new(RunnerOptions::new().with_workspace_path(&fixture.workspace));
        let result = retry.run_job_type(JobType::IndexRebuild, None);
        assert_eq!(result.outcome, RunOutcome::Success, "{result:?}");
        assert_ne!(fixture.index_files()?, before);
        Ok(())
    }

    #[cfg(feature = "lexical-bm25")]
    #[test]
    fn background_index_coalesce_publishes_searchable_memory_and_finishes_queued_job() -> TestResult
    {
        use crate::search::LexicalRead;

        let fixture = BackgroundIndexFixture::new()?;
        let _embedder =
            crate::core::index::install_test_hash_workspace_embedder(&fixture.workspace_id);
        let memory_id = crate::models::MemoryId::from_uuid(uuid::Uuid::now_v7()).to_string();
        let connection = DbConnection::open_file(&fixture.database).map_err(|e| e.to_string())?;
        connection
            .insert_memory(
                &memory_id,
                &CreateMemoryInput {
                    workspace_id: fixture.workspace_id.clone(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "zirconqueue deferred ingestion becomes searchable during maintenance"
                        .to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.5,
                    importance: 0.5,
                    provenance_uri: Some("manual://background-index-test".to_owned()),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|e| e.to_string())?;
        connection.close().map_err(|e| e.to_string())?;
        fixture.queue("sidx_background_publish00000000", &fixture.workspace_id)?;
        let mut options = background_scheduler_tick_options(
            &fixture.workspace.to_string_lossy(),
            Arc::new(AtomicBool::new(false)),
        );
        assert!(options.job_types.contains(&JobType::IndexCoalesce));
        assert!(options.runner_options.continue_on_error);
        // Fail the earlier decay job deterministically. Independent maintenance
        // failures must not prevent this tick from publishing queued memories.
        options.runner_options.as_of = Some("invalid decay reference".to_owned());
        let tick = run_daemon_foreground(&options)?;
        assert_eq!(tick.ticks.len(), 1);
        let decay = tick.ticks[0]
            .report
            .results
            .iter()
            .find(|result| result.job_type == JobType::DecaySweep)
            .ok_or_else(|| "background tick did not execute decay work".to_owned())?;
        assert_eq!(decay.outcome, RunOutcome::Failed, "{decay:?}");
        assert!(
            decay
                .error
                .as_deref()
                .is_some_and(|error| error.contains("as_of"))
        );
        let result = tick
            .ticks
            .into_iter()
            .flat_map(|tick| tick.report.results)
            .find(|result| result.job_type == JobType::IndexCoalesce)
            .ok_or_else(|| "background tick did not execute queued index work".to_owned())?;
        assert_eq!(result.outcome, RunOutcome::Success, "{result:?}");
        assert_eq!(result.items_processed, Some(1));
        let details = result
            .details
            .ok_or_else(|| "missing coalesce report".to_owned())?;
        assert_eq!(details["durableMutation"], true);
        assert_eq!(details["result"]["completed_jobs"], 1);
        let connection =
            DbConnection::open_file_read_only(&fixture.database).map_err(|e| e.to_string())?;
        let stored = connection
            .get_search_index_job("sidx_background_publish00000000")
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "completed durable job disappeared".to_owned())?;
        assert_eq!(stored.status, "completed");
        assert!(stored.started_at.is_some() && stored.completed_at.is_some());
        assert_eq!(fixture.scheduled(), BACKGROUND_SCHEDULER_JOB_TYPES);
        let lexical = crate::search::open_lexical_index_read_only(
            &fixture.workspace.join(".ee/index/lexical"),
        )
        .map_err(|e| e.to_string())?;
        let found = crate::core::run_cli_with_cx(Duration::from_secs(30), |cx| async move {
            lexical
                .search(&cx, "zirconqueue", 10)
                .await
                .map(|hits| {
                    hits.into_iter()
                        .map(|hit| hit.doc_id.to_string())
                        .collect::<Vec<_>>()
                })
                .map_err(|e| e.to_string())
        })
        .map_err(|e| e.to_string())??;
        assert_eq!(found, [memory_id]);
        Ok(())
    }

    /// #83: a background decay sweep used to bump the workspace generation
    /// for every decayed memory without queuing index work, so the next ticks
    /// never scheduled `index_coalesce`, the index stayed stale indefinitely,
    /// and every search fell back to lexical-only until a manual rebuild.
    /// The sweep tick must leave queued work that the following tick drains,
    /// bringing the index back to `ready` with no operator action.
    #[test]
    fn background_decay_sweep_queues_index_work_that_the_next_tick_publishes() -> TestResult {
        let fixture = BackgroundIndexFixture::new()?;
        let _embedder =
            crate::core::index::install_test_hash_workspace_embedder(&fixture.workspace_id);
        let memory_id = crate::models::MemoryId::from_uuid(uuid::Uuid::now_v7()).to_string();
        let connection = DbConnection::open_file(&fixture.database).map_err(|e| e.to_string())?;
        connection
            .insert_memory(
                &memory_id,
                &CreateMemoryInput {
                    workspace_id: fixture.workspace_id.clone(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "obsidianrelay daemon upgrades restart the relay first".to_owned(),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.5,
                    importance: 0.5,
                    provenance_uri: Some("manual://background-decay-test".to_owned()),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|e| e.to_string())?;
        connection.close().map_err(|e| e.to_string())?;

        let status_options = crate::core::index::IndexStatusOptions {
            workspace_path: fixture.workspace.clone(),
            database_path: Some(fixture.database.clone()),
            index_dir: None,
        };
        let index_status =
            || crate::core::index::get_index_status(&status_options).map_err(|e| e.to_string());
        let rebuilt = crate::core::index::rebuild_index(&crate::core::index::IndexRebuildOptions {
            workspace_path: fixture.workspace.clone(),
            database_path: Some(fixture.database.clone()),
            index_dir: None,
            dry_run: false,
        })
        .map_err(|e| e.to_string())?;
        assert_eq!(
            rebuilt.status,
            crate::core::index::IndexRebuildStatus::Success,
            "{rebuilt:?}"
        );
        let built = index_status()?;
        assert_eq!(built.health, crate::core::index::IndexHealth::Ready);
        assert_eq!(fixture.scheduled(), BACKGROUND_SCHEDULER_JOB_TYPES);

        let tick = |expect_coalesce: bool| -> Result<DaemonForegroundReport, String> {
            let mut options = background_scheduler_tick_options(
                &fixture.workspace.to_string_lossy(),
                Arc::new(AtomicBool::new(false)),
            );
            assert_eq!(
                options.job_types.contains(&JobType::IndexCoalesce),
                expect_coalesce,
                "{:?}",
                options.job_types
            );
            // A memory written now is decades stale at this reference time.
            options.runner_options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
            run_daemon_foreground(&options)
        };

        let sweep = tick(false)?;
        let decay = sweep.ticks[0]
            .report
            .results
            .iter()
            .find(|result| result.job_type == JobType::DecaySweep)
            .ok_or_else(|| "the first tick did not run the decay sweep".to_owned())?;
        assert_eq!(decay.outcome, RunOutcome::Success, "{decay:?}");
        let applied = decay
            .details
            .as_ref()
            .and_then(|details| details["summary"]["appliedCount"].as_u64());
        assert_eq!(applied, Some(1), "{decay:?}");
        let swept = index_status()?;
        assert_eq!(swept.health, crate::core::index::IndexHealth::Stale);
        assert!(swept.db_generation > swept.index_generation);
        let connection =
            DbConnection::open_file_read_only(&fixture.database).map_err(|e| e.to_string())?;
        let queued = connection
            .list_pending_search_index_jobs(&fixture.workspace_id, None)
            .map_err(|e| e.to_string())?;
        connection.close().map_err(|e| e.to_string())?;
        assert_eq!(queued.len(), 1, "{queued:?}");
        assert_eq!(queued[0].document_id.as_deref(), Some(memory_id.as_str()));

        let catch_up = tick(true)?;
        let coalesce = catch_up.ticks[0]
            .report
            .results
            .iter()
            .find(|result| result.job_type == JobType::IndexCoalesce)
            .ok_or_else(|| "the next tick did not drain the queued index work".to_owned())?;
        assert_eq!(coalesce.outcome, RunOutcome::Success, "{coalesce:?}");
        let ready = index_status()?;
        assert_eq!(ready.health, crate::core::index::IndexHealth::Ready);
        assert_eq!(ready.index_generation, ready.db_generation);
        let connection =
            DbConnection::open_file_read_only(&fixture.database).map_err(|e| e.to_string())?;
        let remaining = connection
            .list_pending_search_index_jobs(&fixture.workspace_id, None)
            .map_err(|e| e.to_string())?;
        assert!(remaining.is_empty(), "{remaining:?}");
        assert_eq!(fixture.scheduled(), BACKGROUND_SCHEDULER_JOB_TYPES);
        Ok(())
    }

    #[test]
    fn background_index_coalesce_recovers_sole_interrupted_job_without_changing_its_id()
    -> TestResult {
        for status in ["failed", "cancelled", "running"] {
            let fixture = BackgroundIndexFixture::new()?;
            let _embedder =
                crate::core::index::install_test_hash_workspace_embedder(&fixture.workspace_id);
            let job_id = "sidx_background_retry0000000000";
            fixture.queue(job_id, &fixture.workspace_id)?;
            let connection =
                DbConnection::open_file(&fixture.database).map_err(|e| e.to_string())?;
            if status == "cancelled" {
                assert!(
                    connection
                        .cancel_search_index_job(job_id)
                        .map_err(|e| e.to_string())?
                );
            } else {
                assert!(
                    connection
                        .start_search_index_job(job_id)
                        .map_err(|e| e.to_string())?
                );
                if status == "failed" {
                    assert!(
                        connection
                            .fail_search_index_job(job_id, "interrupted publication")
                            .map_err(|e| e.to_string())?
                    );
                }
            }
            assert!(
                connection
                    .list_pending_search_index_jobs(&fixture.workspace_id, None)
                    .map_err(|e| e.to_string())?
                    .is_empty()
            );
            connection.close().map_err(|e| e.to_string())?;
            assert!(
                fixture.scheduled().contains(&JobType::IndexCoalesce),
                "sole {status} job must trigger recovery"
            );
            let mut runner = ManualRunner::new(
                RunnerOptions::new()
                    .with_workspace_path(&fixture.workspace)
                    .with_item_limit(1),
            );
            if status == "running" {
                let connection =
                    DbConnection::open_file(&fixture.database).map_err(|e| e.to_string())?;
                let lease = crate::db::AdvisoryLockId::index(&fixture.workspace_id);
                let live_holder = format!("index:{}:background-test", std::process::id());
                assert!(
                    connection
                        .acquire_advisory_lock(
                            &lease,
                            &live_holder,
                            Some(600),
                            Some("live publisher regression")
                        )
                        .map_err(|e| e.to_string())?
                        .is_acquired()
                );
                let before = connection
                    .get_search_index_job(job_id)
                    .map_err(|e| e.to_string())?;
                let protected = runner.run_job_type(
                    JobType::IndexCoalesce,
                    Some("live publisher probe".to_owned()),
                );
                assert_eq!(protected.outcome, RunOutcome::Success, "{protected:?}");
                assert_eq!(protected.items_processed, Some(0));
                assert_eq!(
                    connection
                        .get_search_index_job(job_id)
                        .map_err(|e| e.to_string())?,
                    before
                );
                assert!(!fixture.workspace.join(".ee/index").exists());
                assert!(
                    connection
                        .release_advisory_lock(&lease, &live_holder)
                        .map_err(|e| e.to_string())?
                );
                connection.close().map_err(|e| e.to_string())?;
            }
            let result = runner.run_job_type(
                JobType::IndexCoalesce,
                Some("retry interrupted indexing".to_owned()),
            );
            assert_eq!(result.outcome, RunOutcome::Success, "{status}: {result:?}");
            assert_eq!(result.items_processed, Some(1));
            let details = result
                .details
                .ok_or_else(|| "missing retry details".to_owned())?;
            assert_eq!(details["preflight"]["pending_jobs"], 0);
            assert_eq!(details["result"]["completed_jobs"], 1);
            let connection =
                DbConnection::open_file_read_only(&fixture.database).map_err(|e| e.to_string())?;
            let jobs = connection
                .list_search_index_jobs(&fixture.workspace_id, None)
                .map_err(|e| e.to_string())?;
            assert_eq!(jobs.len(), 1);
            assert_eq!(jobs[0].id, job_id);
            assert_eq!(jobs[0].status, "completed");
            assert_eq!(fixture.scheduled(), BACKGROUND_SCHEDULER_JOB_TYPES);
        }
        Ok(())
    }

    fn stored_memory_for_consolidation(
        id: &str,
        level: &str,
        kind: &str,
        content: &str,
        confidence: f32,
        utility: f32,
        importance: f32,
    ) -> StoredMemory {
        StoredMemory {
            id: id.to_owned(),
            workspace_id: SCORE_WORKSPACE_ID.to_owned(),
            level: level.to_owned(),
            kind: kind.to_owned(),
            content: content.to_owned(),
            workflow_id: None,
            confidence,
            utility,
            importance,
            provenance_uri: None,
            trust_class: "cass_evidence".to_owned(),
            trust_subclass: None,
            provenance_chain_hash: None,
            provenance_chain_hash_version: "none".to_owned(),
            provenance_verification_status: "unverified".to_owned(),
            provenance_verified_at: None,
            provenance_verification_note: None,
            created_at: "2026-05-21T00:00:00Z".to_owned(),
            updated_at: "2026-05-21T00:00:00Z".to_owned(),
            tombstoned_at: None,
            valid_from: None,
            valid_to: None,
        }
    }

    fn consolidation_metadata_for_fixture(
        memories: &[StoredMemory],
    ) -> BTreeMap<String, crate::models::memory::MemoryConsolidationMetadata> {
        memories
            .iter()
            .map(|memory| (memory.id.clone(), Default::default()))
            .collect()
    }

    #[test]
    fn consolidation_planner_uses_best_duplicate_as_source() -> TestResult {
        let memories = vec![
            stored_memory_for_consolidation(
                "mem_low",
                "procedural",
                "rule",
                "Run cargo fmt",
                0.45,
                0.30,
                0.20,
            ),
            stored_memory_for_consolidation(
                "mem_high",
                "procedural",
                "rule",
                "Run cargo fmt",
                0.91,
                0.80,
                0.70,
            ),
            stored_memory_for_consolidation(
                "mem_other",
                "procedural",
                "rule",
                "Run cargo clippy",
                0.88,
                0.80,
                0.70,
            ),
        ];

        let selection = plan_consolidation_candidates(
            SCORE_WORKSPACE_ID,
            &memories,
            &consolidation_metadata_for_fixture(&memories),
            None,
        );

        ensure(
            selection.considered_candidates,
            1,
            "considered duplicate pair",
        )?;
        ensure(selection.candidates.len(), 1, "selected duplicate pair")?;
        let candidate = selection
            .candidates
            .first()
            .ok_or_else(|| "missing consolidation candidate".to_owned())?;
        ensure(
            candidate.source_memory_id.as_str(),
            "mem_high",
            "highest-quality duplicate source",
        )?;
        ensure(
            candidate.target_memory_id.as_str(),
            "mem_low",
            "lower-quality duplicate target",
        )?;
        ensure(
            candidate.normalized_content.as_str(),
            "Run cargo fmt",
            "lossless content key",
        )?;
        ensure(
            candidate.reason.contains(CONSOLIDATION_SIEVE_ALGORITHM),
            true,
            "reason mentions selector",
        )
    }

    #[test]
    fn consolidation_planner_preserves_distinct_commands_literals_and_code() -> TestResult {
        for (case, original, distinct) in [
            ("flag case", "cargo -V", "cargo -v"),
            (
                "path case",
                "Read /srv/Prod/config.toml",
                "Read /srv/prod/config.toml",
            ),
            ("quoted spacing", "Print \"a  b\"", "Print \"a b\""),
            (
                "indentation",
                "if ready:\n    deploy()\n    notify()",
                "if ready:\n    deploy()\nnotify()",
            ),
            ("line boundary", "Stop\nStart", "Stop Start"),
        ] {
            let memories = vec![
                stored_memory_for_consolidation(
                    "mem_survivor",
                    "procedural",
                    "rule",
                    original,
                    0.95,
                    0.80,
                    0.70,
                ),
                stored_memory_for_consolidation(
                    "mem_exact_duplicate",
                    "procedural",
                    "rule",
                    original,
                    0.40,
                    0.30,
                    0.20,
                ),
                stored_memory_for_consolidation(
                    "mem_distinct",
                    "procedural",
                    "rule",
                    distinct,
                    0.60,
                    0.50,
                    0.40,
                ),
            ];
            let selection = plan_consolidation_candidates(
                SCORE_WORKSPACE_ID,
                &memories,
                &consolidation_metadata_for_fixture(&memories),
                None,
            );
            assert_eq!(selection.considered_candidates, 1, "{case}");
            assert_eq!(selection.candidates.len(), 1, "{case}");
            let candidate = &selection.candidates[0];
            assert_eq!(candidate.source_memory_id, "mem_survivor", "{case}");
            assert_eq!(candidate.target_memory_id, "mem_exact_duplicate", "{case}");
            assert_eq!(candidate.proposed_content, original, "{case}");
        }
        Ok(())
    }

    #[test]
    fn consolidation_planner_preserves_scope_and_protected_sidecars() -> TestResult {
        for case in [
            "workflow",
            "trust_class",
            "trust_subclass",
            "verification",
            "producer_agent",
            "tags",
            "typed_fields",
            "anchors",
            "source_sealed",
            "target_sealed",
            "source_sentinel",
            "target_sentinel",
            "matching_sentinels",
            "source_quarantine",
            "target_quarantine",
            "superseded",
            "missing_metadata",
        ] {
            let mut memories = vec![
                stored_memory_for_consolidation(
                    "mem_scope_source",
                    "procedural",
                    "rule",
                    "Run the release gate.",
                    0.95,
                    0.8,
                    0.7,
                ),
                stored_memory_for_consolidation(
                    "mem_scope_target",
                    "procedural",
                    "rule",
                    "Run the release gate.",
                    0.4,
                    0.3,
                    0.2,
                ),
            ];
            let mut metadata = consolidation_metadata_for_fixture(&memories);
            let positive =
                plan_consolidation_candidates(SCORE_WORKSPACE_ID, &memories, &metadata, None);
            assert_eq!(positive.candidates.len(), 1, "{case}: exact control");
            match case {
                "workflow" => memories[1].workflow_id = Some("other-workflow".to_owned()),
                "trust_class" => memories[1].trust_class = "human_explicit".to_owned(),
                "trust_subclass" => memories[1].trust_subclass = Some("agent:Bob".to_owned()),
                "verification" => {
                    memories[1].provenance_verification_status = "verified".to_owned()
                }
                "producer_agent" => {
                    memories[0].provenance_uri = Some("agent://Alice/release".to_owned());
                    memories[1].provenance_uri = Some("agent://Bob/release".to_owned());
                }
                "missing_metadata" => {
                    metadata.remove("mem_scope_target");
                }
                _ => {
                    let source_side = case.starts_with("source_");
                    let id = if source_side {
                        "mem_scope_source"
                    } else {
                        "mem_scope_target"
                    };
                    let sidecar = metadata.get_mut(id).ok_or("missing fixture metadata")?;
                    match case {
                        "tags" => sidecar.tags.push("workflow:release".to_owned()),
                        "typed_fields" => sidecar.typed_fields_json = Some(
                            r#"{"schema":"ee.memory.typed_fields.v2","kind":"rule","fields":{}}"#
                                .to_owned(),
                        ),
                        "anchors" => {
                            sidecar
                                .anchors
                                .push(crate::models::memory::MemoryConsolidationAnchor {
                                    kind: "path".to_owned(),
                                    value_hash: "a".repeat(64),
                                    redacted_value: "src/release.rs".to_owned(),
                                    confidence_bits: 1.0_f32.to_bits(),
                                    source: "explicit".to_owned(),
                                    provenance: "manual".to_owned(),
                                    captured_span_hash: "b".repeat(64),
                                    freshness: "current".to_owned(),
                                    generation: 0,
                                })
                        }
                        "source_sealed" | "target_sealed" => sidecar.sealed = true,
                        "source_sentinel" | "target_sentinel" | "matching_sentinels" => {
                            sidecar.has_sentinels = true
                        }
                        "source_quarantine" | "target_quarantine" => sidecar.quarantined = true,
                        "superseded" => sidecar.superseded = true,
                        _ => return Err(format!("unknown consolidation fixture {case}")),
                    }
                    if case == "matching_sentinels" {
                        metadata
                            .get_mut("mem_scope_source")
                            .ok_or("missing source metadata")?
                            .has_sentinels = true;
                    }
                }
            }
            let selection =
                plan_consolidation_candidates(SCORE_WORKSPACE_ID, &memories, &metadata, None);
            assert_eq!(selection.considered_candidates, 0, "{case}");
            assert!(selection.candidates.is_empty(), "{case}");
        }
        Ok(())
    }

    #[test]
    fn consolidation_planner_requires_survivor_validity_to_cover_target() -> TestResult {
        for (case, source_start, source_end, target_start, target_end, expected) in [
            ("unbounded", None, None, None, None, 1),
            (
                "unbounded covers bounded",
                None,
                None,
                Some("2026-01-01T00:00:00Z"),
                Some("2030-01-01T00:00:00Z"),
                1,
            ),
            (
                "offset-equivalent",
                Some("2026-01-01T01:00:00+01:00"),
                None,
                Some("2026-01-01T00:00:00Z"),
                None,
                1,
            ),
            (
                "ordinary later duplicate",
                Some("2026-01-01T00:00:00Z"),
                None,
                Some("2026-01-02T00:00:00Z"),
                None,
                1,
            ),
            (
                "narrower start",
                Some("2026-01-01T00:00:00.000000002Z"),
                None,
                Some("2026-01-01T00:00:00.000000001Z"),
                None,
                0,
            ),
            (
                "narrower end",
                None,
                Some("2030-01-01T00:00:00.000000001Z"),
                None,
                Some("2030-01-01T00:00:00.000000002Z"),
                0,
            ),
            (
                "legacy unbounded target",
                Some("2026-01-01T00:00:00Z"),
                None,
                None,
                None,
                0,
            ),
            (
                "target outlives source",
                None,
                Some("2030-01-01T00:00:00Z"),
                None,
                None,
                0,
            ),
            (
                "malformed bound",
                Some("not-an-instant"),
                None,
                None,
                None,
                0,
            ),
            (
                "inverted target",
                None,
                None,
                Some("2030-01-01T00:00:00Z"),
                Some("2026-01-01T00:00:00Z"),
                0,
            ),
        ] {
            let mut source = stored_memory_for_consolidation(
                "mem_time_source",
                "semantic",
                "fact",
                "Release gate passed.",
                0.95,
                0.8,
                0.7,
            );
            let mut target = stored_memory_for_consolidation(
                "mem_time_target",
                "semantic",
                "fact",
                "Release gate passed.",
                0.4,
                0.3,
                0.2,
            );
            source.valid_from = source_start.map(str::to_owned);
            source.valid_to = source_end.map(str::to_owned);
            target.valid_from = target_start.map(str::to_owned);
            target.valid_to = target_end.map(str::to_owned);
            let memories = vec![source, target];
            let selection = plan_consolidation_candidates(
                SCORE_WORKSPACE_ID,
                &memories,
                &consolidation_metadata_for_fixture(&memories),
                None,
            );
            assert_eq!(selection.candidates.len(), expected, "{case}");
            if let Some(candidate) = selection.candidates.first() {
                assert_eq!(candidate.source_memory_id, "mem_time_source", "{case}");
                assert_eq!(candidate.target_memory_id, "mem_time_target", "{case}");
            }
        }
        Ok(())
    }

    #[test]
    fn consolidation_sieve_limits_candidates_with_diversity_bonus() -> TestResult {
        let memories = vec![
            stored_memory_for_consolidation(
                "mem_rule_a",
                "procedural",
                "rule",
                "Repeatable build rule",
                0.95,
                0.95,
                0.95,
            ),
            stored_memory_for_consolidation(
                "mem_rule_b",
                "procedural",
                "rule",
                "Repeatable build rule",
                0.20,
                0.10,
                0.10,
            ),
            stored_memory_for_consolidation(
                "mem_rule_c",
                "procedural",
                "rule",
                "Repeatable build rule",
                0.19,
                0.10,
                0.10,
            ),
            stored_memory_for_consolidation(
                "mem_fact_a",
                "evidence",
                "fact",
                "Worker preflight failed",
                0.80,
                0.60,
                0.60,
            ),
            stored_memory_for_consolidation(
                "mem_fact_b",
                "evidence",
                "fact",
                "Worker preflight failed",
                0.30,
                0.20,
                0.20,
            ),
            stored_memory_for_consolidation(
                "mem_note_a",
                "decision",
                "note",
                "Keep static proof",
                0.60,
                0.40,
                0.30,
            ),
            stored_memory_for_consolidation(
                "mem_note_b",
                "decision",
                "note",
                "Keep static proof",
                0.58,
                0.39,
                0.29,
            ),
        ];

        let selection = plan_consolidation_candidates(
            SCORE_WORKSPACE_ID,
            &memories,
            &consolidation_metadata_for_fixture(&memories),
            Some(2),
        );

        ensure(
            selection.considered_candidates,
            4,
            "all duplicate candidates considered",
        )?;
        ensure(
            selection.max_candidates,
            2,
            "item limit becomes selector bound",
        )?;
        ensure(selection.candidates.len(), 2, "selector applies bound")?;
        ensure(
            selection.objective_value > 0.0,
            true,
            "selector objective is recorded",
        )?;

        let selected_targets = selection
            .candidates
            .iter()
            .map(|candidate| candidate.target_memory_id.as_str())
            .collect::<BTreeSet<_>>();
        ensure(
            selected_targets.contains("mem_rule_b") || selected_targets.contains("mem_rule_c"),
            true,
            "highest-pressure duplicate group selected",
        )?;
        ensure(
            selected_targets.contains("mem_fact_b"),
            true,
            "diverse evidence group selected",
        )
    }

    fn cusum_observed_at(offset_seconds: i64) -> Result<DateTime<Utc>, String> {
        Ok(DateTime::parse_from_rfc3339("2026-05-20T00:00:00Z")
            .map_err(|error| error.to_string())?
            .with_timezone(&Utc)
            + ChronoDuration::seconds(offset_seconds))
    }

    #[test]
    fn cusum_default_state_has_no_events() -> TestResult {
        let state = WorkspaceRegimeState::new();

        ensure(
            state.derived_regime_state(),
            RegimeState::Steady,
            "default regime state",
        )?;
        ensure(
            state.regime_changes_count,
            0,
            "default regime changes count",
        )?;
        ensure(
            state.last_regime_change_at.is_none(),
            true,
            "default last regime change",
        )
    }

    #[test]
    fn cusum_stationary_signal_stays_steady() -> TestResult {
        let mut state = WorkspaceRegimeState::new();

        for (index, value) in [0.1, -0.1, 0.2, -0.2, 0.0].into_iter().enumerate() {
            let result = apply_cusum_observation(
                &mut state,
                cusum_observed_at(i64::try_from(index).map_err(|error| error.to_string())?)?,
                value,
            )?;
            ensure(
                result.regime_change_emitted,
                false,
                "stationary signal emits no change",
            )?;
            ensure(
                result.regime_state,
                RegimeState::Steady,
                "stationary signal remains steady",
            )?;
        }

        ensure(
            state.derived_regime_state(),
            RegimeState::Steady,
            "stationary final state",
        )?;
        ensure(
            state.regime_changes_count,
            0,
            "stationary final event count",
        )
    }

    #[test]
    fn cusum_step_increase_detects_within_five_observations() -> TestResult {
        let mut state = WorkspaceRegimeState::new();
        let mut detected_at = None;

        for offset in 1..=5 {
            let result = apply_cusum_observation(&mut state, cusum_observed_at(offset)?, 3.0)?;
            if result.regime_change_emitted {
                detected_at = Some(offset);
                ensure(
                    result.regime_state,
                    RegimeState::Shifting,
                    "increase event regime state",
                )?;
                ensure(
                    result.direction,
                    RegimeDirection::Increase,
                    "increase event direction",
                )?;
                break;
            }
        }

        let detected_at = detected_at.ok_or_else(|| "increase should be detected".to_owned())?;
        ensure(detected_at <= 5, true, "increase detection latency")?;
        ensure(
            state.derived_regime_state(),
            RegimeState::Steady,
            "increase resets stored accumulators",
        )?;
        ensure(state.regime_changes_count, 1, "increase event count")
    }

    #[test]
    fn cusum_step_decrease_reports_decrease_direction() -> TestResult {
        let mut state = WorkspaceRegimeState::new();
        let mut final_result = None;

        for offset in 1..=5 {
            let result = apply_cusum_observation(&mut state, cusum_observed_at(offset)?, -3.0)?;
            if result.regime_change_emitted {
                final_result = Some(result);
                break;
            }
        }

        let result = final_result.ok_or_else(|| "decrease should be detected".to_owned())?;
        ensure(
            result.direction,
            RegimeDirection::Decrease,
            "decrease event direction",
        )?;
        ensure(
            result.regime_state,
            RegimeState::Shifting,
            "decrease event regime state",
        )?;
        ensure(state.regime_changes_count, 1, "decrease event count")
    }

    #[test]
    fn cusum_replay_is_deterministic() -> TestResult {
        let observations = [0.0, 3.0, 3.0, 3.0, -3.0, -3.0, -3.0, 0.0];
        let mut replays = Vec::new();

        for _ in 0..3 {
            let mut state = WorkspaceRegimeState::new();
            let mut replay = Vec::new();
            for (index, value) in observations.iter().copied().enumerate() {
                let result = apply_cusum_observation(
                    &mut state,
                    cusum_observed_at(i64::try_from(index).map_err(|error| error.to_string())?)?,
                    value,
                )?;
                replay.push((
                    result.previous_state,
                    result.regime_state,
                    result.direction,
                    result.regime_change_emitted,
                    result.z_score,
                    result.cusum_positive,
                    result.cusum_negative,
                    state.regime_changes_count,
                ));
            }
            replays.push(replay);
        }

        ensure(replays[1].clone(), replays[0].clone(), "second replay")?;
        ensure(replays[2].clone(), replays[0].clone(), "third replay")
    }

    #[test]
    fn cusum_threshold_sensitivity_is_configurable() -> TestResult {
        let mut sensitive = WorkspaceRegimeState::new().with_thresholds(3.0, 0.5);
        let mut conservative = WorkspaceRegimeState::new().with_thresholds(10.0, 0.5);

        let mut sensitive_detected = false;
        let mut conservative_detected = false;
        for offset in 1..=5 {
            sensitive_detected |=
                apply_cusum_observation(&mut sensitive, cusum_observed_at(offset)?, 2.0)?
                    .regime_change_emitted;
            conservative_detected |=
                apply_cusum_observation(&mut conservative, cusum_observed_at(offset)?, 2.0)?
                    .regime_change_emitted;
        }

        ensure(sensitive_detected, true, "sensitive threshold detects")?;
        ensure(
            conservative_detected,
            false,
            "conservative threshold does not detect within window",
        )
    }

    #[test]
    fn cusum_gradual_drift_respects_slack_threshold() -> TestResult {
        let mut sensitive = WorkspaceRegimeState::new().with_thresholds(2.0, 0.1);
        let mut slack_filtered = WorkspaceRegimeState::new().with_thresholds(2.0, 0.8);

        let mut sensitive_detected = false;
        let mut filtered_detected = false;
        for offset in 1_i64..=6 {
            sensitive_detected |=
                apply_cusum_observation(&mut sensitive, cusum_observed_at(offset)?, 0.75)?
                    .regime_change_emitted;
            filtered_detected |=
                apply_cusum_observation(&mut slack_filtered, cusum_observed_at(offset)?, 0.75)?
                    .regime_change_emitted;
        }

        ensure(sensitive_detected, true, "low slack detects gradual drift")?;
        ensure(filtered_detected, false, "high slack filters gradual drift")
    }

    #[test]
    fn cusum_test_event_matches_logging_contract() -> TestResult {
        let mut state = WorkspaceRegimeState::new();
        let mut event_result = None;
        for offset in 1_i64..=3 {
            let result = apply_cusum_observation(&mut state, cusum_observed_at(offset)?, 3.0)?;
            if result.regime_change_emitted {
                event_result = Some(result);
                break;
            }
        }
        let result = event_result.ok_or_else(|| "CUSUM event should be emitted".to_owned())?;
        let event = result.test_event_json("wsp_cusum_test", 3.0, CUSUM_DEFAULT_THRESHOLD_H);

        ensure(
            event["schema"].as_str(),
            Some("ee.test_event.v1"),
            "event schema",
        )?;
        ensure(event["kind"].as_str(), Some("cusum"), "event kind")?;
        ensure(
            event["workspace_id"].as_str(),
            Some("wsp_cusum_test"),
            "event workspace",
        )?;
        ensure(
            event["regime_change_emitted"].as_bool(),
            Some(true),
            "event emitted",
        )?;
        ensure(
            event["direction"].as_str(),
            Some("increase"),
            "event direction",
        )?;
        ensure(
            event["threshold_h"].as_f64(),
            Some(CUSUM_DEFAULT_THRESHOLD_H),
            "event threshold",
        )
    }

    #[test]
    fn cusum_baseline_underpowered_threshold_is_documented() -> TestResult {
        ensure(
            cusum_baseline_is_underpowered(0),
            true,
            "empty baseline is underpowered",
        )?;
        ensure(
            cusum_baseline_is_underpowered(CUSUM_BASELINE_MIN_OBSERVATIONS - 1),
            true,
            "baseline just below minimum is underpowered",
        )?;
        ensure(
            cusum_baseline_is_underpowered(CUSUM_BASELINE_MIN_OBSERVATIONS),
            false,
            "baseline at minimum is calibrated",
        )
    }

    #[test]
    fn cusum_regime_change_schedules_steward_jobs() -> TestResult {
        let mut runner = ManualRunner::new(RunnerOptions::new().with_dry_run(true));
        let mut steady = WorkspaceRegimeState::new();
        let steady_result = apply_cusum_observation(&mut steady, cusum_observed_at(0)?, 0.0)?;
        ensure(
            schedule_cusum_regime_change_maintenance(
                &mut runner,
                "wsp_cusum_schedule",
                &steady_result,
            )
            .is_none(),
            true,
            "steady observation does not schedule jobs",
        )?;

        let mut shifting = WorkspaceRegimeState::new();
        let mut event_result = None;
        for offset in 1_i64..=3 {
            let result = apply_cusum_observation(&mut shifting, cusum_observed_at(offset)?, 3.0)?;
            if result.regime_change_emitted {
                event_result = Some(result);
                break;
            }
        }
        let result = event_result.ok_or_else(|| "CUSUM event should be emitted".to_owned())?;
        let schedule =
            schedule_cusum_regime_change_maintenance(&mut runner, "wsp_cusum_schedule", &result)
                .ok_or_else(|| "CUSUM event should schedule steward jobs".to_owned())?;

        ensure(
            schedule.reason,
            CUSUM_REGIME_CHANGE_MAINTENANCE_REASON,
            "schedule reason",
        )?;
        ensure(
            schedule.direction,
            RegimeDirection::Increase,
            "schedule direction",
        )?;
        ensure(schedule.job_ids.len(), 2, "scheduled job count")?;
        ensure(runner.ledger().len(), 2, "ledger job count")?;
        ensure(
            runner.ledger().list_by_type(JobType::DecaySweep).len(),
            1,
            "decay sweep scheduled",
        )?;
        ensure(
            runner.ledger().list_by_type(JobType::CurationReview).len(),
            1,
            "curation review scheduled",
        )?;
        for job in runner.ledger().list_jobs() {
            ensure(job.priority, JobPriority::High, "job priority")?;
            let context = job
                .context
                .as_deref()
                .ok_or_else(|| "scheduled CUSUM job missing context".to_owned())?;
            if !context.contains(CUSUM_REGIME_CHANGE_MAINTENANCE_REASON) {
                return Err(format!("CUSUM job context missing reason: {context}"));
            }
        }

        Ok(())
    }

    #[test]
    fn health_check_emits_cusum_underpowered_then_detects_regime_change_and_schedules_jobs()
    -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let ee_dir = workspace_path.join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        let db_path = ee_dir.join("ee.db");
        let workspace_id = crate::core::workspace::stable_workspace_id(&workspace_path);
        {
            let conn = DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
            conn.migrate().map_err(|error| error.to_string())?;
            conn.insert_workspace(
                &workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().into_owned(),
                    name: Some("cusum-live-test".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
            conn.close().map_err(|error| error.to_string())?;
        }

        // 1. Dry-run evaluates underpowered baseline without persisting cusum_state.json.
        let mut dry_runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(&workspace_path)
                .with_dry_run(true),
        );
        let dry_result = dry_runner.run_job_type(JobType::HealthCheck, None);
        ensure(
            dry_result.outcome,
            RunOutcome::Success,
            "dry-run health_check outcome",
        )?;
        let dry_details = dry_result
            .details
            .ok_or_else(|| "dry-run health_check must return details".to_owned())?;
        ensure(
            dry_details["degraded"][0]["code"].as_str(),
            Some(CUSUM_BASELINE_UNDERPOWERED_CODE),
            "dry-run emits cusum_baseline_underpowered",
        )?;
        ensure(
            dry_details["degraded"][0]["severity"].as_str(),
            Some("info"),
            "underpowered severity is info",
        )?;
        let dry_message = dry_details["degraded"][0]["message"]
            .as_str()
            .unwrap_or_default();
        if !dry_message.contains("CUSUM baseline") || !dry_message.contains("underpowered") {
            return Err(format!("unexpected underpowered message: {dry_message}"));
        }
        let dry_repair = dry_details["degraded"][0]["repair"]
            .as_str()
            .unwrap_or_default();
        if !dry_repair.contains("Collect at least 30 observations") {
            return Err(format!("unexpected underpowered repair: {dry_repair}"));
        }
        ensure(
            ee_dir.join(CUSUM_STATE_FILENAME).exists(),
            false,
            "dry-run must not persist cusum_state.json",
        )?;

        // 2. Collect 30 steady observations to calibrate baseline.
        let mut runner =
            ManualRunner::new(RunnerOptions::new().with_workspace_path(&workspace_path));
        for index in 1..=CUSUM_BASELINE_MIN_OBSERVATIONS {
            let result = runner.run_job_type(JobType::HealthCheck, None);
            ensure(
                result.outcome,
                RunOutcome::Success,
                "calibration tick outcome",
            )?;
            let details = result
                .details
                .ok_or_else(|| "health_check must return details".to_owned())?;
            let degraded = details["degraded"]
                .as_array()
                .ok_or_else(|| "health_check details.degraded must be array".to_owned())?;
            if index < CUSUM_BASELINE_MIN_OBSERVATIONS {
                ensure(
                    degraded.first().and_then(|entry| entry["code"].as_str()),
                    Some(CUSUM_BASELINE_UNDERPOWERED_CODE),
                    "underpowered code before 30 observations",
                )?;
            } else {
                ensure(
                    degraded.is_empty(),
                    true,
                    "calibrated steady workspace emits no underpowered code",
                )?;
            }
        }
        ensure(
            ee_dir.join(CUSUM_STATE_FILENAME).exists(),
            true,
            "cusum_state.json persisted after real ticks",
        )?;

        // 3. Apply a sudden activity step-shift (insert 8 memories -> generation delta +8 > h=5)
        //    and run one health_check tick on a fresh runner to verify regime-change detection
        //    and automatic scheduling of DecaySweep + CurationReview.
        {
            let conn = DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
            for idx in 1..=8_u128 {
                let mem_id = crate::models::MemoryId::from_uuid(uuid::Uuid::from_u128(100 + idx))
                    .to_string();
                conn.insert_memory(
                    &mem_id,
                    &crate::db::CreateMemoryInput {
                        workspace_id: workspace_id.clone(),
                        level: "semantic".to_owned(),
                        kind: "fact".to_owned(),
                        content: format!("cusum activity burst fact #{idx}"),
                        workflow_id: None,
                        confidence: 0.9,
                        utility: 0.7,
                        importance: 0.7,
                        provenance_uri: None,
                        trust_class: "human_explicit".to_owned(),
                        trust_subclass: None,
                        tags: vec!["cusum".to_owned()],
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;
            }
            conn.close().map_err(|error| error.to_string())?;
        }

        let mut shift_runner =
            ManualRunner::new(RunnerOptions::new().with_workspace_path(&workspace_path));
        let shift_result = shift_runner.run_job_type(JobType::HealthCheck, None);
        ensure(
            shift_result.outcome,
            RunOutcome::Success,
            "shift tick outcome",
        )?;
        let shift_details = shift_result
            .details
            .ok_or_else(|| "shift health_check must return details".to_owned())?;
        ensure(
            shift_details["cusum"]["regimeChangeEmitted"].as_bool(),
            Some(true),
            "regimeChangeEmitted is true",
        )?;
        ensure(
            shift_details["degraded"][0]["code"].as_str(),
            Some(CUSUM_REGIME_CHANGE_DETECTED_CODE),
            "emits cusum_regime_change_detected",
        )?;
        ensure(
            shift_details["degraded"][0]["severity"].as_str(),
            Some("warning"),
            "regime change severity is warning",
        )?;
        ensure(
            shift_details["degraded"][0].get("repair").is_none(),
            true,
            "cusum_regime_change_detected omits repair per contract",
        )?;
        let shift_msg = shift_details["degraded"][0]["message"]
            .as_str()
            .unwrap_or_default();
        if !shift_msg.contains("CUSUM regime change")
            || !shift_msg.contains("maintenance scheduled")
        {
            return Err(format!("unexpected regime-change message: {shift_msg}"));
        }
        ensure(
            shift_runner
                .ledger()
                .list_by_type(JobType::DecaySweep)
                .len(),
            1,
            "CUSUM scheduled DecaySweep on live runner",
        )?;
        ensure(
            shift_runner
                .ledger()
                .list_by_type(JobType::CurationReview)
                .len(),
            1,
            "CUSUM scheduled CurationReview on live runner",
        )?;

        // 4. Verify DaemonForegroundReport propagates health_check CUSUM degradations while succeeding.
        let mut daemon_opts =
            DaemonForegroundOptions::new(workspace_path.to_string_lossy().into_owned());
        daemon_opts.tick_limit = 1;
        daemon_opts.interval_ms = 0;
        daemon_opts.dry_run = true;
        daemon_opts.job_types = vec![JobType::HealthCheck];
        let daemon_report = run_daemon_foreground(&daemon_opts)?;
        ensure(
            daemon_report.failed_count(),
            0,
            "daemon foreground succeeded",
        )?;
        // Force a fresh temp workspace to confirm underpowered lifts into daemon report degraded[].
        let fresh_temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let fresh_ws = fresh_temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        fs::create_dir_all(fresh_ws.join(".ee")).map_err(|error| error.to_string())?;
        let fresh_db = fresh_ws.join(".ee").join("ee.db");
        let fresh_wid = crate::core::workspace::stable_workspace_id(&fresh_ws);
        {
            let conn = DbConnection::open_file(&fresh_db).map_err(|error| error.to_string())?;
            conn.migrate().map_err(|error| error.to_string())?;
            conn.insert_workspace(
                &fresh_wid,
                &crate::db::CreateWorkspaceInput {
                    path: fresh_ws.to_string_lossy().into_owned(),
                    name: Some("cusum-daemon-fresh".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
            conn.close().map_err(|error| error.to_string())?;
        }
        let mut fresh_daemon_opts =
            DaemonForegroundOptions::new(fresh_ws.to_string_lossy().into_owned());
        fresh_daemon_opts.tick_limit = 1;
        fresh_daemon_opts.interval_ms = 0;
        fresh_daemon_opts.dry_run = true;
        fresh_daemon_opts.job_types = vec![JobType::HealthCheck];
        let fresh_report = run_daemon_foreground(&fresh_daemon_opts)?;
        ensure(fresh_report.failed_count(), 0, "fresh daemon succeeded")?;
        let fresh_json = fresh_report.data_json();
        ensure(
            fresh_json["degraded"][0]["code"].as_str(),
            Some(CUSUM_BASELINE_UNDERPOWERED_CODE),
            "daemon foreground report surfaces cusum_baseline_underpowered",
        )?;

        Ok(())
    }

    #[derive(Clone, Debug)]
    struct CapturedEvent {
        target: String,
        fields: BTreeMap<String, String>,
    }

    #[derive(Default, Clone)]
    struct CaptureLayer {
        events: Arc<StdMutex<Vec<CapturedEvent>>>,
    }

    impl<S> Layer<S> for CaptureLayer
    where
        S: tracing::Subscriber,
    {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            let mut captured = CapturedEvent {
                target: event.metadata().target().to_owned(),
                fields: BTreeMap::new(),
            };
            let mut visitor = CaptureVisitor {
                fields: &mut captured.fields,
            };
            event.record(&mut visitor);
            match self.events.lock() {
                Ok(mut events) => events.push(captured),
                Err(error) => error.into_inner().push(captured),
            }
        }
    }

    struct CaptureVisitor<'a> {
        fields: &'a mut BTreeMap<String, String>,
    }

    impl tracing::field::Visit for CaptureVisitor<'_> {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            self.fields
                .insert(field.name().to_owned(), format!("{value:?}"));
        }

        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            self.fields
                .insert(field.name().to_owned(), value.to_owned());
        }

        fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
            self.fields
                .insert(field.name().to_owned(), value.to_string());
        }

        fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
            self.fields
                .insert(field.name().to_owned(), value.to_string());
        }

        fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
            self.fields
                .insert(field.name().to_owned(), value.to_string());
        }
    }

    fn capture_events<T>(thunk: impl FnOnce() -> T) -> (T, Vec<CapturedEvent>) {
        // Keep tracing's interest cache aware of threads without a subscriber.
        let _unsubscribed_threads =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let layer = CaptureLayer::default();
        let events = Arc::clone(&layer.events);
        let subscriber = Registry::default()
            .with(layer)
            .with(tracing_subscriber::filter::LevelFilter::TRACE);
        let result = with_default(subscriber, thunk);
        let captured = match events.lock() {
            Ok(events) => events.clone(),
            Err(error) => error.into_inner().clone(),
        };
        (result, captured)
    }

    #[test]
    fn maintenance_job_lock_symlink_scan_accepts_canonical_absolute_roots() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let base =
            fs::canonicalize(tempdir.path()).unwrap_or_else(|_| tempdir.path().to_path_buf());
        let lock_path = base.join(".ee").join("maintenance-job.lock");

        let symlink = first_existing_symlink_component(&lock_path)
            .map_err(|error| format!("{}: {}", error.path.display(), error.source))?;

        ensure(
            symlink,
            None,
            "maintenance lock path scan should skip structural root/prefix anchors",
        )
    }

    #[cfg(unix)]
    #[test]
    fn maintenance_job_lock_rejects_symlinked_path_components() -> TestResult {
        use std::os::unix::fs::symlink;

        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let real_ee = tempdir.path().join("real-ee");
        fs::create_dir_all(&real_ee).map_err(|error| error.to_string())?;
        symlink(&real_ee, tempdir.path().join(".ee")).map_err(|error| error.to_string())?;

        let error = match try_acquire_maintenance_job_lock(tempdir.path(), "test-holder") {
            Ok(lock) => return Err(format!("symlinked .ee lock should fail, got {lock:?}")),
            Err(error) => error,
        };
        ensure(
            error.code(),
            "maintenance_job_lock_open_failed",
            "symlinked .ee error code",
        )?;
        ensure(
            error.message().contains("path traverses symbolic link"),
            true,
            "symlinked .ee error message",
        )?;
        ensure(
            real_ee.join("maintenance-job.lock").exists(),
            false,
            "lock must not be written through symlinked .ee",
        )?;

        let safe_workspace = tempdir.path().join("safe-workspace");
        let safe_ee = safe_workspace.join(".ee");
        fs::create_dir_all(&safe_ee).map_err(|error| error.to_string())?;
        let outside_lock = tempdir.path().join("outside-maintenance-job.lock");
        fs::write(&outside_lock, "").map_err(|error| error.to_string())?;
        symlink(&outside_lock, safe_ee.join("maintenance-job.lock"))
            .map_err(|error| error.to_string())?;

        let error = match try_acquire_maintenance_job_lock(&safe_workspace, "test-holder") {
            Ok(lock) => return Err(format!("symlinked lock target should fail, got {lock:?}")),
            Err(error) => error,
        };
        ensure(
            error.code(),
            "maintenance_job_lock_open_failed",
            "symlinked lock error code",
        )?;
        ensure(
            error.message().contains("path traverses symbolic link"),
            true,
            "symlinked lock error message",
        )?;
        ensure(
            fs::read_to_string(&outside_lock).map_err(|error| error.to_string())?,
            String::new(),
            "lock must not write through symlinked target",
        )
    }

    #[cfg(unix)]
    #[test]
    fn maintenance_job_lock_final_open_rejects_symlinked_lock_path() -> TestResult {
        use std::os::unix::fs::symlink;

        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let lock_path = tempdir.path().join("maintenance-job.lock");
        let outside_lock = tempdir.path().join("outside-maintenance-job.lock");
        fs::write(&outside_lock, "outside sentinel").map_err(|error| error.to_string())?;
        symlink(&outside_lock, &lock_path).map_err(|error| error.to_string())?;

        let error = match open_maintenance_job_lock_file(&lock_path) {
            Ok(_) => return Err("final lock open must reject symlinked path".to_owned()),
            Err(error) => error,
        };

        ensure(
            error.kind() != std::io::ErrorKind::NotFound,
            true,
            "final symlink open should fail because the path is a symlink",
        )?;
        ensure(
            fs::read_to_string(&outside_lock).map_err(|error| error.to_string())?,
            "outside sentinel".to_owned(),
            "outside lock target remains unchanged",
        )?;
        ensure(
            fs::symlink_metadata(&lock_path)
                .map_err(|error| error.to_string())?
                .file_type()
                .is_symlink(),
            true,
            "rejected maintenance lock symlink remains for inspection",
        )
    }

    #[cfg(unix)]
    #[test]
    fn maintenance_job_lock_rejects_symlinked_workspace_before_directory_create() -> TestResult {
        use std::os::unix::fs::symlink;

        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let real_workspace = tempdir.path().join("real-workspace");
        fs::create_dir(&real_workspace).map_err(|error| error.to_string())?;
        let linked_workspace = tempdir.path().join("linked-workspace");
        symlink(&real_workspace, &linked_workspace).map_err(|error| error.to_string())?;

        let error = match try_acquire_maintenance_job_lock(&linked_workspace, "test-holder") {
            Ok(lock) => {
                return Err(format!(
                    "symlinked workspace lock should fail before creating .ee, got {lock:?}"
                ));
            }
            Err(error) => error,
        };

        ensure(
            error.code(),
            "maintenance_job_lock_open_failed",
            "symlinked workspace error code",
        )?;
        ensure(
            error.message().contains("path traverses symbolic link"),
            true,
            "symlinked workspace error message",
        )?;
        ensure(
            real_workspace.join(".ee").exists(),
            false,
            "lock acquisition must not create .ee through a symlinked workspace path",
        )
    }

    #[test]
    fn maintenance_job_lock_rejects_non_regular_final_path() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let lock_path = tempdir.path().join(".ee").join("maintenance-job.lock");
        fs::create_dir_all(&lock_path).map_err(|error| error.to_string())?;

        let error = match try_acquire_maintenance_job_lock(tempdir.path(), "test-holder") {
            Ok(lock) => return Err(format!("non-regular lock target should fail, got {lock:?}")),
            Err(error) => error,
        };
        ensure(
            error.code(),
            "maintenance_job_lock_open_failed",
            "non-regular lock error code",
        )?;
        ensure(
            error.message().contains("path is not a regular file"),
            true,
            "non-regular lock error message",
        )?;
        ensure(
            fs::read_dir(&lock_path)
                .map_err(|error| error.to_string())?
                .next()
                .is_none(),
            true,
            "non-regular lock target must not be modified",
        )
    }

    fn open_score_decay_db() -> Result<DbConnection, String> {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                SCORE_WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-score-decay".to_owned(),
                    name: Some("score-decay".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(connection)
    }

    fn insert_score_memory(
        connection: &DbConnection,
        memory_id: &str,
        confidence: f32,
    ) -> Result<(), String> {
        connection
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: format!("score decay fixture {memory_id}"),
                    workflow_id: None,
                    confidence,
                    utility: 0.5,
                    importance: 0.5,
                    provenance_uri: Some("test://score-decay".to_owned()),
                    trust_class: "agent_validated".to_owned(),
                    trust_subclass: None,
                    tags: vec!["decay".to_owned()],
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn insert_consolidation_memory(
        connection: &DbConnection,
        memory_id: &str,
        content: &str,
        confidence: f32,
        utility: f32,
        importance: f32,
    ) -> Result<(), String> {
        connection
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: content.to_owned(),
                    workflow_id: None,
                    confidence,
                    utility,
                    importance,
                    provenance_uri: Some("test://consolidation-pass".to_owned()),
                    trust_class: "agent_validated".to_owned(),
                    trust_subclass: None,
                    tags: vec!["consolidation".to_owned()],
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn set_score_memory_timestamp(
        connection: &DbConnection,
        memory_id: &str,
        timestamp: &str,
    ) -> Result<(), String> {
        connection
            .execute_raw(&format!(
                "UPDATE memories SET created_at = '{timestamp}', updated_at = '{timestamp}' WHERE id = '{memory_id}'"
            ))
            .map_err(|error| error.to_string())
    }

    fn insert_score_feedback(
        connection: &DbConnection,
        event_id: &str,
        memory_id: &str,
        signal: &str,
        weight: f32,
    ) -> Result<(), String> {
        connection
            .insert_feedback_event(
                event_id,
                &CreateFeedbackEventInput {
                    workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                    target_type: "memory".to_owned(),
                    target_id: memory_id.to_owned(),
                    signal: signal.to_owned(),
                    weight,
                    source_type: "outcome_observed".to_owned(),
                    source_id: Some("test-run".to_owned()),
                    reason: Some("score decay fixture".to_owned()),
                    evidence_json: Some(r#"{"redacted":true}"#.to_owned()),
                    session_id: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn insert_score_memory_link(
        connection: &DbConnection,
        link_id: &str,
        src_memory_id: &str,
        dst_memory_id: &str,
    ) -> Result<(), String> {
        insert_score_memory_link_with_direction(
            connection,
            link_id,
            src_memory_id,
            dst_memory_id,
            false,
        )
    }

    fn insert_directed_score_memory_link(
        connection: &DbConnection,
        link_id: &str,
        src_memory_id: &str,
        dst_memory_id: &str,
    ) -> Result<(), String> {
        insert_score_memory_link_with_direction(
            connection,
            link_id,
            src_memory_id,
            dst_memory_id,
            true,
        )
    }

    fn insert_score_memory_link_with_direction(
        connection: &DbConnection,
        link_id: &str,
        src_memory_id: &str,
        dst_memory_id: &str,
        directed: bool,
    ) -> Result<(), String> {
        connection
            .insert_memory_link(
                link_id,
                &CreateMemoryLinkInput {
                    src_memory_id: src_memory_id.to_owned(),
                    dst_memory_id: dst_memory_id.to_owned(),
                    relation: MemoryLinkRelation::Supports,
                    weight: 1.0,
                    confidence: 1.0,
                    directed,
                    evidence_count: 1,
                    last_reinforced_at: None,
                    source: MemoryLinkSource::Agent,
                    created_by: Some("score-decay-test".to_owned()),
                    metadata_json: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn stored_score_memory_link(
        link_id: &str,
        src_memory_id: &str,
        dst_memory_id: &str,
        metadata_json: Option<String>,
    ) -> StoredMemoryLink {
        StoredMemoryLink {
            id: link_id.to_owned(),
            src_memory_id: src_memory_id.to_owned(),
            dst_memory_id: dst_memory_id.to_owned(),
            relation: MemoryLinkRelation::Supports.as_str().to_owned(),
            weight: 1.0,
            confidence: 1.0,
            directed: false,
            evidence_count: 1,
            last_reinforced_at: None,
            source: MemoryLinkSource::Agent.as_str().to_owned(),
            created_at: "2026-05-16T00:00:00Z".to_owned(),
            created_by: Some("score-decay-test".to_owned()),
            metadata_json,
        }
    }

    fn denied_mesh_score_link_metadata() -> String {
        json!({
            "mesh": {
                "workspaceScopeDecision": "deny",
                "materialLane": "graphSignal",
                "cachedMaterialId": "mesh_steward_denied",
                "originWorkspaceId": "wsp_remote_private",
                "originWorkspaceLabel": "/Users/alice/private/repo",
                "producerPeerId": "peer_builder_one",
                "producerPeerLabel": "/Users/alice/private/peer-agent",
                "importDecisionId": "mesh_steward_decision_denied",
                "trustLane": "quarantined",
                "redactionPosture": "metadata_only"
            }
        })
        .to_string()
    }

    #[test]
    fn subsystem_name_is_stable() {
        assert_eq!(subsystem_name(), "steward");
    }

    #[test]
    fn job_type_roundtrip() -> TestResult {
        for job_type in JobType::all() {
            let s = job_type.as_str();
            let parsed: JobType = s.parse().map_err(|e: ParseJobTypeError| e.to_string())?;
            ensure(parsed, *job_type, &format!("roundtrip {s}"))?;
        }
        ensure(
            " Index-Rebuild "
                .parse::<JobType>()
                .map_err(|e: ParseJobTypeError| e.to_string())?,
            JobType::IndexRebuild,
            "trimmed mixed-case hyphenated job type",
        )?;
        ensure(
            "centrality.refresh"
                .parse::<JobType>()
                .map_err(|e: ParseJobTypeError| e.to_string())?,
            JobType::CentralityRefresh,
            "dotted job type alias",
        )?;
        ensure(
            "GraphSnapshotPrune"
                .parse::<JobType>()
                .map_err(|e: ParseJobTypeError| e.to_string())?,
            JobType::GraphSnapshotPrune,
            "camel case job type",
        )?;
        Ok(())
    }

    #[test]
    fn job_type_all_lists_every_variant() -> TestResult {
        // Drop-guard (bd-3vtwl): a JobType variant that has an executor but is
        // missing from `all()` is silently hidden from `ee maintenance status`
        // and the parse-error "expected one of" list. `PrimerRefresh` was
        // dropped this way. The length pin forces a future variant addition to
        // update `all()` rather than silently omit the new job.
        let all = JobType::all();
        ensure(
            all.contains(&JobType::PrimerRefresh),
            true,
            "all() includes PrimerRefresh",
        )?;
        ensure(
            all.contains(&JobType::EvidenceRescreen),
            true,
            "all() includes EvidenceRescreen",
        )?;
        ensure(
            all.contains(&JobType::TeamSteward),
            true,
            "all() includes TeamSteward",
        )?;
        ensure(
            all.contains(&JobType::CassImport),
            true,
            "all() includes CassImport",
        )?;
        ensure(
            all.contains(&JobType::FreshnessSweep),
            true,
            "all() includes FreshnessSweep",
        )?;
        ensure(
            all.contains(&JobType::SpecPack),
            true,
            "all() includes SpecPack",
        )?;
        ensure(
            all.contains(&JobType::JournalRetention),
            true,
            "all() includes JournalRetention",
        )?;
        ensure(
            "journal-retention".parse::<JobType>().ok(),
            Some(JobType::JournalRetention),
            "journal-retention alias parses to JournalRetention",
        )?;
        ensure(all.len(), 26, "all() lists every JobType variant")?;
        Ok(())
    }

    #[test]
    fn job_type_display() {
        assert_eq!(JobType::IndexRebuild.to_string(), "index_rebuild");
        assert_eq!(JobType::DecaySweep.to_string(), "decay_sweep");
        assert_eq!(JobType::TeamSteward.to_string(), "team_steward");
        assert_eq!(
            JobType::GraphSnapshotPrune.to_string(),
            "graph_snapshot_prune"
        );
    }

    #[test]
    fn job_status_roundtrip() -> TestResult {
        for status in [
            JobStatus::Pending,
            JobStatus::Running,
            JobStatus::Completed,
            JobStatus::Failed,
            JobStatus::Cancelled,
            JobStatus::Skipped,
        ] {
            let s = status.as_str();
            let parsed: JobStatus = s.parse().map_err(|e: ParseJobStatusError| e.to_string())?;
            ensure(parsed, status, &format!("roundtrip {s}"))?;
        }
        ensure(
            " Completed "
                .parse::<JobStatus>()
                .map_err(|e: ParseJobStatusError| e.to_string())?,
            JobStatus::Completed,
            "trimmed mixed-case status",
        )?;
        Ok(())
    }

    #[test]
    fn job_status_is_terminal() {
        assert!(!JobStatus::Pending.is_terminal());
        assert!(!JobStatus::Running.is_terminal());
        assert!(JobStatus::Completed.is_terminal());
        assert!(JobStatus::Failed.is_terminal());
        assert!(JobStatus::Cancelled.is_terminal());
        assert!(JobStatus::Skipped.is_terminal());
    }

    #[test]
    fn job_status_is_success() {
        assert!(!JobStatus::Pending.is_success());
        assert!(!JobStatus::Running.is_success());
        assert!(JobStatus::Completed.is_success());
        assert!(!JobStatus::Failed.is_success());
        assert!(!JobStatus::Cancelled.is_success());
        assert!(JobStatus::Skipped.is_success());
    }

    #[test]
    fn job_lifecycle() {
        let mut job = Job::new("job-001", JobType::IndexRebuild, "2026-04-30T12:00:00Z");
        assert_eq!(job.status, JobStatus::Pending);

        job.start("2026-04-30T12:00:01Z");
        assert_eq!(job.status, JobStatus::Running);
        assert!(job.started_at.is_some());

        job.complete("2026-04-30T12:00:05Z", Some(100));
        assert_eq!(job.status, JobStatus::Completed);
        assert!(job.completed_at.is_some());
        assert_eq!(job.items_processed, Some(100));
    }

    #[test]
    fn job_failure() {
        let mut job = Job::new("job-002", JobType::DecaySweep, "2026-04-30T12:00:00Z");
        job.start("2026-04-30T12:00:01Z");
        job.fail("2026-04-30T12:00:02Z", "Database connection lost");

        assert_eq!(job.status, JobStatus::Failed);
        assert_eq!(job.error, Some("Database connection lost".to_owned()));
    }

    #[test]
    fn job_cancellation() {
        let mut job = Job::new("job-003", JobType::HealthCheck, "2026-04-30T12:00:00Z");
        job.cancel("2026-04-30T12:00:01Z");

        assert_eq!(job.status, JobStatus::Cancelled);
        assert!(job.completed_at.is_some());
    }

    #[test]
    fn job_json_has_required_fields() {
        let job = Job::new("job-004", JobType::StorageCompact, "2026-04-30T12:00:00Z")
            .with_priority(JobPriority::High)
            .with_context("manual trigger");
        let json = job.data_json();

        assert_eq!(json["id"], "job-004");
        assert_eq!(json["jobType"], "storage_compact");
        assert_eq!(json["status"], "pending");
        assert_eq!(json["priority"], "high");
        assert_eq!(json["context"], "manual trigger");
    }

    #[test]
    fn ledger_add_and_get() {
        let mut ledger = JobLedger::new();
        let job = Job::new("job-001", JobType::IndexRebuild, "2026-04-30T12:00:00Z");
        ledger.add_job(job);

        assert_eq!(ledger.len(), 1);
        assert!(ledger.get_job("job-001").is_some());
        assert!(ledger.get_job("job-999").is_none());
    }

    #[test]
    fn ledger_list_by_status() {
        let mut ledger = JobLedger::new();

        let mut job1 = Job::new("job-001", JobType::IndexRebuild, "2026-04-30T12:00:00Z");
        job1.start("2026-04-30T12:00:01Z");
        ledger.add_job(job1);

        let job2 = Job::new("job-002", JobType::DecaySweep, "2026-04-30T12:00:00Z");
        ledger.add_job(job2);

        assert_eq!(ledger.list_by_status(JobStatus::Running).len(), 1);
        assert_eq!(ledger.list_by_status(JobStatus::Pending).len(), 1);
        assert_eq!(ledger.list_by_status(JobStatus::Completed).len(), 0);
    }

    #[test]
    fn ledger_pending_by_priority() {
        let mut ledger = JobLedger::new();

        let job1 = Job::new("job-001", JobType::IndexRebuild, "2026-04-30T12:00:00Z")
            .with_priority(JobPriority::Low);
        let job2 = Job::new("job-002", JobType::HealthCheck, "2026-04-30T12:00:01Z")
            .with_priority(JobPriority::Critical);
        let job3 = Job::new("job-003", JobType::DecaySweep, "2026-04-30T12:00:02Z")
            .with_priority(JobPriority::Normal);

        ledger.add_job(job1);
        ledger.add_job(job2);
        ledger.add_job(job3);

        let pending = ledger.pending_by_priority();
        assert_eq!(pending.len(), 3);
        assert_eq!(pending[0].id, "job-002"); // Critical first
        assert_eq!(pending[1].id, "job-003"); // Normal second
        assert_eq!(pending[2].id, "job-001"); // Low last
    }

    #[test]
    fn ledger_statistics() {
        let mut ledger = JobLedger::new();

        let mut job1 = Job::new("job-001", JobType::IndexRebuild, "2026-04-30T12:00:00Z");
        job1.start("2026-04-30T12:00:01Z");
        job1.complete("2026-04-30T12:00:05Z", Some(50));

        let mut job2 = Job::new("job-002", JobType::DecaySweep, "2026-04-30T12:00:00Z");
        job2.start("2026-04-30T12:00:01Z");
        job2.fail("2026-04-30T12:00:02Z", "error");

        let job3 = Job::new("job-003", JobType::HealthCheck, "2026-04-30T12:00:00Z");

        ledger.add_job(job1);
        ledger.add_job(job2);
        ledger.add_job(job3);

        let stats = ledger.statistics();
        assert_eq!(stats.total, 3);
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.failed, 1);
        assert_eq!(stats.pending, 1);
    }

    #[test]
    fn ledger_report_json_has_schema() {
        let ledger = JobLedger::new();
        let json = ledger.report_json();

        assert_eq!(json["schema"], JOB_LEDGER_SCHEMA_V1);
        assert_eq!(json["command"], "steward jobs");
        assert!(json["statistics"].is_object());
        assert!(json["jobs"].is_array());
    }

    #[test]
    fn create_job_generates_id() {
        let mut ledger = JobLedger::new();

        let id1 = create_job(
            &mut ledger,
            JobType::IndexRebuild,
            JobPriority::Normal,
            "2026-04-30T12:00:00Z",
            None,
        );
        let id2 = create_job(
            &mut ledger,
            JobType::DecaySweep,
            JobPriority::High,
            "2026-04-30T12:00:01Z",
            Some("context".to_owned()),
        );

        assert_eq!(id1, "job-000001");
        assert_eq!(id2, "job-000002");
        assert_eq!(ledger.len(), 2);
    }

    #[test]
    fn job_priority_ordering() {
        assert!(JobPriority::Critical > JobPriority::High);
        assert!(JobPriority::High > JobPriority::Normal);
        assert!(JobPriority::Normal > JobPriority::Low);
    }

    // ========================================================================
    // EE-202: Job Budget Model Tests
    // ========================================================================

    #[test]
    fn resource_type_as_str_roundtrip() {
        for rt in ResourceType::all() {
            let s = rt.as_str();
            assert!(!s.is_empty(), "resource type should have a string form");
        }
    }

    #[test]
    fn resource_type_has_unit() {
        assert_eq!(ResourceType::TimeMs.unit(), "ms");
        assert_eq!(ResourceType::Items.unit(), "count");
        assert_eq!(ResourceType::MemoryBytes.unit(), "bytes");
    }

    #[test]
    fn resource_budget_time_limit() {
        let budget = ResourceBudget::time_limit_ms(5000);
        assert_eq!(budget.resource, ResourceType::TimeMs);
        assert_eq!(budget.limit, 5000);
        assert_eq!(budget.on_exceed, BudgetExceedAction::Cancel);
    }

    #[test]
    fn resource_budget_soft_limit() {
        let budget = ResourceBudget::time_soft_limit_ms(5000);
        assert_eq!(budget.on_exceed, BudgetExceedAction::Warn);
    }

    #[test]
    fn resource_consumption_add() {
        let mut c = ResourceConsumption::default();
        c.add(100);
        assert_eq!(c.consumed, 100);
        assert_eq!(c.peak, 100);

        c.add(50);
        assert_eq!(c.consumed, 150);
        assert_eq!(c.peak, 150);
    }

    #[test]
    fn resource_consumption_exceeds() {
        let mut c = ResourceConsumption::default();
        c.add(100);
        assert!(!c.exceeds(100));
        assert!(c.exceeds(99));
    }

    #[test]
    fn resource_consumption_percent() {
        let mut c = ResourceConsumption::default();
        c.add(50);
        assert!((c.percent_of(100) - 50.0).abs() < 0.01);
        assert!((c.percent_of(200) - 25.0).abs() < 0.01);
    }

    #[test]
    fn job_budget_state_record_and_check() {
        let mut state = JobBudgetState::new("job-001", "2026-04-30T12:00:00Z");
        state.add_budget(ResourceBudget::time_limit_ms(1000));
        state.add_budget(ResourceBudget::item_limit(100));

        state.record(ResourceType::TimeMs, 500);
        state.record(ResourceType::Items, 50);

        assert!(!state.should_cancel());

        state.record(ResourceType::TimeMs, 600); // Now at 1100, exceeds 1000

        assert!(state.should_cancel());
        let violations = state.check_budgets();
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].resource, ResourceType::TimeMs);
    }

    #[test]
    fn job_budget_keeps_independent_warning_and_cancellation_constraints() {
        let mut state = create_custom_budget(
            "layered-budget",
            "2026-04-30T12:00:00Z",
            vec![ResourceBudget::time_soft_limit_ms(100)],
        );
        state.add_budget(ResourceBudget::time_limit_ms(200));
        state.record(ResourceType::TimeMs, 150);
        assert_eq!(state.budgets.len(), 2);
        assert!(!state.should_cancel());
        let warnings = state.check_budgets();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].action, BudgetExceedAction::Warn);

        state.record(ResourceType::TimeMs, 51);
        assert!(state.should_cancel());
        assert_eq!(
            state
                .check_budgets()
                .iter()
                .map(|violation| (violation.limit, violation.action))
                .collect::<Vec<_>>(),
            vec![
                (100, BudgetExceedAction::Warn),
                (200, BudgetExceedAction::Cancel)
            ],
        );
    }

    #[test]
    fn job_budget_state_remaining() {
        let mut state = JobBudgetState::new("job-002", "2026-04-30T12:00:00Z");
        state.add_budget(ResourceBudget::item_limit(100));

        assert_eq!(state.remaining(ResourceType::Items), Some(100));

        state.record(ResourceType::Items, 30);
        assert_eq!(state.remaining(ResourceType::Items), Some(70));

        assert!(state.remaining(ResourceType::TimeMs).is_none());
    }

    #[test]
    fn job_budget_summary() {
        let mut state = JobBudgetState::new("job-003", "2026-04-30T12:00:00Z");
        state.add_budget(ResourceBudget::time_limit_ms(1000));
        state.record(ResourceType::TimeMs, 250);

        let summary = state.summary();
        assert_eq!(summary.job_id, "job-003");
        assert_eq!(summary.resources.len(), 1);
        assert_eq!(summary.resources[0].consumed, 250);
        assert_eq!(summary.resources[0].remaining, 750);
        assert!(!summary.has_violations());
    }

    #[test]
    fn job_budget_summary_with_violation() {
        let mut state = JobBudgetState::new("job-004", "2026-04-30T12:00:00Z");
        state.add_budget(ResourceBudget::item_limit(50));
        state.record(ResourceType::Items, 100);

        let summary = state.summary();
        assert!(summary.has_violations());
        assert_eq!(summary.violations.len(), 1);
        assert!(summary.resources[0].exceeded);
    }

    #[test]
    fn job_budget_json_has_schema() {
        let state = JobBudgetState::new("job-005", "2026-04-30T12:00:00Z");
        let json = state.data_json();

        assert_eq!(json["schema"], JOB_BUDGET_SCHEMA_V1);
        assert_eq!(json["jobId"], "job-005");
        assert!(json["resources"].is_array());
    }

    #[test]
    fn default_budgets_for_index_rebuild() {
        let budgets = default_budgets_for_job_type(JobType::IndexRebuild);
        assert!(!budgets.is_empty());

        let time_budget = budgets.iter().find(|b| b.resource == ResourceType::TimeMs);
        assert!(time_budget.is_some());
    }

    #[test]
    fn default_budgets_vary_by_job_type() {
        let rebuild = default_budgets_for_job_type(JobType::IndexRebuild);
        let health = default_budgets_for_job_type(JobType::HealthCheck);

        let rebuild_time = rebuild
            .iter()
            .find(|b| b.resource == ResourceType::TimeMs)
            .map(|b| b.limit);
        let health_time = health
            .iter()
            .find(|b| b.resource == ResourceType::TimeMs)
            .map(|b| b.limit);

        assert_ne!(rebuild_time, health_time);
    }

    #[test]
    fn default_budgets_for_graph_centrality_bound_time_and_links() -> TestResult {
        let budgets = default_budgets_for_job_type(JobType::CentralityRefresh);

        ensure(
            budgets
                .iter()
                .any(|budget| budget.resource == ResourceType::TimeMs && budget.limit == 180_000),
            true,
            "graph centrality time budget",
        )?;
        ensure(
            budgets
                .iter()
                .any(|budget| budget.resource == ResourceType::Items && budget.limit == 100_000),
            true,
            "graph centrality link budget",
        )
    }

    #[test]
    fn default_budgets_for_graph_snapshot_prune_bound_time_and_rows() -> TestResult {
        let budgets = default_budgets_for_job_type(JobType::GraphSnapshotPrune);

        ensure(
            budgets
                .iter()
                .any(|budget| budget.resource == ResourceType::TimeMs && budget.limit == 60_000),
            true,
            "graph snapshot prune time budget",
        )?;
        ensure(
            budgets
                .iter()
                .any(|budget| budget.resource == ResourceType::Items && budget.limit == 10_000),
            true,
            "graph snapshot prune row budget",
        )
    }

    #[test]
    fn create_job_budget_uses_defaults() {
        let state = create_job_budget("job-006", JobType::DecaySweep, "2026-04-30T12:00:00Z");
        assert!(!state.budgets.is_empty());
    }

    #[test]
    fn create_custom_budget_uses_provided() {
        let custom = vec![
            ResourceBudget::time_limit_ms(999),
            ResourceBudget::item_limit(42),
        ];
        let state = create_custom_budget("job-007", "2026-04-30T12:00:00Z", custom);

        assert_eq!(state.budgets.len(), 2);
        assert_eq!(state.budgets[0].limit, 999);
        assert_eq!(state.budgets[1].limit, 42);
    }

    #[test]
    fn budget_human_summary_format() {
        let mut state = JobBudgetState::new("job-008", "2026-04-30T12:00:00Z");
        state.add_budget(ResourceBudget::time_limit_ms(1000));
        state.record(ResourceType::TimeMs, 500);

        let summary = state.summary();
        let human = summary.human_summary();

        assert!(human.contains("job-008"));
        assert!(human.contains("time_ms"));
        assert!(human.contains("500/1000"));
    }

    #[test]
    fn budget_exceed_action_display() {
        assert_eq!(BudgetExceedAction::Cancel.to_string(), "cancel");
        assert_eq!(BudgetExceedAction::Warn.to_string(), "warn");
        assert_eq!(BudgetExceedAction::Throttle.to_string(), "throttle");
        assert_eq!(BudgetExceedAction::Checkpoint.to_string(), "checkpoint");
    }

    #[test]
    fn steward_qos_throttle_shrinks_background_budget_under_foreground_pressure() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = temp.path();
        let workspace_identity = workspace.display().to_string();
        crate::core::qos::publish_qos_lane_record(
            workspace,
            &crate::core::qos::QosLaneRecordInput {
                workspace_identity: &workspace_identity,
                lane: crate::core::qos::QosLane::ForegroundRead,
                command_class: "context",
                process_id: Some(101),
                profile_label: Some("balanced"),
                budget_label: Some("interactive"),
                request_text: Some("foreground query should be hashed"),
                request_hash: None,
                started_at_epoch_ms: 100,
                ttl_ms: 1_000,
                status: crate::core::qos::QosLaneStatus::Active,
            },
        )
        .map_err(|error| error.to_string())?;

        let budget = create_job_budget("job-qos", JobType::IndexCoalesce, "2026-04-30T12:00:00Z");
        let decision = qos_throttle_decision_for_steward_job(
            workspace,
            JobType::IndexCoalesce,
            &budget,
            100,
            crate::core::qos::QosThrottleCheckpoint::BeforeExpensivePhase,
            false,
            500,
        );

        ensure(
            decision.action,
            crate::core::qos::QosBackgroundThrottleAction::ShrinkItemBudget,
            "qos action",
        )?;
        ensure(decision.adjusted_item_budget, Some(50), "adjusted budget")?;
        ensure(decision.foreground_pressure, true, "foreground pressure")
    }

    #[test]
    fn steward_qos_throttle_ignores_stale_foreground_records() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = temp.path();
        let workspace_identity = workspace.display().to_string();
        crate::core::qos::publish_qos_lane_record(
            workspace,
            &crate::core::qos::QosLaneRecordInput {
                workspace_identity: &workspace_identity,
                lane: crate::core::qos::QosLane::ForegroundRead,
                command_class: "context",
                process_id: Some(102),
                profile_label: Some("balanced"),
                budget_label: Some("interactive"),
                request_text: Some("stale foreground query should be hashed"),
                request_hash: None,
                started_at_epoch_ms: 100,
                ttl_ms: 100,
                status: crate::core::qos::QosLaneStatus::Active,
            },
        )
        .map_err(|error| error.to_string())?;

        let budget = create_job_budget("job-qos", JobType::IndexCoalesce, "2026-04-30T12:00:00Z");
        let decision = qos_throttle_decision_for_steward_job(
            workspace,
            JobType::IndexCoalesce,
            &budget,
            100,
            crate::core::qos::QosThrottleCheckpoint::BeforeExpensivePhase,
            false,
            500,
        );

        ensure(
            decision.action,
            crate::core::qos::QosBackgroundThrottleAction::Continue,
            "qos action",
        )?;
        ensure(decision.foreground_pressure, false, "foreground pressure")
    }

    #[test]
    fn steward_qos_detail_is_emitted_only_when_behavior_changes() -> TestResult {
        let changed = crate::core::qos::QosBackgroundThrottleDecision {
            action: crate::core::qos::QosBackgroundThrottleAction::ShrinkItemBudget,
            foreground_pressure: true,
            adjusted_item_budget: Some(25),
            reason: "foreground_pressure_shrink_budget".to_owned(),
        };
        let unchanged = crate::core::qos::QosBackgroundThrottleDecision {
            action: crate::core::qos::QosBackgroundThrottleAction::Continue,
            foreground_pressure: false,
            adjusted_item_budget: None,
            reason: "no_foreground_pressure".to_owned(),
        };

        let changed_details = with_qos_throttle_detail(json!({"schema": "test"}), &changed);
        ensure(
            changed_details["qosThrottle"]["action"].as_str(),
            Some("shrink_item_budget"),
            "changed detail action",
        )?;
        let unchanged_details = with_qos_throttle_detail(json!({"schema": "test"}), &unchanged);
        ensure(
            unchanged_details.get("qosThrottle").is_none(),
            true,
            "unchanged detail omitted",
        )
    }

    // ========================================================================
    // EE-203: Manual Runner Tests
    // ========================================================================

    #[test]
    fn run_outcome_display() {
        assert_eq!(RunOutcome::Success.to_string(), "success");
        assert_eq!(RunOutcome::Failed.to_string(), "failed");
        assert_eq!(RunOutcome::Cancelled.to_string(), "cancelled");
        assert_eq!(RunOutcome::Skipped.to_string(), "skipped");
        assert_eq!(RunOutcome::TimedOut.to_string(), "timed_out");
    }

    #[test]
    fn run_outcome_is_success() {
        assert!(RunOutcome::Success.is_success());
        assert!(RunOutcome::Skipped.is_success());
        assert!(!RunOutcome::Failed.is_success());
        assert!(!RunOutcome::Cancelled.is_success());
        assert!(!RunOutcome::TimedOut.is_success());
    }

    #[test]
    fn runner_options_defaults() {
        let opts = RunnerOptions::new();
        assert!(!opts.dry_run);
        assert!(!opts.verbose);
        assert!(!opts.continue_on_error);
        assert!(opts.time_limit_ms.is_none());
        assert!(opts.item_limit.is_none());
        assert!(opts.workspace_path.is_none());
        assert!(opts.database_path.is_none());
        assert!(opts.workspace_id.is_none());
        assert!(opts.as_of.is_none());
        assert!(opts.actor.is_none());
        assert!(opts.structural_decay);
        assert_eq!(opts.decay_settings, MemoryDecaySettings::default());
    }

    #[test]
    fn runner_options_builder() {
        let decay_settings = MemoryDecaySettings {
            thresholds: MemoryDecayThresholds {
                demote: 0.08,
                forget: 0.02,
            },
            half_lives: MemoryDecayHalfLives {
                procedural_rule: 730.0,
                ..MemoryDecayHalfLives::default()
            },
        };
        let opts = RunnerOptions::new()
            .with_dry_run(true)
            .with_verbose(true)
            .with_time_limit(5000)
            .with_item_limit(100)
            .with_workspace_path("/tmp/ee-runner")
            .with_database_path("/tmp/ee-runner/.ee/ee.db")
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_as_of("2099-01-01T00:00:00Z")
            .with_actor("runner-test")
            .with_structural_decay(false)
            .with_decay_settings(decay_settings);

        assert!(opts.dry_run);
        assert!(opts.verbose);
        assert_eq!(opts.time_limit_ms, Some(5000));
        assert_eq!(opts.item_limit, Some(100));
        assert_eq!(opts.workspace_path, Some(PathBuf::from("/tmp/ee-runner")));
        assert_eq!(
            opts.database_path,
            Some(PathBuf::from("/tmp/ee-runner/.ee/ee.db"))
        );
        assert_eq!(opts.workspace_id, Some(SCORE_WORKSPACE_ID.to_owned()));
        assert_eq!(opts.as_of, Some("2099-01-01T00:00:00Z".to_owned()));
        assert_eq!(opts.actor, Some("runner-test".to_owned()));
        assert!(!opts.structural_decay);
        assert_eq!(opts.decay_settings, decay_settings);
    }

    #[test]
    fn manual_runner_budget_overrides_control_admission_and_reporting() {
        for (options, job_type, resource, limit, consumed) in [
            (
                RunnerOptions::new().with_time_limit(120_000),
                JobType::EvidenceRescreen,
                ResourceType::TimeMs,
                120_000,
                60_001,
            ),
            (
                RunnerOptions::new().with_time_limit(1000),
                JobType::EvidenceRescreen,
                ResourceType::TimeMs,
                1000,
                1000,
            ),
            (
                RunnerOptions::new().with_item_limit(250),
                JobType::CurationReview,
                ResourceType::Items,
                250,
                101,
            ),
            (
                RunnerOptions::new().with_item_limit(2),
                JobType::CurationReview,
                ResourceType::Items,
                2,
                2,
            ),
            (
                RunnerOptions::new().with_time_limit(20_000),
                JobType::HealthCheck,
                ResourceType::TimeMs,
                20_000,
                10_001,
            ),
        ] {
            let runner = ManualRunner::new(options);
            let mut budget = runner
                .create_run_budget("override-budget", job_type, "2026-04-30T12:00:00Z")
                .expect("explicit budget");
            let constraints = budget
                .budgets
                .iter()
                .filter(|constraint| constraint.resource == resource)
                .collect::<Vec<_>>();
            assert_eq!(constraints.len(), 1);
            assert_eq!(constraints[0].limit, limit);
            assert_eq!(constraints[0].on_exceed, BudgetExceedAction::Cancel);
            for default in default_budgets_for_job_type(job_type)
                .into_iter()
                .filter(|default| default.resource != resource)
            {
                assert!(budget.budgets.iter().any(|constraint| {
                    constraint.resource == default.resource
                        && constraint.limit == default.limit
                        && constraint.on_exceed == default.on_exceed
                }));
            }

            // Virtual consumption crosses the old limit in the raised cases;
            // neither an old cancellation nor an old soft warning may survive.
            budget.record(resource, consumed);
            assert!(!budget_cancels_before_mutation(&budget));
            assert_eq!(budget.remaining(resource), Some(limit - consumed));
            let summary = budget.summary();
            assert!(summary.violations.is_empty());
            let resources = summary
                .resources
                .iter()
                .filter(|entry| entry.resource == resource)
                .collect::<Vec<_>>();
            assert_eq!(resources.len(), 1);
            assert_eq!(resources[0].limit, limit);
            assert_eq!(resources[0].consumed, consumed);
            assert_eq!(resources[0].remaining, limit - consumed);
            assert!(!resources[0].exceeded);

            budget.record(resource, limit - consumed + 1);
            assert!(budget_cancels_before_mutation(&budget));
            assert_eq!(budget.remaining(resource), Some(0));
            let violations = budget.check_budgets();
            assert_eq!(violations.len(), 1);
            assert_eq!(violations[0].resource, resource);
            assert_eq!(violations[0].limit, limit);
            assert_eq!(violations[0].action, BudgetExceedAction::Cancel);
        }
    }

    #[test]
    fn manual_runner_budget_preserves_defaults_and_honors_zero_and_combined_overrides() {
        let runner = ManualRunner::new(RunnerOptions::new());
        for job_type in JobType::all() {
            let budget = runner
                .create_run_budget("default-budget", *job_type, "2026-04-30T12:00:00Z")
                .expect("per-job budget");
            let constraints = |budgets: Vec<ResourceBudget>| {
                budgets
                    .into_iter()
                    .map(|budget| (budget.resource, budget.limit, budget.on_exceed))
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                constraints(budget.budgets),
                constraints(default_budgets_for_job_type(*job_type)),
            );
        }
        for (options, resource) in [
            (
                RunnerOptions::new().with_time_limit(0),
                ResourceType::TimeMs,
            ),
            (RunnerOptions::new().with_item_limit(0), ResourceType::Items),
        ] {
            let runner = ManualRunner::new(options);
            let budget = runner
                .create_run_budget(
                    "zero-budget",
                    JobType::EvidenceRescreen,
                    "2026-04-30T12:00:00Z",
                )
                .expect("explicit zero budget");
            assert!(budget_cancels_before_mutation(&budget));
            assert_eq!(budget.remaining(resource), Some(0));
        }

        let runner = ManualRunner::new(
            RunnerOptions::new()
                .with_time_limit(120_000)
                .with_item_limit(250),
        );
        let mut budget = runner
            .create_run_budget(
                "combined-budget",
                JobType::EvidenceRescreen,
                "2026-04-30T12:00:00Z",
            )
            .expect("combined budget");
        assert_eq!(budget.budgets.len(), 2);
        budget.record(ResourceType::TimeMs, 60_001);
        budget.record(ResourceType::Items, 200);
        assert!(!budget_cancels_before_mutation(&budget));
        assert_eq!(budget.remaining(ResourceType::TimeMs), Some(59_999));
        assert_eq!(budget.remaining(ResourceType::Items), Some(50));
        budget.record(ResourceType::Items, 51);
        assert!(budget_cancels_before_mutation(&budget));
    }

    #[test]
    fn elapsed_job_accounting_fills_unrecorded_time_without_double_charging() {
        let mut budget = JobBudgetState::new("elapsed-budget", "2026-04-30T12:00:00Z");
        budget.add_budget(ResourceBudget::time_limit_ms(10));
        budget.record(ResourceType::TimeMs, 4);
        budget.record(ResourceType::Items, 7);
        budget.record_elapsed(Duration::from_millis(9));
        assert_eq!(budget.remaining(ResourceType::TimeMs), Some(1));
        assert!(budget.summary().violations.is_empty());
        budget.record_elapsed(Duration::from_millis(11));
        assert_eq!(budget.summary().violations.len(), 1);
        assert_eq!(budget.summary().violations[0].consumed, 11);
        // Keep explicit/virtual consumption if a handler already recorded more
        // than the enclosing clock observed; completion can never erase usage.
        budget.record_elapsed(Duration::from_millis(2));
        assert_eq!(budget.summary().violations[0].consumed, 11);
        assert_eq!(budget.consumption[&ResourceType::Items].consumed, 7);
    }

    #[test]
    fn configured_job_budget_changes_admission_and_explicit_limit_wins() -> TestResult {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir_all(directory.path().join(".ee")).map_err(|error| error.to_string())?;
        let config = directory.path().join(".ee/config.toml");
        for limit in [1_u64, 1000] {
            std::fs::write(&config, format!("[runtime]\njob_budget_ms = {limit}\n"))
                .map_err(|error| error.to_string())?;
            let mut runner =
                ManualRunner::new(RunnerOptions::new().with_workspace_path(directory.path()));
            let mut budget = runner
                .create_run_budget(
                    "configured-budget",
                    JobType::HealthCheck,
                    "2026-04-30T12:00:00Z",
                )
                .map_err(|error| error.to_string())?;
            budget.record(ResourceType::TimeMs, 2);
            assert_eq!(budget_cancels_before_mutation(&budget), limit == 1);
            let time_limits = budget
                .budgets
                .iter()
                .filter(|constraint| constraint.resource == ResourceType::TimeMs)
                .collect::<Vec<_>>();
            assert_eq!(time_limits.len(), 1);
            assert_eq!(time_limits[0].limit, limit);
            let (outcome, _, _, _) = runner.execute_health_check(&mut budget);
            assert_eq!(
                outcome,
                if limit == 1 {
                    RunOutcome::TimedOut
                } else {
                    RunOutcome::Success
                },
            );
        }
        std::fs::write(&config, "[runtime]\njob_budget_ms = 1\n")
            .map_err(|error| error.to_string())?;
        let mut configured =
            ManualRunner::new(RunnerOptions::new().with_workspace_path(directory.path()));
        for job_type in [
            JobType::HealthCheck,
            JobType::IntegrityCheck,
            JobType::BackupExport,
        ] {
            let mut budget = configured
                .create_run_budget("configured-handler", job_type, "2026-04-30T12:00:00Z")
                .map_err(|error| error.to_string())?;
            budget.record(ResourceType::TimeMs, 2);
            let (outcome, items, _, details) = configured.execute_job_work(job_type, &mut budget);
            assert_eq!(outcome, RunOutcome::TimedOut, "{}", job_type.as_str());
            assert_eq!(items, Some(0));
            assert_eq!(
                details.as_ref().map(|value| &value["durableMutation"]),
                Some(&json!(false))
            );
        }
        let runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(directory.path())
                .with_time_limit(1000),
        );
        let mut budget = runner
            .create_run_budget(
                "explicit-budget",
                JobType::HealthCheck,
                "2026-04-30T12:00:00Z",
            )
            .map_err(|error| error.to_string())?;
        budget.record(ResourceType::TimeMs, 2);
        assert!(!budget_cancels_before_mutation(&budget));
        assert_eq!(budget.remaining(ResourceType::TimeMs), Some(998));
        Ok(())
    }

    #[test]
    fn invalid_configured_job_budget_fails_before_job_work() -> TestResult {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir_all(directory.path().join(".ee")).map_err(|error| error.to_string())?;
        std::fs::write(
            directory.path().join(".ee/config.toml"),
            "[runtime]\njob_budget_ms = 0\n",
        )
        .map_err(|error| error.to_string())?;
        let mut runner =
            ManualRunner::new(RunnerOptions::new().with_workspace_path(directory.path()));
        let result = runner.run_job_type(JobType::HealthCheck, None);
        assert_eq!(result.outcome, RunOutcome::Failed);
        assert_eq!(result.items_processed, Some(0));
        assert!(
            result
                .error
                .as_deref()
                .is_some_and(|message| message.contains("runtime.job_budget_ms"))
        );
        assert!(!directory.path().join(".ee/ee.db").exists());
        Ok(())
    }

    #[test]
    fn decay_sweep_empty_workspace_path_is_successful_noop() -> TestResult {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = tempdir.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or_else(|| "database parent missing".to_owned())?,
        )
        .map_err(|error| error.to_string())?;
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        drop(connection);

        let options = RunnerOptions::new()
            .with_workspace_path(tempdir.path())
            .with_database_path(&database_path)
            .with_dry_run(true);
        let mut runner = ManualRunner::new(options);
        let result = runner.run_job_type(JobType::DecaySweep, None);

        ensure(result.outcome, RunOutcome::Success, "outcome")?;
        ensure(result.items_processed, Some(0), "items processed")?;
        ensure(result.error, None, "error")?;
        ensure(
            result
                .details
                .as_ref()
                .and_then(|details| details["schema"].as_str())
                .unwrap_or_default(),
            SCORE_DECAY_JOB_SCHEMA_V1,
            "details schema",
        )
    }

    // ========================================================================
    // EE-206: Score Decay Job Tests
    // ========================================================================

    #[derive(Clone)]
    struct PreparedScoreDecayTest {
        memory: StoredMemory,
        feedback: Vec<StoredFeedbackEvent>,
        last_accessed_at: Option<DateTime<Utc>>,
        structural_generation: Option<u64>,
        change: ScoreDecayMemoryChange,
    }

    impl PreparedScoreDecayTest {
        fn new(connection: &DbConnection, options: &ScoreDecayJobOptions) -> Result<Self, String> {
            let structural_generation = score_decay_structural_generation(connection, options)
                .map_err(|error| error.to_string())?;
            let memory = connection
                .get_memory(SCORE_MEMORY_A)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "missing decay target".to_owned())?;
            let feedback = connection
                .list_feedback_events_for_target("memory", SCORE_MEMORY_A)
                .map_err(|error| error.to_string())?
                .into_iter()
                .filter(|event| event.applied_at.is_none())
                .collect();
            let last_accessed_at = latest_memory_access_timestamps(connection, SCORE_WORKSPACE_ID)?
                .get(SCORE_MEMORY_A)
                .copied();
            let mut preview = options.clone();
            preview.dry_run = true;
            let change = run_score_decay_job(connection, &preview)?
                .changes
                .into_iter()
                .find(|change| change.memory_id == SCORE_MEMORY_A)
                .ok_or_else(|| "fixture must produce a decay proposal".to_owned())?;
            Ok(Self {
                memory,
                feedback,
                last_accessed_at,
                structural_generation,
                change,
            })
        }

        fn apply(
            self,
            connection: &DbConnection,
            options: &ScoreDecayJobOptions,
        ) -> Result<Option<(ScoreDecayMemoryChange, Option<u64>)>, String> {
            apply_score_decay_change(
                connection,
                &ScoreDecayMemorySnapshot {
                    memory: &self.memory,
                    feedback_events: &self.feedback,
                    last_accessed_at: self.last_accessed_at,
                    structural_generation: self.structural_generation,
                },
                self.change,
                options,
                options.as_of.as_deref().ok_or("fixture needs as_of")?,
            )
        }
    }

    fn score_decay_durable_state(
        connection: &DbConnection,
    ) -> Result<BTreeMap<String, BTreeMap<i64, String>>, String> {
        [
            "memories",
            "feedback_events",
            "audit_log",
            "search_index_jobs",
            "workspace_generations",
            "memory_links",
        ]
        .into_iter()
        .map(|table| {
            connection
                .table_row_digests_by_rowid(table)
                .map(|digest| (table.to_owned(), digest))
                .map_err(|error| error.to_string())
        })
        .collect()
    }

    #[test]
    fn score_decay_skips_new_learning_promotions_and_changed_feedback() -> TestResult {
        const EVENT: &str = "fb_00000000000000000000009910";
        for interleave in [
            "posterior",
            "promotion",
            "superseded",
            "feedback_applied",
            "feedback_added",
            "feedback_reweighted",
        ] {
            let connection = open_score_decay_db()?;
            insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
            if interleave == "promotion" {
                connection
                    .execute_raw(&format!(
                        "UPDATE memories SET level = 'semantic' WHERE id = '{SCORE_MEMORY_A}'"
                    ))
                    .map_err(|error| error.to_string())?;
            }
            set_score_memory_timestamp(&connection, SCORE_MEMORY_A, "2026-01-01T00:00:00Z")?;
            insert_score_feedback(&connection, EVENT, SCORE_MEMORY_A, "harmful", 1.0)?;
            let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
            options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
            options.include_decay_actions = true;
            // Exercise the row/feedback fences independently of the topology
            // generation, including applied_at-only feedback changes.
            options.structural_decay = false;
            let plan = PreparedScoreDecayTest::new(&connection, &options)?;
            assert_eq!(plan.change.decay_action, MemoryDecayAction::Tombstone);
            match interleave {
                "posterior" => {
                    assert!(
                        connection
                            .with_transaction(|| connection.update_memory_learning_posterior(
                                SCORE_MEMORY_A,
                                7.0,
                                1.0,
                            ))
                            .map_err(|error| error.to_string())?
                    );
                }
                "promotion" => {
                    assert!(
                        connection
                            .apply_memory_level_transition_audited(
                                SCORE_MEMORY_A,
                                &crate::db::ApplyMemoryLevelTransitionInput {
                                    workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                                    expected_level: Some("semantic".to_owned()),
                                    level: "procedural".to_owned(),
                                    updated_at: "2099-01-01T00:00:00Z".to_owned(),
                                    actor: Some("decay-race-test".to_owned()),
                                    reason: "new evidence promotes this memory".to_owned(),
                                    automatic: false,
                                    event: "memory.promoted".to_owned(),
                                    evidence_refs: Vec::new(),
                                    source_action: None,
                                },
                            )
                            .map_err(|error| error.to_string())?
                            .is_some()
                    );
                }
                "feedback_applied" => {
                    let generation = connection
                        .get_workspace_generation(SCORE_WORKSPACE_ID)
                        .map_err(|error| error.to_string())?;
                    assert!(
                        connection
                            .apply_feedback_event(EVENT)
                            .map_err(|error| error.to_string())?
                    );
                    assert_eq!(
                        connection
                            .get_workspace_generation(SCORE_WORKSPACE_ID)
                            .map_err(|error| error.to_string())?,
                        generation,
                        "feedback markers are not covered by the memory generation"
                    );
                }
                "superseded" => {
                    connection
                        .execute_raw(&format!(
                            "UPDATE memories SET superseded_at = '2099-01-01T00:00:00Z' WHERE id = '{SCORE_MEMORY_A}'"
                        ))
                        .map_err(|error| error.to_string())?;
                    assert_eq!(
                        connection
                            .get_memory(SCORE_MEMORY_A)
                            .map_err(|error| error.to_string())?
                            .as_ref(),
                        Some(&plan.memory),
                        "supersession is outside StoredMemory's projection"
                    );
                }
                "feedback_added" => insert_score_feedback(
                    &connection,
                    "fb_00000000000000000000009911",
                    SCORE_MEMORY_A,
                    "helpful",
                    1.0,
                )?,
                "feedback_reweighted" => connection
                    .execute_raw(&format!(
                        "UPDATE feedback_events SET weight = 0.0 WHERE id = '{EVENT}'"
                    ))
                    .map_err(|error| error.to_string())?,
                _ => unreachable!(),
            }
            let before = score_decay_durable_state(&connection)?;
            assert!(plan.apply(&connection, &options)?.is_none(), "{interleave}");
            assert_eq!(
                score_decay_durable_state(&connection)?,
                before,
                "{interleave}"
            );
        }
        Ok(())
    }

    #[test]
    fn score_decay_skips_recent_access_and_changed_graph_topology() -> TestResult {
        for action in [
            audit_actions::SEARCH_RETURNED_MEM,
            audit_actions::PACK_INCLUDED_MEM,
            audit_actions::MEMORY_SHOW,
            audit_actions::WHY_INSPECTED,
            "topology",
        ] {
            let connection = open_score_decay_db()?;
            insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
            insert_score_memory(&connection, SCORE_MEMORY_B, 0.8)?;
            set_score_memory_timestamp(&connection, SCORE_MEMORY_A, "2026-01-01T00:00:00Z")?;
            let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
            options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
            options.include_decay_actions = true;
            let plan = PreparedScoreDecayTest::new(&connection, &options)?;
            if action == "topology" {
                insert_score_memory_link(
                    &connection,
                    "link_00000000000000000000009921",
                    SCORE_MEMORY_A,
                    SCORE_MEMORY_B,
                )?;
                assert_ne!(
                    score_decay_structural_generation(&connection, &options)
                        .map_err(|error| error.to_string())?,
                    plan.structural_generation
                );
            } else {
                connection
                    .insert_audit(
                        "audit_00000000000000000000009922",
                        &CreateAuditInput {
                            workspace_id: Some(SCORE_WORKSPACE_ID.to_owned()),
                            actor: Some("decay-access-test".to_owned()),
                            action: action.to_owned(),
                            target_type: Some("memory".to_owned()),
                            target_id: Some(SCORE_MEMORY_A.to_owned()),
                            details: None,
                        },
                    )
                    .map_err(|error| error.to_string())?;
            }
            assert_eq!(
                connection
                    .get_memory(SCORE_MEMORY_A)
                    .map_err(|error| error.to_string())?
                    .as_ref(),
                Some(&plan.memory),
                "{action} must exercise evidence outside the memory row"
            );
            let before = score_decay_durable_state(&connection)?;
            assert!(plan.apply(&connection, &options)?.is_none(), "{action}");
            assert_eq!(score_decay_durable_state(&connection)?, before, "{action}");
        }
        Ok(())
    }

    #[test]
    fn score_decay_rolls_back_score_feedback_and_jobs_when_lifecycle_fails() -> TestResult {
        for (as_of, expected_action, rejected_audit) in [
            (
                "2030-01-01T00:00:00Z",
                MemoryDecayAction::Demote,
                audit_actions::MEMORY_DECAY_DEMOTE,
            ),
            (
                "2099-01-01T00:00:00Z",
                MemoryDecayAction::Tombstone,
                audit_actions::MEMORY_DECAY_TOMBSTONE,
            ),
        ] {
            let connection = open_score_decay_db()?;
            insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
            set_score_memory_timestamp(&connection, SCORE_MEMORY_A, "2026-01-01T00:00:00Z")?;
            insert_score_feedback(
                &connection,
                "fb_00000000000000000000009930",
                SCORE_MEMORY_A,
                "harmful",
                1.0,
            )?;
            let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
            options.as_of = Some(as_of.to_owned());
            options.include_decay_actions = true;
            options.structural_decay = false;
            let mut preview = options.clone();
            preview.dry_run = true;
            let planned = run_score_decay_job(&connection, &preview)?;
            assert!(planned.changes[0].confidence_changed(options.min_delta));
            assert_eq!(planned.changes[0].decay_action, expected_action);
            connection
                .execute_raw(&format!(
                    "CREATE TRIGGER reject_decay_lifecycle BEFORE INSERT ON audit_log \
                 WHEN NEW.action = '{rejected_audit}' BEGIN \
                 SELECT RAISE(ABORT, 'injected decay lifecycle audit failure'); END"
                ))
                .map_err(|error| error.to_string())?;
            let before = score_decay_durable_state(&connection)?;
            let error =
                run_score_decay_job(&connection, &options).expect_err("lifecycle audit must fail");
            assert!(
                error.contains("injected decay lifecycle audit failure"),
                "{error}"
            );
            assert_eq!(
                score_decay_durable_state(&connection)?,
                before,
                "{expected_action:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn score_decay_commits_coherent_structural_plans_and_rejects_replay() -> TestResult {
        let connection = open_score_decay_db()?;
        for id in [SCORE_MEMORY_A, SCORE_MEMORY_B] {
            insert_score_memory(&connection, id, 0.8)?;
            set_score_memory_timestamp(&connection, id, "2026-01-01T00:00:00Z")?;
        }
        insert_score_feedback(
            &connection,
            "fb_00000000000000000000009940",
            SCORE_MEMORY_A,
            "harmful",
            1.0,
        )?;
        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2030-01-01T00:00:00Z".to_owned());
        options.include_decay_actions = true;
        let old_plan = PreparedScoreDecayTest::new(&connection, &options)?;
        let applied = run_score_decay_job(&connection, &options)?;
        assert_eq!(
            applied.applied_count, 2,
            "the sweep must not invalidate its own later plans"
        );
        assert_eq!(applied.demoted_count, 2);
        assert!(
            applied
                .changes
                .iter()
                .all(|change| change.audit_id.is_some() && change.lifecycle_audit_id.is_some())
        );
        let before_replay = score_decay_durable_state(&connection)?;
        assert!(old_plan.apply(&connection, &options)?.is_none());
        assert_eq!(score_decay_durable_state(&connection)?, before_replay);
        Ok(())
    }

    #[test]
    fn score_decay_defers_remaining_structural_plans_after_own_tombstone() -> TestResult {
        const MEMORY_C: &str = "mem_00000000000000000000009903";
        const AUTO_LINK: &str = "link_00000000000000000000009961";
        let connection = open_score_decay_db()?;
        for id in [SCORE_MEMORY_A, SCORE_MEMORY_B, MEMORY_C] {
            insert_score_memory(&connection, id, 0.8)?;
            set_score_memory_timestamp(&connection, id, "2026-01-01T00:00:00Z")?;
        }
        insert_score_memory_link(&connection, AUTO_LINK, SCORE_MEMORY_A, SCORE_MEMORY_B)?;
        connection
            .execute_raw(&format!(
                "UPDATE memory_links SET source = 'auto' WHERE id = '{AUTO_LINK}'"
            ))
            .map_err(|error| error.to_string())?;
        insert_score_memory_link(
            &connection,
            "link_00000000000000000000009962",
            SCORE_MEMORY_B,
            MEMORY_C,
        )?;
        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2030-01-01T00:00:00Z".to_owned());
        options.include_decay_actions = true;
        let mut preview = options.clone();
        preview.dry_run = true;
        let initial_plan = run_score_decay_job(&connection, &preview)?;
        assert_eq!(initial_plan.changes[0].memory_id, SCORE_MEMORY_A);
        assert_eq!(
            initial_plan.changes[0].decay_action,
            MemoryDecayAction::Tombstone
        );
        let bridge = initial_plan
            .changes
            .iter()
            .find(|change| change.memory_id == SCORE_MEMORY_B)
            .ok_or_else(|| "bridge proposal missing".to_owned())?;
        assert_eq!(bridge.decay_action, MemoryDecayAction::Preserve);
        assert!(
            bridge
                .structural_adjustment
                .as_ref()
                .is_some_and(|adjustment| adjustment.is_articulation_point)
        );
        let before_b = connection
            .get_memory(SCORE_MEMORY_B)
            .map_err(|error| error.to_string())?;
        let before_c = connection
            .get_memory(MEMORY_C)
            .map_err(|error| error.to_string())?;

        let first = run_score_decay_job(&connection, &options)?;
        assert_eq!(first.scanned_count, 3);
        assert_eq!(first.applied_count, 1);
        assert_eq!(first.tombstoned_count, 1);
        assert_eq!(first.skipped_count, 2);
        assert_eq!(first.changes[0].memory_id, SCORE_MEMORY_A);
        assert_eq!(
            connection
                .get_memory(SCORE_MEMORY_B)
                .map_err(|error| error.to_string())?,
            before_b
        );
        assert_eq!(
            connection
                .get_memory(MEMORY_C)
                .map_err(|error| error.to_string())?,
            before_c
        );
        assert!(
            connection
                .list_all_memory_links(None)
                .map_err(|error| error.to_string())?
                .iter()
                .all(|link| link.id != AUTO_LINK),
            "the committed tombstone must remove its derived graph edge"
        );

        let second = run_score_decay_job(&connection, &options)?;
        assert_eq!(second.scanned_count, 2);
        assert_eq!(second.applied_count, 2);
        assert_eq!(second.demoted_count, 2);
        assert_eq!(second.skipped_count, 0);
        let reevaluated = second
            .changes
            .iter()
            .find(|change| change.memory_id == SCORE_MEMORY_B)
            .ok_or_else(|| "reevaluated bridge missing".to_owned())?;
        assert_eq!(reevaluated.decay_action, MemoryDecayAction::Demote);
        assert!(
            reevaluated
                .structural_adjustment
                .as_ref()
                .is_some_and(|adjustment| !adjustment.is_articulation_point)
        );
        Ok(())
    }

    #[test]
    fn score_decay_cancellation_after_planning_keeps_every_durable_row() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID)
            .with_cancellation_flag(Arc::clone(&cancelled));
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        let plan = PreparedScoreDecayTest::new(&connection, &options)?;
        let before = score_decay_durable_state(&connection)?;
        cancelled.store(true, Ordering::SeqCst);
        let error = plan
            .apply(&connection, &options)
            .expect_err("cancelled decay must stop");
        assert!(score_decay_was_cancelled(&error), "{error}");
        assert_eq!(score_decay_durable_state(&connection)?, before);
        Ok(())
    }

    #[test]
    fn score_decay_score_helper_rejects_invalid_feedback_and_preserves_noops() -> TestResult {
        const EVENT: &str = "fb_00000000000000000000009950";
        for invalid in ["missing", "already_applied", "other_target", "duplicate"] {
            let connection = open_score_decay_db()?;
            insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
            insert_score_memory(&connection, SCORE_MEMORY_B, 0.8)?;
            if invalid != "missing" {
                let target = if invalid == "other_target" {
                    SCORE_MEMORY_B
                } else {
                    SCORE_MEMORY_A
                };
                insert_score_feedback(&connection, EVENT, target, "harmful", 1.0)?;
            }
            if invalid == "already_applied" {
                assert!(
                    connection
                        .apply_feedback_event(EVENT)
                        .map_err(|error| error.to_string())?
                );
            }
            let mut input = ApplyMemoryScoreUpdateInput {
                workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                confidence: 0.8,
                utility: 0.5,
                importance: 0.5,
                updated_at: "2099-01-01T00:00:00Z".to_owned(),
                actor: Some("decay-feedback-test".to_owned()),
                details: "{}".to_owned(),
                feedback_event_ids: vec![EVENT.to_owned()],
            };
            if invalid == "duplicate" {
                input.feedback_event_ids.push(EVENT.to_owned());
            }
            let before = score_decay_durable_state(&connection)?;
            assert!(
                connection
                    .apply_memory_score_update_audited(SCORE_MEMORY_A, &input)
                    .map_err(|error| error.to_string())?
                    .is_none(),
                "unchanged scores must not consume {invalid} feedback"
            );
            assert_eq!(score_decay_durable_state(&connection)?, before, "{invalid}");
            input.confidence = 0.4;
            let error = connection
                .apply_memory_score_update_audited(SCORE_MEMORY_A, &input)
                .expect_err("invalid feedback must reject the entire score update");
            assert!(
                error.to_string().contains("Score decay feedback"),
                "{error}"
            );
            assert_eq!(score_decay_durable_state(&connection)?, before, "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn score_decay_job_dry_run_does_not_mutate_memory_or_feedback() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        insert_score_feedback(
            &connection,
            "fb_decaydry000000000000000001",
            SCORE_MEMORY_A,
            "harmful",
            1.0,
        )?;
        insert_score_feedback(
            &connection,
            "fb_decaydry000000000000000002",
            SCORE_MEMORY_A,
            "harmful",
            1.0,
        )?;

        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        options.dry_run = true;
        let report = run_score_decay_job(&connection, &options)?;

        ensure(report.schema, SCORE_DECAY_JOB_SCHEMA_V1, "schema")?;
        ensure(report.dry_run, true, "dry run flag")?;
        ensure(report.durable_mutation, false, "dry run mutation flag")?;
        ensure(report.scanned_count, 1, "scanned count")?;
        ensure(report.changed_count, 1, "changed count")?;
        ensure(report.applied_count, 0, "applied count")?;
        ensure(report.changes[0].applied, false, "change not applied")?;
        ensure(
            report.changes[0].new_confidence < report.changes[0].old_confidence,
            true,
            "dry run reports decrease",
        )?;

        let memory = connection
            .get_memory(SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "memory missing".to_owned())?;
        ensure((memory.confidence - 0.8).abs() < 0.0001, true, "unchanged")?;
        let events = connection
            .list_feedback_events_for_target("memory", SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?;
        ensure(
            events.iter().all(|event| event.applied_at.is_none()),
            true,
            "feedback remains unapplied",
        )
    }

    #[test]
    fn score_decay_job_applies_negative_feedback_and_is_idempotent() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        insert_score_feedback(
            &connection,
            "fb_decayapply0000000000000001",
            SCORE_MEMORY_A,
            "harmful",
            1.0,
        )?;
        insert_score_feedback(
            &connection,
            "fb_decayapply0000000000000002",
            SCORE_MEMORY_A,
            "harmful",
            1.0,
        )?;

        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        options.actor = Some("score-decay-test".to_owned());
        let first = run_score_decay_job(&connection, &options)?;

        ensure(first.changed_count, 1, "first changed")?;
        ensure(first.applied_count, 1, "first applied")?;
        ensure(first.durable_mutation, true, "durable mutation")?;
        ensure(first.changes[0].audit_id.is_some(), true, "audit id")?;

        let memory = connection
            .get_memory(SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "memory missing".to_owned())?;
        ensure(
            memory.confidence < 0.8,
            true,
            "confidence decreased after job",
        )?;
        ensure(
            memory.provenance_verification_status,
            "unverified".to_owned(),
            "score update invalidates provenance verification",
        )?;
        let audit = connection
            .list_audit_by_target("memory", SCORE_MEMORY_A, None)
            .map_err(|error| error.to_string())?;
        ensure(audit.len(), 1, "audit count")?;
        ensure(
            audit[0].action.as_str(),
            audit_actions::MEMORY_SCORE_DECAY,
            "audit action",
        )?;
        let events = connection
            .list_feedback_events_for_target("memory", SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?;
        ensure(
            events.iter().all(|event| event.applied_at.is_some()),
            true,
            "feedback marked applied",
        )?;

        let second = run_score_decay_job(&connection, &options)?;
        ensure(second.changed_count, 0, "second changed count")?;
        ensure(second.applied_count, 0, "second applied count")
    }

    #[test]
    fn score_decay_job_include_decay_dry_run_reports_demote_without_mutation() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        set_score_memory_timestamp(&connection, SCORE_MEMORY_A, "2026-01-01T00:00:00Z")?;

        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2030-01-01T00:00:00Z".to_owned());
        options.include_decay_actions = true;
        options.dry_run = true;
        let report = run_score_decay_job(&connection, &options)?;

        ensure(report.changed_count, 1, "changed count")?;
        ensure(report.demoted_count, 1, "planned demotion count")?;
        ensure(report.tombstoned_count, 0, "planned tombstone count")?;
        ensure(
            report.changes[0].decay_action,
            MemoryDecayAction::Demote,
            "decay action",
        )?;
        ensure(
            report.changes[0].new_level.as_str(),
            "semantic",
            "demoted level",
        )?;
        let memory = connection
            .get_memory(SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "memory missing".to_owned())?;
        ensure(memory.level.as_str(), "procedural", "dry run keeps level")?;
        let audits = connection
            .list_audit_by_target("memory", SCORE_MEMORY_A, None)
            .map_err(|error| error.to_string())?;
        ensure(audits.is_empty(), true, "dry run writes no audit rows")
    }

    #[test]
    fn score_decay_structural_decay_protects_articulation_memory() -> TestResult {
        const SCORE_MEMORY_C: &str = "mem_scoredecay0000000000000003";
        const SCORE_MEMORY_D: &str = "mem_scoredecay0000000000000004";
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        insert_score_memory(&connection, SCORE_MEMORY_B, 0.8)?;
        insert_score_memory(&connection, SCORE_MEMORY_C, 0.8)?;
        insert_score_memory(&connection, SCORE_MEMORY_D, 0.8)?;
        for memory_id in [
            SCORE_MEMORY_A,
            SCORE_MEMORY_B,
            SCORE_MEMORY_C,
            SCORE_MEMORY_D,
        ] {
            set_score_memory_timestamp(&connection, memory_id, "2026-01-01T00:00:00Z")?;
        }
        insert_score_memory_link(
            &connection,
            "link_00000000000000000000000051",
            SCORE_MEMORY_A,
            SCORE_MEMORY_B,
        )?;
        insert_score_memory_link(
            &connection,
            "link_00000000000000000000000052",
            SCORE_MEMORY_B,
            SCORE_MEMORY_C,
        )?;
        insert_score_memory_link(
            &connection,
            "link_00000000000000000000000053",
            SCORE_MEMORY_A,
            SCORE_MEMORY_C,
        )?;
        insert_score_memory_link(
            &connection,
            "link_00000000000000000000000054",
            SCORE_MEMORY_A,
            SCORE_MEMORY_D,
        )?;

        let mut legacy = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        legacy.as_of = Some("2029-01-01T00:00:00Z".to_owned());
        legacy.include_decay_actions = true;
        legacy.structural_decay = false;
        legacy.dry_run = true;
        let legacy_report = run_score_decay_job(&connection, &legacy)?;

        let mut structural = legacy.clone();
        structural.structural_decay = true;
        let structural_report = run_score_decay_job(&connection, &structural)?;

        let legacy_bridge = legacy_report
            .changes
            .iter()
            .find(|change| change.memory_id == SCORE_MEMORY_A)
            .ok_or_else(|| "legacy bridge change missing".to_owned())?;
        let structural_bridge = structural_report
            .changes
            .iter()
            .find(|change| change.memory_id == SCORE_MEMORY_A)
            .ok_or_else(|| "structural bridge change missing".to_owned())?;

        ensure(
            legacy_bridge.decay_action,
            MemoryDecayAction::Demote,
            "legacy bridge demotes",
        )?;
        ensure(
            structural_bridge.decay_action,
            MemoryDecayAction::Preserve,
            "structural bridge preserves",
        )?;
        let adjustment = structural_bridge
            .structural_adjustment
            .as_ref()
            .ok_or_else(|| "structural adjustment missing".to_owned())?;
        ensure(
            adjustment.is_articulation_point,
            true,
            "bridge articulation",
        )?;
        ensure(
            adjustment.structural_multiplier < 1.0,
            true,
            "bridge multiplier protects",
        )?;
        ensure(
            structural_report.data_json()["decay"]["structuralAdjustments"].is_array(),
            true,
            "structural adjustments json",
        )
    }

    #[test]
    fn score_decay_item_limit_keeps_full_topology_and_reuses_one_analysis() -> TestResult {
        const MEMORY_C: &str = "mem_00000000000000000000009903";
        const MEMORY_D: &str = "mem_00000000000000000000009904";
        let connection = open_score_decay_db()?;
        for id in [SCORE_MEMORY_A, SCORE_MEMORY_B, MEMORY_C, MEMORY_D] {
            insert_score_memory(&connection, id, 0.8)?;
            set_score_memory_timestamp(&connection, id, "2026-01-01T00:00:00Z")?;
        }
        for (index, (source, target)) in [
            (SCORE_MEMORY_A, SCORE_MEMORY_B),
            (SCORE_MEMORY_B, MEMORY_C),
            (MEMORY_C, SCORE_MEMORY_A),
            (SCORE_MEMORY_A, MEMORY_D),
        ]
        .into_iter()
        .enumerate()
        {
            insert_score_memory_link(
                &connection,
                &format!("link_{:026}", index + 1),
                source,
                target,
            )?;
        }
        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2029-01-01T00:00:00Z".to_owned());
        options.include_decay_actions = true;
        options.dry_run = true;
        let builds = std::cell::Cell::new(0);
        let complete = run_score_decay_job_with_structural_index(&connection, &options, |graph| {
            builds.set(builds.get() + 1);
            crate::graph::decay::try_compute_structural_decay_index(graph)
        })?;
        assert_eq!(builds.get(), 1, "one graph analysis for all four memories");
        assert_eq!(complete.scanned_count, 4);
        let bridge = complete
            .changes
            .iter()
            .find(|change| change.memory_id == SCORE_MEMORY_A)
            .ok_or_else(|| "complete sweep omitted the bridge proposal".to_owned())?;
        assert_eq!(bridge.decay_action, MemoryDecayAction::Preserve);
        assert!(
            bridge
                .structural_adjustment
                .as_ref()
                .is_some_and(|adjustment| adjustment.is_articulation_point)
        );

        // Topology needs every live ID, but timestamps outside the selected
        // item budget must not be interpreted as lifecycle work.
        set_score_memory_timestamp(&connection, MEMORY_D, "malformed-unselected-timestamp")?;
        let before = score_decay_durable_state(&connection)?;
        for limit in [1, 2] {
            options.item_limit = Some(limit);
            let bounded = run_score_decay_job(&connection, &options)?;
            assert_eq!(
                bounded.scanned_count,
                usize::try_from(limit).expect("small fixture limit")
            );
            assert_eq!(
                bounded
                    .changes
                    .iter()
                    .find(|change| change.memory_id == SCORE_MEMORY_A),
                Some(bridge),
                "an item limit must not change the bridge's protection or decay decision"
            );
        }
        assert_eq!(score_decay_durable_state(&connection)?, before);

        let unselected = connection
            .list_memories(SCORE_WORKSPACE_ID, None, false)
            .map_err(|error| error.to_string())?
            .into_iter()
            .skip(1)
            .collect::<Vec<_>>();
        options.item_limit = Some(1);
        options.dry_run = false;
        let applied = run_score_decay_job(&connection, &options)?;
        assert_eq!(applied.scanned_count, 1);
        assert_eq!(applied.applied_count, 1, "score decay remains actionable");
        assert_eq!(applied.demoted_count, 0);
        assert_eq!(applied.tombstoned_count, 0);
        let retained = connection
            .get_memory(SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "bounded sweep lost the bridge".to_owned())?;
        assert_eq!(retained.level, "procedural");
        assert!(retained.tombstoned_at.is_none());
        assert_eq!(
            connection
                .list_memories(SCORE_WORKSPACE_ID, None, false)
                .map_err(|error| error.to_string())?
                .into_iter()
                .skip(1)
                .collect::<Vec<_>>(),
            unselected,
            "the complete topology does not enlarge the mutation budget"
        );
        Ok(())
    }

    #[test]
    fn score_decay_graph_failure_preserves_memory_feedback_audits_and_index_jobs() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        insert_score_feedback(
            &connection,
            "fb_00000000000000000000009951",
            SCORE_MEMORY_A,
            "harmful",
            1.0,
        )?;
        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        options.include_decay_actions = true;
        let before = score_decay_durable_state(&connection)?;
        for failure in [
            crate::graph::GraphError::AlgorithmTimeout {
                algorithm: "onion_layers".to_owned(),
                timeout_ms: 2_000,
            },
            crate::graph::GraphError::GraphEngine {
                operation: "articulation_points",
                source: "injected graph worker failure".to_owned(),
            },
        ] {
            let error =
                run_score_decay_job_with_structural_index(&connection, &options, |_| Err(failure))
                    .expect_err("unavailable graph protection must refuse lifecycle mutation");
            assert!(
                error.contains("Failed to compute structural decay protection"),
                "{error}"
            );
            assert_eq!(score_decay_durable_state(&connection)?, before);
        }
        Ok(())
    }

    #[test]
    fn score_decay_cancellation_during_graph_analysis_precedes_its_result() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID)
            .with_cancellation_flag(Arc::clone(&cancelled));
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        options.include_decay_actions = true;
        let before = score_decay_durable_state(&connection)?;
        for fail_analysis in [false, true] {
            cancelled.store(false, Ordering::SeqCst);
            let error = run_score_decay_job_with_structural_index(&connection, &options, |graph| {
                let result = if fail_analysis {
                    Err(crate::graph::GraphError::AlgorithmTimeout {
                        algorithm: "articulation_points".to_owned(),
                        timeout_ms: 2_000,
                    })
                } else {
                    crate::graph::decay::try_compute_structural_decay_index(graph)
                };
                cancelled.store(true, Ordering::SeqCst);
                result
            })
            .expect_err("cancellation during analysis must stop before durable writes");
            assert!(score_decay_was_cancelled(&error), "{error}");
            assert_eq!(score_decay_durable_state(&connection)?, before);
        }
        Ok(())
    }

    #[test]
    fn score_decay_skips_graph_work_for_empty_or_disabled_selection() -> TestResult {
        let connection = open_score_decay_db()?;
        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        options.include_decay_actions = true;
        options.dry_run = true;
        let unused = |_: &Graph| -> crate::graph::GraphResult<StructuralDecayIndex> {
            panic!("this sweep has no structural lifecycle work")
        };
        let empty = run_score_decay_job_with_structural_index(&connection, &options, unused)?;
        assert_eq!(empty.scanned_count, 0);
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        options.item_limit = Some(0);
        let zero = run_score_decay_job_with_structural_index(&connection, &options, unused)?;
        assert_eq!(zero.scanned_count, 0);
        options.item_limit = None;
        options.structural_decay = false;
        let disabled = run_score_decay_job_with_structural_index(&connection, &options, unused)?;
        assert_eq!(disabled.scanned_count, 1);
        options.structural_decay = true;
        options.include_decay_actions = false;
        let scores = run_score_decay_job_with_structural_index(&connection, &options, unused)?;
        assert_eq!(scores.scanned_count, 1);
        Ok(())
    }

    #[test]
    fn score_decay_structural_graph_ignores_denied_mesh_links() -> TestResult {
        let memory_ids = [
            SCORE_MEMORY_A.to_owned(),
            SCORE_MEMORY_B.to_owned(),
            "mem_scoredecay0000000000000003".to_owned(),
        ]
        .into_iter()
        .collect::<BTreeSet<_>>();
        let allowed_links = vec![
            stored_score_memory_link(
                "link_00000000000000000000000151",
                SCORE_MEMORY_A,
                SCORE_MEMORY_B,
                None,
            ),
            stored_score_memory_link(
                "link_00000000000000000000000152",
                SCORE_MEMORY_B,
                "mem_scoredecay0000000000000003",
                None,
            ),
        ];
        let denied_links = vec![
            allowed_links[0].clone(),
            stored_score_memory_link(
                "link_00000000000000000000000153",
                SCORE_MEMORY_B,
                "mem_scoredecay0000000000000003",
                Some(denied_mesh_score_link_metadata()),
            ),
        ];

        let allowed_graph = structural_decay_graph(&memory_ids, &allowed_links);
        let denied_graph = structural_decay_graph(&memory_ids, &denied_links);

        ensure(
            compute_structural_decay_adjustment(&allowed_graph, SCORE_MEMORY_B)
                .is_articulation_point,
            true,
            "visible local link can make middle memory structural",
        )?;
        ensure(
            compute_structural_decay_adjustment(&denied_graph, SCORE_MEMORY_B)
                .is_articulation_point,
            false,
            "denied mesh link is ignored for structural decay",
        )
    }

    #[test]
    fn score_decay_job_uses_configured_decay_half_life_and_thresholds() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        set_score_memory_timestamp(&connection, SCORE_MEMORY_A, "2026-01-01T00:00:00Z")?;

        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2026-01-11T00:00:00Z".to_owned());
        options.include_decay_actions = true;
        options.dry_run = true;
        options.decay_thresholds = MemoryDecayThresholds {
            demote: 0.3,
            forget: 0.0001,
        };
        options.decay_half_lives = MemoryDecayHalfLives {
            procedural_rule: 1.0,
            ..MemoryDecayHalfLives::default()
        };

        let report = run_score_decay_job(&connection, &options)?;

        ensure(report.demoted_count, 1, "configured demotion count")?;
        ensure(report.tombstoned_count, 0, "configured tombstone count")?;
        ensure(
            report.changes[0].half_life_days,
            1.0,
            "configured procedural half-life",
        )?;
        ensure(
            report.changes[0].demote_threshold,
            0.3,
            "configured demote threshold",
        )?;
        ensure(
            report.data_json()["decay"]["halfLifeDays"]["proceduralRule"].as_f64(),
            Some(1.0),
            "configured half-life JSON",
        )
    }

    #[test]
    fn score_decay_job_include_decay_tombstones_and_audits() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        set_score_memory_timestamp(&connection, SCORE_MEMORY_A, "2026-01-01T00:00:00Z")?;

        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        options.include_decay_actions = true;
        options.actor = Some("decay-lifecycle-test".to_owned());
        let report = run_score_decay_job(&connection, &options)?;

        ensure(report.tombstoned_count, 1, "tombstone count")?;
        ensure(report.applied_count, 1, "applied count")?;
        ensure(
            report.changes[0].decay_action,
            MemoryDecayAction::Tombstone,
            "decay action",
        )?;
        ensure(
            report.changes[0].lifecycle_audit_id.is_some(),
            true,
            "lifecycle audit id",
        )?;
        let memory = connection
            .get_memory(SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "memory missing".to_owned())?;
        ensure(memory.tombstoned_at.is_some(), true, "memory tombstoned")?;
        let audits = connection
            .list_audit_by_target("memory", SCORE_MEMORY_A, None)
            .map_err(|error| error.to_string())?;
        ensure(
            audits
                .iter()
                .any(|entry| entry.action == audit_actions::MEMORY_DECAY_TOMBSTONE),
            true,
            "decay tombstone audit row",
        )?;
        // Each applied decay write (score update and tombstone) queues its own
        // reindex, so the tombstoned document leaves the persisted index (#83).
        let expected_jobs = usize::from(report.changes[0].audit_id.is_some())
            + usize::from(report.changes[0].lifecycle_audit_id.is_some());
        let jobs = connection
            .list_pending_search_index_jobs(SCORE_WORKSPACE_ID, None)
            .map_err(|error| error.to_string())?;
        ensure(jobs.len(), expected_jobs, "one reindex job per decay write")?;
        ensure(
            jobs.iter()
                .all(|job| job.document_id.as_deref() == Some(SCORE_MEMORY_A)),
            true,
            "reindex jobs target the decayed memory",
        )
    }

    /// A decay sweep that changes memories must leave index work queued for
    /// each of them; a dry run or an idempotent rerun must queue none (#83).
    #[test]
    fn score_decay_job_queues_one_reindex_job_per_applied_memory() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        insert_score_memory(&connection, SCORE_MEMORY_B, 0.6)?;
        let pending_jobs = || {
            connection
                .list_pending_search_index_jobs(SCORE_WORKSPACE_ID, None)
                .map_err(|error| error.to_string())
        };

        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        options.dry_run = true;
        let preview = run_score_decay_job(&connection, &options)?;
        ensure(preview.changed_count, 2, "dry run plans both decays")?;
        ensure(pending_jobs()?.len(), 0, "dry run queues no index work")?;

        options.dry_run = false;
        let applied = run_score_decay_job(&connection, &options)?;
        ensure(applied.applied_count, 2, "both decays applied")?;
        let jobs = pending_jobs()?;
        ensure(
            jobs.iter().all(|job| {
                job.job_type_enum() == Some(crate::db::SearchIndexJobType::SingleDocument)
                    && job.document_source.as_deref() == Some("memory")
                    && job.documents_total == 1
            }),
            true,
            "decay queues single-document memory jobs",
        )?;
        let mut targets = jobs
            .iter()
            .filter_map(|job| job.document_id.clone())
            .collect::<Vec<_>>();
        targets.sort();
        ensure(
            targets,
            vec![SCORE_MEMORY_A.to_owned(), SCORE_MEMORY_B.to_owned()],
            "one job per decayed memory",
        )?;

        let rerun = run_score_decay_job(&connection, &options)?;
        ensure(rerun.applied_count, 0, "rerun applies nothing")?;
        ensure(pending_jobs()?.len(), 2, "rerun queues no new index work")
    }

    #[test]
    fn score_decay_job_keeps_helpful_and_neutral_feedback_pending() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
        insert_score_feedback(
            &connection,
            "fb_decaymixed0000000000000001",
            SCORE_MEMORY_A,
            "harmful",
            1.0,
        )?;
        insert_score_feedback(
            &connection,
            "fb_decaymixed0000000000000002",
            SCORE_MEMORY_A,
            "stale",
            1.0,
        )?;
        insert_score_feedback(
            &connection,
            "fb_decaymixed0000000000000003",
            SCORE_MEMORY_A,
            "helpful",
            1.0,
        )?;
        insert_score_feedback(
            &connection,
            "fb_decaymixed0000000000000004",
            SCORE_MEMORY_A,
            "neutral",
            1.0,
        )?;

        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        let report = run_score_decay_job(&connection, &options)?;

        ensure(report.changed_count, 1, "changed count")?;
        ensure(report.applied_count, 1, "applied count")?;
        ensure(
            report.changes[0].feedback_total_count,
            4,
            "all pending feedback considered",
        )?;
        ensure(
            report.changes[0]
                .feedback_event_ids
                .contains(&"fb_decaymixed0000000000000001".to_owned()),
            true,
            "harmful feedback consumed",
        )?;
        ensure(
            report.changes[0]
                .feedback_event_ids
                .contains(&"fb_decaymixed0000000000000002".to_owned()),
            true,
            "stale feedback consumed",
        )?;
        ensure(
            report.changes[0]
                .feedback_event_ids
                .contains(&"fb_decaymixed0000000000000003".to_owned()),
            false,
            "helpful feedback not consumed",
        )?;
        ensure(
            report.changes[0]
                .feedback_event_ids
                .contains(&"fb_decaymixed0000000000000004".to_owned()),
            false,
            "neutral feedback not consumed",
        )?;

        let events = connection
            .list_feedback_events_for_target("memory", SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?;
        let event_applied = |event_id: &str| -> Result<bool, String> {
            events
                .iter()
                .find(|event| event.id == event_id)
                .map(|event| event.applied_at.is_some())
                .ok_or_else(|| format!("feedback event missing: {event_id}"))
        };

        ensure(
            event_applied("fb_decaymixed0000000000000001")?,
            true,
            "harmful feedback applied",
        )?;
        ensure(
            event_applied("fb_decaymixed0000000000000002")?,
            true,
            "stale feedback applied",
        )?;
        ensure(
            event_applied("fb_decaymixed0000000000000003")?,
            false,
            "helpful feedback remains pending",
        )?;
        ensure(
            event_applied("fb_decaymixed0000000000000004")?,
            false,
            "neutral feedback remains pending",
        )
    }

    #[test]
    fn score_decay_job_decays_stale_memory_without_feedback() -> TestResult {
        let connection = open_score_decay_db()?;
        insert_score_memory(&connection, SCORE_MEMORY_B, 0.6)?;

        let mut options = ScoreDecayJobOptions::new(SCORE_WORKSPACE_ID);
        options.as_of = Some("2099-01-01T00:00:00Z".to_owned());
        options.item_limit = Some(1);
        let report = run_score_decay_job(&connection, &options)?;

        ensure(report.scanned_count, 1, "scanned count")?;
        ensure(report.changed_count, 1, "changed count")?;
        ensure(report.changes[0].feedback_total_count, 0, "feedback count")?;
        ensure(
            report.changes[0].stale_periods > 0,
            true,
            "stale periods present",
        )?;
        ensure(
            report.changes[0].new_confidence < 0.6,
            true,
            "stale memory decayed",
        )
    }

    #[test]
    fn manual_runner_decay_sweep_uses_real_score_decay_handler() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: temp.path().to_string_lossy().into_owned(),
                        name: Some("score-decay-runner".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
            insert_score_feedback(
                &connection,
                "fb_runreal0000000000000000001",
                SCORE_MEMORY_A,
                "harmful",
                1.0,
            )?;
            connection.close().map_err(|error| error.to_string())?;
        }

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_as_of("2099-01-01T00:00:00Z")
            .with_actor("manual-runner-test");
        let mut runner = ManualRunner::new(opts);
        let result = runner.run_job_type(JobType::DecaySweep, Some("manual test".to_owned()));

        assert_eq!(result.job_type, JobType::DecaySweep);
        assert_eq!(result.outcome, RunOutcome::Success);
        assert_eq!(result.items_processed, Some(1));
        let details = result
            .details
            .ok_or_else(|| "score decay runner details missing".to_owned())?;
        ensure(
            details["schema"].as_str(),
            Some(SCORE_DECAY_JOB_SCHEMA_V1),
            "details schema",
        )?;
        ensure(
            details["summary"]["appliedCount"].as_u64(),
            Some(1),
            "applied count",
        )?;

        let connection =
            DbConnection::open_file(database_path).map_err(|error| error.to_string())?;
        let memory = connection
            .get_memory(SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "memory missing after runner".to_owned())?;
        ensure(
            memory.confidence < 0.8,
            true,
            "runner applied confidence decay",
        )
    }

    #[test]
    fn manual_runner_evidence_rescreen_applies_legacy_mixed_and_key_recovery_batches() -> TestResult
    {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        let session_id =
            crate::models::SessionId::from_uuid(uuid::Uuid::from_u128(0x85_900)).to_string();
        let evidence_id =
            crate::models::EvidenceId::from_uuid(uuid::Uuid::from_u128(0x85_901)).to_string();
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: temp.path().to_string_lossy().into_owned(),
                        name: Some("evidence-rescreen-runner".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            connection
                .insert_session(
                    &session_id,
                    &crate::db::CreateSessionInput {
                        workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                        cass_session_id: "legacy-rescreen-runner-session".to_owned(),
                        source_path: None,
                        agent_name: Some("codex".to_owned()),
                        model: Some("gpt-5".to_owned()),
                        started_at: Some("2026-07-27T00:00:00Z".to_owned()),
                        ended_at: Some("2026-07-27T00:01:00Z".to_owned()),
                        message_count: 1,
                        token_count: Some(8),
                        content_hash:
                            "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                                .to_owned(),
                        metadata_json: None,
                    },
                )
                .map_err(|error| error.to_string())?;
            connection
                .execute_raw(&format!(
                    "INSERT INTO evidence_spans (
                        id, workspace_id, session_id, cass_span_id, span_kind,
                        start_line, end_line, role, excerpt, content_hash,
                        metadata_json, created_at, updated_at
                     ) VALUES (
                        '{evidence_id}', '{SCORE_WORKSPACE_ID}', '{session_id}',
                        '/Users/alice/raw/session.jsonl:1', 'message',
                        1, 1, 'assistant',
                        'Legacy build evidence passed verification.',
                        'legacy-hash',
                        '{{\"sourcePath\":\"/Users/alice/raw/session.jsonl\"}}',
                        '2026-07-27T00:00:00Z',
                        '2026-07-27T00:00:00Z'
                     )"
                ))
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
        }

        let preview_options = RunnerOptions::new()
            .with_workspace_path(temp.path())
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_item_limit(1)
            .with_dry_run(true)
            .with_actor("evidence-rescreen-runner-test");
        let mut preview_runner = ManualRunner::new(preview_options);
        let preview =
            preview_runner.run_job_type(JobType::EvidenceRescreen, Some("preview".to_owned()));
        ensure(preview.outcome, RunOutcome::Success, "preview outcome")?;
        ensure(preview.items_processed, Some(1), "preview items")?;
        let preview_details = preview
            .details
            .ok_or_else(|| "evidence rescreen preview details missing".to_owned())?;
        ensure(
            preview_details["schema"].as_str(),
            Some(crate::db::EVIDENCE_SECURITY_RESCREEN_REPORT_SCHEMA_V1),
            "preview schema",
        )?;
        ensure(
            preview_details["status"].as_str(),
            Some("previewed"),
            "preview status",
        )?;
        ensure(
            preview_details["updated"].as_u64(),
            Some(0),
            "preview update count",
        )?;

        let apply_options = RunnerOptions::new()
            .with_workspace_path(temp.path())
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_item_limit(1)
            .with_actor("evidence-rescreen-runner-test");
        let mut apply_runner = ManualRunner::new(apply_options);
        let applied =
            apply_runner.run_job_type(JobType::EvidenceRescreen, Some("apply".to_owned()));
        ensure(applied.outcome, RunOutcome::Success, "apply outcome")?;
        ensure(applied.items_processed, Some(1), "apply items")?;
        let applied_details = applied
            .details
            .ok_or_else(|| "evidence rescreen apply details missing".to_owned())?;
        ensure(
            applied_details["status"].as_str(),
            Some("applied"),
            "apply status",
        )?;
        ensure(
            applied_details["pendingAfter"].as_u64(),
            Some(0),
            "apply pending count",
        )?;
        ensure(
            applied_details["nextCommand"].as_str(),
            Some("ee index rebuild --workspace . --json"),
            "apply rebuild command",
        )?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let span = connection
            .get_evidence_span(&evidence_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "rescreened evidence row missing".to_owned())?;
        ensure(
            span.producer_kind.as_str(),
            "cass_import",
            "applied producer",
        )?;
        ensure(
            span.search_eligibility.as_str(),
            "admitted",
            "applied admission",
        )?;
        let audits = connection
            .list_audit_by_action(audit_actions::EVIDENCE_SECURITY_RESCREEN, None)
            .map_err(|error| error.to_string())?;
        ensure(audits.len(), 1, "rescreen audit count")?;
        ensure(
            audits[0].actor.as_deref(),
            Some("evidence-rescreen-runner-test"),
            "rescreen audit actor",
        )?;

        // The final batch can contain only retained CASS decisions even
        // though an earlier batch promoted evidence that needs indexing.
        let mut cass_ids = [
            crate::models::EvidenceId::from_uuid(uuid::Uuid::from_u128(0x85_902)).to_string(),
            crate::models::EvidenceId::from_uuid(uuid::Uuid::from_u128(0x85_903)).to_string(),
        ];
        cass_ids.sort();
        for (id, role, line) in [(&cass_ids[0], "assistant", 2), (&cass_ids[1], "tool", 3)] {
            let excerpt = json!({
                "role": role,
                "content": "The release verification passed.",
            })
            .to_string();
            let content_hash = format!("blake3:{}", blake3::hash(excerpt.as_bytes()).to_hex());
            let metadata = json!({
                "schema": crate::models::CASS_EVIDENCE_SPAN_SCHEMA_V1,
                "cassSource": {
                    "schema": crate::db::CASS_SOURCE_COMMITMENT_SCHEMA_V1,
                    "contentHash": &content_hash,
                    "byteLength": excerpt.len(),
                    "excerptProducerVersion": 1,
                },
            });
            connection
                .insert_evidence_span(
                    id,
                    &crate::db::CreateEvidenceSpanInput {
                        workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                        session_id: session_id.clone(),
                        memory_id: None,
                        producer_kind: crate::db::EvidenceProducerKind::CassImport,
                        cass_span_id: format!("runner-source:{id}"),
                        span_kind: "message".to_owned(),
                        start_line: line,
                        end_line: line,
                        start_byte: None,
                        end_byte: None,
                        role: Some(role.to_owned()),
                        excerpt,
                        content_hash,
                        metadata_json: Some(metadata.to_string()),
                        inherited_redaction_classes: Vec::new(),
                    },
                )
                .map_err(|error| error.to_string())?;
        }
        let recoverable = connection
            .get_evidence_span(&cass_ids[0])
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "recoverable CASS fixture missing".to_owned())?;
        let mut metadata: JsonValue = serde_json::from_str(
            recoverable
                .metadata_json
                .as_deref()
                .ok_or_else(|| "CASS security metadata missing".to_owned())?,
        )
        .map_err(|error| error.to_string())?;
        metadata["instructionRisk"] = json!("high");
        metadata["searchEligibility"] = json!("quarantined");
        metadata["packEligibility"] = json!("quarantined");
        connection
            .execute_raw(&format!(
                "UPDATE evidence_spans SET instruction_risk = 'high', \
                 search_eligibility = 'quarantined', pack_eligibility = 'quarantined', \
                 metadata_json = '{}' WHERE id = '{}'",
                metadata.to_string().replace('\'', "''"),
                cass_ids[0],
            ))
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())?;

        let mut runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(temp.path())
                .with_database_path(database_path.clone())
                .with_workspace_id(SCORE_WORKSPACE_ID)
                .with_item_limit(1),
        );
        for (updated, pending_after, next_command) in [
            (1, 1, "ee job run evidence_rescreen --workspace . --json"),
            (0, 0, "ee index rebuild --workspace . --json"),
        ] {
            let result = runner.run_job_type(JobType::EvidenceRescreen, None);
            ensure(result.outcome, RunOutcome::Success, "CASS batch outcome")?;
            ensure(result.items_processed, Some(1), "CASS decisions processed")?;
            let details = result
                .details
                .ok_or_else(|| "CASS batch details missing".to_owned())?;
            assert_eq!(details["selected"], json!(1));
            assert_eq!(details["updated"], json!(updated));
            assert_eq!(details["pendingAfter"], json!(pending_after));
            assert_eq!(details["durableMutation"], json!(true));
            assert_eq!(details["indexRebuildRequired"], json!(updated > 0));
            assert_eq!(details["nextCommand"], json!(next_command));
        }
        let completed = runner.run_job_type(JobType::EvidenceRescreen, None);
        ensure(
            completed.outcome,
            RunOutcome::Success,
            "completed sweep outcome",
        )?;
        ensure(completed.items_processed, Some(0), "completed sweep items")?;
        let details = completed
            .details
            .ok_or_else(|| "completed sweep details missing".to_owned())?;
        assert_eq!(details["durableMutation"], json!(false));
        assert_eq!(
            details["nextCommand"],
            json!("ee index status --workspace . --json")
        );

        // A missing keyed proof must remain retryable, even after this sweep
        // has written terminal receipts for other CASS rows.
        use crate::policy::cass_source::{CassSourceCommitment, CassSourceIdentity};
        use crate::policy::store_auth::{StoreAuthRoot, workspace_keys_dir};

        let keys_dir = workspace_keys_dir(temp.path());
        let original_key = StoreAuthRoot::create(&keys_dir).map_err(|error| error.to_string())?;
        let keyed_id =
            crate::models::EvidenceId::from_uuid(uuid::Uuid::from_u128(0x85_904)).to_string();
        let raw_locator = "runner-source:key-recovery:4";
        let locator_hash = format!("blake3:{}", blake3::hash(raw_locator.as_bytes()).to_hex());
        let excerpt = json!({
            "role": "assistant",
            "content": "The release verification passed with complete retained evidence.",
        })
        .to_string();
        let source = CassSourceCommitment::capture(
            &original_key,
            CassSourceIdentity {
                session_id: &session_id,
                upstream_ref_hash: &locator_hash,
            },
            &blake3::hash(excerpt.as_bytes()),
            excerpt.len() as u64,
            5,
        )
        .map_err(|error| error.to_string())?;
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection
            .insert_evidence_span(
                &keyed_id,
                &crate::db::CreateEvidenceSpanInput {
                    workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                    session_id: session_id.clone(),
                    memory_id: None,
                    producer_kind: crate::db::EvidenceProducerKind::CassImport,
                    cass_span_id: raw_locator.to_owned(),
                    span_kind: "message".to_owned(),
                    start_line: 4,
                    end_line: 4,
                    start_byte: None,
                    end_byte: None,
                    role: Some("assistant".to_owned()),
                    content_hash: format!("blake3:{}", blake3::hash(excerpt.as_bytes()).to_hex()),
                    excerpt,
                    metadata_json: Some(
                        json!({
                            "schema": crate::models::CASS_EVIDENCE_SPAN_SCHEMA_V1,
                            "cassSource": source,
                        })
                        .to_string(),
                    ),
                    inherited_redaction_classes: Vec::new(),
                },
            )
            .map_err(|error| error.to_string())?;
        let seeded = connection
            .get_evidence_span(&keyed_id)
            .map_err(|error| error.to_string())?
            .ok_or("keyed CASS evidence missing")?;
        let mut metadata: JsonValue = serde_json::from_str(
            seeded
                .metadata_json
                .as_deref()
                .ok_or("keyed CASS metadata missing")?,
        )
        .map_err(|error| error.to_string())?;
        metadata["instructionRisk"] = json!("high");
        metadata["searchEligibility"] = json!("quarantined");
        metadata["packEligibility"] = json!("quarantined");
        connection
            .execute_raw(&format!(
                "UPDATE evidence_spans SET instruction_risk = 'high', \
             search_eligibility = 'quarantined', pack_eligibility = 'quarantined', \
             metadata_json = '{}' WHERE id = '{keyed_id}'",
                metadata.to_string().replace('\'', "''"),
            ))
            .map_err(|error| error.to_string())?;
        let quarantined = connection
            .get_evidence_span(&keyed_id)
            .map_err(|error| error.to_string())?
            .ok_or("quarantined keyed CASS evidence missing")?;
        let audits_before = connection
            .list_audit_by_action(audit_actions::EVIDENCE_SECURITY_RESCREEN, None)
            .map_err(|error| error.to_string())?
            .len();
        connection.close().map_err(|error| error.to_string())?;
        drop(original_key);

        // Preserve the original key material while simulating its loss from
        // the active workspace. A dry run must not recreate a key or lock.
        let recovery_keys = temp.path().join("source-key-recovery-backup");
        std::fs::rename(&keys_dir, &recovery_keys).map_err(|error| error.to_string())?;
        let mut preview_runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(temp.path())
                .with_database_path(database_path.clone())
                .with_workspace_id(SCORE_WORKSPACE_ID)
                .with_item_limit(1)
                .with_dry_run(true),
        );
        let preview = preview_runner.run_job_type(JobType::EvidenceRescreen, None);
        assert_eq!(preview.outcome, RunOutcome::Success);
        let preview = preview.details.ok_or("keyless preview details missing")?;
        assert_eq!(preview["retryableKeyFailures"], json!(1));
        assert_eq!(preview["durableMutation"], json!(false));
        assert!(
            !keys_dir.exists(),
            "preview must not create the workspace key directory"
        );
        assert!(
            !keys_dir.join("store_auth_root.lock").exists(),
            "preview must not create a key lock"
        );

        let blocked = runner.run_job_type(JobType::EvidenceRescreen, None);
        assert_eq!(blocked.outcome, RunOutcome::Success);
        let blocked = blocked.details.ok_or("keyless apply details missing")?;
        assert_eq!(blocked["retryableKeyFailures"], json!(1));
        assert_eq!(blocked["pendingAfter"], json!(1));
        assert_eq!(blocked["updated"], json!(0));
        assert_eq!(blocked["durableMutation"], json!(false));
        assert_eq!(blocked["auditIds"], json!([]));
        assert!(
            blocked["repair"]
                .as_str()
                .is_some_and(|repair| repair.contains("ee backup keys import"))
        );
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        assert_eq!(
            connection
                .get_evidence_span(&keyed_id)
                .map_err(|error| error.to_string())?,
            Some(quarantined.clone())
        );
        assert_eq!(
            connection
                .list_audit_by_action(audit_actions::EVIDENCE_SECURITY_RESCREEN, None)
                .map_err(|error| error.to_string())?
                .len(),
            audits_before,
            "missing key must not write a terminal receipt"
        );
        connection.close().map_err(|error| error.to_string())?;

        // Restore the original key window, retaining any keyless-attempt lock
        // files separately. The same runner must reconsider the pending row.
        if keys_dir.exists() {
            std::fs::rename(&keys_dir, temp.path().join("keyless-attempt-files"))
                .map_err(|error| error.to_string())?;
        }
        std::fs::rename(&recovery_keys, &keys_dir).map_err(|error| error.to_string())?;
        let recovered = runner.run_job_type(JobType::EvidenceRescreen, None);
        assert_eq!(recovered.outcome, RunOutcome::Success);
        let recovered = recovered.details.ok_or("recovered apply details missing")?;
        assert_eq!(recovered["updated"], json!(1));
        assert_eq!(recovered["pendingAfter"], json!(0));
        assert_eq!(recovered["indexRebuildRequired"], json!(true));
        assert!(recovered.get("retryableKeyFailures").is_none());
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let admitted = connection
            .get_evidence_span(&keyed_id)
            .map_err(|error| error.to_string())?
            .ok_or("recovered CASS evidence missing")?;
        assert_eq!(admitted.search_eligibility, "admitted");
        assert_eq!(admitted.pack_eligibility, "admitted");
        assert_eq!(admitted.excerpt, quarantined.excerpt);
        assert_eq!(admitted.cass_span_id, quarantined.cass_span_id);
        let admitted_metadata: JsonValue = serde_json::from_str(
            admitted
                .metadata_json
                .as_deref()
                .ok_or("recovered metadata missing")?,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(admitted_metadata["cassSource"], metadata["cassSource"]);
        assert_eq!(
            connection
                .list_audit_by_action(audit_actions::EVIDENCE_SECURITY_RESCREEN, None)
                .map_err(|error| error.to_string())?
                .len(),
            audits_before + 1
        );
        Ok(())
    }

    #[test]
    fn manual_runner_consolidation_pass_inserts_canonical_candidate_metadata() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: temp.path().to_string_lossy().into_owned(),
                        name: Some("consolidation-pass-runner".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            insert_consolidation_memory(
                &connection,
                "mem_consolpass0000000000000001",
                "Run rustfmt before commit.",
                0.92,
                0.80,
                0.70,
            )?;
            insert_consolidation_memory(
                &connection,
                "mem_consolpass0000000000000002",
                "Run rustfmt before commit.",
                0.41,
                0.20,
                0.10,
            )?;
            connection.close().map_err(|error| error.to_string())?;
        }

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_as_of("2026-05-22T00:00:00Z");
        let mut runner = ManualRunner::new(opts);
        let first = runner.run_job_type(
            JobType::ConsolidationPass,
            Some("canonical curation metadata".to_owned()),
        );

        ensure(first.outcome, RunOutcome::Success, "first outcome")?;
        ensure(first.items_processed, Some(1), "first planned candidates")?;
        let first_details = first
            .details
            .as_ref()
            .ok_or_else(|| "first consolidation details missing".to_owned())?;
        ensure(
            first_details["insertedCandidates"].as_u64(),
            Some(1),
            "first inserted candidates",
        )?;
        ensure(
            first_details["alreadyPendingCandidates"].as_u64(),
            Some(0),
            "first pending candidates",
        )?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let candidates = connection
            .list_curation_candidates(
                SCORE_WORKSPACE_ID,
                Some(CandidateType::Consolidate.as_str()),
                Some("pending"),
                None,
            )
            .map_err(|error| error.to_string())?;
        ensure(candidates.len(), 1, "canonical candidate count")?;
        let candidate = candidates
            .first()
            .ok_or_else(|| "missing curation candidate".to_owned())?;
        ensure(
            candidate.candidate_type.as_str(),
            CandidateType::Consolidate.as_str(),
            "candidate type",
        )?;
        ensure(
            candidate.source_type.as_str(),
            CandidateSource::RuleEngine.as_str(),
            "candidate source type",
        )?;
        ensure(
            candidate.source_id.as_deref(),
            Some("mem_consolpass0000000000000001"),
            "candidate source id",
        )?;
        drop(connection);

        let second = runner.run_job_type(
            JobType::ConsolidationPass,
            Some("dedupe existing consolidation candidate".to_owned()),
        );
        ensure(second.outcome, RunOutcome::Success, "second outcome")?;
        let second_details = second
            .details
            .as_ref()
            .ok_or_else(|| "second consolidation details missing".to_owned())?;
        ensure(
            second_details["insertedCandidates"].as_u64(),
            Some(0),
            "second inserted candidates",
        )?;
        ensure(
            second_details["alreadyPendingCandidates"].as_u64(),
            Some(1),
            "second pending candidates",
        )
    }

    fn seed_consolidation_pass_database(
        temp_path: &std::path::Path,
    ) -> Result<std::path::PathBuf, String> {
        let database_path = temp_path.join("ee.db");
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                SCORE_WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: temp_path.to_string_lossy().into_owned(),
                    name: Some("consolidation-pass-runner".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        insert_consolidation_memory(
            &connection,
            "mem_consolpass0000000000000001",
            "Run rustfmt before commit.",
            0.92,
            0.80,
            0.70,
        )?;
        insert_consolidation_memory(
            &connection,
            "mem_consolpass0000000000000002",
            "Run rustfmt before commit.",
            0.41,
            0.20,
            0.10,
        )?;
        connection.close().map_err(|error| error.to_string())?;
        Ok(database_path)
    }

    fn consolidation_pass_durable_counts(
        database_path: &std::path::Path,
    ) -> Result<(usize, usize), String> {
        let connection =
            DbConnection::open_file(database_path).map_err(|error| error.to_string())?;
        let candidates = connection
            .list_curation_candidates(
                SCORE_WORKSPACE_ID,
                Some(CandidateType::Consolidate.as_str()),
                None,
                None,
            )
            .map_err(|error| error.to_string())?;
        let create_audits = connection
            .list_audit_by_action(audit_actions::CURATION_CANDIDATE_CREATE, None)
            .map_err(|error| error.to_string())?;
        Ok((candidates.len(), create_audits.len()))
    }

    /// Full direct-DB durable-state snapshot for the consolidation fixture:
    /// memory rows (including tombstoned), curation candidates across every
    /// status, creation-audit rows, memory links incident to both fixture
    /// memories, search-index job rows, and the workspace generation.
    #[derive(Debug, PartialEq, Eq)]
    struct ConsolidationDbSnapshot {
        memories: usize,
        candidates: usize,
        create_audits: usize,
        links: usize,
        index_jobs: usize,
        generation: Option<u64>,
    }

    fn consolidation_pass_db_snapshot(
        database_path: &std::path::Path,
    ) -> Result<ConsolidationDbSnapshot, String> {
        let connection =
            DbConnection::open_file(database_path).map_err(|error| error.to_string())?;
        let memories = connection
            .list_memories(SCORE_WORKSPACE_ID, None, true)
            .map_err(|error| error.to_string())?;
        let candidates = connection
            .list_curation_candidates(SCORE_WORKSPACE_ID, None, None, None)
            .map_err(|error| error.to_string())?;
        let create_audits = connection
            .list_audit_by_action(audit_actions::CURATION_CANDIDATE_CREATE, None)
            .map_err(|error| error.to_string())?;
        let mut links = 0_usize;
        for memory in &memories {
            links += connection
                .list_memory_links_for_memory(&memory.id, None)
                .map_err(|error| error.to_string())?
                .len();
        }
        let index_jobs = connection
            .list_search_index_jobs(SCORE_WORKSPACE_ID, None)
            .map_err(|error| error.to_string())?;
        let generation = connection
            .get_workspace_generation(SCORE_WORKSPACE_ID)
            .map_err(|error| error.to_string())?;
        Ok(ConsolidationDbSnapshot {
            memories: memories.len(),
            candidates: candidates.len(),
            create_audits: create_audits.len(),
            links,
            index_jobs: index_jobs.len(),
            generation,
        })
    }

    #[test]
    fn manual_runner_consolidation_pass_dry_run_plans_without_mutation() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = seed_consolidation_pass_database(temp.path())?;
        let before = consolidation_pass_db_snapshot(&database_path)?;
        ensure(before.memories, 2, "fixture seeds two live memories")?;
        ensure(before.candidates, 0, "fixture starts with no candidates")?;

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_as_of("2026-08-01T00:00:00Z")
            .with_dry_run(true);
        let mut runner = ManualRunner::new(opts);
        let result = runner.run_job_type(
            JobType::ConsolidationPass,
            Some("dry-run must not mutate".to_owned()),
        );

        ensure(result.outcome, RunOutcome::Success, "dry-run outcome")?;
        ensure(
            result.items_processed,
            Some(1),
            "dry-run bounded item accounting",
        )?;
        let details = result
            .details
            .as_ref()
            .ok_or_else(|| "dry-run details missing".to_owned())?;
        ensure(details["dryRun"].as_bool(), Some(true), "dry-run flag")?;
        ensure(
            details["insertedCandidates"].as_u64(),
            Some(0),
            "dry-run inserted candidates",
        )?;
        ensure(
            details["plannedCandidates"].as_u64(),
            Some(1),
            "dry-run planned candidates",
        )?;
        ensure(
            details["selector"]["maxCandidates"].as_u64(),
            Some(64),
            "dry-run bounded selector budget",
        )?;
        ensure(
            details["durableMutation"].as_bool(),
            Some(false),
            "dry-run durable mutation",
        )?;

        // Full durable-state comparison: memories, candidates, audits,
        // links, index jobs, and the workspace generation are all untouched.
        let after = consolidation_pass_db_snapshot(&database_path)?;
        ensure(after, before, "dry-run full DB snapshot unchanged")
    }

    #[test]
    fn manual_runner_consolidation_pass_writes_creation_audit_once() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = seed_consolidation_pass_database(temp.path())?;

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_as_of("2026-08-01T00:00:00Z");
        let mut runner = ManualRunner::new(opts);
        let first = runner.run_job_type(
            JobType::ConsolidationPass,
            Some("creation audit".to_owned()),
        );
        ensure(first.outcome, RunOutcome::Success, "first outcome")?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let create_audits = connection
            .list_audit_by_action(audit_actions::CURATION_CANDIDATE_CREATE, None)
            .map_err(|error| error.to_string())?;
        ensure(create_audits.len(), 1, "one creation audit row")?;
        let audit = create_audits
            .first()
            .ok_or_else(|| "creation audit missing".to_owned())?;
        let details = audit
            .details
            .as_deref()
            .ok_or_else(|| "creation audit details missing".to_owned())?;
        if !details.contains("steward.consolidation_pass")
            || !details.contains(CONSOLIDATION_SIEVE_ALGORITHM)
            || !details.contains("mem_consolpass0000000000000001")
            || !details.contains("mem_consolpass0000000000000002")
        {
            return Err(format!(
                "creation audit details must carry steward provenance: {details}"
            ));
        }
        drop(connection);

        // Idempotent re-run dedupes the candidate and writes no second audit.
        let second = runner.run_job_type(
            JobType::ConsolidationPass,
            Some("creation audit dedupe".to_owned()),
        );
        ensure(second.outcome, RunOutcome::Success, "second outcome")?;
        let (candidates, create_audits) = consolidation_pass_durable_counts(&database_path)?;
        ensure(candidates, 1, "still exactly one candidate")?;
        ensure(create_audits, 1, "still exactly one creation audit")
    }

    #[test]
    fn manual_runner_consolidation_pass_failure_injection_converges_on_retry() -> TestResult {
        // Phase 1: failure BEFORE the durable insert leaves no state behind.
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = seed_consolidation_pass_database(temp.path())?;
        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_as_of("2026-08-01T00:00:00Z");
        let mut runner = ManualRunner::new(opts);

        set_consolidation_pass_fail_phase(Some("before_candidate_insert"));
        let failed = runner.run_job_type(
            JobType::ConsolidationPass,
            Some("injected pre-insert failure".to_owned()),
        );
        set_consolidation_pass_fail_phase(None);
        ensure(failed.outcome, RunOutcome::Failed, "pre-insert outcome")?;
        let (candidates, create_audits) = consolidation_pass_durable_counts(&database_path)?;
        ensure(candidates, 0, "pre-insert failure leaves no candidate")?;
        ensure(create_audits, 0, "pre-insert failure leaves no audit")?;

        // Retry converges to exactly one durable candidate + audit.
        let retried = runner.run_job_type(
            JobType::ConsolidationPass,
            Some("retry after pre-insert failure".to_owned()),
        );
        ensure(retried.outcome, RunOutcome::Success, "pre-insert retry")?;
        let (candidates, create_audits) = consolidation_pass_durable_counts(&database_path)?;
        ensure(candidates, 1, "retry inserts exactly one candidate")?;
        ensure(create_audits, 1, "retry writes exactly one audit")?;

        // Phase 2: failure AFTER the durable insert reports Failed but the
        // candidate is durable; retry dedupes instead of duplicating.
        let temp_after = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path_after = seed_consolidation_pass_database(temp_after.path())?;
        let opts_after = RunnerOptions::new()
            .with_database_path(database_path_after.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_as_of("2026-08-01T00:00:00Z");
        let mut runner_after = ManualRunner::new(opts_after);

        set_consolidation_pass_fail_phase(Some("after_candidate_insert"));
        let failed_after = runner_after.run_job_type(
            JobType::ConsolidationPass,
            Some("injected post-insert failure".to_owned()),
        );
        set_consolidation_pass_fail_phase(None);
        ensure(
            failed_after.outcome,
            RunOutcome::Failed,
            "post-insert outcome",
        )?;
        let (candidates, create_audits) = consolidation_pass_durable_counts(&database_path_after)?;
        ensure(candidates, 1, "post-insert failure keeps durable candidate")?;
        ensure(create_audits, 1, "post-insert failure keeps durable audit")?;

        let retried_after = runner_after.run_job_type(
            JobType::ConsolidationPass,
            Some("retry after post-insert failure".to_owned()),
        );
        ensure(
            retried_after.outcome,
            RunOutcome::Success,
            "post-insert retry",
        )?;
        let retry_details = retried_after
            .details
            .as_ref()
            .ok_or_else(|| "post-insert retry details missing".to_owned())?;
        ensure(
            retry_details["insertedCandidates"].as_u64(),
            Some(0),
            "post-insert retry inserts nothing new",
        )?;
        ensure(
            retry_details["alreadyPendingCandidates"].as_u64(),
            Some(1),
            "post-insert retry dedupes the pending candidate",
        )?;
        let (candidates, create_audits) = consolidation_pass_durable_counts(&database_path_after)?;
        ensure(candidates, 1, "no duplicate candidate after retry")?;
        ensure(create_audits, 1, "no duplicate audit after retry")
    }

    #[test]
    fn manual_runner_consolidation_pass_zero_item_budget_cancels_before_mutation() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = seed_consolidation_pass_database(temp.path())?;

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_as_of("2026-08-01T00:00:00Z")
            .with_item_limit(0);
        let mut runner = ManualRunner::new(opts);
        let result = runner.run_job_type(
            JobType::ConsolidationPass,
            Some("zero item budget".to_owned()),
        );

        ensure(result.outcome, RunOutcome::Cancelled, "cancel outcome")?;
        let (candidates, create_audits) = consolidation_pass_durable_counts(&database_path)?;
        ensure(candidates, 0, "cancel before mutation leaves no candidate")?;
        ensure(create_audits, 0, "cancel before mutation leaves no audit")
    }

    #[test]
    fn manual_runner_decay_sweep_zero_time_budget_times_out_before_mutation() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: temp.path().to_string_lossy().into_owned(),
                        name: Some("score-decay-zero-budget".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
            insert_score_feedback(
                &connection,
                "fb_runbudget00000000000000001",
                SCORE_MEMORY_A,
                "harmful",
                1.0,
            )?;
            connection.close().map_err(|error| error.to_string())?;
        }

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_as_of("2099-01-01T00:00:00Z")
            .with_time_limit(0)
            .with_actor("zero-budget-test");
        let mut runner = ManualRunner::new(opts);
        let result = runner.run_job_type(JobType::DecaySweep, Some("zero budget".to_owned()));

        ensure(result.job_type, JobType::DecaySweep, "job type")?;
        ensure(result.outcome, RunOutcome::TimedOut, "zero-budget outcome")?;
        ensure(result.items_processed, Some(1), "preflight scanned count")?;
        ensure(
            result.error.as_deref().is_some_and(|message| {
                message.contains("Timed out before durable decay mutations")
            }),
            true,
            "timeout reason",
        )?;
        let details = result
            .details
            .ok_or_else(|| "score decay preflight details missing".to_owned())?;
        ensure(
            details["summary"]["appliedCount"].as_u64(),
            Some(0),
            "preflight applied count",
        )?;
        ensure(
            details["durableMutation"].as_bool(),
            Some(false),
            "preflight durable mutation",
        )?;

        let connection =
            DbConnection::open_file(database_path).map_err(|error| error.to_string())?;
        let memory = connection
            .get_memory(SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "memory missing after zero-budget runner".to_owned())?;
        ensure((memory.confidence - 0.8).abs() < 0.0001, true, "unchanged")?;
        let events = connection
            .list_feedback_events_for_target("memory", SCORE_MEMORY_A)
            .map_err(|error| error.to_string())?;
        ensure(
            events.iter().all(|event| event.applied_at.is_none()),
            true,
            "feedback remains unapplied",
        )?;
        let audit = connection
            .list_audit_by_target("memory", SCORE_MEMORY_A, None)
            .map_err(|error| error.to_string())?;
        ensure(audit.is_empty(), true, "no score-decay audit rows")
    }

    #[test]
    fn manual_runner_decay_sweep_dry_run_missing_db_does_not_create_file() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("missing-ee.db");
        ensure(database_path.exists(), false, "database initially absent")?;

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_dry_run(true);
        let mut runner = ManualRunner::new(opts);
        let result =
            runner.run_job_type(JobType::DecaySweep, Some("dry-run missing db".to_owned()));

        ensure(result.job_type, JobType::DecaySweep, "job type")?;
        ensure(
            result.outcome,
            RunOutcome::Failed,
            "dry-run missing db outcome",
        )?;
        ensure(
            database_path.exists(),
            false,
            "dry-run must not create db file",
        )?;
        let details = result
            .details
            .ok_or_else(|| "missing-db dry-run details missing".to_owned())?;
        ensure(
            details["code"].as_str(),
            Some("decay_sweep_database_missing"),
            "missing db code",
        )?;
        ensure(details["dryRun"].as_bool(), Some(true), "dry-run detail")?;
        ensure(
            details["durableMutation"].as_bool(),
            Some(false),
            "durable mutation detail",
        )
    }

    #[test]
    fn manual_runner_runs_a_job_under_a_caller_chosen_id() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("missing-ee.db");
        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_dry_run(true);
        let mut runner = ManualRunner::new(opts);
        ensure(
            runner.database_path(),
            Some(database_path),
            "explicit database path",
        )?;

        let chosen = runner.run_job_type_with_id(
            "job_caller_chosen",
            JobType::DecaySweep,
            Some("chosen id".to_owned()),
        );
        ensure(chosen.job_id.as_str(), "job_caller_chosen", "chosen job id")?;
        ensure(chosen.job_type, JobType::DecaySweep, "chosen job type")?;
        let job = runner
            .ledger()
            .get_job("job_caller_chosen")
            .ok_or_else(|| "chosen job missing from the ledger".to_owned())?;
        ensure(
            job.context.as_deref(),
            Some("chosen id"),
            "chosen job context",
        )?;

        // The ledger's own numbering is unaffected by caller-chosen IDs.
        let numbered = runner.run_job_type(JobType::DecaySweep, None);
        ensure(numbered.job_id.as_str(), "job-000001", "ledger job id")?;
        ensure(runner.ledger().len(), 2, "both jobs recorded")
    }

    #[test]
    fn manual_runner_default_database_path_is_inside_the_workspace() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let runner =
            ManualRunner::new(RunnerOptions::new().with_workspace_path(temp.path().to_path_buf()));
        let workspace = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        ensure(
            runner.database_path(),
            Some(workspace.join(".ee").join("ee.db")),
            "default database path",
        )?;
        ensure(
            ManualRunner::new(RunnerOptions::new()).database_path(),
            None,
            "no workspace and no database",
        )
    }

    #[test]
    fn manual_runner_graph_refresh_applies_the_workspace_graph_memory_caps() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir_all(temp.path().join(".ee")).map_err(|error| error.to_string())?;
        std::fs::write(
            temp.path().join(".ee").join("config.toml"),
            "[graph.memory]\nsnapshot_cap_mb = 1\nper_algorithm_cap_mb = 2\n",
        )
        .map_err(|error| error.to_string())?;
        let runner = ManualRunner::new(RunnerOptions::new().with_workspace_path(temp.path()));
        let policy = runner.graph_memory_budget_policy();
        // The steward used MemoryBudgetPolicy::defaults() here, 250 MB and
        // 100 MB, so `ee job run centrality_refresh` ignored these caps.
        ensure(policy.snapshot_cap_bytes, 1024 * 1024, "snapshot cap")?;
        ensure(
            policy.per_algorithm_cap_bytes,
            2 * 1024 * 1024,
            "per-algorithm cap",
        )
    }

    #[test]
    fn manual_runner_graph_centrality_dry_run_uses_budgeted_handler() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: temp.path().to_string_lossy().into_owned(),
                        name: Some("graph-centrality-runner".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
        }

        let opts = RunnerOptions::new()
            .with_database_path(database_path)
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_dry_run(true)
            .with_item_limit(7);
        let mut runner = ManualRunner::new(opts);
        let result =
            runner.run_job_type(JobType::CentralityRefresh, Some("graph dry-run".to_owned()));

        ensure(result.job_type, JobType::CentralityRefresh, "job type")?;
        ensure(result.outcome, RunOutcome::Success, "outcome")?;
        ensure(result.error, None, "error")?;
        let details = result
            .details
            .ok_or_else(|| "graph centrality details missing".to_owned())?;
        ensure(
            details["schema"].as_str(),
            Some(GRAPH_CENTRALITY_JOB_SCHEMA_V1),
            "details schema",
        )?;
        ensure(details["dryRun"].as_bool(), Some(true), "details dry-run")?;
        ensure(
            details["durableMutation"].as_bool(),
            Some(false),
            "no durable mutation",
        )?;
        ensure(
            details["preflight"]["command"].as_str(),
            Some("graph centrality refresh"),
            "preflight command",
        )?;
        ensure(details["result"].is_null(), true, "dry-run result absent")?;
        let budget = result
            .budget_summary
            .ok_or_else(|| "budget summary missing".to_owned())?;
        ensure(
            budget
                .resources
                .iter()
                .any(|resource| resource.resource == ResourceType::Items && resource.limit == 7),
            true,
            "runner link limit budget",
        )
    }

    #[test]
    fn manual_runner_graph_centrality_zero_budget_cancels_before_mutation() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: temp.path().to_string_lossy().into_owned(),
                        name: Some("graph-zero-budget".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
        }

        let opts = RunnerOptions::new()
            .with_database_path(database_path)
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_time_limit(0);
        let mut runner = ManualRunner::new(opts);
        let result = runner.run_job_type(
            JobType::CentralityRefresh,
            Some("zero graph budget".to_owned()),
        );

        ensure(result.job_type, JobType::CentralityRefresh, "job type")?;
        ensure(result.outcome, RunOutcome::Cancelled, "outcome")?;
        ensure(
            result
                .error
                .as_deref()
                .is_some_and(|message| message.contains("before durable graph snapshot mutation")),
            true,
            "cancel reason",
        )?;
        let details = result
            .details
            .ok_or_else(|| "graph budget details missing".to_owned())?;
        ensure(
            details["dryRun"].as_bool(),
            Some(false),
            "non-dry-run cancellation must report dry-run false",
        )?;
        ensure(
            details["durableMutation"].as_bool(),
            Some(false),
            "cancelled before mutation",
        )?;
        ensure(
            details["result"].is_null(),
            true,
            "cancelled before non-dry-run result",
        )
    }

    #[test]
    fn manual_runner_graph_centrality_qos_shrinks_link_limit_under_foreground_pressure()
    -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        let workspace_identity = temp.path().display().to_string();
        let score_memory_c = "mem_scoredecay0000000000000003";
        let score_memory_d = "mem_scoredecay0000000000000004";
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: workspace_identity.clone(),
                        name: Some("graph-centrality-qos".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            for memory_id in [
                SCORE_MEMORY_A,
                SCORE_MEMORY_B,
                score_memory_c,
                score_memory_d,
            ] {
                insert_score_memory(&connection, memory_id, 0.8)?;
            }
            insert_directed_score_memory_link(
                &connection,
                "link_00000000000000000000000161",
                SCORE_MEMORY_A,
                SCORE_MEMORY_B,
            )?;
            insert_directed_score_memory_link(
                &connection,
                "link_00000000000000000000000162",
                SCORE_MEMORY_B,
                score_memory_c,
            )?;
            insert_directed_score_memory_link(
                &connection,
                "link_00000000000000000000000163",
                score_memory_c,
                score_memory_d,
            )?;
            connection.close().map_err(|error| error.to_string())?;
        }
        crate::core::qos::publish_qos_lane_record(
            temp.path(),
            &crate::core::qos::QosLaneRecordInput {
                workspace_identity: &workspace_identity,
                lane: crate::core::qos::QosLane::ForegroundRead,
                command_class: "context",
                process_id: Some(202),
                profile_label: Some("balanced"),
                budget_label: Some("interactive"),
                request_text: Some("foreground graph query should be hashed"),
                request_hash: None,
                started_at_epoch_ms: current_epoch_millis(),
                ttl_ms: 60_000,
                status: crate::core::qos::QosLaneStatus::Active,
            },
        )
        .map_err(|error| error.to_string())?;

        let opts = RunnerOptions::new()
            .with_database_path(database_path)
            .with_workspace_path(temp.path())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_item_limit(10);
        let mut runner = ManualRunner::new(opts);
        let result = runner.run_job_type(
            JobType::CentralityRefresh,
            Some("graph qos pressure".to_owned()),
        );

        ensure(result.job_type, JobType::CentralityRefresh, "job type")?;
        ensure(result.outcome, RunOutcome::Success, "outcome")?;
        let details = result
            .details
            .ok_or_else(|| "graph qos details missing".to_owned())?;
        ensure(
            details["qosThrottle"]["action"].as_str(),
            Some("shrink_item_budget"),
            "qos action",
        )?;
        ensure(
            details["qosThrottle"]["adjustedItemBudget"].as_u64(),
            Some(1),
            "qos adjusted link limit",
        )?;
        ensure(
            details["preflight"]["graph"]["edgeCount"].as_u64(),
            Some(3),
            "preflight edge count",
        )?;
        ensure(
            details["result"]["graph"]["edgeCount"].as_u64(),
            Some(1),
            "result edge count follows qos link limit",
        )
    }

    #[test]
    fn manual_runner_graph_centrality_dry_run_missing_db_does_not_create_file() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("missing-graph-ee.db");
        ensure(database_path.exists(), false, "database initially absent")?;

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_dry_run(true);
        let mut runner = ManualRunner::new(opts);
        let result = runner.run_job_type(
            JobType::CentralityRefresh,
            Some("dry-run missing graph db".to_owned()),
        );

        ensure(result.job_type, JobType::CentralityRefresh, "job type")?;
        ensure(result.outcome, RunOutcome::Failed, "missing db outcome")?;
        ensure(database_path.exists(), false, "dry-run must not create db")?;
        let details = result
            .details
            .ok_or_else(|| "missing-db graph details missing".to_owned())?;
        ensure(
            details["schema"].as_str(),
            Some(GRAPH_CENTRALITY_ERROR_SCHEMA_V1),
            "error schema",
        )?;
        ensure(
            details["code"].as_str(),
            Some("graph_centrality_database_missing"),
            "error code",
        )?;
        ensure(details["dryRun"].as_bool(), Some(true), "dry-run detail")?;
        ensure(
            details["durableMutation"].as_bool(),
            Some(false),
            "durable mutation detail",
        )
    }

    // ========================================================================
    // EE-207: Foreground Daemon Tests
    // ========================================================================

    #[test]
    fn daemon_foreground_once_runs_configured_job() -> TestResult {
        let mut options = DaemonForegroundOptions::new("/tmp/ee-daemon");
        options.interval_ms = 0;
        options.job_types = vec![JobType::HealthCheck];

        let report = run_daemon_foreground(&options)?;

        ensure(report.schema, DAEMON_FOREGROUND_SCHEMA_V1, "schema")?;
        ensure(report.command, "daemon", "command")?;
        ensure(report.mode, "foreground", "mode")?;
        ensure(report.daemonized, false, "daemonized")?;
        ensure(report.ticks.len(), 1, "tick count")?;
        ensure(report.jobs_run(), 1, "jobs run")?;
        ensure(report.succeeded_count(), 1, "succeeded")?;
        ensure(report.failed_count(), 0, "failed")?;
        ensure(report.skipped_count(), 0, "skipped")?;
        let json = report.data_json();
        ensure(
            json["summary"]["tickCount"].as_u64(),
            Some(1),
            "json tick count",
        )?;
        ensure(
            json["jobTypes"][0].as_str(),
            Some("health_check"),
            "json job type",
        )
    }

    #[test]
    fn daemon_foreground_lab_runtime_schedule_is_deterministic() -> TestResult {
        let mut lab = LabRuntime::new(LabConfig::new(207));
        let root = lab.state.create_root_region(Budget::INFINITE);
        let mut options = DaemonForegroundOptions::new("/tmp/ee-daemon-lab");
        options.interval_ms = 0;
        options.tick_limit = 2;
        options.job_types = vec![JobType::HealthCheck];

        let (task_id, mut handle) = lab
            .state
            .create_task(root, Budget::INFINITE, async move {
                let Some(cx) = Cx::current() else {
                    return Outcome::Err("LabRuntime task should install Cx".to_owned());
                };
                run_daemon_foreground_supervised(&cx, &options).await
            })
            .map_err(|error| error.to_string())?;
        lab.scheduler.lock().schedule(task_id, 0);
        lab.run_until_quiescent();

        let outcome = handle
            .try_join()
            .map_err(|error| format!("daemon lab join failed: {error}"))?
            .ok_or_else(|| "daemon lab task did not finish".to_owned())?;
        let Outcome::Ok(report) = outcome else {
            return Err(format!("daemon lab outcome was not ok: {outcome:?}"));
        };
        ensure(report.ticks.len(), 2, "tick count")?;
        ensure(report.jobs_run(), 2, "jobs run")?;
        ensure(report.succeeded_count(), 2, "success count")?;

        let golden = json!({
            "schema": "ee.steward.daemon_schedule_golden.v1",
            "supervisor": "asupersync_foreground",
            "tickCount": 2,
            "jobsRun": 2,
            "succeeded": 2,
            "failed": 0,
            "jobTypes": ["health_check"],
            "ticks": [
                {
                    "tick": 1,
                    "jobs": [
                        {
                            "id": "job-000001",
                            "jobType": "health_check",
                            "outcome": "success"
                        }
                    ]
                },
                {
                    "tick": 2,
                    "jobs": [
                        {
                            "id": "job-000001",
                            "jobType": "health_check",
                            "outcome": "success"
                        }
                    ]
                }
            ]
        });
        let actual = json!({
            "schema": "ee.steward.daemon_schedule_golden.v1",
            "supervisor": report.supervisor,
            "tickCount": report.ticks.len(),
            "jobsRun": report.jobs_run(),
            "succeeded": report.succeeded_count(),
            "failed": report.failed_count(),
            "jobTypes": report
                .job_types
                .iter()
                .map(|job_type| job_type.as_str())
                .collect::<Vec<_>>(),
            "ticks": report
                .ticks
                .iter()
                .map(|tick| {
                    json!({
                        "tick": tick.tick,
                        "jobs": tick
                            .report
                            .results
                            .iter()
                            .map(|result| {
                                json!({
                                    "id": result.job_id,
                                    "jobType": result.job_type.as_str(),
                                    "outcome": result.outcome.as_str(),
                                })
                            })
                            .collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>(),
        });
        ensure(actual, golden, "daemon schedule golden")
    }

    #[test]
    fn daemon_foreground_lab_runtime_observes_cancellation_between_ticks() -> TestResult {
        let mut lab = LabRuntime::new(LabConfig::new(208));
        let root = lab.state.create_root_region(Budget::INFINITE);
        let mut options = DaemonForegroundOptions::new("/tmp/ee-daemon-cancel-lab");
        options.interval_ms = 1_000;
        options.tick_limit = 2;
        options.job_types = vec![JobType::HealthCheck];
        let observed_cx: Arc<StdMutex<Option<Cx>>> = Arc::new(StdMutex::new(None));
        let observed_cx_for_task = Arc::clone(&observed_cx);

        let (task_id, mut handle) = lab
            .state
            .create_task(root, Budget::INFINITE, async move {
                let Some(cx) = Cx::current() else {
                    return Outcome::Err("LabRuntime task should install Cx".to_owned());
                };
                {
                    let Ok(mut slot) = observed_cx_for_task.lock() else {
                        return Outcome::Err("daemon cancellation Cx slot poisoned".to_owned());
                    };
                    *slot = Some(cx.clone());
                }
                run_daemon_foreground_supervised(&cx, &options).await
            })
            .map_err(|error| error.to_string())?;
        lab.scheduler.lock().schedule(task_id, 0);
        lab.run_until_idle();
        ensure(
            handle.is_finished(),
            false,
            "task should wait between ticks",
        )?;

        let reason = CancelReason::user("daemon cancellation test");
        let (tasks_to_cancel, cancellation_wakes) =
            lab.state.cancel_request(root, &reason, None).into_parts();
        for (cancelled_task, priority) in tasks_to_cancel {
            lab.scheduler
                .lock()
                .schedule_cancel(cancelled_task, priority);
        }
        cancellation_wakes.dispatch();
        lab.scheduler.lock().schedule(task_id, 0);
        lab.advance_time(1_000_000_000);
        lab.run_until_quiescent();

        let cancellation_reason = match handle.try_join() {
            Ok(Some(Outcome::Cancelled(reason))) => reason,
            Err(JoinError::Cancelled(reason))
                if reason.message.as_deref() == Some("join channel closed") =>
            {
                observed_cx
                    .lock()
                    .map_err(|_| "daemon cancellation Cx slot poisoned".to_owned())?
                    .as_ref()
                    .and_then(Cx::cancel_reason)
                    .ok_or_else(|| "daemon cancellation reason missing from Cx".to_owned())?
            }
            Err(JoinError::Cancelled(reason)) => reason,
            Ok(Some(other)) => {
                return Err(format!(
                    "daemon cancellation outcome was not cancelled: {other:?}"
                ));
            }
            Ok(None) => return Err("daemon cancellation task did not finish".to_owned()),
            Err(error) => return Err(format!("daemon cancellation join failed: {error}")),
        };

        {
            let golden = json!({
                "schema": "ee.steward.daemon_cancellation_golden.v1",
                "outcome": "cancelled",
                "reason": "daemon cancellation test",
            });
            let actual = json!({
                "schema": "ee.steward.daemon_cancellation_golden.v1",
                "outcome": "cancelled",
                "reason": cancellation_reason.message.as_deref(),
            });
            ensure(actual, golden, "daemon cancellation golden")
        }
    }

    #[test]
    fn daemon_foreground_rejects_zero_tick_limit() -> TestResult {
        let mut options = DaemonForegroundOptions::new("/tmp/ee-daemon");
        options.tick_limit = 0;

        ensure(
            run_daemon_foreground(&options).is_err(),
            true,
            "zero tick limit rejected",
        )
    }

    #[test]
    fn daemon_foreground_accepts_configured_safety_limits() -> TestResult {
        let mut options = DaemonForegroundOptions::new("/tmp/ee-daemon");
        options.tick_limit = MAX_DAEMON_FOREGROUND_TICK_LIMIT;
        options.interval_ms = MAX_DAEMON_FOREGROUND_INTERVAL_MS;

        validate_daemon_foreground_options(&options)
    }

    #[test]
    fn daemon_foreground_rejects_excessive_tick_limit() -> TestResult {
        let mut options = DaemonForegroundOptions::new("/tmp/ee-daemon");
        options.tick_limit = MAX_DAEMON_FOREGROUND_TICK_LIMIT + 1;

        let Err(error) = run_daemon_foreground(&options) else {
            return Err("excessive daemon tick limit accepted".to_owned());
        };
        if error.contains(&MAX_DAEMON_FOREGROUND_TICK_LIMIT.to_string()) {
            Ok(())
        } else {
            Err(format!("tick limit error omitted configured cap: {error}"))
        }
    }

    #[test]
    fn daemon_foreground_rejects_excessive_interval() -> TestResult {
        let mut options = DaemonForegroundOptions::new("/tmp/ee-daemon");
        options.interval_ms = MAX_DAEMON_FOREGROUND_INTERVAL_MS + 1;

        let Err(error) = run_daemon_foreground(&options) else {
            return Err("excessive daemon interval accepted".to_owned());
        };
        if error.contains(&MAX_DAEMON_FOREGROUND_INTERVAL_MS.to_string()) {
            Ok(())
        } else {
            Err(format!("interval error omitted configured cap: {error}"))
        }
    }

    #[test]
    fn manual_runner_schedule_and_run() -> TestResult {
        let opts = RunnerOptions::new();
        let mut runner = ManualRunner::new(opts);

        let job_id = runner.schedule(JobType::HealthCheck, JobPriority::Normal, None);
        assert!(!job_id.is_empty());

        let result = runner.run_job(&job_id, "2026-04-30T12:00:00Z");
        assert!(result.is_some());

        let result = result.ok_or_else(|| "manual runner result missing".to_string())?;
        assert_eq!(result.outcome, RunOutcome::Success);
        assert!(!result.dry_run);
        assert_eq!(result.items_processed, Some(0));
        let details = result
            .details
            .ok_or_else(|| "health-check details missing".to_owned())?;
        ensure(
            details["schema"].as_str(),
            Some("ee.steward.health_check.v1"),
            "health-check details schema",
        )?;
        ensure(
            details["jobType"].as_str(),
            Some("health_check"),
            "health-check job type",
        )
    }

    #[test]
    fn manual_runner_dry_run() -> TestResult {
        let opts = RunnerOptions::new().with_dry_run(true);
        let mut runner = ManualRunner::new(opts);

        let job_id = runner.schedule(JobType::HealthCheck, JobPriority::High, None);
        let result = runner
            .run_job(&job_id, "2026-04-30T12:00:00Z")
            .ok_or_else(|| "manual runner dry-run result missing".to_string())?;

        assert_eq!(result.outcome, RunOutcome::Success);
        assert!(result.dry_run);
        assert_eq!(result.items_processed, Some(0));
        let details = result
            .details
            .ok_or_else(|| "dry-run health-check details missing".to_owned())?;
        ensure(
            details["schema"].as_str(),
            Some("ee.steward.health_check.v1"),
            "dry-run health-check details schema",
        )
    }

    #[test]
    fn manual_runner_run_pending() {
        let opts = RunnerOptions::new();
        let mut runner = ManualRunner::new(opts);

        runner.schedule(JobType::HealthCheck, JobPriority::Low, None);
        runner.schedule(JobType::CachePruning, JobPriority::High, None);

        let report = runner.run_pending();

        assert_eq!(report.results.len(), 2);
        assert_eq!(report.succeeded, 2);
        assert_eq!(report.failed, 0);
        assert_eq!(report.skipped, 0);
        assert!(!report.was_cancelled);
    }

    #[test]
    fn manual_runner_run_job_type() {
        let opts = RunnerOptions::new();
        let mut runner = ManualRunner::new(opts);

        let result = runner.run_job_type(JobType::CachePruning, Some("manual test".to_owned()));

        assert_eq!(result.job_type, JobType::CachePruning);
        assert_eq!(result.outcome, RunOutcome::Success);
    }

    #[test]
    fn manual_runner_graph_snapshot_prune_uses_db_backed_report() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: temp.path().to_string_lossy().into_owned(),
                        name: Some("graph-snapshot-prune-runner".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
        }
        let opts = RunnerOptions::new()
            .with_dry_run(true)
            .with_database_path(database_path)
            .with_workspace_id(SCORE_WORKSPACE_ID);
        let mut runner = ManualRunner::new(opts);

        let result = runner.run_job_type(
            JobType::GraphSnapshotPrune,
            Some("graph snapshot prune dry run".to_owned()),
        );

        ensure(result.job_type, JobType::GraphSnapshotPrune, "job type")?;
        ensure(result.outcome, RunOutcome::Success, "outcome")?;
        ensure(result.items_processed, Some(0), "items processed")?;
        let details = result
            .details
            .ok_or_else(|| "graph snapshot prune details missing".to_owned())?;
        ensure(
            details["schema"].as_str(),
            Some(GRAPH_SNAPSHOT_PRUNE_JOB_SCHEMA_V1),
            "schema",
        )?;
        ensure(
            details["workspaceId"].as_str(),
            Some(SCORE_WORKSPACE_ID),
            "workspace id",
        )?;
        ensure(
            details["lock"]["resourceType"].as_str(),
            Some("graph_snapshot_prune"),
            "lock resource type",
        )?;
        ensure(
            details["lock"]["acquired"].as_bool(),
            Some(false),
            "dry-run does not acquire advisory locks",
        )?;
        ensure(
            details["lock"]["holderId"].is_null(),
            true,
            "dry-run lock holder id",
        )?;
        ensure(
            details["degraded"].as_array().map(Vec::is_empty),
            Some(true),
            "no taxonomy-only degradation",
        )?;
        ensure(
            details["candidateCount"].as_u64(),
            Some(0),
            "candidate count",
        )?;

        Ok(())
    }

    #[test]
    fn manual_runner_graph_snapshot_prune_acquires_and_releases_locks() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: temp.path().to_string_lossy().into_owned(),
                        name: Some("graph-snapshot-prune-locks".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
        }
        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID);
        let mut runner = ManualRunner::new(opts);

        let result = runner.run_job_type(
            JobType::GraphSnapshotPrune,
            Some("graph snapshot prune lock acquisition".to_owned()),
        );

        ensure(result.outcome, RunOutcome::Success, "outcome")?;
        let details = result
            .details
            .ok_or_else(|| "graph snapshot prune details missing".to_owned())?;
        ensure(
            details["lock"]["acquired"].as_bool(),
            Some(true),
            "lock acquired",
        )?;
        ensure(
            details["lock"]["holderId"].as_str().is_some(),
            true,
            "lock holder id",
        )?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        ensure(
            connection
                .is_lock_held(&graph_snapshot_prune_lock_id(
                    SCORE_WORKSPACE_ID,
                    GraphSnapshotType::MemoryLinks,
                ))
                .map_err(|error| error.to_string())?
                .is_none(),
            true,
            "prune lock should release after the runner returns",
        )?;
        ensure(
            connection
                .is_lock_held(&graph_snapshot_refresh_lock_id(
                    SCORE_WORKSPACE_ID,
                    GraphSnapshotType::MemoryLinks,
                ))
                .map_err(|error| error.to_string())?
                .is_none(),
            true,
            "refresh-conflict lock should release after the runner returns",
        )?;
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn graph_snapshot_prune_rejects_oversize_batches_before_store_access() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database = temp.path().join("missing.db");
        assert_eq!(graph_snapshot_prune_limit(None)?, 10_000);
        assert_eq!(graph_snapshot_prune_limit(Some(10_000))?, 10_000);
        assert_eq!(graph_snapshot_prune_limit(Some(0))?, 0);
        for limit in [10_001, u64::MAX] {
            for preview in [true, false] {
                let mut runner = ManualRunner::new(
                    RunnerOptions::new()
                        .with_database_path(database.clone())
                        .with_workspace_id(SCORE_WORKSPACE_ID)
                        .with_item_limit(limit)
                        .with_dry_run(preview),
                );
                let result = runner.run_job_type(JobType::GraphSnapshotPrune, None);
                assert_eq!(result.outcome, RunOutcome::Failed);
                let details = result.details.ok_or("missing oversize rejection")?;
                assert_eq!(details["code"], "graph_snapshot_prune_limit_too_large");
                assert_eq!(details["dryRun"], preview);
                assert_eq!(details["durableMutation"], false);
                assert!(!database.exists());
            }
        }
        Ok(())
    }

    #[test]
    fn graph_snapshot_prune_rejects_unsupported_families_before_store_access() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        for graph_type in [
            GraphSnapshotType::SessionGraph,
            GraphSnapshotType::ProcedureGraph,
            GraphSnapshotType::EvidenceGraph,
            GraphSnapshotType::Composite,
            GraphSnapshotType::RetrievalAffinity,
        ] {
            for dry_run in [false, true] {
                let database_path = temp
                    .path()
                    .join(format!("unsupported-{graph_type}-{dry_run}.db"));
                let mut runner = ManualRunner::new(
                    RunnerOptions::new()
                        .with_database_path(database_path.clone())
                        .with_workspace_id(SCORE_WORKSPACE_ID)
                        .with_graph_snapshot_prune_type(graph_type)
                        .with_dry_run(dry_run),
                );
                let result = runner.run_job_type(JobType::GraphSnapshotPrune, None);
                ensure(
                    result.outcome,
                    RunOutcome::Failed,
                    "unsupported family fails",
                )?;
                let details = result
                    .details
                    .ok_or_else(|| "missing unsupported-family result".to_owned())?;
                ensure(
                    details["code"].as_str(),
                    Some("graph_snapshot_prune_type_unsupported"),
                    "specific rejection",
                )?;
                ensure(
                    details["dryRun"].as_bool(),
                    Some(dry_run),
                    "requested preview mode",
                )?;
                ensure(
                    details["durableMutation"].as_bool(),
                    Some(false),
                    "rejection is nonmutating",
                )?;
                ensure(
                    database_path.exists(),
                    false,
                    "rejection never opens the store",
                )?;
            }
        }
        Ok(())
    }

    #[test]
    fn manual_runner_graph_snapshot_prune_bounds_each_family_and_workspace() -> TestResult {
        let families = [
            GraphSnapshotType::MemoryLinks,
            GraphSnapshotType::CausalEvidence,
            GraphSnapshotType::RevisionDag,
            GraphSnapshotType::RuleProvenance,
            GraphSnapshotType::ContradictionSubgraph,
        ];
        for (family_index, graph_type) in families.into_iter().enumerate() {
            let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
            let database_path = temp.path().join("ee.db");
            let other_workspace = "wsp_00000000000000000000009903";
            let other_type = families[(family_index + 1) % families.len()];
            let ids = [
                "gsnap_0000000000000000000000931",
                "gsnap_0000000000000000000000932",
                "gsnap_0000000000000000000000933",
                "gsnap_0000000000000000000000934",
                "gsnap_0000000000000000000000935",
                "gsnap_0000000000000000000000936",
                "gsnap_0000000000000000000000937",
                "gsnap_0000000000000000000000938",
            ];
            {
                let connection =
                    DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
                connection.migrate().map_err(|error| error.to_string())?;
                for workspace_id in [SCORE_WORKSPACE_ID, other_workspace] {
                    connection
                        .insert_workspace(
                            workspace_id,
                            &CreateWorkspaceInput {
                                path: temp
                                    .path()
                                    .join(workspace_id)
                                    .to_string_lossy()
                                    .into_owned(),
                                name: Some("graph-family-retention".to_owned()),
                            },
                        )
                        .map_err(|error| error.to_string())?;
                }
                let cases = [
                    (GraphSnapshotStatus::Archived, "2000-01-01"),
                    (GraphSnapshotStatus::Archived, "2000-01-02"),
                    (GraphSnapshotStatus::Archived, "2999-01-01"),
                    (GraphSnapshotStatus::Valid, "2000-01-01"),
                    (GraphSnapshotStatus::Stale, "2000-01-01"),
                    (GraphSnapshotStatus::Invalid, "2000-01-01"),
                    (GraphSnapshotStatus::Archived, "2000-01-01"),
                    (GraphSnapshotStatus::Archived, "2000-01-01"),
                ];
                for (index, (status, created_at)) in cases.into_iter().enumerate() {
                    let id = ids[index];
                    connection
                        .insert_graph_snapshot(
                            id,
                            &CreateGraphSnapshotInput {
                                workspace_id: if index == 7 {
                                    other_workspace.to_owned()
                                } else {
                                    SCORE_WORKSPACE_ID.to_owned()
                                },
                                snapshot_version: usize_to_u32(index + 1),
                                schema_version: "ee.graph.snapshot.v1".to_owned(),
                                graph_type: if index == 6 { other_type } else { graph_type },
                                node_count: 2,
                                edge_count: 1,
                                metrics_json: r#"{"nodes":["a","b"],"edges":[["a","b"]]}"#
                                    .to_owned(),
                                content_hash: format!("blake3:family-prune-{index}"),
                                source_generation: 1,
                                expires_at: None,
                            },
                        )
                        .map_err(|error| error.to_string())?;
                    connection
                        .update_graph_snapshot_status(id, status)
                        .map_err(|error| error.to_string())?;
                    connection
                        .execute_raw(&format!(
                            "UPDATE graph_snapshots SET created_at = '{created_at}T00:00:00Z' \
                             WHERE id = '{id}'"
                        ))
                        .map_err(|error| error.to_string())?;
                }
                let before_cutoff = connection
                    .list_archived_graph_snapshot_prune_candidates(
                        SCORE_WORKSPACE_ID,
                        graph_type,
                        "2000-01-02T00:00:00Z",
                        100,
                    )
                    .map_err(|error| error.to_string())?;
                ensure(before_cutoff.len(), 1, "cutoff equality is retained")?;
                ensure(
                    before_cutoff[0].id.as_str(),
                    ids[0],
                    "only the strictly older same-family row is eligible",
                )?;
                connection.close().map_err(|error| error.to_string())?;
            }

            let options = RunnerOptions::new()
                .with_database_path(database_path.clone())
                .with_workspace_id(SCORE_WORKSPACE_ID)
                .with_graph_snapshot_prune_type(graph_type)
                .with_item_limit(1)
                .with_time_limit(60_000);
            let mut preview = ManualRunner::new(options.clone().with_dry_run(true));
            let result = preview.run_job_type(JobType::GraphSnapshotPrune, None);
            ensure(
                result.outcome,
                RunOutcome::Success,
                "family preview outcome",
            )?;
            let details = result
                .details
                .ok_or_else(|| "missing prune preview".to_owned())?;
            ensure(
                details["graphType"].as_str(),
                Some(graph_type.as_str()),
                "selected family",
            )?;
            ensure(
                details["candidateCount"].as_u64(),
                Some(1),
                "bounded preview",
            )?;
            ensure(
                details["prunedCount"].as_u64(),
                Some(0),
                "preview keeps rows",
            )?;
            ensure(
                details["lock"]["acquired"].as_bool(),
                Some(false),
                "preview takes no lock",
            )?;
            ensure(
                details["lock"]["holderId"].is_null(),
                true,
                "preview has no holder",
            )?;
            ensure(
                details["retentionDays"].as_i64(),
                Some(7),
                "retention window",
            )?;
            ensure(
                details["lock"]["ttlSeconds"].as_u64(),
                Some(300),
                "separate lock lease",
            )?;

            for expected_count in [1, 1, 0] {
                let mut runner = ManualRunner::new(options.clone());
                let result = runner.run_job_type(JobType::GraphSnapshotPrune, None);
                ensure(
                    result.outcome,
                    RunOutcome::Success,
                    "family durable outcome",
                )?;
                let details = result
                    .details
                    .ok_or_else(|| "missing prune result".to_owned())?;
                ensure(
                    details["prunedCount"].as_u64(),
                    Some(expected_count),
                    "bounded prune and repeated no-op",
                )?;
                ensure(
                    details["lock"]["acquired"].as_bool(),
                    Some(true),
                    "durable family lock",
                )?;
            }
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            for (index, id) in ids.into_iter().enumerate() {
                ensure(
                    connection
                        .get_graph_snapshot(id)
                        .map_err(|error| error.to_string())?
                        .is_some(),
                    index >= 2,
                    "retain young, active, invalid, stale, other-family and other-workspace rows",
                )?;
            }
            for lock_id in [
                graph_snapshot_prune_lock_id(SCORE_WORKSPACE_ID, graph_type),
                graph_snapshot_refresh_lock_id(SCORE_WORKSPACE_ID, graph_type),
            ] {
                ensure(
                    connection
                        .is_lock_held(&lock_id)
                        .map_err(|error| error.to_string())?
                        .is_none(),
                    true,
                    "family locks release after each job",
                )?;
            }
            connection.close().map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    #[test]
    fn graph_snapshot_prune_locks_allow_another_family_and_workspace() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let first = acquire_graph_snapshot_prune_lock_owner(
            &connection,
            SCORE_WORKSPACE_ID,
            GraphSnapshotType::CausalEvidence,
        )
        .map_err(|error| error.message())?;
        ensure(
            acquire_graph_snapshot_prune_lock_owner(
                &connection,
                SCORE_WORKSPACE_ID,
                GraphSnapshotType::CausalEvidence,
            )
            .is_err(),
            true,
            "same-family prune conflicts",
        )?;
        let other_family = acquire_graph_snapshot_prune_lock_owner(
            &connection,
            SCORE_WORKSPACE_ID,
            GraphSnapshotType::RuleProvenance,
        )
        .map_err(|error| error.message())?;
        let other_workspace = acquire_graph_snapshot_prune_lock_owner(
            &connection,
            "wsp_00000000000000000000009903",
            GraphSnapshotType::CausalEvidence,
        )
        .map_err(|error| error.message())?;
        drop(other_workspace);
        drop(other_family);
        drop(first);
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn manual_runner_graph_snapshot_prune_emits_operator_request_cache_evict() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        let snapshot_id = "gsnap_0000000000000000000000931";
        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: temp.path().to_string_lossy().into_owned(),
                        name: Some("graph-snapshot-prune-operator-cache".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            connection
                .insert_graph_snapshot(
                    snapshot_id,
                    &CreateGraphSnapshotInput {
                        workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                        snapshot_version: 1,
                        schema_version: "ee.graph.snapshot.v1".to_owned(),
                        graph_type: GraphSnapshotType::MemoryLinks,
                        node_count: 2,
                        edge_count: 1,
                        metrics_json: r#"{"nodes":[],"edges":[]}"#.to_owned(),
                        content_hash: "blake3:steward-prune-operator-cache".to_owned(),
                        source_generation: 1,
                        expires_at: None,
                    },
                )
                .map_err(|error| error.to_string())?;
            connection
                .update_graph_snapshot_status(snapshot_id, GraphSnapshotStatus::Archived)
                .map_err(|error| error.to_string())?;
            connection
                .execute_raw(&format!(
                    "UPDATE graph_snapshots \
                     SET created_at = '2026-05-01T00:00:00Z' \
                     WHERE id = '{snapshot_id}'"
                ))
                .map_err(|error| error.to_string())?;
            connection
                .upsert_graph_algorithm_result(&CreateGraphAlgorithmResultInput {
                    workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                    snapshot_id: snapshot_id.to_owned(),
                    algorithm: "pagerank".to_owned(),
                    params_hash: "blake3:steward-prune-operator-cache-result".to_owned(),
                    result_json: r#"{"scores":[["mem_a",0.42]]}"#.to_owned(),
                    ttl_seconds: 300,
                })
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
        }

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID);
        // Exercise the handler after job admission. A later successful run
        // must still find both the snapshot and its cached algorithm result.
        for (shutdown, limit, expected) in [
            (true, 60_000, RunOutcome::Cancelled),
            (false, 0, RunOutcome::TimedOut),
        ] {
            let runner = ManualRunner::new(
                opts.clone()
                    .with_cancellation_flag(Arc::new(AtomicBool::new(shutdown))),
            );
            let mut budget = JobBudgetState::new("prune", "2026-05-15T00:00:00Z");
            budget.add_budget(ResourceBudget::time_limit_ms(limit));
            let ((outcome, count, _, details), events) =
                capture_events(|| runner.execute_graph_snapshot_prune(&mut budget));
            ensure(outcome, expected, "interrupted prune outcome")?;
            ensure(count, Some(1), "snapshot remains eligible")?;
            ensure(
                budget.consumption.contains_key(&ResourceType::TimeMs),
                true,
                "handler accounts for elapsed time before deletion",
            )?;
            let details = details.ok_or_else(|| "missing interrupted prune details".to_owned())?;
            ensure(details["prunedCount"].as_u64(), Some(0), "no deletion")?;
            ensure(
                events.iter().any(|event| event.target == CACHE_EVICT_EVENT),
                false,
                "no eviction on interruption",
            )?;
        }
        let mut runner = ManualRunner::new(opts);

        let (result, events) = capture_events(|| {
            runner.run_job_type(
                JobType::GraphSnapshotPrune,
                Some("operator requested graph snapshot prune".to_owned()),
            )
        });

        ensure(result.outcome, RunOutcome::Success, "outcome")?;
        let details = result
            .details
            .ok_or_else(|| "graph snapshot prune details missing".to_owned())?;
        ensure(details["prunedCount"].as_u64(), Some(1), "pruned count")?;
        let event = events
            .iter()
            .find(|event| event.target == CACHE_EVICT_EVENT)
            .ok_or_else(|| "cache eviction telemetry should be emitted".to_owned())?;
        ensure(
            event.fields.get("reason").map(String::as_str),
            Some("operator_request"),
            "cache eviction reason",
        )?;
        ensure(
            event.fields.get("count").map(String::as_str),
            Some("1"),
            "cache eviction count",
        )?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        ensure(
            connection
                .list_graph_algorithm_results(SCORE_WORKSPACE_ID, snapshot_id, None)
                .map_err(|error| error.to_string())?
                .is_empty(),
            true,
            "graph algorithm result rows should be evicted by snapshot prune",
        )?;
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn manual_runner_graph_snapshot_prune_conflicts_with_refresh_lock() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join("ee.db");
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                SCORE_WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: temp.path().to_string_lossy().into_owned(),
                    name: Some("graph-snapshot-prune-conflict".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        let refresh_lock_id =
            graph_snapshot_refresh_lock_id(SCORE_WORKSPACE_ID, GraphSnapshotType::MemoryLinks);
        match connection
            .acquire_advisory_lock(
                &refresh_lock_id,
                "refresh-holder",
                Some(GRAPH_SNAPSHOT_PRUNE_LOCK_TTL_SECS),
                Some("test refresh lock"),
            )
            .map_err(|error| error.to_string())?
        {
            AcquireLockResult::Acquired(_) | AcquireLockResult::Expired { .. } => {}
            AcquireLockResult::AlreadyHeld { holder_id, .. } => {
                return Err(format!(
                    "test refresh lock unexpectedly held by {holder_id}"
                ));
            }
        }

        let opts = RunnerOptions::new()
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID);
        let mut runner = ManualRunner::new(opts);

        let result = runner.run_job_type(
            JobType::GraphSnapshotPrune,
            Some("graph snapshot prune lock conflict".to_owned()),
        );

        ensure(result.outcome, RunOutcome::Failed, "outcome")?;
        let details = result
            .details
            .ok_or_else(|| "graph snapshot prune error details missing".to_owned())?;
        ensure(
            details["code"].as_str(),
            Some("graph_snapshot_prune_lock_busy"),
            "lock conflict code",
        )?;
        ensure(
            details["message"]
                .as_str()
                .is_some_and(|message| message.contains("graph_snapshot:")),
            true,
            "lock conflict identifies refresh lock",
        )?;
        ensure(
            connection
                .is_lock_held(&graph_snapshot_prune_lock_id(
                    SCORE_WORKSPACE_ID,
                    GraphSnapshotType::MemoryLinks,
                ))
                .map_err(|error| error.to_string())?
                .is_none(),
            true,
            "prune lock should release when refresh lock acquisition fails",
        )?;
        ensure(
            connection
                .is_lock_held(&refresh_lock_id)
                .map_err(|error| error.to_string())?
                .is_some(),
            true,
            "pre-existing refresh lock should remain held",
        )?;
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn manual_runner_maintenance_cluster_uses_real_subsystems() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = temp.path().to_path_buf();
        let ee_dir = workspace_path.join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        let database_path = ee_dir.join("ee.db");
        let cache_root = workspace_path.join("pack-l2-root");
        let cache_workspace =
            cache_root.join(steward_pack_l2_workspace_component(SCORE_WORKSPACE_ID));
        fs::create_dir_all(&cache_workspace).map_err(|error| error.to_string())?;
        let cache_entry = cache_workspace.join("cluster-cache.json");
        fs::write(
            &cache_entry,
            br#"{"schema":"ee.pack.l2_cache.entry.v1","storedAtEpochSeconds":1,"body":{"stale":true}}"#,
        )
        .map_err(|error| error.to_string())?;
        let cache_root_literal = serde_json::to_string(&cache_root.to_string_lossy().to_string())
            .map_err(|error| error.to_string())?;
        fs::write(
            ee_dir.join("config.toml"),
            format!(
                "[cache.pack_l2]\ndirectory = {cache_root_literal}\nmax_bytes = 1\nmax_age_days = 30\n"
            ),
        )
        .map_err(|error| error.to_string())?;

        {
            let connection =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    SCORE_WORKSPACE_ID,
                    &CreateWorkspaceInput {
                        path: workspace_path.to_string_lossy().into_owned(),
                        name: Some("manual-runner-maintenance-cluster".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            insert_score_memory(&connection, SCORE_MEMORY_A, 0.8)?;
            insert_score_memory(&connection, SCORE_MEMORY_B, 0.7)?;
            let mut auto_link = CreateMemoryLinkInput {
                src_memory_id: SCORE_MEMORY_A.to_owned(),
                dst_memory_id: SCORE_MEMORY_B.to_owned(),
                relation: MemoryLinkRelation::Related,
                weight: 1.0,
                confidence: 1.0,
                directed: false,
                evidence_count: 1,
                last_reinforced_at: None,
                source: MemoryLinkSource::Auto,
                created_by: Some("manual-runner-cluster-test".to_owned()),
                metadata_json: Some(r#"{"schema":"test.auto_link"}"#.to_owned()),
            };
            connection
                .insert_memory_link("link_00000000000000000000009901", &auto_link)
                .map_err(|error| error.to_string())?;
            auto_link.source = MemoryLinkSource::Agent;
            auto_link.relation = MemoryLinkRelation::Supports;
            connection
                .insert_memory_link("link_00000000000000000000009902", &auto_link)
                .map_err(|error| error.to_string())?;
            connection
                .insert_curation_candidate(
                    "curate_00000000000000000000009901",
                    &CreateCurationCandidateInput {
                        workspace_id: SCORE_WORKSPACE_ID.to_owned(),
                        candidate_type: CandidateType::Consolidate.as_str().to_owned(),
                        target_memory_id: Some(SCORE_MEMORY_A.to_owned()),
                        proposed_content: Some("Prefer the canonical steward fixture.".to_owned()),
                        proposed_confidence: Some(0.82),
                        proposed_trust_class: None,
                        source_type: CandidateSource::RuleEngine.as_str().to_owned(),
                        source_id: Some(SCORE_MEMORY_B.to_owned()),
                        reason: "manual runner cluster fixture".to_owned(),
                        confidence: 0.82,
                        status: Some("pending".to_owned()),
                        created_at: Some("2026-05-01T00:00:00Z".to_owned()),
                        ttl_expires_at: None,
                        derivation_source_refs_json: None,
                        derivation_metadata_json: None,
                    },
                )
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
        }

        let opts = RunnerOptions::new()
            .with_workspace_path(workspace_path.clone())
            .with_database_path(database_path.clone())
            .with_workspace_id(SCORE_WORKSPACE_ID)
            .with_structural_decay(false)
            .with_actor("manual-runner-cluster-test");
        let mut runner = ManualRunner::new(opts);

        let cache = runner.run_job_type(JobType::CachePruning, Some("cluster cache".to_owned()));
        ensure(cache.outcome, RunOutcome::Success, "cache outcome")?;
        let cache_details = cache
            .details
            .ok_or_else(|| "cache pruning details missing".to_owned())?;
        ensure(
            cache_details["filesDeleted"].as_u64(),
            Some(1),
            "cache files deleted",
        )?;
        ensure(
            cache_details["durableMutation"].as_bool(),
            Some(true),
            "cache durable mutation",
        )?;
        ensure(cache_entry.exists(), false, "cache entry pruned")?;

        let garbage =
            runner.run_job_type(JobType::GarbageCollection, Some("cluster gc".to_owned()));
        ensure(garbage.outcome, RunOutcome::Success, "garbage outcome")?;
        let garbage_details = garbage
            .details
            .ok_or_else(|| "garbage collection details missing".to_owned())?;
        ensure(
            garbage_details["autoMemoryLinksCollected"].as_u64(),
            Some(1),
            "auto links collected",
        )?;
        ensure(
            garbage_details["durableMutation"].as_bool(),
            Some(true),
            "garbage durable mutation",
        )?;

        let integrity = runner.run_job_type(
            JobType::IntegrityCheck,
            Some("cluster integrity".to_owned()),
        );
        ensure(integrity.outcome, RunOutcome::Success, "integrity outcome")?;
        let integrity_details = integrity
            .details
            .ok_or_else(|| "integrity details missing".to_owned())?;
        ensure(
            integrity_details["healthy"].as_bool(),
            Some(true),
            "integrity healthy",
        )?;
        ensure(
            integrity_details["sqliteIntegrity"]["passed"].as_bool(),
            Some(true),
            "sqlite integrity passed",
        )?;

        let storage =
            runner.run_job_type(JobType::StorageCompact, Some("cluster compact".to_owned()));
        ensure(storage.outcome, RunOutcome::Success, "storage outcome")?;
        let storage_details = storage
            .details
            .ok_or_else(|| "storage compact details missing".to_owned())?;
        ensure(
            storage_details["operation"].as_str(),
            Some("vacuum_optimize_checkpoint"),
            "storage operation",
        )?;
        ensure(
            storage_details["durableMutation"].as_bool(),
            Some(true),
            "storage durable mutation",
        )?;

        let backup = runner.run_job_type(JobType::BackupExport, Some("cluster backup".to_owned()));
        ensure(
            backup.outcome,
            RunOutcome::Success,
            &format!("backup outcome: {backup:?}"),
        )?;
        let backup_details = backup
            .details
            .ok_or_else(|| "backup details missing".to_owned())?;
        ensure(
            backup_details["operation"].as_str(),
            Some("backup_create"),
            "backup operation",
        )?;
        ensure(
            backup_details["status"].as_str(),
            Some("completed"),
            "backup status",
        )?;
        let backup_path = backup_details["backupPath"]
            .as_str()
            .ok_or_else(|| "backup path missing".to_owned())?;
        ensure(
            Path::new(backup_path).is_dir(),
            true,
            "backup directory exists",
        )?;

        let curation =
            runner.run_job_type(JobType::CurationReview, Some("cluster curation".to_owned()));
        ensure(curation.outcome, RunOutcome::Success, "curation outcome")?;
        let curation_details = curation
            .details
            .ok_or_else(|| "curation details missing".to_owned())?;
        ensure(
            curation_details["command"].as_str(),
            Some("curate disposition"),
            "curation command",
        )?;
        ensure(
            curation_details["summary"]["totalCandidates"].as_u64(),
            Some(1),
            "curation candidate count",
        )?;

        let connection =
            DbConnection::open_file(database_path).map_err(|error| error.to_string())?;
        let remaining_links = connection
            .list_all_memory_links(None)
            .map_err(|error| error.to_string())?;
        ensure(
            remaining_links
                .iter()
                .any(|link| link.source == MemoryLinkSource::Auto.as_str()),
            false,
            "auto links removed",
        )?;
        ensure(
            remaining_links
                .iter()
                .any(|link| link.source == MemoryLinkSource::Agent.as_str()),
            true,
            "agent links retained",
        )?;
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn job_run_result_json() {
        let result = JobRunResult {
            job_id: "job-test".to_owned(),
            job_type: JobType::HealthCheck,
            outcome: RunOutcome::Success,
            duration_ms: 42,
            items_processed: Some(1),
            error: None,
            budget_summary: None,
            details: Some(json!({"schema": "test.details.v1"})),
            dry_run: false,
        };

        let json = result.data_json();
        assert_eq!(json["jobId"], "job-test");
        assert_eq!(json["outcome"], "success");
        assert_eq!(json["durationMs"], 42);
        assert_eq!(json["details"]["schema"], "test.details.v1");
    }

    #[test]
    fn runner_report_json_has_schema() {
        let report = RunnerReport {
            results: vec![],
            total_duration_ms: 0,
            succeeded: 0,
            failed: 0,
            skipped: 0,
            was_cancelled: false,
            started_at: "2026-04-30T12:00:00Z".to_owned(),
            completed_at: "2026-04-30T12:00:01Z".to_owned(),
        };

        let json = report.data_json();
        assert_eq!(json["schema"], RUNNER_REPORT_SCHEMA_V1);
        assert_eq!(json["command"], "steward run");
    }

    #[test]
    fn runner_report_all_succeeded() {
        let report_success = RunnerReport {
            results: vec![],
            total_duration_ms: 0,
            succeeded: 2,
            failed: 0,
            skipped: 0,
            was_cancelled: false,
            started_at: "2026-04-30T12:00:00Z".to_owned(),
            completed_at: "2026-04-30T12:00:01Z".to_owned(),
        };
        assert!(report_success.all_succeeded());

        let report_fail = RunnerReport {
            results: vec![],
            total_duration_ms: 0,
            succeeded: 1,
            failed: 1,
            skipped: 0,
            was_cancelled: false,
            started_at: "2026-04-30T12:00:00Z".to_owned(),
            completed_at: "2026-04-30T12:00:01Z".to_owned(),
        };
        assert!(!report_fail.all_succeeded());
    }

    #[test]
    fn runner_report_human_summary() {
        let report = RunnerReport {
            results: vec![JobRunResult {
                job_id: "job-001".to_owned(),
                job_type: JobType::HealthCheck,
                outcome: RunOutcome::Success,
                duration_ms: 10,
                items_processed: Some(1),
                error: None,
                budget_summary: None,
                details: None,
                dry_run: false,
            }],
            total_duration_ms: 10,
            succeeded: 1,
            failed: 0,
            skipped: 0,
            was_cancelled: false,
            started_at: "2026-04-30T12:00:00Z".to_owned(),
            completed_at: "2026-04-30T12:00:01Z".to_owned(),
        };

        let human = report.human_summary();
        assert!(human.contains("Steward Run Report"));
        assert!(human.contains("job-001"));
        assert!(human.contains("success"));
    }

    #[test]
    fn manual_runner_skip_completed_job() -> TestResult {
        let opts = RunnerOptions::new();
        let mut runner = ManualRunner::new(opts);

        let job_id = runner.schedule(JobType::HealthCheck, JobPriority::Normal, None);

        // Run once
        let _ = runner.run_job(&job_id, "2026-04-30T12:00:00Z");

        // Try to run again - should skip
        let result = runner
            .run_job(&job_id, "2026-04-30T12:00:01Z")
            .ok_or_else(|| "manual runner skipped result missing".to_string())?;
        assert_eq!(result.outcome, RunOutcome::Skipped);
        assert!(result.error.is_some());
        Ok(())
    }

    // ========================================================================
    // EE-244: Job Diagnostic Output Tests
    // ========================================================================

    #[test]
    fn job_diagnostic_schema_is_stable() -> TestResult {
        ensure(
            JOB_DIAGNOSTIC_SCHEMA_V1,
            "ee.steward.job_diagnostic.v1",
            "diagnostic schema constant",
        )
    }

    #[test]
    fn diagnostic_severity_as_str() -> TestResult {
        ensure(DiagnosticSeverity::Info.as_str(), "info", "info")?;
        ensure(DiagnosticSeverity::Warning.as_str(), "warning", "warning")?;
        ensure(DiagnosticSeverity::Error.as_str(), "error", "error")
    }

    #[test]
    fn health_status_as_str() -> TestResult {
        ensure(HealthStatus::Healthy.as_str(), "healthy", "healthy")?;
        ensure(HealthStatus::Degraded.as_str(), "degraded", "degraded")?;
        ensure(HealthStatus::Unhealthy.as_str(), "unhealthy", "unhealthy")
    }

    #[test]
    fn job_diagnostic_data_json() {
        let diag = JobDiagnostic::new("TEST_CODE", DiagnosticSeverity::Warning, "Test message")
            .with_suggestion("Do something")
            .for_job("job-001");

        let json = diag.data_json();

        assert_eq!(json["code"], "TEST_CODE");
        assert_eq!(json["severity"], "warning");
        assert_eq!(json["message"], "Test message");
        assert_eq!(json["suggestion"], "Do something");
        assert_eq!(json["jobId"], "job-001");
    }

    #[test]
    fn diagnose_empty_ledger() {
        let ledger = JobLedger::new();
        let report = diagnose_ledger(&ledger);

        assert_eq!(report.health, HealthStatus::Healthy);
        assert_eq!(report.summary.jobs_analyzed, 0);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "STEWARD_LEDGER_EMPTY")
        );
    }

    #[test]
    fn diagnose_ledger_with_failed_job() {
        let mut ledger = JobLedger::new();
        let mut job = Job::new("job-001", JobType::HealthCheck, "2026-04-30T12:00:00Z");
        job.fail("2026-04-30T12:00:01Z", "Test failure");
        ledger.add_job(job);

        let report = diagnose_ledger(&ledger);

        assert_eq!(report.health, HealthStatus::Unhealthy);
        assert_eq!(report.summary.error_count, 1);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "STEWARD_JOB_FAILED")
        );
    }

    #[test]
    fn diagnose_ledger_with_running_job() {
        let mut ledger = JobLedger::new();
        let mut job = Job::new("job-001", JobType::HealthCheck, "2026-04-30T12:00:00Z");
        job.start("2026-04-30T12:00:00Z");
        ledger.add_job(job);

        let report = diagnose_ledger(&ledger);

        assert_eq!(report.health, HealthStatus::Degraded);
        assert_eq!(report.summary.warning_count, 1);
    }

    #[test]
    fn diagnose_ledger_with_cancelled_job_warns() {
        let mut ledger = JobLedger::new();
        let mut job = Job::new("job-001", JobType::HealthCheck, "2026-04-30T12:00:00Z");
        job.cancel("2026-04-30T12:00:01Z");
        ledger.add_job(job);

        let report = diagnose_ledger(&ledger);

        assert_eq!(report.health, HealthStatus::Degraded);
        assert_eq!(report.summary.warning_count, 1);
        assert_eq!(report.summary.jobs_with_issues, 1);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.code == "STEWARD_JOB_CANCELLED")
        );
    }

    #[test]
    fn diagnostic_report_json_has_required_fields() {
        let ledger = JobLedger::new();
        let report = diagnose_ledger(&ledger);
        let json = report.data_json();

        assert_eq!(json["schema"], JOB_DIAGNOSTIC_SCHEMA_V1);
        assert_eq!(json["command"], "steward diag");
        assert!(json["health"].is_string());
        assert!(json["summary"].is_object());
        assert!(json["diagnostics"].is_array());
    }

    #[test]
    fn diagnostic_report_human_summary() {
        let ledger = JobLedger::new();
        let report = diagnose_ledger(&ledger);
        let human = report.human_summary();

        assert!(human.contains("Job Diagnostics"));
        assert!(human.contains("Health:"));
        assert!(human.contains("Summary:"));
    }

    #[test]
    fn job_duration_calculated_from_timestamps() -> TestResult {
        // Bug: eidetic_engine_cli-s048 - was returning hardcoded zero
        let mut job = Job::new("job-dur-001", JobType::HealthCheck, "2026-04-30T12:00:00Z");
        job.start("2026-04-30T12:00:01.000Z");
        job.complete("2026-04-30T12:00:03.500Z", Some(10));

        ensure(job.duration_ms, Some(2500), "duration should be 2500ms")?;

        let json = job.data_json();
        ensure(
            json["durationMs"].as_u64(),
            Some(2500),
            "JSON durationMs should be 2500",
        )
    }

    #[test]
    fn job_duration_handles_failed_job() -> TestResult {
        let mut job = Job::new("job-dur-002", JobType::IndexRebuild, "2026-04-30T10:00:00Z");
        job.start("2026-04-30T10:00:00.100Z");
        job.fail("2026-04-30T10:00:05.600Z", "index corruption");

        ensure(
            job.duration_ms,
            Some(5500),
            "failed job duration should be 5500ms",
        )
    }

    #[test]
    fn job_duration_none_without_start() {
        let mut job = Job::new("job-dur-003", JobType::DecaySweep, "2026-04-30T08:00:00Z");
        // Complete without starting (edge case)
        job.completed_at = Some("2026-04-30T08:00:10Z".to_string());
        job.calculate_duration();

        assert!(
            job.duration_ms.is_none(),
            "duration should be None without started_at"
        );
    }

    // ========================================================================
    // Background Scheduler (bd-2ohzq)
    // ========================================================================

    #[test]
    fn background_scheduler_wait_retains_deadline_after_early_unpark() {
        let worker = std::thread::spawn(|| {
            let shutdown = AtomicBool::new(false);
            let deadline = Instant::now() + Duration::from_millis(30);
            // Queue the token before the scheduler parks. It must consume the
            // wake and wait again, never treating a wake as permission to tick.
            std::thread::current().unpark();
            assert!(wait_for_background_scheduler_tick(&shutdown, deadline));
            assert!(Instant::now() >= deadline);
            assert!(!shutdown.load(Ordering::Acquire));
        });
        worker.join().expect("scheduler wait must not panic");
    }

    #[test]
    fn background_scheduler_wait_checks_shutdown_before_expired_deadline() {
        let shutdown = AtomicBool::new(true);
        assert!(
            !wait_for_background_scheduler_tick(&shutdown, Instant::now()),
            "shutdown must prevent a tick even when its deadline has arrived"
        );
    }

    #[test]
    fn background_scheduler_exits_promptly_when_shutdown_fires() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_for_thread = Arc::clone(&shutdown);

        // Signal shutdown after a short delay (well within any test timeout).
        let signal_thread = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(150));
            shutdown_for_thread.store(true, Ordering::SeqCst);
        });

        // The scheduler exits once the shutdown signal fires.
        // A non-existent workspace causes the first tick to skip gracefully.
        run_daemon_background_scheduler(
            "/tmp/ee-bg-sched-test-nonexistent-workspace",
            Arc::clone(&shutdown),
        );

        signal_thread.join().expect("signal thread must not panic");
        assert!(
            shutdown.load(Ordering::Relaxed),
            "shutdown signal must be set after scheduler returns"
        );
    }

    #[test]
    fn manual_runner_executes_opt_in_journal_retention_dry_run_and_apply() -> TestResult {
        use crate::core::workspace::{ensure_bound_workspace, stable_workspace_id};
        use crate::db::{DbConnection, StoredJournalEntry, audit_actions};

        let temp_dir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace_path = temp_dir
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let ee_dir = workspace_path.join(".ee");
        std::fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        std::fs::write(
            ee_dir.join("config.toml"),
            "[journal]\nretention_days = 10\n",
        )
        .map_err(|error| error.to_string())?;
        let db_path = ee_dir.join("ee.db");

        let conn = DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        let workspace_id = ensure_bound_workspace(
            &conn,
            &stable_workspace_id(&workspace_path),
            &[workspace_path.as_path()],
        )
        .map_err(|error| error.to_string())?;

        let old_ts = (Utc::now() - ChronoDuration::days(30))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let fresh_ts = (Utc::now() - ChronoDuration::days(2))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        for (id, ts) in [("jrn_steward_old", old_ts), ("jrn_steward_fresh", fresh_ts)] {
            conn.insert_journal_entry_for_recovery(&StoredJournalEntry {
                entry_id: id.to_owned(),
                workspace_id: workspace_id.clone(),
                agent_name: Some("StewardTest".to_owned()),
                session_key: None,
                kind: "note".to_owned(),
                source: "manual".to_owned(),
                body: format!("steward retention body {id}"),
                structured: None,
                redaction_report: r#"{"applied":false,"classes":[],"spanCount":0}"#.to_owned(),
                instruction_risk: "none".to_owned(),
                created_at: ts,
                distilled_at: None,
                tombstoned_at: None,
            })
            .map_err(|error| error.to_string())?;
        }
        conn.close().map_err(|error| error.to_string())?;

        // Dry run via ManualRunner previews without mutating.
        let mut dry_runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(&workspace_path)
                .with_database_path(&db_path)
                .with_dry_run(true),
        );
        let dry_res = dry_runner.run_job_type(JobType::JournalRetention, None);
        ensure(dry_res.outcome, RunOutcome::Success, "dry run succeeds")?;
        let dry_details = dry_res
            .details
            .as_ref()
            .ok_or_else(|| "missing dry-run details".to_owned())?;
        ensure(
            dry_details["schema"].as_str(),
            Some("ee.steward.journal_retention.v1"),
            "dry-run schema",
        )?;
        ensure(
            dry_details["status"].as_str(),
            Some("previewed"),
            "dry-run status",
        )?;
        ensure(
            dry_details["durableMutation"].as_bool(),
            Some(false),
            "dry-run durableMutation false",
        )?;
        ensure(
            dry_details["retentionDays"].as_u64(),
            Some(10),
            "dry-run retentionDays",
        )?;
        ensure(
            dry_details["eligibleCount"].as_u64(),
            Some(1),
            "dry-run eligibleCount",
        )?;
        ensure(
            dry_details["tombstonedCount"].as_u64(),
            Some(0),
            "dry-run tombstonedCount",
        )?;

        // Live run tombstones the old entry and emits one audit row.
        let mut live_runner = ManualRunner::new(
            RunnerOptions::new()
                .with_workspace_path(&workspace_path)
                .with_database_path(&db_path)
                .with_dry_run(false),
        );
        let live_res = live_runner.run_job_type(JobType::JournalRetention, None);
        ensure(live_res.outcome, RunOutcome::Success, "live run succeeds")?;
        let live_details = live_res
            .details
            .as_ref()
            .ok_or_else(|| "missing live details".to_owned())?;
        ensure(
            live_details["status"].as_str(),
            Some("applied"),
            "live status",
        )?;
        ensure(
            live_details["durableMutation"].as_bool(),
            Some(true),
            "live durableMutation true",
        )?;
        ensure(
            live_details["tombstonedCount"].as_u64(),
            Some(1),
            "live tombstonedCount",
        )?;

        let verify = DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
        let old_row = verify
            .get_journal_entry(&workspace_id, "jrn_steward_old")
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "old row must stay present (tombstoned, not deleted)".to_owned())?;
        ensure(
            old_row.tombstoned_at.is_some(),
            true,
            "old row tombstoned_at set",
        )?;
        let fresh_row = verify
            .get_journal_entry(&workspace_id, "jrn_steward_fresh")
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "fresh row missing".to_owned())?;
        ensure(
            fresh_row.tombstoned_at.is_none(),
            true,
            "fresh row untouched",
        )?;
        let audits: Vec<_> = verify
            .list_audit_entries(Some(&workspace_id), Some(100))
            .map_err(|error| error.to_string())?
            .into_iter()
            .filter(|entry| entry.action == audit_actions::JOURNAL_RETENTION_TOMBSTONE)
            .collect();
        ensure(audits.len(), 1, "one journal.retention.tombstone audit row")?;
        verify.close().map_err(|error| error.to_string())?;
        Ok(())
    }
}
