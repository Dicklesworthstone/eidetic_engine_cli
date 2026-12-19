//! Capability-narrowed command context.
//!
//! Every command handler accepts a [`CommandContext`] that bundles
//! - the active [`WorkspaceLocation`] (produced by EE-023),
//! - the per-request [`RequestBudget`] (EE-010), and
//! - a [`CapabilitySet`] naming which subsystems the handler may touch
//!   and at what [`AccessLevel`].
//!
//! Narrowing is element-wise `min` against a mask, so capabilities can
//! only contract — never widen — as control flows from the CLI entry
//! point down into subsystems. The narrowing law (`narrow(a, mask) ≤ a`
//! on every axis, with `≤` ordered as `None < Read < Write`) is the
//! load-bearing invariant: a downstream handler that holds a `Read`
//! capability for `db` cannot accidentally execute a write because the
//! narrow operation never produces a higher level than the input.
//!
//! EE-011 (this bead) ships only the type and its math. The wiring
//! that constructs a `CommandContext` from CLI arguments + workspace
//! discovery + a default capability set per command lives in EE-005 /
//! EE-018. The mapping from a capability denial to a stable
//! `degraded[]` code (e.g. `policy_capability_denied`) belongs to
//! EE-006 / EE-016. Strict scope: this module must not depend on any
//! of those landing first.

#[cfg(test)]
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
#[cfg(unix)]
use rustix::fs::{FlockOperation, flock};
#[cfg(unix)]
use rustix::io::Errno;
use sqlmodel_core::Value as SqlValue;

use crate::cache::hotset::{
    MemoryStorageTier, MemoryTierAssignment, MemoryTierInput, MemoryTierPolicyConfig,
    assign_memory_storage_tiers,
};
use crate::cache::pack_l2::{
    DEFAULT_MAX_BYTES as PACK_L2_DEFAULT_MAX_BYTES, PackL2Cache, PackL2CacheError,
    PackL2CacheLookup, PackL2CacheMiss, PackL2CacheMissReason, PackL2CacheOptions,
    PackL2CompressionHit, PackL2WriteOutcome,
};
use crate::config::{
    ConfigFile, EnvVar, GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY,
    GRAPH_FEATURE_PACK_DNA_ENABLED_KEY, GRAPH_FEATURE_PPR_ENABLED_KEY,
    GRAPH_FEATURE_PROXIMITY_ENABLED_KEY, GRAPH_PACK_DNA_MAX_EDGES_KEY,
    GRAPH_PACK_DNA_MAX_ITEMS_KEY, ReadPoolConfig, WorkspaceLocation, env_var_is_set,
    parse_env_bool_flag, read_env_var,
};
use crate::core::budget::RequestBudget;
use crate::core::focus::{focus_state_hash, focus_state_path, read_active_focus_state};
use crate::core::index::{
    prepare_read_only_search_embedder_for_workspace, prepare_search_embedder_for_workspace,
    validate_index_corpus_compatibility_for_lexical_search,
};
use crate::core::memory_drift::{
    GitDriftProbe, MemoryDriftSelectionHint, memory_drift_selection_hint_for_memory,
    memory_drift_selection_hint_for_memory_with_anchors,
};
use crate::core::memory_scope::{
    MemoryScopeContext, MeshDisplayProvenance, MeshQueryVisibility, mesh_query_visibility,
};
use crate::core::named_context_profile::{
    ContextProfileBudgetCeiling, NamedContextProfileError, NamedContextProfileInput,
    ResolvedContextProfile, resolve_named_context_profile,
};
use crate::core::profile::{RuntimeProfileReport, runtime_profile_for_workspace};
use crate::core::search::{
    PERFORMANCE_EXPLAIN_SCHEMA_V1, ScoreSource, SearchAdvisoryDeliveryReservation,
    SearchAdvisorySession, SearchDegradation, SearchError, SearchHit, SearchOptions,
    SearchPerformanceTrace, SearchReport, SearchSourceMode, SearchStatus,
    SearchWorkspaceProbeState, elapsed_timing_json, map_frankensearch_error,
    model_free_search_generation_possible, performance_redaction_json,
    prepare_model_free_search_generation, query_observation_json,
    reconcile_search_index_before_read_with_cx, resolve_search_rerank_runtime_posture,
    run_context_search_with_prepared_generation,
    search_advisory_snapshot_data_json_with_delivery_reservation, search_degraded_data_json,
};
#[cfg(test)]
use crate::db::StoredProceduralRule;
use crate::db::read_pool::{
    PoolConfig, PoolStats, READ_POOL_ACQUIRE_TIMEOUT_CODE, READ_POOL_UNDERSIZED_CODE,
    READ_POOL_UNDERSIZED_P99_THRESHOLD, READ_POOL_UNDERSIZED_SAMPLE_FLOOR, ReadConnectionPool,
    SnapshotPin, SnapshotPinMetadata, registered_process_read_pool,
};
use crate::db::{
    CreatePackBaselineInput, CreatePackEvidenceItemInput, CreatePackItemInput,
    CreatePackOmissionInput, CreatePackRecordInput, CreatePackTaskLensInput, DatabaseConfig,
    DbConnection, PackRecordInsertTimings, StoredAgentContextProfileForPack, StoredMemory,
};
use crate::models::degradation::{
    GRAPH_PACK_DNA_TIMEOUT_CODE, GRAPH_PPR_EMPTY_SEED_SET_CODE, GRAPH_PPR_SNAPSHOT_STALE_CODE,
};
use crate::models::{
    AGENT_CONTEXT_PROFILE_SCHEMA_V1, AGENT_PROFILE_BIAS_CAP, AGENT_PROFILE_COLD_START_OUTCOMES,
    AgentContextProfileCounts, ContextProfileHitsBoostWeights, ContextProfileObjective,
    EmbedBackend, EvidenceId, GLOBAL_MEMORY_SCOPE_TAG, MemoryId, MemoryScope, MemoryScopeStats,
    MemorySentinelResultStatus, PACK_SCHEMA_V2, PackId, ProvenanceUri, RedactionLevel, RuleId,
    TrustClass, UnitScore, posture_for_trust_class,
};
use crate::pack::PackScoreBreakdown;
use crate::pack::{
    ConflictKind, ConflictRecommendedAction, ConsensusConflictReport, ContextPackProfile,
    ContextRequest, ContextRequestInput, ContextResponse, ContextResponseDegradation,
    ContextResponsePagination, ContextResponseSeverity, PACK_ATTEMPT_FAMILY_MULTIPLICITY_SCHEMA_V1,
    PACK_COMMAND, PackAdmissionPosture, PackAssemblySlo, PackAssemblySloActuals,
    PackAttemptFamilyMembershipSnapshot, PackAttemptFamilyMultiplicitySnapshot, PackCandidate,
    PackCandidateInput, PackCoordinationSnapshot, PackDraft, PackDraftItem, PackEvidenceItem,
    PackFreshnessAnchorFacet, PackFreshnessFacet, PackItemLifecycle, PackOmission,
    PackOmissionReason, PackProvenance, PackRejectionStage, PackResourceProfile, PackSection,
    PackTrustPosture, PackTrustSignal, TokenBudget, WhyNotSelectedInput, WhyNotSelectedReport,
    assemble_draft_with_profile_and_options_seeded,
    assemble_draft_with_resolved_profile_and_options_seeded,
    budget_classifier::{AdaptiveBudgetDecision, AdaptiveBudgetInput, classify_adaptive_budget},
    estimate_tokens_default, pack_item_provenance_json, redact_pack_provenance_text,
};
use crate::runtime::determinism::{Deterministic, Seed};
use crate::search::RuleIndexProjection;
use crate::search::query::QueryExclusions;
use crate::util::radix_ulid_sort::{
    sort_by_ulid_payload_or_lexical, sort_slice_by_ulid_payload_or_lexical,
};

#[path = "context_turn.rs"]
mod turn;

#[path = "context_why_not.rs"]
mod why_not;
use why_not::OmissionCause;
pub use why_not::{
    TypedWhyNotSelectedReport, WHY_NOT_SELECTED_SCHEMA_V2, WhyNotEntity, WhyNotEntityScores,
    WhyNotEntityTokenFrontier, explain_why_not_entity_default, parse_why_not_entity,
};

static PACK_HASH_LOG_RUN_INDEX: AtomicU64 = AtomicU64::new(0);
static PACK_SLOT_PROCESS_GATES: OnceLock<Mutex<BTreeSet<PathBuf>>> = OnceLock::new();
static CONTEXT_PROXIMITY_TREE_CACHE: OnceLock<RwLock<Option<CachedContextProximityTree>>> =
    OnceLock::new();
const PACK_SLOT_RETRY_AFTER_MS: u64 = 250;
/// Wall-clock budget for one pack-pipeline command.
///
/// RELEASE IS UNCHANGED at the interactive 60 seconds. Debug gets the same
/// headroom `SEARCH_REQUEST_TIMEOUT` already grants itself (src/core/search.rs:142)
/// for the reason stated there: Frankensearch's unoptimized CPU work "can exceed
/// the release budget even for tiny fixtures".
///
/// Pack CALLS search, so a flat 60 s here was internally inconsistent with its own
/// dependency's stated requirement: in a debug build pack was cancelled by its own
/// wrapper while the search beneath it was still inside its sanctioned 300 s. The
/// corpus size is not the lever -- the comment above says "even for tiny fixtures",
/// and bd-bka39 measured it on a published index of THREE documents:
///
///     ee pack ... --candidate-pool 1   exit 130
///     {"code":"cancelled","message":"Deadline exceeded.",
///      "details":{"cancelKind":"deadline","cancelClass":"budget_exhausted"}}
///
/// Keeping release at 60 s deliberately: a genuine pack performance regression must
/// still fail a release gate. This only stops a debug test binary from being killed
/// by a budget its own retrieval layer does not accept.
#[cfg(not(debug_assertions))]
const PACK_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
#[cfg(debug_assertions)]
const PACK_COMMAND_TIMEOUT: Duration = Duration::from_secs(300);
#[allow(dead_code, reason = "staged for bd-ndzfg.3 L2 cache wiring")]
/// v12: bind concrete store/scope identity in addition to executed selection
/// policies, and miss responses written before pack-hash input v7 (ADR 0087 §8).
pub(crate) const PACK_L2_CACHE_KEY_SCHEMA_V12: &str = "ee.pack.l2_cache_key.v12";
const PACK_L2_CONTEXT_RESPONSE_SCHEMA_V4: &str = "ee.pack.l2_context_response.v4";
const CONTEXT_SEARCH_ADVISORY_SNAPSHOT_SCHEMA_V1: &str = "ee.context.search_advisory_snapshot.v1";
pub const DEFAULT_CONTEXT_PPR_WEIGHT: f32 = 0.30;
const CONTEXT_CHANGED_SYMBOL_BOOST: f32 = 0.05;
const CONTEXT_MEMORY_TIER_HOT_BOOST: f32 = 0.025;
const CONTEXT_MEMORY_TIER_WARM_BOOST: f32 = 0.010;
const CONTEXT_CHANGED_SYMBOL_ADJACENCY_LINE_WINDOW: u32 = 20;

#[derive(Clone, Debug)]
struct CachedContextProximityTree {
    projection_hash: blake3::Hash,
    tree: Arc<crate::graph::gomory_hu::GomoryHuTree>,
}

#[derive(Debug)]
struct PackSlotGuard {
    path: PathBuf,
    _file: File,
}

impl Drop for PackSlotGuard {
    fn drop(&mut self) {
        release_pack_slot_process_gate(&self.path);
    }
}

#[derive(Debug)]
enum PackSlotAcquisition {
    Acquired {
        guard: PackSlotGuard,
        queue_depth: usize,
        concurrent_pack_max: usize,
    },
    LimitReached {
        retry_after_ms: u64,
        queue_depth: usize,
        concurrent_pack_max: usize,
    },
    Unavailable {
        path: PathBuf,
        message: String,
    },
    /// `--read-only` / `--no-persist` must not create `.ee/pack-slots` locks.
    /// Concurrent LimitReached otherwise empties the candidate set and forks
    /// `pack.hash` (bd-reality-core-convergence-1azkt.2).
    ///
    /// Observe existing slots through `PackAssemblySlo::admission` only.
    /// `degraded[]` is hash-bearing, so reporting contention there or emptying
    /// the candidate set would make a read-only pack depend on machine load.
    /// An unavailable observation stays `None`, not a false admission.
    Bypassed {
        admission: Option<PackAdmissionPosture>,
    },
}

fn pack_slot_process_gates() -> &'static Mutex<BTreeSet<PathBuf>> {
    PACK_SLOT_PROCESS_GATES.get_or_init(|| Mutex::new(BTreeSet::new()))
}

fn try_acquire_pack_slot_process_gate(path: &Path) -> bool {
    let mut active_paths = pack_slot_process_gates()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    active_paths.insert(path.to_path_buf())
}

fn release_pack_slot_process_gate(path: &Path) {
    let mut active_paths = pack_slot_process_gates()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    active_paths.remove(path);
}

/// Observe admission without creating files, reserving a process slot, or
/// retaining a lock. This is a point-in-time observation, not a reservation.
fn probe_pack_slot_admission(
    workspace_path: &Path,
    profile: PackResourceProfile,
) -> Result<PackAdmissionPosture, String> {
    let concurrent_pack_max = profile.budget_class().concurrent_pack_max;
    let slots_dir = workspace_path.join(".ee").join("pack-slots");
    ensure_pack_slot_path_is_not_symlink(&slots_dir, "pack slot directory")?;

    let mut queue_depth = 0_usize;
    for slot_index in 0..concurrent_pack_max {
        let slot_path = slots_dir.join(format!("{}-{slot_index:02}.lock", profile.as_str()));
        ensure_pack_slot_path_is_not_symlink(&slot_path, "pack slot lock")?;
        ensure_pack_slot_path_is_regular_or_missing(&slot_path, "pack slot lock")?;
        let process_slot_held = pack_slot_process_gates()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(&slot_path);
        if process_slot_held {
            queue_depth = queue_depth.saturating_add(1);
            continue;
        }

        let mut options = OpenOptions::new();
        options.read(true);
        configure_pack_slot_lock_options(&mut options);
        let file = match options.open(&slot_path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(PackAdmissionPosture::admitted(
                    queue_depth,
                    concurrent_pack_max,
                ));
            }
            Err(error) => {
                return Err(format!(
                    "Failed to observe pack slot lock '{}': {error}",
                    slot_path.display()
                ));
            }
        };
        let metadata = file.metadata().map_err(|error| {
            format!(
                "Failed to inspect opened pack slot lock '{}': {error}",
                slot_path.display()
            )
        })?;
        if !metadata.is_file() {
            return Err(format!(
                "Refusing to observe pack slot lock '{}': path is not a regular file",
                slot_path.display()
            ));
        }

        // Writers hold exclusive locks. Shared probes detect those holders
        // without making simultaneous read-only observers block each other.
        // The read-only descriptor and its transient lock drop before return.
        #[cfg(unix)]
        if let Err(error) = flock(&file, FlockOperation::NonBlockingLockShared) {
            if error == Errno::WOULDBLOCK || error == Errno::AGAIN {
                queue_depth = queue_depth.saturating_add(1);
                continue;
            }
            return Err(format!(
                "Failed to probe pack slot lock '{}': {error}",
                slot_path.display()
            ));
        }
        return Ok(PackAdmissionPosture::admitted(
            queue_depth,
            concurrent_pack_max,
        ));
    }

    Ok(PackAdmissionPosture::backoff(
        queue_depth,
        concurrent_pack_max,
        PACK_SLOT_RETRY_AFTER_MS,
    ))
}

fn try_acquire_pack_slot(
    workspace_path: &Path,
    profile: PackResourceProfile,
) -> PackSlotAcquisition {
    let budget = profile.budget_class();
    let slots_dir = workspace_path.join(".ee").join("pack-slots");
    if let Err(message) = ensure_pack_slot_path_is_not_symlink(&slots_dir, "pack slot directory") {
        return PackSlotAcquisition::Unavailable {
            path: slots_dir,
            message,
        };
    }
    if let Err(error) = std::fs::create_dir_all(&slots_dir) {
        return PackSlotAcquisition::Unavailable {
            path: slots_dir,
            message: format!("Failed to create pack slot directory: {error}"),
        };
    }
    if let Err(message) = ensure_pack_slot_path_is_not_symlink(&slots_dir, "pack slot directory") {
        return PackSlotAcquisition::Unavailable {
            path: slots_dir,
            message,
        };
    }

    let mut queue_depth = 0_usize;
    for slot_index in 0..budget.concurrent_pack_max {
        let slot_path = slots_dir.join(format!("{}-{slot_index:02}.lock", profile.as_str()));
        if let Err(message) = ensure_pack_slot_path_is_not_symlink(&slot_path, "pack slot lock") {
            return PackSlotAcquisition::Unavailable {
                path: slot_path,
                message,
            };
        }
        if let Err(message) =
            ensure_pack_slot_path_is_regular_or_missing(&slot_path, "pack slot lock")
        {
            return PackSlotAcquisition::Unavailable {
                path: slot_path,
                message,
            };
        }
        if !try_acquire_pack_slot_process_gate(&slot_path) {
            queue_depth = queue_depth.saturating_add(1);
            continue;
        }
        if let Err(message) = ensure_pack_slot_path_is_not_symlink(&slot_path, "pack slot lock") {
            release_pack_slot_process_gate(&slot_path);
            return PackSlotAcquisition::Unavailable {
                path: slot_path,
                message,
            };
        }
        if let Err(message) =
            ensure_pack_slot_path_is_regular_or_missing(&slot_path, "pack slot lock")
        {
            release_pack_slot_process_gate(&slot_path);
            return PackSlotAcquisition::Unavailable {
                path: slot_path,
                message,
            };
        }

        let file = match open_pack_slot_lock_file(&slot_path) {
            Ok(file) => file,
            Err(error) => {
                release_pack_slot_process_gate(&slot_path);
                return PackSlotAcquisition::Unavailable {
                    path: slot_path,
                    message: format!("Failed to open pack slot lock: {error}"),
                };
            }
        };

        #[cfg(unix)]
        if let Err(error) = flock(&file, FlockOperation::NonBlockingLockExclusive) {
            release_pack_slot_process_gate(&slot_path);
            if error == Errno::WOULDBLOCK || error == Errno::AGAIN {
                queue_depth = queue_depth.saturating_add(1);
                continue;
            }
            return PackSlotAcquisition::Unavailable {
                path: slot_path,
                message: format!("Failed to acquire pack slot lock: {error}"),
            };
        }

        return PackSlotAcquisition::Acquired {
            guard: PackSlotGuard {
                path: slot_path,
                _file: file,
            },
            queue_depth,
            concurrent_pack_max: budget.concurrent_pack_max,
        };
    }

    PackSlotAcquisition::LimitReached {
        retry_after_ms: PACK_SLOT_RETRY_AFTER_MS,
        queue_depth,
        concurrent_pack_max: budget.concurrent_pack_max,
    }
}

fn open_pack_slot_lock_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    configure_pack_slot_lock_options(&mut options);
    options.open(path)
}

#[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
fn configure_pack_slot_lock_options(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;

    options
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32);
}

#[cfg(not(all(unix, not(any(target_os = "espidf", target_os = "horizon")))))]
fn configure_pack_slot_lock_options(_options: &mut OpenOptions) {}

fn ensure_pack_slot_path_is_not_symlink(path: &Path, path_type: &str) -> Result<(), String> {
    if let Some(symlink_path) = first_existing_pack_slot_symlink_component(path)? {
        return Err(format!(
            "Refusing to use {} '{}': path traverses symbolic link '{}'",
            path_type,
            path.display(),
            symlink_path.display()
        ));
    }
    Ok(())
}

fn ensure_pack_slot_path_is_regular_or_missing(path: &Path, path_type: &str) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(format!(
            "Refusing to use {} '{}': path is not a regular file",
            path_type,
            path.display()
        )),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(format!(
            "Failed to inspect {} '{}': {error}",
            path_type,
            path.display()
        )),
    }
}

fn first_existing_pack_slot_symlink_component(path: &Path) -> Result<Option<PathBuf>, String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Ok(Some(current)),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(error) => {
                return Err(format!(
                    "Failed to inspect pack slot path component '{}': {error}",
                    current.display()
                ));
            }
        }
    }
    Ok(None)
}

/// Per-subsystem permission level. `None < Read < Write` under the
/// derived `Ord`, which is what the narrowing law relies on.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
#[repr(u8)]
pub enum AccessLevel {
    /// The handler may not touch the subsystem at all.
    #[default]
    None = 0,
    /// The handler may observe state without mutating it.
    Read = 1,
    /// The handler may mutate the subsystem.
    Write = 2,
}

impl AccessLevel {
    /// Stable string representation suitable for log fields and future
    /// JSON renderers.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::Write => "write",
        }
    }

    /// `true` if at least `Read`.
    #[must_use]
    pub const fn allows_read(self) -> bool {
        matches!(self, Self::Read | Self::Write)
    }

    /// `true` if `Write`.
    #[must_use]
    pub const fn allows_write(self) -> bool {
        matches!(self, Self::Write)
    }

    /// Element-wise lattice meet (`min`) usable in `const` context.
    /// `Ord` derive would cover this for non-`const` callers, but
    /// narrowing math runs inside `const fn`s where `Ord::min` is not
    /// yet stable.
    #[must_use]
    pub const fn min_const(a: Self, b: Self) -> Self {
        if (a as u8) <= (b as u8) { a } else { b }
    }
}

/// Per-subsystem permission map. Each slot is independent; narrowing
/// a single dimension does not affect the others.
///
/// Adding a new subsystem here is a deliberate edit: every consumer
/// pattern-matches on the named slots, and the schema-drift gate
/// (EE-SCHEMA-DRIFT-001) will eventually pin the variant order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CapabilitySet {
    /// FrankenSQLite source-of-truth database access.
    pub db: AccessLevel,
    /// Frankensearch / FTS5 lexical and vector indexes.
    pub search_index: AccessLevel,
    /// FrankenNetworkX graph snapshot artefacts.
    pub graph_snapshot: AccessLevel,
    /// `cass` subprocess invocation rights.
    pub cass_subprocess: AccessLevel,
    /// Workspace filesystem access beyond the database file.
    pub filesystem: AccessLevel,
    /// Outbound network access (off by default; only adapters may
    /// hold any non-`None` value here).
    pub network: AccessLevel,
    /// Append-only audit log writes. Reads are gated by `db`.
    pub audit_log: AccessLevel,
}

impl CapabilitySet {
    /// All subsystems set to [`AccessLevel::None`]. Useful as a
    /// starting point when explicitly opting in to capabilities.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            db: AccessLevel::None,
            search_index: AccessLevel::None,
            graph_snapshot: AccessLevel::None,
            cass_subprocess: AccessLevel::None,
            filesystem: AccessLevel::None,
            network: AccessLevel::None,
            audit_log: AccessLevel::None,
        }
    }

    /// All subsystems set to [`AccessLevel::Read`]. Suitable as the
    /// starting capability set for read-only commands such as
    /// `ee status`, `ee search`, `ee why`, and `ee pack`.
    #[must_use]
    pub const fn read_only() -> Self {
        Self {
            db: AccessLevel::Read,
            search_index: AccessLevel::Read,
            graph_snapshot: AccessLevel::Read,
            cass_subprocess: AccessLevel::Read,
            filesystem: AccessLevel::Read,
            network: AccessLevel::None,
            audit_log: AccessLevel::Read,
        }
    }

    /// Every subsystem set to [`AccessLevel::Write`] except `network`,
    /// which stays `None` because v1 is local-first and outbound
    /// network is opt-in per adapter (see README §Local First).
    #[must_use]
    pub const fn full_local() -> Self {
        Self {
            db: AccessLevel::Write,
            search_index: AccessLevel::Write,
            graph_snapshot: AccessLevel::Write,
            cass_subprocess: AccessLevel::Write,
            filesystem: AccessLevel::Write,
            network: AccessLevel::None,
            audit_log: AccessLevel::Write,
        }
    }

    /// Element-wise narrow against `mask`. Each slot becomes
    /// `min(self.slot, mask.slot)`.
    ///
    /// The narrowing law: for every slot `s`,
    /// `self.narrow(mask).s ≤ self.s` and
    /// `self.narrow(mask).s ≤ mask.s`. Repeated narrowing therefore
    /// never widens.
    #[must_use]
    pub const fn narrow(self, mask: Self) -> Self {
        Self {
            db: AccessLevel::min_const(self.db, mask.db),
            search_index: AccessLevel::min_const(self.search_index, mask.search_index),
            graph_snapshot: AccessLevel::min_const(self.graph_snapshot, mask.graph_snapshot),
            cass_subprocess: AccessLevel::min_const(self.cass_subprocess, mask.cass_subprocess),
            filesystem: AccessLevel::min_const(self.filesystem, mask.filesystem),
            network: AccessLevel::min_const(self.network, mask.network),
            audit_log: AccessLevel::min_const(self.audit_log, mask.audit_log),
        }
    }
}

/// Bundle threaded through every command handler.
///
/// Ownership is `Clone` rather than `Copy` because [`WorkspaceLocation`]
/// owns `PathBuf`s. Cloning is cheap relative to a command's actual work
/// and keeps narrowing free of borrow gymnastics.
#[derive(Clone, Debug)]
pub struct CommandContext {
    workspace: WorkspaceLocation,
    budget: RequestBudget,
    capabilities: CapabilitySet,
}

/// A command checkpoint can fail because an ee resource budget was exceeded
/// or because Asupersync cancelled the caller-owned task context.
///
/// Keeping the two cases typed prevents a user, deadline, or parent
/// cancellation from being rewritten as a fabricated wall-clock budget
/// breach at the CLI boundary.
#[derive(Clone, Debug)]
pub enum CommandCancellation {
    BudgetExceeded(crate::core::budget::BudgetExceeded),
    Cancelled(asupersync::CancelReason),
}

impl std::fmt::Display for CommandCancellation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BudgetExceeded(error) => std::fmt::Display::fmt(error, formatter),
            Self::Cancelled(reason) => {
                formatter.write_str(&crate::core::outcome::cancel_message(reason))
            }
        }
    }
}

impl std::error::Error for CommandCancellation {}

impl CommandContext {
    /// Build a new context. The CLI entry point constructs one of
    /// these from the resolved workspace, the parsed CLI flags, and
    /// the per-command capability default.
    #[must_use]
    pub const fn new(
        workspace: WorkspaceLocation,
        budget: RequestBudget,
        capabilities: CapabilitySet,
    ) -> Self {
        Self {
            workspace,
            budget,
            capabilities,
        }
    }

    /// The active workspace location.
    #[must_use]
    pub const fn workspace(&self) -> &WorkspaceLocation {
        &self.workspace
    }

    /// Convenience accessor for the workspace root directory.
    #[must_use]
    pub fn workspace_root(&self) -> &Path {
        self.workspace.root.as_path()
    }

    /// The per-request budget. Read-only access for handlers that
    /// only need to consult deadlines; mutating access goes through
    /// [`Self::budget_mut`].
    #[must_use]
    pub const fn budget(&self) -> &RequestBudget {
        &self.budget
    }

    /// Mutable access to the per-request budget so handlers can
    /// record consumption (`record_tokens`, `record_io_bytes`, etc.).
    #[must_use]
    pub const fn budget_mut(&mut self) -> &mut RequestBudget {
        &mut self.budget
    }

    /// The current capability set.
    #[must_use]
    pub const fn capabilities(&self) -> CapabilitySet {
        self.capabilities
    }

    /// Checks the request budget and the Cx cooperative-cancellation signal.
    ///
    /// Resource-budget exhaustion wins when both signals are already set, but
    /// an Asupersync cancellation otherwise retains its complete
    /// [`asupersync::CancelReason`] provenance.
    pub fn check_cancellation(&self, cx: &asupersync::Cx) -> Result<(), CommandCancellation> {
        self.budget
            .check()
            .map_err(CommandCancellation::BudgetExceeded)?;
        cx.checkpoint().map_err(|_| {
            CommandCancellation::Cancelled(cx.cancel_reason().unwrap_or_else(|| {
                crate::core::outcome::attributed_cancel_reason(
                    cx,
                    asupersync::CancelKind::User,
                    "command checkpoint cancelled without a recorded reason",
                )
            }))
        })
    }

    /// Return a clone whose capability set is the element-wise `min`
    /// of `self.capabilities` and `mask`. Workspace and budget pass
    /// through unchanged so cancellation / deadline state is
    /// preserved across narrowing.
    #[must_use]
    pub fn with_narrowed_capabilities(&self, mask: CapabilitySet) -> Self {
        Self {
            workspace: self.workspace.clone(),
            budget: self.budget,
            capabilities: self.capabilities.narrow(mask),
        }
    }
}

#[path = "context_bead_affinity.rs"]
mod bead_affinity;
#[path = "context_task_paths.rs"]
mod task_paths;
pub use task_paths::{
    normalize as normalize_context_task_paths, query_hash as task_paths_query_hash,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextTaskLens {
    pub id: String,
    pub version: u32,
    pub lens_hash: String,
}

#[derive(Clone, Debug)]
pub struct ContextPackOptions {
    /// Exclude the separate user-global memory store for this pack.
    pub no_global: bool,
    /// Literal workspace-relative task targets for directory/file-scoped rules.
    pub task_paths: Vec<String>,
    pub workspace_path: PathBuf,
    pub database_path: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub query: String,
    /// Opt-in local bead context used as a bounded memory-ranking prior.
    pub bead_id: Option<String>,
    pub speed: crate::search::SpeedMode,
    pub source_mode: crate::core::search::SearchSourceMode,
    pub strict_source_mode: bool,
    pub filters: crate::models::QueryFilters,
    pub profile: Option<ContextPackProfile>,
    pub max_tokens: Option<u32>,
    pub candidate_pool: Option<u32>,
    pub max_results: Option<u32>,
    pub include_tombstoned: bool,
    pub as_of: Option<DateTime<Utc>>,
    pub include_expired: bool,
    pub include_future: bool,
    pub include_stale: bool,
    pub relevance_floor: Option<f32>,
    pub redaction_level: crate::models::RedactionLevel,
    pub memory_scope: MemoryScope,
    pub strict_scope: bool,
    pub ppr_weight: Option<f32>,
    pub changed_symbols: Vec<String>,
    pub changed_symbols_from_git: bool,
    pub pagination: Option<ContextPagination>,
    pub coordination_snapshot_path: Option<PathBuf>,
    pub coordination_stale_after_ms: u64,
    pub task_lens: Option<ContextTaskLens>,
    pub require_fresh_sentinels: bool,
    pub output_options: ContextPackOutputOptions,
    pub persist_pack: bool,
    /// bd-7lvbg.6: when set, a per-agent baseline row is recorded after
    /// the pack persists, making `--since last` resolvable next session.
    /// `None` (no agent identity, `--no-baseline-write`, or any read-only
    /// path) writes nothing.
    pub baseline_write: Option<PackBaselineWrite>,
    /// bd-1n0np.5.8 (E5): when `true` (via `pack --no-lod`), the
    /// level-of-detail tiering is disabled and the pack is assembled with
    /// `lod_budget_shares: None` — the legacy flat selector that places
    /// every selected candidate at the `Full` tier. This reproduces
    /// pre-LOD packs byte-for-byte (zero `truncated_preview`/`link_only`
    /// budget ⇒ `has_compressed_tiers()` is false ⇒ heap selector), giving
    /// callers a deterministic escape hatch when LOD compression is
    /// undesirable. Defaults to `false` (LOD on, the post-bd-1n0np.5.2
    /// behavior).
    pub no_lod: bool,
}

/// One stored memory admitted through the context-pack policy path for a
/// bounded, recency-ordered caller such as `ee orient --fast`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AdmittedContextMemory {
    pub item: PackDraftItem,
    pub created_at: String,
    pub tags: Vec<String>,
}

/// Per-agent baseline ledger write request (bd-7lvbg.6): rides the pack
/// persistence chokepoint, so read-only / no-persist paths skip it for
/// free.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackBaselineWrite {
    /// Agent identity from `EE_AGENT_NAME`.
    pub agent_name: String,
    /// Optional task scope from `--task-key`.
    pub task_key: Option<String>,
}

/// In-code default for `[pack] baseline_ledger_max_rows` (bd-7lvbg.6).
pub const DEFAULT_PACK_BASELINE_LEDGER_MAX_ROWS: u32 = 32;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextPackOutputProfile {
    Lean,
    #[default]
    Standard,
    Verbose,
}

impl ContextPackOutputProfile {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lean => "lean",
            Self::Standard => "standard",
            Self::Verbose => "verbose",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ContextPackOutputOptions {
    pub profile: ContextPackOutputProfile,
    pub resource_profile: PackResourceProfile,
    pub cache_json_response: bool,
    /// Attach graph DNA from the held context snapshot before finalizing text
    /// and persisting its identity. DNA requests always bypass L2 replay.
    pub include_pack_dna: bool,
    pub include_coverage_fill: bool,
    pub include_rendered_text: bool,
    pub include_skipped: bool,
    pub include_meta: bool,
    pub include_verbose_meta: bool,
    /// Bead bd-17c65.5.2 (E2): when `false` (the default), per-response
    /// `degraded[]` filters out signals whose [`crate::pack::DegradedCategory`]
    /// classifies them as build-time feature gaps or workspace-state
    /// conditions that did not affect this particular response. When
    /// `true` (via `--include-non-affecting-degradations`), every
    /// signal surfaces — the pre-E2 verbose behavior. Defaults differ
    /// per profile only in the Verbose profile (true), to match the
    /// existing "verbose surfaces everything" convention.
    pub include_non_affecting_degradations: bool,
    /// bd-pack-compact-mode-ibksx: emit `pack.selectionAudit`.
    ///
    /// The single largest block in a pack response — `selectedItems[]` plus
    /// `steps[]` — and the main reason field reports measured pack metadata
    /// outweighing the returned memories roughly 10:1. `false` under
    /// [`ContextPackOutputProfile::Lean`].
    pub include_selection_audit: bool,
    /// bd-pack-compact-mode-ibksx: emit `pack.quality`.
    ///
    /// Walks every section plus the omission set to build its metrics, so it
    /// is both large and non-trivial to produce. `false` under `Lean`.
    pub include_quality_metrics: bool,
    /// bd-pack-compact-mode-ibksx: emit the `pack.budget.adaptiveBudget`
    /// sub-object, including `classifierContributions`.
    ///
    /// Deliberately narrower than "emit `pack.budget`": `maxTokens`,
    /// `usedTokens` and `utilization` are three scalars an agent needs in
    /// order to decide whether to re-pack, so suppressing them would cost
    /// real utility for almost no bytes. The adaptive-budget explanation is
    /// the part that is large and diagnostic. `false` under `Lean`.
    pub include_budget_detail: bool,
    /// bd-pack-compact-mode-ibksx: emit `pack.slo`.
    ///
    /// Safe to suppress only because bd-jikgj (`11f77d25a`) routed elapsed
    /// overruns into `degraded[]` via `PackAssemblySlo::timing_degradations`.
    /// Before that, `pack.slo.elapsedStatus` was the ONLY place a blown
    /// latency budget was reported, and dropping this block would have made
    /// `--compact` hide it. `false` under `Lean`.
    pub include_slo: bool,
    /// bd-r1gbq: emit the `repair` hint on each `degraded[]` entry.
    ///
    /// The field report behind bd-lexical-fallback-hint-suppression-s2c10 was
    /// that a degraded workspace repeats the same `ee index rebuild` hint on
    /// every single pack. That bead asked for per-session suppression, which
    /// cannot work: `ee` is a one-shot CLI, so there is no session to suppress
    /// across, and a persisted marker would break the AGENTS.md determinism
    /// contract (two identical invocations must be byte-identical).
    ///
    /// Suppressing by PROFILE is deterministic instead: the output is a pure
    /// function of (inputs, profile), and `finalize_context_response` already
    /// takes `ContextPackOutputOptions` as a hash input, so the hash is already
    /// profile-aware.
    ///
    /// The degraded ENTRY is never suppressed — code, severity and message are
    /// always emitted. Only the repair text is elided, and only when the caller
    /// asked for less. Demoting the entry's `DegradedCategory` to achieve this
    /// would drop the whole entry and hide that a pack came from the lexical
    /// fallback at all; see the explicit arm in `crate::pack::category_for_code`.
    /// `false` under `Lean`.
    pub include_degraded_repair_hints: bool,
}

impl Default for ContextPackOutputOptions {
    fn default() -> Self {
        Self::for_profile(ContextPackOutputProfile::Standard)
    }
}

impl ContextPackOutputOptions {
    #[must_use]
    pub const fn for_profile(profile: ContextPackOutputProfile) -> Self {
        match profile {
            ContextPackOutputProfile::Lean => Self {
                profile,
                resource_profile: PackResourceProfile::Standard,
                cache_json_response: false,
                include_pack_dna: false,
                include_coverage_fill: false,
                include_rendered_text: false,
                include_skipped: false,
                include_meta: true,
                include_verbose_meta: false,
                include_non_affecting_degradations: false,
                // bd-pack-compact-mode-ibksx: this is the whole point of the
                // Lean profile. Before this, Lean dropped only coverage_fill,
                // rendered_text and skipped[] while still emitting every heavy
                // diagnostic block, so it barely shrank the response.
                include_selection_audit: false,
                include_quality_metrics: false,
                include_budget_detail: false,
                include_slo: false,
                include_degraded_repair_hints: false,
            },
            ContextPackOutputProfile::Standard => Self {
                profile,
                resource_profile: PackResourceProfile::Standard,
                cache_json_response: false,
                include_pack_dna: false,
                include_coverage_fill: true,
                include_rendered_text: true,
                include_skipped: true,
                include_meta: true,
                include_verbose_meta: false,
                include_non_affecting_degradations: false,
                // Standard is the default profile, so these stay true: nobody
                // who did not ask for Lean sees a field disappear.
                include_selection_audit: true,
                include_quality_metrics: true,
                include_budget_detail: true,
                include_slo: true,
                include_degraded_repair_hints: true,
            },
            ContextPackOutputProfile::Verbose => Self {
                profile,
                resource_profile: PackResourceProfile::Standard,
                cache_json_response: false,
                include_pack_dna: false,
                include_coverage_fill: true,
                include_rendered_text: true,
                include_skipped: true,
                include_meta: true,
                include_verbose_meta: true,
                include_non_affecting_degradations: true,
                include_selection_audit: true,
                include_quality_metrics: true,
                include_budget_detail: true,
                include_slo: true,
                include_degraded_repair_hints: true,
            },
        }
    }

    #[must_use]
    pub fn with_overrides(self, overrides: ContextPackOutputOptionOverrides) -> Self {
        Self {
            profile: self.profile,
            resource_profile: self.resource_profile,
            cache_json_response: self.cache_json_response,
            include_pack_dna: self.include_pack_dna,
            include_coverage_fill: overrides
                .no_coverage_fill
                .map_or(self.include_coverage_fill, |value| !value),
            include_rendered_text: overrides
                .no_rendered_text
                .map_or(self.include_rendered_text, |value| !value),
            include_skipped: overrides
                .no_skipped
                .map_or(self.include_skipped, |value| !value),
            include_meta: overrides.no_meta.map_or(self.include_meta, |value| !value),
            include_verbose_meta: self.include_verbose_meta,
            include_non_affecting_degradations: overrides
                .include_non_affecting_degradations
                .unwrap_or(self.include_non_affecting_degradations),
            // bd-pack-compact-mode-ibksx: carried through from the profile.
            // These have no per-call override flag of their own — `--compact`
            // selects the Lean profile rather than adding four more knobs.
            include_selection_audit: self.include_selection_audit,
            include_quality_metrics: self.include_quality_metrics,
            include_budget_detail: self.include_budget_detail,
            include_slo: self.include_slo,
            include_degraded_repair_hints: self.include_degraded_repair_hints,
        }
    }

    #[must_use]
    pub const fn with_resource_profile(mut self, resource_profile: PackResourceProfile) -> Self {
        self.resource_profile = resource_profile;
        self
    }

    #[must_use]
    pub const fn with_cache_json_response(mut self, cache_json_response: bool) -> Self {
        self.cache_json_response = cache_json_response;
        self
    }

    #[must_use]
    pub const fn with_pack_dna(mut self, include_pack_dna: bool) -> Self {
        self.include_pack_dna = include_pack_dna;
        self
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ContextPackOutputOptionOverrides {
    pub no_coverage_fill: Option<bool>,
    pub no_rendered_text: Option<bool>,
    pub no_skipped: Option<bool>,
    pub no_meta: Option<bool>,
    /// Bead bd-17c65.5.2 (E2): when `Some(true)`, surface every
    /// degraded signal regardless of category (the
    /// `--include-non-affecting-degradations` CLI flag).
    pub include_non_affecting_degradations: Option<bool>,
}

/// Pagination state for context pack execution.
#[derive(Clone, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ContextPagination {
    /// Page size limit.
    pub limit: u32,
    /// Offset from decoded cursor (0 for first page).
    pub offset: u32,
    /// Query shape hash for cursor validation.
    pub query_hash: String,
}

#[derive(Clone, Debug)]
pub(crate) struct ContextPackL2StoreReceipt {
    pub key: String,
    pub database_generation: u64,
    pub index_generation: u64,
    pub graph_generation: Option<u64>,
    pub personalization_generation: Option<u64>,
    pub was_cache_hit: bool,
}

#[derive(Clone, Debug)]
pub struct ContextPackPerformanceRun {
    pub response: ContextResponse,
    pub performance: serde_json::Value,
    /// The authoritative search observation that produced this pack. Long-lived
    /// transports retain advisory delivery state and render this report only
    /// when the response is ready to be written. L2 cache hits retain the
    /// minimal authoritative observation required for the same delivery-aware
    /// rendering without repeating retrieval.
    pub(crate) search_report: Option<SearchReport>,
    pub(crate) search_advisory_snapshot: ContextSearchAdvisorySnapshot,
    pub(crate) l2_store_receipt: Option<ContextPackL2StoreReceipt>,
}

#[derive(Clone, Debug)]
pub(crate) struct ContextSearchAdvisorySnapshot {
    rerank_configured_mode: crate::config::SearchRerankMode,
    rerank_configured_top_k: usize,
    rerank_runtime_available: bool,
    rerank_score_count: usize,
    degraded: Vec<SearchDegradation>,
}

impl ContextSearchAdvisorySnapshot {
    pub(crate) fn from_search_report(report: &SearchReport) -> Self {
        let rerank_score_count = report
            .data_json()
            .pointer("/rerank/rerankScoreCount")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(0);
        Self {
            rerank_configured_mode: report.rerank_configured_mode,
            rerank_configured_top_k: report.rerank_configured_top_k,
            rerank_runtime_available: report.rerank_runtime_available,
            rerank_score_count,
            degraded: report.degraded.clone(),
        }
    }

    fn cache_json(&self) -> serde_json::Value {
        serde_json::json!({
            "schema": CONTEXT_SEARCH_ADVISORY_SNAPSHOT_SCHEMA_V1,
            "rerankConfiguredMode": self.rerank_configured_mode.as_str(),
            "rerankConfiguredTopK": self.rerank_configured_top_k,
            "rerankRuntimeAvailable": self.rerank_runtime_available,
            "rerankScoreCount": self.rerank_score_count,
            "degraded": self.degraded.iter().map(|entry| serde_json::json!({
                "code": entry.code,
                "severity": entry.severity,
                "message": entry.message,
                "repair": entry.repair,
            })).collect::<Vec<_>>(),
        })
    }

    fn refresh_rerank_posture_from(&mut self, current: &Self) {
        self.rerank_configured_mode = current.rerank_configured_mode;
        self.rerank_configured_top_k = current.rerank_configured_top_k;
        self.rerank_runtime_available = current.rerank_runtime_available;
        self.degraded
            .retain(|entry| entry.code != "rerank_model_unavailable");
        self.degraded.extend(
            current
                .degraded
                .iter()
                .filter(|entry| entry.code == "rerank_model_unavailable")
                .cloned(),
        );
    }

    fn from_current_rerank_posture(
        posture: crate::core::search::SearchRerankRuntimePosture,
    ) -> Self {
        Self {
            rerank_configured_mode: posture.configured_mode,
            rerank_configured_top_k: posture.configured_top_k,
            rerank_runtime_available: posture.runtime_available,
            rerank_score_count: 0,
            degraded: posture.degraded,
        }
    }

    fn from_cache_json(value: &serde_json::Value) -> Result<Self, String> {
        if value.get("schema").and_then(serde_json::Value::as_str)
            != Some(CONTEXT_SEARCH_ADVISORY_SNAPSHOT_SCHEMA_V1)
        {
            return Err(
                "L2 pack cache search advisory snapshot has an unexpected schema".to_owned(),
            );
        }
        let configured_mode = value
            .get("rerankConfiguredMode")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "L2 pack cache search advisory snapshot is missing rerankConfiguredMode".to_owned())?
            .parse::<crate::config::SearchRerankMode>()
            .map_err(|error| format!("L2 pack cache search advisory snapshot has an invalid rerankConfiguredMode: {error}"))?;
        let configured_top_k = value
            .get("rerankConfiguredTopK")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| {
                "L2 pack cache search advisory snapshot is missing rerankConfiguredTopK".to_owned()
            })?;
        let runtime_available = value
            .get("rerankRuntimeAvailable")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| {
                "L2 pack cache search advisory snapshot is missing rerankRuntimeAvailable"
                    .to_owned()
            })?;
        let rerank_score_count = value
            .get("rerankScoreCount")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| {
                "L2 pack cache search advisory snapshot is missing rerankScoreCount".to_owned()
            })?;
        let degraded = value
            .get("degraded")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "L2 pack cache search advisory snapshot is missing degraded".to_owned())?
            .iter()
            .map(|entry| {
                let field = |name| {
                    entry
                        .get(name)
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                        .ok_or_else(|| format!("L2 pack cache search advisory snapshot degradation is missing {name}"))
                };
                let repair = match entry.get("repair") {
                    Some(value) if value.is_null() => None,
                    Some(value) => Some(value.as_str().ok_or_else(|| {
                        "L2 pack cache search advisory snapshot degradation repair is invalid".to_owned()
                    })?.to_owned()),
                    None => return Err("L2 pack cache search advisory snapshot degradation is missing repair".to_owned()),
                };
                Ok(SearchDegradation {
                    code: field("code")?,
                    severity: field("severity")?,
                    message: field("message")?,
                    repair,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(Self {
            rerank_configured_mode: configured_mode,
            rerank_configured_top_k: configured_top_k,
            rerank_runtime_available: runtime_available,
            rerank_score_count,
            degraded,
        })
    }

    fn data_json_with_delivery_reservation(
        &self,
        session: &mut SearchAdvisorySession,
        workspace_id: &str,
        reservation: &mut SearchAdvisoryDeliveryReservation,
    ) -> serde_json::Value {
        search_advisory_snapshot_data_json_with_delivery_reservation(
            self.rerank_score_count,
            &self.degraded,
            self.rerank_configured_mode,
            self.rerank_configured_top_k,
            self.rerank_runtime_available,
            session,
            workspace_id,
            Some(reservation),
        )
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ContextPerformanceTrace {
    db_open_count: usize,
    index_status_checks: usize,
    pack_record_writes: usize,
    read_snapshot: Option<ReadSnapshotTrace>,
    filter_input_count: usize,
    filtered_count: usize,
    focus_state_read_attempts: usize,
    focus_state_hits: usize,
    focus_candidate_count: usize,
    search: SearchPerformanceTrace,
    candidate_resolution: CandidateResolutionMetrics,
    pack_persistence: PackPersistenceSubspans,
    timings: Vec<PerformanceTiming>,
}

/// A rejected retrieval handoff is still part of the same caller request.
/// Keep its elapsed time and read work when canonical local admission retries.
struct ContextPackAttempt {
    total_start: Instant,
    embedder_resolved_before: bool,
    trace: ContextPerformanceTrace,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ReadSnapshotTrace {
    pinned: bool,
    slot_id: Option<u64>,
    snapshot_generation: Option<u64>,
    lease_held_ms: u64,
    expired: bool,
    poisoned: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct CandidateResolutionMetrics {
    search_hits: usize,
    artifact_link_lookups: usize,
    resolved_memory_ids: usize,
    unique_memory_ids: usize,
    memory_batch_reads: usize,
    tag_batch_reads: usize,
    tag_filtered_candidates: usize,
    trust_filtered_candidates: usize,
    redaction_filtered_candidates: usize,
    scope_filtered_candidates: usize,
    temporal_filtered_candidates: usize,
    temporal_relaxed_candidates: usize,
    graph_boosted_candidates: usize,
    graph_expanded_candidates: usize,
    graph_filtered_candidates: usize,
    graph_missing_seeds: usize,
    graph_traversed_edges: usize,
    tier_boosted_candidates: usize,
    tier_cold_candidates: usize,
    tier_required_cold_candidates: usize,
    converted_candidates: usize,
    skipped_candidates: usize,
    subspans: CandidateResolutionSubspans,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct CandidateResolutionSubspans {
    hit_id_resolution: Duration,
    memory_id_dedupe: Duration,
    memory_tag_batch_load: Duration,
    filtering: Duration,
    freshness_provenance: Duration,
    candidate_construction: Duration,
    graph_hints: Duration,
    scoring_ordering: Duration,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct PackPersistenceSubspans {
    attempted: bool,
    succeeded: bool,
    item_count: usize,
    omission_count: usize,
    item_write_batches: usize,
    omission_write_batches: usize,
    connection_open: Duration,
    workspace_lookup: Duration,
    pack_hash: Duration,
    degraded_serialization: Duration,
    item_input_build: Duration,
    omission_input_build: Duration,
    ledger_serialization: Duration,
    transaction: Duration,
    record_write: Duration,
    item_writes: Duration,
    omission_writes: Duration,
    audit: Duration,
}

impl PackPersistenceSubspans {
    fn apply_insert_timings(&mut self, timings: &PackRecordInsertTimings) {
        self.ledger_serialization = timings.ledger_serialization;
        self.transaction = timings.transaction;
        self.record_write = timings.record_write;
        self.item_writes = timings.item_writes;
        self.omission_writes = timings.omission_writes;
        self.item_write_batches = timings.item_write_batches;
        self.omission_write_batches = timings.omission_write_batches;
    }

    fn transaction_overhead(&self) -> Duration {
        self.transaction
            .checked_sub(self.record_write + self.item_writes + self.omission_writes)
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PerformanceTiming {
    name: &'static str,
    elapsed: std::time::Duration,
}

impl ContextPerformanceTrace {
    fn record_elapsed(&mut self, name: &'static str, start: Instant) {
        self.record_duration(name, start.elapsed());
    }

    fn record_duration(&mut self, name: &'static str, elapsed: Duration) {
        if let Some(timing) = self.timings.iter_mut().find(|timing| timing.name == name) {
            timing.elapsed = timing.elapsed.saturating_add(elapsed);
        } else {
            self.timings.push(PerformanceTiming { name, elapsed });
        }
    }

    fn record_pack_persistence_subspans(&mut self) {
        if !self.pack_persistence.attempted {
            return;
        }
        let spans = self.pack_persistence.clone();
        self.record_duration("packPersistence::connectionOpen", spans.connection_open);
        self.record_duration("packPersistence::workspaceLookup", spans.workspace_lookup);
        self.record_duration("packPersistence::packHash", spans.pack_hash);
        self.record_duration(
            "packPersistence::degradedSerialization",
            spans.degraded_serialization,
        );
        self.record_duration("packPersistence::itemInputBuild", spans.item_input_build);
        self.record_duration(
            "packPersistence::omissionInputBuild",
            spans.omission_input_build,
        );
        self.record_duration(
            "packPersistence::ledgerSerialization",
            spans.ledger_serialization,
        );
        self.record_duration("packPersistence::recordWrite", spans.record_write);
        self.record_duration("packPersistence::itemWrites", spans.item_writes);
        self.record_duration("packPersistence::omissionWrites", spans.omission_writes);
        self.record_duration("packPersistence::transaction", spans.transaction);
        self.record_duration(
            "packPersistence::transactionOverhead",
            spans.transaction_overhead(),
        );
        self.record_duration("packPersistence::audit", spans.audit);
    }

    fn record_search_subspans(&mut self, search: SearchPerformanceTrace) {
        for (name, elapsed) in search.timings() {
            self.record_duration(name, elapsed);
        }
        self.search = search;
    }

    fn record_candidate_resolution_subspans(&mut self, subspans: &CandidateResolutionSubspans) {
        self.record_duration(
            "candidateResolution::hitIdResolution",
            subspans.hit_id_resolution,
        );
        self.record_duration(
            "candidateResolution::memoryIdDedupe",
            subspans.memory_id_dedupe,
        );
        self.record_duration(
            "candidateResolution::memoryTagBatchLoad",
            subspans.memory_tag_batch_load,
        );
        self.record_duration("candidateResolution::filtering", subspans.filtering);
        self.record_duration(
            "candidateResolution::freshnessProvenance",
            subspans.freshness_provenance,
        );
        self.record_duration(
            "candidateResolution::candidateConstruction",
            subspans.candidate_construction,
        );
        self.record_duration("candidateResolution::graphHints", subspans.graph_hints);
        self.record_duration(
            "candidateResolution::scoringOrdering",
            subspans.scoring_ordering,
        );
    }

    fn record_read_snapshot(
        &mut self,
        snapshot: &SnapshotPin<'_>,
        snapshot_generation: Option<u64>,
    ) {
        self.read_snapshot = Some(ReadSnapshotTrace {
            pinned: snapshot.is_pinned(),
            slot_id: snapshot.slot_id(),
            snapshot_generation,
            lease_held_ms: duration_millis_u64(snapshot.age()),
            expired: snapshot.is_expired(),
            poisoned: snapshot.is_poisoned(),
        });
    }

    /// Test-only span lookup.
    ///
    /// Production deliberately does NOT source elapsed time this way -- see the
    /// note at the `observed_elapsed_ms` computation, which explains that
    /// `"total"` is not recorded yet at that point and that this answers 0 for
    /// an unknown span. Its only caller is
    /// `trace_elapsed_ms_answers_zero_for_an_unrecorded_span`, which pins that
    /// behaviour. Leaving it ungated made it dead code in every non-test build,
    /// which `-D warnings` turns into a hard error; `#[cfg(test)]` states the
    /// fact instead of suppressing the symptom.
    #[cfg(test)]
    fn elapsed_ms(&self, name: &str) -> u64 {
        self.timings
            .iter()
            .find(|timing| timing.name == name)
            .map_or(0, |timing| duration_millis_u64(timing.elapsed))
    }
}

fn duration_millis_u64(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[derive(Debug)]
pub enum ContextPackError {
    Storage(String),
    /// The addressed workspace has no store at the looked-for database path
    /// (bd-workspace-miss-init-suggestion-sfjvq). Kept distinct from
    /// [`Self::Storage`] so the CLI can surface the dedicated
    /// `workspace_store_missing` identity and exit code.
    WorkspaceStoreMissing(std::path::PathBuf),
    Search(SearchError),
    Pack(String),
    NamedProfile(NamedContextProfileError),
    PolicyDenied(String),
    DeadlineExceeded(asupersync::CancelReason),
    Cancelled(asupersync::CancelReason),
}

impl ContextPackError {
    #[must_use]
    pub fn repair_hint(&self) -> Option<&str> {
        match self {
            // `ee init` creates state; it never repairs an existing store.
            // A read snapshot the watchdog expired, or a busy/locked database,
            // is transient under load: retrying is the repair.
            Self::Storage(message) if storage_error_is_transient(message) => Some(
                "Retry the command; the store was busy or the read snapshot expired under load. If it persists: ee doctor --json",
            ),
            Self::Storage(_) => Some("ee doctor --json"),
            // The full dynamic repair (exact looked-for path, nearby stores,
            // conditional init LAST) is built by the CLI mapping via
            // `core::storeless_workspace_error`; this static hint only backs
            // surfaces that cannot carry a computed string.
            Self::WorkspaceStoreMissing(_) => {
                Some("Re-check --workspace addressing; only if you intended a NEW store: ee init")
            }
            Self::Search(error) => error.repair_hint(),
            Self::Pack(_) => Some("ee context --help"),
            Self::NamedProfile(error) => Some(error.repair.as_str()),
            Self::PolicyDenied(_) | Self::DeadlineExceeded(_) | Self::Cancelled(_) => None,
        }
    }

    #[must_use]
    pub const fn is_policy_denied(&self) -> bool {
        matches!(self, Self::PolicyDenied(_))
    }
}

/// Classify a storage failure as transient from its TEXT, because the typed
/// error is gone by the time it reaches [`ContextPackError::Storage`], which
/// holds a `String`.
///
/// That makes this function a silent responder to any rewording upstream: drop
/// the matched words and a retryable fault starts recommending
/// `ee doctor --json`, with nothing failing to say so. `deadline elapsed` is
/// listed for exactly that reason -- `DbError::ReadSnapshotUnavailable`
/// (bd-vdmn4) renders both "snapshot pin" and "deadline elapsed", so the
/// classification survives losing either one.
fn storage_error_is_transient(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "snapshot pin",
        "deadline elapsed",
        "watchdog",
        "database is locked",
        "database is busy",
        "sqlite_busy",
        "busy timeout",
        "contention",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

impl std::fmt::Display for ContextPackError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Storage(message) | Self::Pack(message) | Self::PolicyDenied(message) => {
                formatter.write_str(message)
            }
            Self::WorkspaceStoreMissing(path) => {
                write!(formatter, "Database not found at {}", path.display())
            }
            Self::DeadlineExceeded(reason) | Self::Cancelled(reason) => {
                formatter.write_str(&crate::core::outcome::cancel_message(reason))
            }
            Self::Search(error) => std::fmt::Display::fmt(error, formatter),
            Self::NamedProfile(error) => std::fmt::Display::fmt(error, formatter),
        }
    }
}

impl std::error::Error for ContextPackError {}

impl ContextPackError {
    /// Classify a pack error into an exit-code-independent typed outcome.
    #[must_use]
    pub fn typed_outcome(&self) -> crate::models::TypedEvidenceOutcome {
        use crate::models::{
            EvidenceCoverageState, SourceValidityState, TypedEvidenceOutcome, TypedOutcomeStatus,
        };

        match self {
            Self::WorkspaceStoreMissing(_) => TypedEvidenceOutcome::new(
                "pack",
                TypedOutcomeStatus::MissingStore,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                true,
            )
            .with_reason_codes(["workspace_store_missing"])
            .with_incomplete_coverage_reasons(["workspace_store_missing"]),
            Self::PolicyDenied(_) => TypedEvidenceOutcome::new(
                "pack",
                TypedOutcomeStatus::Failed,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Invalid,
                true,
            )
            .with_reason_codes(["policy_denied"])
            .with_incomplete_coverage_reasons(["policy_denied"]),
            Self::DeadlineExceeded(_) | Self::Cancelled(_) => TypedEvidenceOutcome::new(
                "pack",
                TypedOutcomeStatus::Unknown,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                true,
            )
            .with_reason_codes(["pack_cancelled_or_deadline"])
            .with_incomplete_coverage_reasons(["pack_cancelled_or_deadline"]),
            Self::Storage(_) | Self::Search(_) | Self::Pack(_) | Self::NamedProfile(_) => {
                TypedEvidenceOutcome::new(
                    "pack",
                    TypedOutcomeStatus::Failed,
                    EvidenceCoverageState::Incomplete,
                    SourceValidityState::Unknown,
                    true,
                )
                .with_reason_codes(["pack_failed"])
                .with_incomplete_coverage_reasons(["pack_failed"])
            }
        }
    }
}

fn context_pack_cancellation_error(reason: asupersync::CancelReason) -> ContextPackError {
    match reason.kind {
        asupersync::CancelKind::Deadline | asupersync::CancelKind::Timeout => {
            ContextPackError::DeadlineExceeded(reason)
        }
        _ => ContextPackError::Cancelled(reason),
    }
}

fn context_pack_persist_failed_message_and_repair(persist_error: &str) -> (String, String) {
    if context_pack_persist_error_is_contention(persist_error) {
        (
            format!(
                "Pack assembled, but the pack ledger write was skipped because another process held the database write lock: {persist_error}"
            ),
            "Retry after a short delay, or use `ee pack \"<task>\" --read-only --json` when you only need prompt context and do not need a persisted pack ledger."
                .to_owned(),
        )
    } else {
        (
            format!("Pack assembled but persistence failed: {persist_error}"),
            "Run `ee status --json` and inspect storage/index posture; use `--read-only` if prompt context is sufficient for this run."
                .to_owned(),
        )
    }
}

fn context_pack_persist_error_is_contention(persist_error: &str) -> bool {
    persist_error.contains("could not acquire database write lock")
        || persist_error.contains("database transaction begin failed")
        || persist_error.contains("Resource temporarily unavailable")
        || persist_error.contains("contention timeout")
}

pub fn run_context_pack(options: &ContextPackOptions) -> Result<ContextResponse, ContextPackError> {
    run_context_pack_with_performance(options, PACK_COMMAND).map(|run| run.response)
}

/// Run a context pack resolving a versioned named context profile from a bounded,
/// caller-approved source before retrieval executes.
pub fn run_context_pack_with_named_profile(
    options: &ContextPackOptions,
    named_profile: &NamedContextProfileInput,
) -> Result<ContextResponse, ContextPackError> {
    run_context_pack_with_performance_and_named_profile_controlled(
        options,
        PACK_COMMAND,
        Some(named_profile),
        None,
        None,
    )
    .map(|run| run.response)
}

/// Run a fixture through production packing with its own corpus, embedder,
/// and optional named context profile input.
/// Even checking whether a user store exists can change the degradation list.
pub(crate) fn run_fixture_context_pack_with_named_profile(
    options: &ContextPackOptions,
    embedder: Arc<dyn crate::search::Embedder>,
    named_profile: Option<&NamedContextProfileInput>,
) -> Result<ContextResponse, ContextPackError> {
    crate::core::run_cli_with_cx(PACK_COMMAND_TIMEOUT, |cx| async move {
        run_context_pack_with_performance_inner(
            options,
            PACK_COMMAND,
            &mut Deterministic::from_seed(0),
            PackRecordPersistence::Seeded,
            ContextPackControl {
                isolated_workspace: true,
                named_profile,
                ..ContextPackControl::new(&cx, None, None)
            },
            Some(embedder),
            None,
        )
        .await
        .map(|run| run.response)
    })
    .map_err(|error| ContextPackError::Pack(format!("Failed to start pack runtime: {error}")))?
}

/// Admit the newest live workspace memories through the same policy and pack
/// machinery used by normal context assembly.
///
/// This deliberately returns pack items rather than stored memory bodies. The
/// caller only receives content after temporal, workspace-scope, provenance,
/// secret-screening, tier-admission, and output-redaction checks have run.
pub(crate) fn admit_recent_context_memories_with_connection(
    options: &ContextPackOptions,
    limit: usize,
    shared_connection: Option<&DbConnection>,
) -> Result<Vec<AdmittedContextMemory>, ContextPackError> {
    if limit == 0 {
        return Ok(Vec::new());
    }

    let database_path = crate::core::config_surface::resolve_workspace_database_path(
        &options.workspace_path,
        options.database_path.as_deref(),
    )
    .map_err(|error| ContextPackError::Search(SearchError::Configuration(error.to_string())))?;
    if !database_path.exists() {
        return Err(ContextPackError::WorkspaceStoreMissing(database_path));
    }
    let owned_connection;
    let connection = if let Some(conn) = shared_connection {
        conn
    } else {
        owned_connection = DbConnection::open_file_read_only(&database_path)
            .map_err(|error| ContextPackError::Storage(error.to_string()))?;
        &owned_connection
    };
    // Keep recency, body hydration and every authority read on one view, even
    // when the caller passed an open connection without a transaction.
    let snapshot = crate::core::search::RevisionReadSnapshot::begin_or_borrow(connection)
        .map_err(|error| ContextPackError::Storage(error.to_string()))?;
    let mut degraded = Vec::new();
    let reference_time =
        context_validity_reference_time(options, &options.filters).unwrap_or_else(Utc::now);
    // Implicit wall-clock reads preserve precise row timestamps for newly
    // committed memories; explicit clocks share the pack's millisecond domain.
    // Storage derives a separate canonical bound for author-validity columns.
    let reference_time_text = crate::core::memory::normalize_row_timestamp(reference_time);
    let candidate_cap = limit.saturating_mul(4).max(limit);
    let mut memories = BTreeMap::new();
    for workspace_id in context_workspace_ids(connection, &options.workspace_path, &mut degraded) {
        let remaining = candidate_cap.saturating_sub(memories.len());
        if remaining == 0 {
            break;
        }
        let workspace_memories = connection
            .list_recent_current_memories_for_retrieval(
                &workspace_id,
                &reference_time_text,
                u32::try_from(remaining).unwrap_or(u32::MAX),
            )
            .map_err(|error| ContextPackError::Storage(error.to_string()))?;
        for memory in workspace_memories {
            memories.insert(memory.id.clone(), memory);
        }
    }

    // A recent, unexpired body can still be under a pending review hold or
    // inherit a closed seal. Apply the same authority as direct pack search
    // before tags, snippets or provenance can identify the memory.
    let ids = memories.keys().map(String::as_str).collect();
    let mut visibility = Vec::new();
    let admitted = crate::core::search::admit_local_memory_ids(
        connection,
        &ids,
        reference_time,
        &mut visibility,
    );
    if admitted.is_empty()
        && visibility
            .iter()
            .any(|entry| entry.code == "revision_visibility_unavailable")
    {
        return Err(ContextPackError::Storage(
            "Recent memory visibility could not be verified.".to_owned(),
        ));
    }
    memories.retain(|id, _| admitted.contains(id));
    let mut ordered = memories.values().cloned().collect::<Vec<_>>();
    ordered.sort_by(|left, right| {
        parse_stored_memory_timestamp(&right.created_at)
            .cmp(&parse_stored_memory_timestamp(&left.created_at))
            .then_with(|| left.id.cmp(&right.id))
    });

    let ordered_ids = ordered
        .iter()
        .map(|memory| memory.id.as_str())
        .collect::<Vec<_>>();
    let tags_by_memory = connection
        .get_memory_tags_batch(&ordered_ids)
        .map_err(|error| ContextPackError::Storage(error.to_string()))?;
    let mut metadata = BTreeMap::new();
    let mut candidates = Vec::with_capacity(candidate_cap);
    for (recency_rank, memory) in ordered.into_iter().enumerate() {
        if candidates.len() >= candidate_cap {
            break;
        }
        if !matches!(
            fallback_memory_validity_visibility(&memory, reference_time, false, false, false),
            FallbackMemoryVisibility::Visible
        ) || !crate::policy::redact_secret_like_content(&memory.content)
            .redacted_reasons
            .is_empty()
        {
            continue;
        }
        let Ok(memory_id) = MemoryId::from_str(&memory.id) else {
            continue;
        };
        let tags = tags_by_memory
            .get(&memory.id)
            .cloned()
            .unwrap_or_else(Vec::new);
        let Some(memory_provenance) = provenance_for_memory(
            &memory,
            memory_id,
            &options.workspace_path,
            Some(memory.workspace_id.as_str()),
            &mut degraded,
        ) else {
            continue;
        };
        let mut provenance = Vec::with_capacity(1);
        let source_signals = memory_provenance.attach_to(&mut provenance);
        let relevance = unit_score(1.0 - (recency_rank.min(500) as f32 * 0.001))
            .ok_or_else(|| ContextPackError::Pack("invalid recent relevance score".to_owned()))?;
        let utility = unit_score(memory.utility)
            .ok_or_else(|| ContextPackError::Pack("invalid recent utility score".to_owned()))?;
        let content = orient_fast_snippet_source(&memory.content);
        let candidate = PackCandidate::new(PackCandidateInput {
            memory_id,
            section: section_for_memory(&memory),
            estimated_tokens: estimate_tokens_default(&content),
            content,
            relevance,
            utility,
            provenance,
            why: "Selected by the bounded orient-fast recency strategy after context admission."
                .to_owned(),
        })
        .map_err(|error| ContextPackError::Pack(error.to_string()))?;
        let candidate = source_signals
            .apply(candidate)
            .with_diversity_key(diversity_key_for_memory(&memory, &tags))
            .with_trust_signal(trust_signal_for_memory(&memory, memory_id, &mut degraded))
            .with_lifecycle(pack_lifecycle_for_memory(&memory, Some(reference_time)));
        metadata.insert(memory.id, (memory.created_at, tags));
        candidates.push(candidate);
    }

    // GH49 / bd-jikgj: reuse the request's already-open read snapshot for the
    // team roster instead of opening a second read-only connection and
    // re-querying `team_members` inside `load_team_members`. The helper
    // compares the supplied connection's file path against
    // `<workspace>/.ee/ee.db` itself, so an explicit `--database` or campaign
    // store still falls back to its own roster lookup; passing the connection
    // is therefore safe unconditionally and cannot widen scope.
    let scope_context = MemoryScopeContext::for_workspace_with_connection(
        &options.workspace_path,
        options.memory_scope,
        options.strict_scope,
        Some(connection),
    );
    filter_candidates_by_memory_scope(
        connection,
        &mut candidates,
        &scope_context,
        &mut degraded,
        Some(&memories),
        &BTreeSet::new(),
    );
    if context_memory_tier_admission_enabled(&options.workspace_path).unwrap_or(false) {
        apply_memory_tier_candidate_admission(connection, &mut candidates, &mut degraded);
    }
    // Enforce the same instruction-authority policy as `ee pack` on the
    // orient-fast recency lane before truncating to `limit` (#97).
    filter_candidates_by_instruction_authority(&mut candidates, &mut degraded);
    candidates.sort_by(|left, right| {
        let left_created_at = metadata
            .get(&left.memory_id.to_string())
            .map(|(created_at, _)| created_at.as_str())
            .and_then(parse_stored_memory_timestamp);
        let right_created_at = metadata
            .get(&right.memory_id.to_string())
            .map(|(created_at, _)| created_at.as_str())
            .and_then(parse_stored_memory_timestamp);
        right_created_at
            .cmp(&left_created_at)
            .then_with(|| left.memory_id.cmp(&right.memory_id))
    });
    candidates.truncate(limit);
    annotate_attempt_family_multiplicity_in_current_snapshot(connection, &mut candidates)?;
    snapshot
        .finish()
        .map_err(|error| ContextPackError::Storage(error.to_string()))?;

    let budget = TokenBudget::new(options.max_tokens.unwrap_or(4_000))
        .map_err(|error| ContextPackError::Pack(error.to_string()))?;
    let output_redaction_enabled =
        crate::config::workspace_output_redaction_enabled(&options.workspace_path);
    let draft = assemble_draft_with_profile_and_options_seeded(
        ContextPackProfile::Orientation,
        "orient fast recent memories",
        budget,
        candidates,
        crate::pack::PackAssemblyOptions {
            redaction_level: options.redaction_level,
            include_coverage_fill: options.output_options.include_coverage_fill,
            include_anti_pattern_first: true,
            relevance_floor: options.relevance_floor,
            mmr_relevance_weight: resolved_mmr_relevance_weight(options)?,
            output_redaction_enabled,
            lod_budget_shares: if options.no_lod {
                None
            } else {
                crate::pack::PackAssemblyOptions::default().lod_budget_shares
            },
            arena_mode: crate::pack::ArenaMode::Disabled,
        },
        &Deterministic::from_seed(0),
    )
    .map_err(|error| ContextPackError::Pack(error.to_string()))?;

    Ok(draft
        .items
        .into_iter()
        .filter_map(|item| {
            let (created_at, tags) = metadata.get(&item.memory_id.to_string())?.clone();
            Some(AdmittedContextMemory {
                item,
                created_at,
                tags,
            })
        })
        .collect())
}

fn orient_fast_snippet_source(content: &str) -> String {
    const MAX_CHARS: usize = 480;
    let truncated = content.chars().count() > MAX_CHARS;
    let kept_chars = if truncated {
        MAX_CHARS.saturating_sub(1)
    } else {
        MAX_CHARS
    };
    let mut snippet = content.chars().take(kept_chars).collect::<String>();
    if truncated {
        snippet.push('…');
    }
    snippet
}

pub fn run_context_pack_seeded(
    options: &ContextPackOptions,
    determinism: Deterministic<Seed>,
) -> Result<ContextResponse, ContextPackError> {
    run_context_pack_with_performance_seeded(options, PACK_COMMAND, determinism)
        .map(|run| run.response)
}

const PACK_DNA_SERIAL_GRAPH_TASK_COUNT: u64 = 1;
const DEFAULT_CONTEXT_PACK_DNA_MAX_ITEMS: usize = 10;
const DEFAULT_CONTEXT_PACK_DNA_MAX_EDGES: usize = 30;
const PACK_DNA_SERIAL_MERGE_ORDER_KEY: &str = concat!(
    "serial:normalize_inputs>voronoi_dominator>community_of_mass>",
    "ego_subgraph>ppr_neighbors>degraded"
);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ContextPackDnaConfig {
    enabled: bool,
    max_items: usize,
    max_edges: usize,
}

fn elapsed_millis_u64(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn trace_pack_dna_explain_orchestration(
    graph_explain_start: Instant,
    pack_dna_degraded_code: &str,
    graph_task_count: u64,
) {
    trace_pack_dna_explain_orchestration_with_timeout(
        graph_explain_start,
        pack_dna_degraded_code,
        graph_task_count,
        0,
    );
}

fn trace_pack_dna_explain_orchestration_with_timeout(
    graph_explain_start: Instant,
    pack_dna_degraded_code: &str,
    graph_task_count: u64,
    pack_dna_timeout_ms: u64,
) {
    tracing::debug!(
        target: "ee::context::pack_dna",
        explain_enabled = true,
        selection_latency_ms = 0_u64,
        graph_explain_latency_ms = elapsed_millis_u64(graph_explain_start),
        overlap_latency_ms = 0_u64,
        pack_dna_timeout_ms = pack_dna_timeout_ms,
        pack_dna_degraded_code = pack_dna_degraded_code,
        graph_task_count = graph_task_count,
        graph_merge_order_key = PACK_DNA_SERIAL_MERGE_ORDER_KEY,
        "pack DNA explain orchestration completed on serial path"
    );
}

#[cfg(test)]
type AfterPackPersistenceHook = Box<dyn FnOnce(&asupersync::Cx, bool)>;

#[cfg(test)]
thread_local! {
    static CONTEXT_PACK_DNA_COMPUTE_ERROR: RefCell<Option<crate::graph::GraphError>> = const { RefCell::new(None) };
    static AFTER_PACK_PERSISTENCE_HOOK: RefCell<Option<AfterPackPersistenceHook>> = const { RefCell::new(None) };
}

#[cfg(test)]
fn set_context_pack_dna_compute_error(error: Option<crate::graph::GraphError>) {
    CONTEXT_PACK_DNA_COMPUTE_ERROR.with(|slot| {
        *slot.borrow_mut() = error;
    });
}

#[cfg(test)]
fn install_after_pack_persistence_hook(hook: impl FnOnce(&asupersync::Cx, bool) + 'static) {
    AFTER_PACK_PERSISTENCE_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(hook));
    });
}

#[cfg(test)]
fn run_after_pack_persistence_hook(cx: &asupersync::Cx, succeeded: bool) {
    AFTER_PACK_PERSISTENCE_HOOK.with(|slot| {
        if let Some(hook) = slot.borrow_mut().take() {
            hook(cx, succeeded);
        }
    });
}

#[cfg(not(test))]
fn run_after_pack_persistence_hook(_cx: &asupersync::Cx, _succeeded: bool) {}

fn compute_context_pack_dna(
    projection: &crate::graph::MemoryGraphProjection,
    input: &crate::graph::pack_dna::PackDnaInput,
) -> crate::graph::GraphResult<crate::graph::pack_dna::PackDna> {
    #[cfg(test)]
    {
        if let Some(error) = CONTEXT_PACK_DNA_COMPUTE_ERROR.with(|slot| slot.borrow_mut().take()) {
            return Err(error);
        }
    }
    crate::graph::pack_dna::compute_pack_dna(projection, input)
}

fn resolve_pack_dna_config_for_response(
    workspace_path: Option<&Path>,
    response: &mut ContextResponse,
) -> Option<ContextPackDnaConfig> {
    match workspace_path
        .map(context_pack_dna_config)
        .unwrap_or(Ok(ContextPackDnaConfig {
            enabled: false,
            max_items: DEFAULT_CONTEXT_PACK_DNA_MAX_ITEMS,
            max_edges: DEFAULT_CONTEXT_PACK_DNA_MAX_EDGES,
        })) {
        Ok(config) if config.enabled => Some(config),
        Ok(_) => {
            response.data.pack_dna = Some(serde_json::Value::Null);
            push_pack_dna_feature_disabled_degradation(&mut response.data.degraded);
            None
        }
        Err(message) => {
            response.data.pack_dna = Some(serde_json::Value::Null);
            push_degradation(
                &mut response.data.degraded,
                "context_config_unavailable",
                ContextResponseSeverity::Medium,
                message,
                Some("Fix or remove .ee/config.toml.".to_string()),
            );
            None
        }
    }
}

/// Attach DNA while building an unfinalized response. Production callers
/// request it through `ContextPackOutputOptions::with_pack_dna` so the held
/// read snapshot supplies the graph before identity and persistence. A
/// finalized response is immutable and is left unchanged by this helper.
pub fn attach_pack_dna_to_context_response(database_path: &Path, response: &mut ContextResponse) {
    if response.data.finalized_text.is_some() {
        return;
    }
    let workspace_path = workspace_path_from_database_path(database_path);
    let Some(pack_dna_config) =
        resolve_pack_dna_config_for_response(workspace_path.as_deref(), response)
    else {
        return;
    };
    let graph_explain_start = Instant::now();
    let mut explanation_budget =
        crate::core::explanation_latency_budget::ExplanationWorkBudget::for_workspace(
            workspace_path.as_deref(),
        );
    let connection = match DbConnection::open_file_read_only(database_path) {
        Ok(connection) => connection,
        Err(error) => {
            response.data.pack_dna = Some(serde_json::Value::Null);
            push_degradation(
                &mut response.data.degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!("Pack DNA was requested but the memory graph could not be opened: {error}"),
                Some("ee status --json".to_string()),
            );
            trace_pack_dna_explain_orchestration(
                graph_explain_start,
                "context_graph_snapshot_unavailable",
                0,
            );
            return;
        }
    };

    attach_pack_dna_from_snapshot(
        &connection,
        response,
        pack_dna_config,
        graph_explain_start,
        &mut explanation_budget,
    );
    append_pack_explanation_budget_notices(
        response,
        &mut explanation_budget,
        workspace_path.as_deref(),
        database_path,
        None,
    );
}

fn pack_explanation_replay_command(
    response: &ContextResponse,
    options: Option<&ContextPackOptions>,
    workspace: Option<&Path>,
    database: &Path,
) -> String {
    const ORIGINAL_REQUEST_REPAIR: &str = "Repeat the original pack/context request with EE_EXPLANATION_BUDGET_MS=0, retaining its original filters, lens, pagination and admission options; the captured request cannot be represented faithfully by a standalone context command.";
    let Some(options) = options else {
        return ORIGINAL_REQUEST_REPAIR.to_owned();
    };
    // The context CLI can replay the scalar/graph controls below, but arbitrary
    // query-file filters, max-results, pagination and resolved lenses have no
    // equivalent context arguments. Never replace those with broader defaults.
    let mut remaining_filters = options.filters.clone();
    remaining_filters.temporal.as_of = None;
    let conflicting_clocks = options
        .as_of
        .zip(options.filters.temporal.as_of)
        .is_some_and(|(validity, query)| validity != query);
    if !remaining_filters.is_empty()
        || options.max_results.is_some()
        || options.pagination.is_some()
        || options.task_lens.is_some()
        || options.redaction_level == crate::models::RedactionLevel::Full
        || conflicting_clocks
    {
        return ORIGINAL_REQUEST_REPAIR.to_owned();
    }
    let mut replay = crate::core::explanation_latency_budget::ExplanationReplayCommand::new(
        "context",
        &response.data.request.query,
        workspace,
        database,
    );
    replay.flag("explain");
    replay.flag("read-only");
    replay.option(
        "max-tokens",
        &response.data.request.budget.max_tokens().to_string(),
    );
    replay.option(
        "candidate-pool",
        &response.data.request.candidate_pool.to_string(),
    );
    if response.data.request.named_profile().is_none() {
        replay.option("profile", response.data.request.profile.as_str());
    }
    replay.option("speed", options.speed.as_str());
    replay.option("source-mode", options.source_mode.as_str());
    replay.option("memory-scope", options.memory_scope.as_str());
    replay.option("redaction", options.redaction_level.as_str());
    if let Some(index) = &options.index_dir {
        replay.option("index-dir", &index.to_string_lossy());
    }
    if let Some(bead) = &options.bead_id {
        replay.option("bead-id", bead);
    }
    for task_path in &options.task_paths {
        replay.option("task-path", task_path);
    }
    if let Some(reference_time) = options.filters.temporal.as_of.or(options.as_of) {
        replay.option("as-of", &reference_time.to_rfc3339());
    }
    if let Some(floor) = options.relevance_floor {
        replay.option("relevance-floor", &floor.to_string());
    }
    if let Some(weight) = options.ppr_weight {
        replay.option("ppr-weight", &weight.to_string());
    }
    for symbol in &options.changed_symbols {
        replay.option("changed-symbol", symbol);
    }
    if let Some(snapshot) = &options.coordination_snapshot_path {
        replay.option("coordination-snapshot", &snapshot.to_string_lossy());
    }
    replay.option(
        "coordination-stale-after-ms",
        &options.coordination_stale_after_ms.to_string(),
    );
    for (enabled, flag) in [
        (options.strict_source_mode, "strict-source-mode"),
        (options.strict_scope, "strict-scope"),
        (options.no_global, "no-global"),
        (options.include_tombstoned, "include-tombstoned"),
        (options.include_expired, "include-expired"),
        (options.include_future, "include-future"),
        (options.include_stale, "include-stale"),
        (options.changed_symbols_from_git, "changed-symbols-from-git"),
        (options.require_fresh_sentinels, "require-fresh-sentinels"),
        (options.no_lod, "no-lod"),
    ] {
        if enabled {
            replay.flag(flag);
        }
    }
    let output = options.output_options;
    replay.option("pack-profile", output.profile.as_str());
    replay.option("resource-profile", output.resource_profile.as_str());
    for (name, value) in [
        ("no-coverage-fill", !output.include_coverage_fill),
        ("no-rendered-text", !output.include_rendered_text),
        ("no-skipped", !output.include_skipped),
        ("no-meta", !output.include_meta),
        (
            "include-non-affecting-degradations",
            output.include_non_affecting_degradations,
        ),
    ] {
        replay.option(name, &value.to_string());
    }
    replay.finish()
}

fn append_pack_explanation_budget_notices(
    response: &mut ContextResponse,
    budget: &mut crate::core::explanation_latency_budget::ExplanationWorkBudget,
    workspace: Option<&Path>,
    database: &Path,
    options: Option<&ContextPackOptions>,
) {
    let repair = pack_explanation_replay_command(response, options, workspace, database);
    for notice in budget.take_notices(&repair) {
        push_degradation(
            &mut response.data.degraded,
            notice.code,
            ContextResponseSeverity::Low,
            notice.message,
            Some(notice.repair),
        );
    }
}

fn attach_pack_dna_from_snapshot(
    connection: &DbConnection,
    response: &mut ContextResponse,
    pack_dna_config: ContextPackDnaConfig,
    graph_explain_start: Instant,
    budget: &mut crate::core::explanation_latency_budget::ExplanationWorkBudget,
) {
    if !budget.allows(crate::core::explanation_latency_budget::ExplanationComponent::PackDna) {
        response.data.pack_dna = None;
        return;
    }
    let pack_memory_ids = response
        .data
        .pack
        .items
        .iter()
        .map(|item| item.memory_id)
        .collect::<Vec<_>>();
    let query_seed_weights = response
        .data
        .pack
        .items
        .iter()
        .filter_map(|item| {
            let score = item.relevance.into_inner();
            (score.is_finite() && score > 0.0).then_some((item.memory_id, f64::from(score)))
        })
        .collect::<BTreeMap<_, _>>();
    let trust_anchor_memory_ids = response
        .data
        .pack
        .items
        .iter()
        .filter(|item| item.trust.posture() == PackTrustPosture::Authoritative)
        .map(|item| item.memory_id)
        .collect::<Vec<_>>();

    let input = crate::graph::pack_dna::PackDnaInput {
        pack_memory_ids,
        query_seed_weights,
        trust_anchor_memory_ids,
        ego_radius: crate::graph::pack_dna::DEFAULT_PACK_DNA_EGO_RADIUS,
        ppr_neighbor_limit: crate::graph::pack_dna::DEFAULT_PACK_DNA_PPR_NEIGHBOR_LIMIT,
    };
    let projection_seed_ids = pack_dna_projection_seed_ids(&input, pack_dna_config.max_items);
    let projection = match crate::graph::build_memory_graph_for_frontier(
        connection,
        &projection_seed_ids,
        &crate::graph::FrontierProjectionOptions {
            max_depth: input.ego_radius,
            max_edges: pack_dna_config.max_edges,
            min_weight: None,
            min_confidence: None,
        },
    ) {
        Ok(projection) => projection,
        Err(error) => {
            response.data.pack_dna = Some(serde_json::Value::Null);
            push_degradation(
                &mut response.data.degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!("Pack DNA was requested but memory graph projection failed: {error}"),
                Some("ee graph centrality-refresh --workspace .".to_string()),
            );
            trace_pack_dna_explain_orchestration(
                graph_explain_start,
                "context_graph_snapshot_unavailable",
                0,
            );
            return;
        }
    };
    // Projection may itself spend the allowance. Do not start graph algorithms
    // after optional work has run out of budget.
    if !budget.allows(crate::core::explanation_latency_budget::ExplanationComponent::PackDna) {
        response.data.pack_dna = None;
        return;
    }
    let pack_dna = match compute_context_pack_dna(&projection, &input) {
        Ok(pack_dna) => pack_dna,
        Err(crate::graph::GraphError::AlgorithmTimeout { timeout_ms, .. }) => {
            let pack_dna = crate::graph::pack_dna::PackDna {
                schema: crate::graph::pack_dna::PACK_DNA_SCHEMA_V1,
                snapshot_version: projection.snapshot_version,
                pack_memory_count: input.pack_memory_ids.len(),
                query_seed_count: input.query_seed_weights.len(),
                trust_anchor_count: input.trust_anchor_memory_ids.len(),
                dominator: None,
                community_of_mass: None,
                ego_subgraph: None,
                ppr_neighbors: Vec::new(),
                degraded: vec![crate::graph::pack_dna::pack_dna_timeout_degradation(
                    timeout_ms,
                )],
            };
            for degradation in &pack_dna.degraded {
                push_degradation(
                    &mut response.data.degraded,
                    &degradation.code,
                    context_severity_from_pack_dna(&degradation.severity),
                    degradation.message.clone(),
                    Some(degradation.repair.clone()),
                );
            }
            trace_pack_dna_explain_orchestration_with_timeout(
                graph_explain_start,
                GRAPH_PACK_DNA_TIMEOUT_CODE,
                PACK_DNA_SERIAL_GRAPH_TASK_COUNT,
                timeout_ms,
            );
            response.data.pack_dna =
                Some(serde_json::to_value(&pack_dna).unwrap_or(serde_json::Value::Null));
            return;
        }
        Err(error) => {
            response.data.pack_dna = Some(serde_json::Value::Null);
            push_degradation(
                &mut response.data.degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!("Pack DNA computation failed: {error}"),
                Some("ee graph centrality-refresh --workspace .".to_string()),
            );
            trace_pack_dna_explain_orchestration(
                graph_explain_start,
                "context_graph_snapshot_unavailable",
                PACK_DNA_SERIAL_GRAPH_TASK_COUNT,
            );
            return;
        }
    };

    for degradation in &pack_dna.degraded {
        push_degradation(
            &mut response.data.degraded,
            &degradation.code,
            context_severity_from_pack_dna(&degradation.severity),
            degradation.message.clone(),
            Some(degradation.repair.clone()),
        );
    }

    let pack_dna_degraded_codes = pack_dna
        .degraded
        .iter()
        .map(|degradation| degradation.code.as_str())
        .collect::<Vec<_>>()
        .join(",");
    trace_pack_dna_explain_orchestration(
        graph_explain_start,
        if pack_dna_degraded_codes.is_empty() {
            "none"
        } else {
            pack_dna_degraded_codes.as_str()
        },
        PACK_DNA_SERIAL_GRAPH_TASK_COUNT,
    );
    response.data.pack_dna =
        Some(serde_json::to_value(&pack_dna).unwrap_or(serde_json::Value::Null));
}

fn workspace_path_from_database_path(database_path: &Path) -> Option<PathBuf> {
    let ee_dir = database_path.parent()?;
    (ee_dir.file_name()? == ".ee").then(|| ee_dir.parent().map(Path::to_path_buf))?
}

fn context_pack_dna_config(workspace_path: &Path) -> Result<ContextPackDnaConfig, String> {
    let config = context_workspace_config(workspace_path, "Pack DNA")?;
    let Some(config) = config else {
        return Ok(ContextPackDnaConfig {
            enabled: false,
            max_items: DEFAULT_CONTEXT_PACK_DNA_MAX_ITEMS,
            max_edges: DEFAULT_CONTEXT_PACK_DNA_MAX_EDGES,
        });
    };
    Ok(ContextPackDnaConfig {
        enabled: config.graph.feature.pack_dna_enabled.unwrap_or(false),
        max_items: pack_dna_usize_config(
            config.graph.pack_dna.max_items,
            GRAPH_PACK_DNA_MAX_ITEMS_KEY,
        )?
        .unwrap_or(DEFAULT_CONTEXT_PACK_DNA_MAX_ITEMS),
        max_edges: pack_dna_usize_config(
            config.graph.pack_dna.max_edges,
            GRAPH_PACK_DNA_MAX_EDGES_KEY,
        )?
        .unwrap_or(DEFAULT_CONTEXT_PACK_DNA_MAX_EDGES),
    })
}

fn pack_dna_usize_config(value: Option<u64>, key: &str) -> Result<Option<usize>, String> {
    value
        .map(|value| {
            usize::try_from(value).map_err(|_| {
                format!("Pack DNA skipped because {key}={value} does not fit this platform")
            })
        })
        .transpose()
}

fn pack_dna_projection_seed_ids(
    input: &crate::graph::pack_dna::PackDnaInput,
    max_items: usize,
) -> Vec<String> {
    let mut seeds = Vec::new();
    let mut seen = BTreeSet::new();
    pack_dna_push_seed_ids(
        &mut seeds,
        &mut seen,
        input.trust_anchor_memory_ids.iter().copied(),
        max_items,
    );
    pack_dna_push_seed_ids(
        &mut seeds,
        &mut seen,
        input.query_seed_weights.keys().copied(),
        max_items,
    );
    pack_dna_push_seed_ids(
        &mut seeds,
        &mut seen,
        input.pack_memory_ids.iter().copied(),
        max_items,
    );
    seeds
}

fn pack_dna_push_seed_ids(
    seeds: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
    memory_ids: impl IntoIterator<Item = MemoryId>,
    max_items: usize,
) {
    if seeds.len() >= max_items {
        return;
    }
    let mut memory_ids = memory_ids
        .into_iter()
        .map(|memory_id| memory_id.to_string())
        .collect::<Vec<_>>();
    sort_by_ulid_payload_or_lexical(&mut memory_ids, String::as_str);
    for memory_id in memory_ids {
        if seeds.len() >= max_items {
            return;
        }
        if seen.insert(memory_id.clone()) {
            seeds.push(memory_id);
        }
    }
}

fn push_pack_dna_feature_disabled_degradation(degraded: &mut Vec<ContextResponseDegradation>) {
    push_degradation(
        degraded,
        "graph_feature_disabled",
        ContextResponseSeverity::Medium,
        format!("Pack DNA is disabled by {GRAPH_FEATURE_PACK_DNA_ENABLED_KEY}."),
        Some(format!(
            "ee config set {GRAPH_FEATURE_PACK_DNA_ENABLED_KEY} true"
        )),
    );
}

fn context_severity_from_pack_dna(severity: &str) -> ContextResponseSeverity {
    ContextResponseSeverity::parse_lossy(severity)
}

pub fn run_context_pack_with_performance(
    options: &ContextPackOptions,
    command: &'static str,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    crate::core::run_cli_with_cx(PACK_COMMAND_TIMEOUT, |cx| async move {
        run_context_pack_with_performance_with_cx(&cx, options, command).await
    })
    .map_err(|error| ContextPackError::Pack(format!("Failed to start pack runtime: {error}")))?
}

/// Optional retrieval adapter; pack policy, budgets, hydration, and all writes
/// remain in the canonical pipeline. An unavailable adapter returns its actual
/// degradation and the pipeline performs ordinary in-process retrieval.
/// The boolean permits an already-loaded local model or an admitted complete
/// current lexical fallback for a read-only request. A provider must not
/// initialize or download a model when it is true.
pub(crate) type ContextSearchProvider<'a> = dyn Fn(
        &SearchOptions,
        bool,
    )
        -> Result<crate::core::search::PackSearchHandoff, crate::core::search::SearchDegradation>
    + Sync
    + 'a;

pub(crate) fn run_context_pack_with_search_provider(
    options: &ContextPackOptions,
    command: &'static str,
    provider: &ContextSearchProvider<'_>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    crate::core::run_cli_with_cx(PACK_COMMAND_TIMEOUT, |cx| async move {
        run_context_pack_with_performance_inner(
            options,
            command,
            &mut Deterministic::from_seed(0),
            PackRecordPersistence::Ambient,
            ContextPackControl::new(&cx, None, None),
            None,
            Some(provider),
        )
        .await
    })
    .map_err(|error| ContextPackError::Pack(format!("Failed to start pack runtime: {error}")))?
}

pub async fn run_context_pack_with_performance_with_cx(
    cx: &asupersync::Cx,
    options: &ContextPackOptions,
    command: &'static str,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    let mut determinism = Deterministic::from_seed(0);
    run_context_pack_with_performance_inner(
        options,
        command,
        &mut determinism,
        PackRecordPersistence::Ambient,
        ContextPackControl::new(cx, None, None),
        None,
        None,
    )
    .await
}

pub fn context_request_from_options(
    options: &ContextPackOptions,
) -> Result<ContextRequest, ContextPackError> {
    let runtime_profile = runtime_profile_for_workspace(&options.workspace_path);
    Ok(context_request_from_options_with_runtime_profile(options, &runtime_profile)?.request)
}

/// An omitted candidate pool follows `pack.candidate_pool` (GH #49). The
/// profile caps apply afterwards, to the resolved value.
fn resolved_candidate_pool(options: &ContextPackOptions) -> Result<Option<u32>, ContextPackError> {
    crate::core::config_surface::resolve_pack_candidate_pool(
        &options.workspace_path,
        options.candidate_pool,
    )
    .map_err(|error| ContextPackError::Search(SearchError::Configuration(error.to_string())))
}

fn resolved_mmr_relevance_weight(options: &ContextPackOptions) -> Result<f32, ContextPackError> {
    crate::core::config_surface::resolve_pack_mmr_relevance_weight(&options.workspace_path)
        .map_err(|error| ContextPackError::Search(SearchError::Configuration(error.to_string())))
}

/// An omitted budget follows `pack.default_max_tokens` through every config
/// layer. `options.max_tokens` stays the caller's explicit request: adaptive
/// budgeting and the L2 key both need to tell an explicit budget from a
/// default one.
fn resolved_max_tokens(options: &ContextPackOptions) -> Result<Option<u32>, ContextPackError> {
    crate::core::config_surface::resolve_pack_max_tokens(
        &options.workspace_path,
        options.max_tokens,
    )
    .map_err(|error| ContextPackError::Search(SearchError::Configuration(error.to_string())))
}

/// An omitted profile follows `pack.default_profile` through every config layer.
fn resolved_profile(
    options: &ContextPackOptions,
) -> Result<Option<ContextPackProfile>, ContextPackError> {
    crate::core::config_surface::resolve_pack_profile(&options.workspace_path, options.profile)
        .map_err(|error| ContextPackError::Search(SearchError::Configuration(error.to_string())))
}

struct RuntimeProfileCappedRequest {
    request: ContextRequest,
    effective_max_tokens: u32,
    tokens_capped: bool,
    effective_candidate_pool: u32,
    candidate_pool_capped: bool,
}

fn context_request_from_options_with_runtime_profile(
    options: &ContextPackOptions,
    runtime_profile: &RuntimeProfileReport,
) -> Result<RuntimeProfileCappedRequest, ContextPackError> {
    context_request_from_options_with_runtime_profile_and_named(options, runtime_profile, None)
}

fn context_request_from_options_with_runtime_profile_and_named(
    options: &ContextPackOptions,
    runtime_profile: &RuntimeProfileReport,
    named_profile_input: Option<&NamedContextProfileInput>,
) -> Result<RuntimeProfileCappedRequest, ContextPackError> {
    bead_affinity::validate_request(options)?;
    let configured_max_tokens = resolved_max_tokens(options)?;
    let configured_candidate_pool = resolved_candidate_pool(options)?;
    let resolved_named = if let Some(named_input) = named_profile_input {
        let ceiling = ContextProfileBudgetCeiling {
            max_tokens: configured_max_tokens.unwrap_or(crate::pack::DEFAULT_CONTEXT_MAX_TOKENS),
            candidate_pool: configured_candidate_pool
                .unwrap_or(crate::pack::DEFAULT_CANDIDATE_POOL),
        };
        Some(
            resolve_named_context_profile(&options.workspace_path, named_input, ceiling)
                .map_err(ContextPackError::NamedProfile)?,
        )
    } else {
        None
    };
    let effective_profile_opt = match &resolved_named {
        Some(named) => Some(named.base_profile),
        None => resolved_profile(options)?,
    };
    let effective_max_tokens_input = resolved_named
        .as_ref()
        .and_then(|named| named.max_tokens_cap)
        .or(configured_max_tokens);
    let effective_candidate_pool_input = resolved_named
        .as_ref()
        .and_then(|named| named.candidate_pool_cap)
        .or(configured_candidate_pool);

    let mut request = ContextRequest::new(ContextRequestInput {
        query: options.query.clone(),
        profile: effective_profile_opt,
        max_tokens: effective_max_tokens_input,
        candidate_pool: effective_candidate_pool_input,
        max_results: options.max_results,
        sections: Vec::new(),
    })
    .map_err(|error| ContextPackError::Pack(error.to_string()))?;
    request.resolved_profile = resolved_named;
    let (effective_max_tokens, tokens_capped) =
        runtime_profile.cap_pack_max_tokens(request.budget.max_tokens());
    let (effective_candidate_pool, candidate_pool_capped) =
        runtime_profile.cap_pack_candidate_pool(request.candidate_pool);
    if tokens_capped || candidate_pool_capped {
        let preserved_resolved_profile = request.resolved_profile.take();
        request = ContextRequest::new(ContextRequestInput {
            query: request.query.clone(),
            profile: Some(request.profile),
            max_tokens: Some(effective_max_tokens),
            candidate_pool: Some(effective_candidate_pool),
            max_results: request.max_results,
            sections: Vec::new(),
        })
        .map_err(|error| ContextPackError::Pack(error.to_string()))?;
        request.resolved_profile = preserved_resolved_profile;
    }
    request.task_paths = task_paths::normalize(&options.workspace_path, &options.task_paths)?;
    request.reference_time = context_validity_reference_time(options, &options.filters);
    Ok(RuntimeProfileCappedRequest {
        request,
        effective_max_tokens,
        tokens_capped,
        effective_candidate_pool,
        candidate_pool_capped,
    })
}

pub fn run_context_pack_with_performance_controlled(
    options: &ContextPackOptions,
    command: &'static str,
    deadline: Option<Duration>,
    cancellation_flag: Option<&AtomicBool>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    run_context_pack_with_performance_and_named_profile_controlled(
        options,
        command,
        None,
        deadline,
        cancellation_flag,
    )
}

pub fn run_context_pack_with_performance_and_named_profile_controlled(
    options: &ContextPackOptions,
    command: &'static str,
    named_profile: Option<&NamedContextProfileInput>,
    deadline: Option<Duration>,
    cancellation_flag: Option<&AtomicBool>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    run_context_pack_with_runtime_and_named_profile_controlled(
        options,
        command,
        named_profile,
        deadline,
        cancellation_flag,
        None,
    )
}

pub(crate) fn run_context_pack_with_runtime_and_performance_controlled(
    options: &ContextPackOptions,
    command: &'static str,
    deadline: Option<Duration>,
    cancellation_flag: Option<&AtomicBool>,
    runtime: Option<&asupersync::runtime::Runtime>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    run_context_pack_with_runtime_and_named_profile_controlled(
        options,
        command,
        None,
        deadline,
        cancellation_flag,
        runtime,
    )
}

pub(crate) fn run_context_pack_with_runtime_and_named_profile_controlled(
    options: &ContextPackOptions,
    command: &'static str,
    named_profile: Option<&NamedContextProfileInput>,
    deadline: Option<Duration>,
    cancellation_flag: Option<&AtomicBool>,
    runtime: Option<&asupersync::runtime::Runtime>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    let runtime_timeout = deadline
        .unwrap_or(Duration::from_secs(60))
        .max(Duration::from_secs(60));
    match runtime {
        Some(runtime) => {
            crate::core::run_with_runtime_cx(runtime, runtime_timeout, |cx| async move {
                let mut determinism = Deterministic::from_seed(0);
                run_context_pack_with_performance_inner(
                    options,
                    command,
                    &mut determinism,
                    PackRecordPersistence::Ambient,
                    ContextPackControl {
                        named_profile,
                        ..ContextPackControl::new(&cx, deadline, cancellation_flag)
                    },
                    None,
                    None,
                )
                .await
            })
        }
        None => crate::core::run_cli_with_cx(runtime_timeout, |cx| async move {
            let mut determinism = Deterministic::from_seed(0);
            run_context_pack_with_performance_inner(
                options,
                command,
                &mut determinism,
                PackRecordPersistence::Ambient,
                ContextPackControl {
                    named_profile,
                    ..ContextPackControl::new(&cx, deadline, cancellation_flag)
                },
                None,
                None,
            )
            .await
        })
        .map_err(|error| {
            ContextPackError::Pack(format!("Failed to start pack runtime: {error}"))
        })?,
    }
}

/// Captured pre-persistence assembly artifacts shared across identical
/// concurrent `ee.daemon.context` requests (bd-daemon-context-coalescing-7uhki).
///
/// The leader performs full canonical retrieval, index reconciliation, L2
/// lookup, ranking, pack assembly, and finalization without writing
/// `pack_records`, `audit_log`, or L2 cache entries. Each caller (leader and
/// followers) then finishes its own persistence and audit under its own
/// deadline and shutdown signal.
#[derive(Clone, Debug)]
struct ContextPackCoalescedMeta {
    non_ledger_memory_ids: BTreeSet<String>,
    read_snapshot_generation: Option<u64>,
    database_path: PathBuf,
    l2_cache_context: Option<ContextPackL2Context>,
    search_options: SearchOptions,
    search_audit_facts: Option<crate::core::search::SearchAuditFacts>,
}

#[derive(Clone, Debug)]
pub(crate) struct ContextPackCoalescedAssembly {
    pub(crate) run: ContextPackPerformanceRun,
    meta: Option<ContextPackCoalescedMeta>,
}

/// Non-search workspace inputs read during canonical context pack assembly,
/// exposed so `ee.daemon.context` single-flight keys cover every input the pack
/// reads (bd-daemon-context-coalescing-7uhki).
#[derive(Clone, Debug)]
pub(crate) struct ContextPackCoalescingWitnesses {
    pub(crate) search_options: SearchOptions,
    pub(crate) graph_generation: Option<u64>,
    pub(crate) personalization_generation: Option<u64>,
    pub(crate) runtime_profile_debug: String,
    pub(crate) focus_state_digest: String,
    pub(crate) legacy_selection_certificate: bool,
}

const CONTEXT_COALESCING_FOCUS_STATE_MAX_BYTES: u64 = 256 * 1024;

/// Gather the workspace-level witnesses required to build a sound single-flight
/// key for `ee.daemon.context`. Returns `None` when any input cannot be
/// attested cleanly (missing store, live file/anchor freshness required,
/// symlinked/oversize focus state, or invalid options), causing the request to
/// run independently without coalescing.
pub(crate) fn context_pack_coalescing_witnesses(
    options: &ContextPackOptions,
) -> Option<ContextPackCoalescingWitnesses> {
    if options.baseline_write.is_some()
        || options.bead_id.is_some()
        || options.changed_symbols_from_git
        || options.coordination_snapshot_path.is_some()
        || options.require_fresh_sentinels
        || options.output_options.include_pack_dna
    {
        return None;
    }

    let runtime_profile = runtime_profile_for_workspace(&options.workspace_path);
    let RuntimeProfileCappedRequest { request, .. } =
        context_request_from_options_with_runtime_profile(options, &runtime_profile).ok()?;
    let effective_filters = context_effective_filters(options);
    if effective_filters.redaction.requests_bypass() {
        return None;
    }

    let database_path = crate::core::config_surface::resolve_workspace_database_path(
        &options.workspace_path,
        options.database_path.as_deref(),
    )
    .ok()?;
    if !database_path.is_file() {
        return None;
    }
    let index_dir = crate::core::config_surface::resolve_workspace_index_dir(
        &options.workspace_path,
        Some(&database_path),
        options.index_dir.as_deref(),
    )
    .ok()?;

    let search_options = SearchOptions {
        workspace_path: options.workspace_path.clone(),
        database_path: Some(database_path.clone()),
        index_dir: Some(index_dir),
        query: request.query,
        limit: request.candidate_pool,
        speed: options.speed,
        explain: false,
        as_of: context_validity_reference_time(options, &effective_filters),
        include_tombstoned: options.include_tombstoned,
        include_expired: context_include_expired(options, &effective_filters),
        include_future: context_include_future(options, &effective_filters),
        include_stale: context_include_stale(options, &effective_filters),
        relevance_floor: Some(options.relevance_floor.unwrap_or(0.0)),
        dedup_mode: crate::core::search::SearchDedupMode::DocId,
        source_mode: options.source_mode,
        strict_source_mode: options.strict_source_mode,
        memory_scope: options.memory_scope,
        no_global: options.no_global,
        strict_scope: options.strict_scope,
    };
    search_options.validate().ok()?;

    let connection = DbConnection::open_file_read_only(&database_path).ok()?;
    // File-backed evidence and live code anchors inspect workspace files during
    // assembly independently of SQLite generations; run those independently.
    if context_pack_l2_requires_live_freshness(&connection) {
        return None;
    }
    let graph_generation = context_pack_l2_graph_generation(&connection).ok()?;
    let personalization_generation =
        context_pack_l2_personalization_generation(&connection).ok()?;

    let focus_path = focus_state_path(&options.workspace_path);
    let focus_state_digest = if context_pack_l2_path_is_definitely_absent(&focus_path) {
        "absent".to_owned()
    } else {
        let metadata = std::fs::symlink_metadata(&focus_path).ok()?;
        if metadata.file_type().is_symlink()
            || !metadata.file_type().is_file()
            || metadata.len() > CONTEXT_COALESCING_FOCUS_STATE_MAX_BYTES
        {
            return None;
        }
        let bytes = std::fs::read(&focus_path).ok()?;
        format!("blake3:{}", blake3::hash(&bytes).to_hex())
    };

    Some(ContextPackCoalescingWitnesses {
        search_options,
        graph_generation,
        personalization_generation,
        runtime_profile_debug: format!("{runtime_profile:?}"),
        focus_state_digest,
        legacy_selection_certificate: env_var_is_set(EnvVar::LegacySelectionCertificate),
    })
}

/// Run the canonical context pack assembly path without writing pack records,
/// audit rows, or L2 cache files so identical concurrent `ee.daemon.context`
/// requests can share one assembly pass and then finish persistence
/// independently (bd-daemon-context-coalescing-7uhki).
pub(crate) fn run_context_pack_coalescible_assembly_controlled(
    options: &ContextPackOptions,
    command: &'static str,
    deadline: Option<Duration>,
    cancellation_flag: Option<&AtomicBool>,
    runtime: Option<&asupersync::runtime::Runtime>,
) -> Result<ContextPackCoalescedAssembly, ContextPackError> {
    let runtime_timeout = deadline
        .unwrap_or(Duration::from_secs(60))
        .max(Duration::from_secs(60));
    match runtime {
        Some(runtime) => {
            crate::core::run_with_runtime_cx(runtime, runtime_timeout, |cx| async move {
                let mut determinism = Deterministic::from_seed(0);
                let mut coalesced_meta = None;
                let run = run_context_pack_attempt(
                    options,
                    command,
                    &mut determinism,
                    PackRecordPersistence::DeferredToCaller,
                    ContextPackControl::new(&cx, deadline, cancellation_flag),
                    None,
                    None,
                    ContextPackAttempt {
                        total_start: Instant::now(),
                        embedder_resolved_before:
                            crate::core::index::default_search_embedder_resolved(),
                        trace: ContextPerformanceTrace::default(),
                    },
                    Some(&mut coalesced_meta),
                )
                .await?;
                Ok(ContextPackCoalescedAssembly {
                    run,
                    meta: coalesced_meta,
                })
            })
        }
        None => crate::core::run_cli_with_cx(runtime_timeout, |cx| async move {
            let mut determinism = Deterministic::from_seed(0);
            let mut coalesced_meta = None;
            let run = run_context_pack_attempt(
                options,
                command,
                &mut determinism,
                PackRecordPersistence::DeferredToCaller,
                ContextPackControl::new(&cx, deadline, cancellation_flag),
                None,
                None,
                ContextPackAttempt {
                    total_start: Instant::now(),
                    embedder_resolved_before: crate::core::index::default_search_embedder_resolved(
                    ),
                    trace: ContextPerformanceTrace::default(),
                },
                Some(&mut coalesced_meta),
            )
            .await?;
            Ok(ContextPackCoalescedAssembly {
                run,
                meta: coalesced_meta,
            })
        })
        .map_err(|error| {
            ContextPackError::Pack(format!("Failed to start pack runtime: {error}"))
        })?,
    }
}

fn check_coalesced_caller_control(
    deadline_at: Option<Instant>,
    cancellation_flag: Option<&AtomicBool>,
) -> Result<(), ContextPackError> {
    if cancellation_flag.is_some_and(|flag| flag.load(Ordering::SeqCst)) {
        return Err(ContextPackError::Cancelled(
            asupersync::CancelReason::shutdown()
                .with_message("context pack cancelled by caller shutdown signal"),
        ));
    }
    if let Some(deadline) = deadline_at
        && Instant::now() >= deadline
    {
        return Err(ContextPackError::DeadlineExceeded(
            asupersync::CancelReason::deadline()
                .with_message("context pack deadline expired before persistence checkpoint"),
        ));
    }
    Ok(())
}

/// Complete per-request pack-record persistence, retrieval + pack audit rows,
/// SLO timing degradations, and (once for the leader/first persister) L2 cache
/// storage for a coalesced `ee.daemon.context` request
/// (bd-daemon-context-coalescing-7uhki).
pub(crate) fn finish_coalesced_context_pack_request(
    assembly: ContextPackCoalescedAssembly,
    options: &ContextPackOptions,
    command: &'static str,
    allow_l2_store: bool,
    deadline: Option<Duration>,
    cancellation_flag: Option<&AtomicBool>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    let deadline_at = deadline.and_then(|duration| Instant::now().checked_add(duration));
    check_coalesced_caller_control(deadline_at, cancellation_flag)?;

    let mut run = assembly.run;
    let Some(meta) = assembly.meta else {
        // L2 hit: read-only replay has no durable persistence or audit writes.
        return Ok(run);
    };

    let mut persist_connection = None;
    let persist_result = if options.persist_pack {
        match DbConnection::open_file(&meta.database_path) {
            Ok(connection) => {
                let mut pack_persistence = PackPersistenceSubspans::default();
                if let (Some(audit_facts), Some(search_report)) =
                    (meta.search_audit_facts.as_ref(), run.search_report.as_ref())
                {
                    audit_facts.record_ambient(
                        &meta.search_options,
                        &connection,
                        &search_report.results,
                        search_report.status,
                    );
                }
                let result = persist_pack_record_measured(
                    &connection,
                    &options.workspace_path,
                    &run.response.data.request,
                    &run.response.data.pack,
                    &run.response.data.degraded,
                    &meta.non_ledger_memory_ids,
                    options.task_lens.as_ref(),
                    options.baseline_write.as_ref(),
                    &mut pack_persistence,
                )
                .map(Some);
                persist_connection = Some(connection);
                result
            }
            Err(error) => Err(error.to_string()),
        }
    } else {
        Ok(None)
    };

    check_coalesced_caller_control(deadline_at, cancellation_flag)?;
    let persist_succeeded = matches!(persist_result, Ok(Some(_)));
    if let Err(persist_error) = &persist_result {
        run.response.data.degraded.retain(|entry| {
            entry.code != GLOBAL_ITEMS_NOT_PERSISTED_CODE
                && entry.code != CROSS_SHARD_ITEMS_NOT_PERSISTED_CODE
        });
        let (message, repair) = context_pack_persist_failed_message_and_repair(persist_error);
        push_degradation(
            &mut run.response.data.degraded,
            "context_pack_persist_failed",
            ContextResponseSeverity::Medium,
            message,
            Some(repair),
        );
        finalize_context_response(
            &mut run.response,
            options.output_options,
            meta.read_snapshot_generation,
            options.task_lens.as_ref(),
        );
    }

    if let Some(slo) = &run.response.data.slo {
        run.response.data.degraded.extend(slo.timing_degradations());
    }

    check_coalesced_caller_control(deadline_at, cancellation_flag)?;
    if options.persist_pack && persist_succeeded {
        if let Some(connection) = persist_connection.as_ref() {
            audit_context_pack_assembly_with_connection(
                connection,
                &options.workspace_path,
                &run.response,
            );
        } else {
            audit_context_pack_assembly(
                &meta.database_path,
                &options.workspace_path,
                &run.response,
            );
        }
    }

    check_coalesced_caller_control(deadline_at, cancellation_flag)?;
    if allow_l2_store
        && persist_succeeded
        && let Some(l2_context) = &meta.l2_cache_context
        && let Some(connection) = persist_connection.as_ref()
        && let Some(search_report) = run.search_report.as_ref()
        && context_pack_l2_database_generation(connection, Some(&l2_context.key_input.workspace_id))
            .ok()
            == Some(l2_context.key_input.database_generation)
        && let Some(stored_key) = context_pack_l2_store_with_mode(
            l2_context,
            options,
            search_report,
            &mut run.response,
            false,
        )
    {
        if options.filters.is_empty() {
            record_spec_pack_ring_from_foreground(
                l2_context,
                command,
                options,
                &run.response,
                &stored_key,
            );
        }
        run.l2_store_receipt = Some(ContextPackL2StoreReceipt {
            key: stored_key,
            database_generation: l2_context.key_input.database_generation,
            index_generation: l2_context.key_input.index_generation,
            graph_generation: l2_context.key_input.graph_generation,
            personalization_generation: l2_context.key_input.personalization_generation,
            was_cache_hit: false,
        });
    }

    // The coalesced draft and any shared cache entry must be free of caller IDs.
    run.response.data.ledger_pack_id = persist_result.ok().flatten();
    Ok(run)
}

pub fn run_context_pack_with_performance_seeded(
    options: &ContextPackOptions,
    command: &'static str,
    mut determinism: Deterministic<Seed>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    crate::core::run_cli_with_cx(PACK_COMMAND_TIMEOUT, |cx| async move {
        run_context_pack_with_performance_inner(
            options,
            command,
            &mut determinism,
            PackRecordPersistence::Seeded,
            ContextPackControl::new(&cx, None, None),
            None,
            None,
        )
        .await
    })
    .map_err(|error| ContextPackError::Pack(format!("Failed to start pack runtime: {error}")))?
}

static ACTIVE_FOREGROUND_CONTEXT_PACKS: OnceLock<Mutex<BTreeMap<PathBuf, usize>>> = OnceLock::new();

fn active_foreground_context_packs() -> &'static Mutex<BTreeMap<PathBuf, usize>> {
    ACTIVE_FOREGROUND_CONTEXT_PACKS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

fn canonical_foreground_pack_key(workspace_path: &Path) -> PathBuf {
    workspace_path
        .canonicalize()
        .unwrap_or_else(|_| workspace_path.to_path_buf())
}

struct ForegroundContextPackGuard {
    workspace_key: Option<PathBuf>,
}

impl ForegroundContextPackGuard {
    fn acquire(is_foreground: bool, workspace_path: &Path) -> Self {
        let workspace_key = is_foreground.then(|| {
            let key = canonical_foreground_pack_key(workspace_path);
            let mut active = active_foreground_context_packs()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *active.entry(key.clone()).or_insert(0) += 1;
            key
        });
        Self { workspace_key }
    }
}

impl Drop for ForegroundContextPackGuard {
    fn drop(&mut self) {
        if let Some(key) = self.workspace_key.take() {
            let mut active = active_foreground_context_packs()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(count) = active.get_mut(&key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    active.remove(&key);
                }
            }
        }
    }
}

/// Returns true when at least one foreground context-pack assembly is currently
/// executing for `workspace_path` in this process. Used by speculative
/// pre-assembly QoS gates.
#[must_use]
pub(crate) fn foreground_context_pack_active(workspace_path: &Path) -> bool {
    let key = canonical_foreground_pack_key(workspace_path);
    active_foreground_context_packs()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .copied()
        .unwrap_or(0)
        > 0
}

#[derive(Clone, Copy)]
enum PackRecordPersistence {
    Ambient,
    Seeded,
    /// Side-effect-free speculative L2 warm-up: never mutates the database,
    /// audit log, baseline ledger, or spec-pack ring, but may write an L2
    /// cache entry when live source generations still match the snapshot.
    SpeculativeL2Only,
    /// Coalesced daemon context assembly (bd-daemon-context-coalescing-7uhki):
    /// performs canonical assembly and finalization once without mutating
    /// SQLite or L2, returning persistence metadata so each coalesced caller
    /// performs its own durable persistence and audit independently.
    DeferredToCaller,
}

#[derive(Clone, Copy)]
struct ContextPackControl<'a> {
    cx: &'a asupersync::Cx,
    isolated_workspace: bool,
    deadline: Option<Instant>,
    cancellation_flag: Option<&'a AtomicBool>,
    why_not: Option<&'a why_not::WhyNotSelectionProbe>,
    named_profile: Option<&'a NamedContextProfileInput>,
}

impl<'a> ContextPackControl<'a> {
    fn new(
        cx: &'a asupersync::Cx,
        deadline: Option<Duration>,
        cancellation_flag: Option<&'a AtomicBool>,
    ) -> Self {
        let now = Instant::now();
        Self {
            cx,
            isolated_workspace: false,
            deadline: deadline.and_then(|duration| now.checked_add(duration)),
            cancellation_flag,
            why_not: None,
            named_profile: None,
        }
    }

    fn check(self) -> Result<(), ContextPackError> {
        if let Some(flag) = self.cancellation_flag
            && flag.load(Ordering::SeqCst)
        {
            return Err(ContextPackError::Cancelled(
                crate::core::outcome::attributed_cancel_reason(
                    self.cx,
                    asupersync::CancelKind::Shutdown,
                    "context pack cancelled by caller shutdown signal",
                ),
            ));
        }
        if let Some(deadline) = self.deadline
            && Instant::now() >= deadline
        {
            return Err(ContextPackError::DeadlineExceeded(
                crate::core::outcome::attributed_cancel_reason(
                    self.cx,
                    asupersync::CancelKind::Deadline,
                    "context pack deadline expired before the next execution checkpoint",
                ),
            ));
        }
        self.cx.checkpoint().map_err(|_| {
            context_pack_cancellation_error(self.cx.cancel_reason().unwrap_or_else(|| {
                crate::core::outcome::attributed_cancel_reason(
                    self.cx,
                    asupersync::CancelKind::User,
                    "context pack cancelled without a recorded reason",
                )
            }))
        })
    }
}

/// Explain why a target memory was (or was not) selected for a context pack.
///
/// This is the read-only counterfactual of [`run_context_pack_with_performance`]
/// (`ee why-not`, the reverse of `ee why`). A one-target observer follows the
/// production pack through retrieval, filtering and mixed-source selection.
/// The report therefore reflects native rule/evidence budget competition,
/// graph/focus fan-in, pagination and the contradiction guard. Missing targets
/// are reconstructed only for explanation, never inserted into selection.
/// Nothing is persisted, mutated, or cached.
///
/// When the target is in the candidate pool the report's `reason_source` is
/// `authoritative`; for a reconstructed not-retrieved candidate it is
/// `reconstructed` (E1.4 — handled by the library's `reason_source` mapping).
///
/// # Errors
///
/// Returns [`ContextPackError`] when the database is missing, the search
/// backend fails, the target memory does not exist, or the report cannot be
/// assembled.
pub fn explain_why_not(
    options: &ContextPackOptions,
    target_memory_id: MemoryId,
    determinism: &mut Deterministic<Seed>,
) -> Result<WhyNotSelectedReport, ContextPackError> {
    why_not::explain_memory(options, target_memory_id, determinism)
}

/// CLI-facing convenience wrapper for [`explain_why_not`] that uses the same
/// fixed determinism seed as [`run_context_pack_with_performance`], so the
/// counterfactual reflects the exact selection the default `ee pack` would make.
///
/// # Errors
///
/// Propagates every [`ContextPackError`] from [`explain_why_not`].
pub fn explain_why_not_default(
    options: &ContextPackOptions,
    target_memory_id: MemoryId,
) -> Result<WhyNotSelectedReport, ContextPackError> {
    let mut determinism = Deterministic::from_seed(0);
    explain_why_not(options, target_memory_id, &mut determinism)
}

/// Build a `PackCandidate` for a memory that did not appear in the retrieved
/// candidate pool, so `ee why-not` can still render its scores and provenance.
///
/// The candidate is intentionally kept out of the candidate list passed to
/// [`crate::pack::explain_why_not_selected`]; its absence drives the
/// `not_retrieved` primary reason and `reconstructed` reason source.
fn reconstruct_not_retrieved_candidate(
    connection: &DbConnection,
    workspace_path: &Path,
    memory_id: MemoryId,
    reference_time: Option<DateTime<Utc>>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Result<PackCandidate, ContextPackError> {
    let memory = connection
        .get_memory(&memory_id.to_string())
        .map_err(|error| ContextPackError::Storage(error.to_string()))?
        .ok_or_else(|| {
            ContextPackError::Pack(format!(
                "Memory {memory_id} not found; cannot explain why it was not selected."
            ))
        })?;
    let tags = connection.get_memory_tags(&memory.id).unwrap_or_default();
    let mut provenance = Vec::new();
    let mut source_signals = None;
    let bound_workspace_id = crate::core::workspace::bound_workspace_id_or_hash(
        connection,
        &crate::core::workspace::stable_workspace_id(workspace_path),
        &[workspace_path],
    )
    .ok();
    if let Some(memory_provenance) = provenance_for_memory(
        &memory,
        memory_id,
        workspace_path,
        bound_workspace_id.as_deref(),
        degraded,
    ) {
        source_signals = Some(memory_provenance.attach_to(&mut provenance));
    }
    if provenance.is_empty() {
        provenance.push(
            PackProvenance::new(
                ProvenanceUri::from_str(&format!("ee://memory/{memory_id}"))
                    .map_err(|error| ContextPackError::Pack(error.to_string()))?,
                "Target memory identity; no external source provenance is available.",
            )
            .map_err(|error| ContextPackError::Pack(error.to_string()))?,
        );
    }
    let relevance = unit_score(0.0)
        .ok_or_else(|| ContextPackError::Pack("invalid relevance score".to_string()))?;
    let utility = unit_score(memory.utility)
        .ok_or_else(|| ContextPackError::Pack("invalid utility score".to_string()))?;
    let candidate = PackCandidate::new(PackCandidateInput {
        memory_id,
        section: section_for_memory(&memory),
        content: memory.content.clone(),
        estimated_tokens: estimate_tokens_default(&memory.content),
        relevance,
        utility,
        provenance,
        why: format!(
            "Reconstructed candidate: memory {memory_id} was not in the retrieved candidate pool for this task."
        ),
    })
    .map_err(|error| ContextPackError::Pack(error.to_string()))?;
    let candidate = apply_source_signals(candidate, source_signals)
        .with_diversity_key(diversity_key_for_memory(&memory, &tags))
        .with_trust_signal(trust_signal_for_memory(&memory, memory_id, degraded))
        .with_lifecycle(pack_lifecycle_for_memory(&memory, reference_time));
    let candidate = match memory.tombstoned_at.as_ref() {
        Some(tombstoned_at) => candidate.with_tombstoned_at(tombstoned_at.clone()),
        None => candidate,
    };
    Ok(candidate)
}

async fn run_context_pack_with_performance_inner(
    options: &ContextPackOptions,
    command: &'static str,
    determinism: &mut Deterministic<Seed>,
    pack_record_persistence: PackRecordPersistence,
    control: ContextPackControl<'_>,
    fast_embedder_override: Option<Arc<dyn crate::search::Embedder>>,
    search_provider: Option<&ContextSearchProvider<'_>>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    let attempt = ContextPackAttempt {
        total_start: Instant::now(),
        // Capture once, before either daemon retrieval or a local retry.
        embedder_resolved_before: crate::core::index::default_search_embedder_resolved(),
        trace: ContextPerformanceTrace::default(),
    };
    run_context_pack_attempt(
        options,
        command,
        determinism,
        pack_record_persistence,
        control,
        fast_embedder_override,
        search_provider,
        attempt,
        None,
    )
    .await
}

fn resolve_context_perf_live_surface(
    command: &str,
    pack_record_persistence: PackRecordPersistence,
) -> Option<crate::core::perf_live_metrics::PerfLiveSurface> {
    if matches!(
        pack_record_persistence,
        PackRecordPersistence::SpeculativeL2Only
    ) {
        return None;
    }
    if let Some(override_surface) = crate::core::perf_live_metrics::current_surface_override() {
        return Some(override_surface);
    }
    match command {
        "pack_build" | "pack-build" => {
            Some(crate::core::perf_live_metrics::PerfLiveSurface::PackBuild)
        }
        "context" | "pack" => Some(crate::core::perf_live_metrics::PerfLiveSurface::Context),
        _ => None,
    }
}

#[allow(clippy::expect_used, clippy::too_many_arguments)]
async fn run_context_pack_attempt(
    options: &ContextPackOptions,
    command: &'static str,
    determinism: &mut Deterministic<Seed>,
    pack_record_persistence: PackRecordPersistence,
    control: ContextPackControl<'_>,
    fast_embedder_override: Option<Arc<dyn crate::search::Embedder>>,
    search_provider: Option<&ContextSearchProvider<'_>>,
    attempt: ContextPackAttempt,
    coalesced_out: Option<&mut Option<ContextPackCoalescedMeta>>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    let perf_live_guard =
        resolve_context_perf_live_surface(command, pack_record_persistence).map(|surface| {
            crate::core::perf_live_metrics::begin_async_global_span(
                &options.workspace_path,
                surface,
                crate::core::perf_live_metrics::PerfLiveQosClass::ForegroundRead,
                true,
            )
        });
    let result = run_context_pack_attempt_inner(
        options,
        command,
        determinism,
        pack_record_persistence,
        control,
        fast_embedder_override,
        search_provider,
        attempt,
        coalesced_out,
    )
    .await;
    if let Some(guard) = perf_live_guard {
        match &result {
            Ok(_) => guard.finish_ok(),
            Err(
                ContextPackError::Cancelled(_)
                | ContextPackError::DeadlineExceeded(_)
                | ContextPackError::Search(SearchError::Cancelled(_)),
            ) => guard.finish_cancelled(),
            Err(_) => guard.finish_failed(),
        }
    }
    result
}

#[allow(clippy::expect_used, clippy::too_many_arguments)]
async fn run_context_pack_attempt_inner(
    options: &ContextPackOptions,
    command: &'static str,
    determinism: &mut Deterministic<Seed>,
    pack_record_persistence: PackRecordPersistence,
    control: ContextPackControl<'_>,
    fast_embedder_override: Option<Arc<dyn crate::search::Embedder>>,
    search_provider: Option<&ContextSearchProvider<'_>>,
    attempt: ContextPackAttempt,
    coalesced_out: Option<&mut Option<ContextPackCoalescedMeta>>,
) -> Result<ContextPackPerformanceRun, ContextPackError> {
    let ContextPackAttempt {
        total_start,
        embedder_resolved_before,
        mut trace,
    } = attempt;
    let _foreground_pack_guard = ForegroundContextPackGuard::acquire(
        !matches!(
            pack_record_persistence,
            PackRecordPersistence::SpeculativeL2Only
        ),
        &options.workspace_path,
    );
    control.check()?;
    let runtime_profile = runtime_profile_for_workspace(&options.workspace_path);

    let request_start = Instant::now();
    let RuntimeProfileCappedRequest {
        mut request,
        effective_max_tokens,
        tokens_capped,
        effective_candidate_pool,
        candidate_pool_capped,
    } = context_request_from_options_with_runtime_profile_and_named(
        options,
        &runtime_profile,
        control.named_profile,
    )?;
    control.check()?;
    trace.record_elapsed("requestValidate", request_start);
    let query_exclusions = QueryExclusions::from_query(&request.query);

    let mut effective_filters = context_effective_filters(options);

    if effective_filters.redaction.requests_bypass() {
        return Err(ContextPackError::PolicyDenied(
            "Redaction bypass requires elevated permission. The 'bypass' policy is not yet \
             supported; use 'respect' (default) to apply redaction filtering."
                .to_string(),
        ));
    }

    // Storage overrides come from the merged config, so a failure here is a
    // configuration error like every other `resolved_*` read in this path, not
    // a usage error: same `configuration` code, exit code and repair.
    let database_path = crate::core::config_surface::resolve_workspace_database_path(
        &options.workspace_path,
        options.database_path.as_deref(),
    )
    .map_err(|error| {
        ContextPackError::Search(SearchError::Configuration(format!(
            "Failed to resolve storage.database_path: {error}"
        )))
    })?;
    if !database_path.exists() {
        return Err(ContextPackError::WorkspaceStoreMissing(database_path));
    }
    control.check()?;

    let mut degraded = Vec::new();

    // Capture external tracker inputs exactly once. Only this normalized
    // snapshot may influence ranking and the resulting pack identity.
    let bead_context = bead_affinity::resolve(options, &mut degraded);
    request.bead_affinity_identity = bead_context.as_ref().map(|bead| bead.identity.clone());

    let index_dir = crate::core::config_surface::resolve_workspace_index_dir(
        &options.workspace_path,
        Some(&database_path),
        options.index_dir.as_deref(),
    )
    .map_err(|error| {
        ContextPackError::Search(SearchError::Configuration(format!(
            "Failed to resolve storage.index_dir: {error}"
        )))
    })?;
    let search_options = SearchOptions {
        workspace_path: options.workspace_path.clone(),
        database_path: Some(database_path.clone()),
        index_dir: Some(index_dir.clone()),
        query: request.query.clone(),
        limit: request.candidate_pool,
        speed: options.speed,
        explain: false,
        as_of: context_validity_reference_time(options, &effective_filters),
        include_tombstoned: options.include_tombstoned,
        include_expired: context_include_expired(options, &effective_filters),
        include_future: context_include_future(options, &effective_filters),
        include_stale: context_include_stale(options, &effective_filters),
        // Context packing owns relevance and budget filtering after retrieval.
        // Keep the default candidate pool broad so an exact single-memory match
        // is not dropped by the interactive search command's presentation floor.
        // An explicit caller floor still applies for diagnostic/e2e paths.
        relevance_floor: Some(options.relevance_floor.unwrap_or(0.0)),
        dedup_mode: crate::core::search::SearchDedupMode::DocId,
        source_mode: options.source_mode,
        strict_source_mode: options.strict_source_mode,
        memory_scope: options.memory_scope,
        no_global: options.no_global,
        strict_scope: options.strict_scope,
    };
    search_options
        .validate()
        .map_err(ContextPackError::Search)?;
    // Read-only workers may reuse an already-loaded local model or execute a
    // complete current lexical source snapshot. They must never initialize a
    // model merely because the caller requested hybrid retrieval.
    let read_only_embeddings =
        !options.persist_pack && search_options.execution_source_mode().uses_embeddings();
    let mut remote_search = if let Some(provider) = search_provider {
        let remote_start = Instant::now();
        let result = provider(&search_options, read_only_embeddings);
        trace.record_elapsed("daemonRetrieval", remote_start);
        control.check()?;
        match result {
            Ok(handoff) if !read_only_embeddings || handoff.supports_read_only_pack() => {
                Some(handoff)
            }
            Ok(_) => {
                push_search_degradations(
                    &mut degraded,
                    &[crate::core::search::SearchDegradation::daemon_fallback(
                        "daemon did not attest an already-loaded local model or complete model-free source retrieval",
                    )],
                );
                None
            }
            Err(fallback) => {
                push_search_degradations(&mut degraded, &[fallback]);
                None
            }
        }
    } else {
        None
    };
    let index_reconcile_elapsed = if remote_search.is_none() && options.persist_pack {
        let reconcile_start = Instant::now();
        reconcile_search_index_before_read_with_cx(control.cx, &search_options, true).await;
        reconcile_start.elapsed()
    } else {
        Duration::ZERO
    };
    let embedder_resolved_after_reconcile =
        embedder_resolved_before || crate::core::index::default_search_embedder_resolved();
    let (read_pool_config, pin_snapshot) =
        context_read_pool_config(&options.workspace_path, &mut degraded);
    let read_pool = registered_process_read_pool(
        DatabaseConfig::file(database_path.clone()),
        read_pool_config,
    );
    let read_pool_ad_hoc_bypass_baseline = read_pool.stats().ad_hoc_bypass_count;
    let mut prepared_read_snapshot = None;
    let mut prepared_generation = None;
    if remote_search.is_none()
        && fast_embedder_override.is_none()
        && search_options.execution_source_mode().uses_embeddings()
        && pin_snapshot
        && model_free_search_generation_possible(&search_options, &index_dir)
    {
        let snapshot_open_start = Instant::now();
        let snapshot = read_pool
            .pin_snapshot_with_metadata(context_snapshot_pin_metadata(&request))
            .map_err(|error| {
                ContextPackError::Storage(format!("Failed to open database: {error}"))
            })?;
        trace.db_open_count = trace.db_open_count.saturating_add(1);
        trace.record_elapsed("dbOpen", snapshot_open_start);
        prepared_generation = prepare_model_free_search_generation(
            control.cx,
            &search_options,
            checked_context_read_snapshot(&read_pool, &snapshot)?,
        )
        .await
        .map_err(ContextPackError::Search)?;
        if prepared_generation.is_some() {
            prepared_read_snapshot = Some(snapshot);
        } else {
            // A generation that still needs vector retrieval uses ordinary
            // preparation. Never hold a read pin during model loading.
            snapshot.commit().map_err(|error| {
                ContextPackError::Storage(format!(
                    "Failed to release model-free generation probe snapshot: {error}"
                ))
            })?;
        }
    }
    let embedder_preparation = if remote_search.is_none()
        && fast_embedder_override.is_none()
        && prepared_generation.is_none()
        && search_options.execution_source_mode().uses_embeddings()
        // Snapshot recovery can select a retained generation even when the
        // live directory is absent or incompatible. Always provide a safe
        // concrete model for read-only embedding requests on that path too.
        && (!options.persist_pack
            || (index_dir.exists()
                // Resolve the workspace model before comparing producer
                // identity; an ambient default can belong to another model.
                && validate_index_corpus_compatibility_for_lexical_search(&index_dir).is_ok()))
    {
        let preparation = if options.persist_pack {
            prepare_search_embedder_for_workspace(
                control.cx,
                &options.workspace_path,
                &database_path,
            )
            .await
        } else {
            prepare_read_only_search_embedder_for_workspace(
                control.cx,
                &options.workspace_path,
                &database_path,
            )
        }
        .map_err(|error| {
            if let frankensearch::SearchError::SubsystemError {
                subsystem: "model registry",
                source,
            } = &error
                && let Some(db_error) = source.downcast_ref::<crate::db::DbError>()
            {
                return ContextPackError::Storage(format!("Failed to open database: {db_error}"));
            }
            ContextPackError::Search(map_frankensearch_error(
                control.cx,
                "context embedder preparation",
                error,
            ))
        })?;
        trace.record_duration("embedderPrepare", preparation.elapsed);
        control.check()?;
        Some(preparation)
    } else {
        None
    };

    let read_snapshot = match prepared_read_snapshot {
        Some(snapshot) => snapshot,
        None => {
            let snapshot_open_start = Instant::now();
            // A handoff proves equality at one source view. Keep that view
            // pinned through hydration and assembly even when ordinary local
            // reads are configured to release their pin between operations.
            let snapshot = if pin_snapshot || remote_search.is_some() {
                read_pool.pin_snapshot_with_metadata(context_snapshot_pin_metadata(&request))
            } else {
                read_pool.acquire_snapshot(false)
            }
            .map_err(|error| {
                ContextPackError::Storage(format!("Failed to open database: {error}"))
            })?;
            trace.db_open_count = trace.db_open_count.saturating_add(1);
            trace.record_elapsed("dbOpen", snapshot_open_start);
            snapshot
        }
    };
    control.check()?;
    let read_snapshot_generation = checked_context_read_snapshot(&read_pool, &read_snapshot)
        .ok()
        .and_then(|connection| context_read_snapshot_generation(connection).ok());

    let validated_handoff_feedback = if let Some(handoff) = &remote_search {
        let validation_start = Instant::now();
        // The canonical local search uses the profile captured before the
        // provider ran. A peer may have selected different budgets, even when
        // the source generation and the current configuration still match.
        // Candidate truncation under another profile cannot be undone here.
        let profile_matches = handoff.report.runtime_profile.active_profile
            == runtime_profile.active_profile
            && handoff.report.runtime_profile.budgets == runtime_profile.budgets;
        let validated = if profile_matches {
            handoff.validate_snapshot(
                &search_options,
                checked_context_read_snapshot(&read_pool, &read_snapshot)?,
            )
        } else {
            None
        };
        trace.record_elapsed("daemonHandoffValidation", validation_start);
        validated
    } else {
        None
    };
    if remote_search.is_some() && validated_handoff_feedback.is_none() {
        // The source view or retrieval policy differs. Release the old
        // snapshot and perform the complete canonical path once, including
        // reconciliation, without trying the daemon again. The discarded
        // work still counts toward the caller's total and elapsed SLO.
        drop(validated_handoff_feedback);
        drop(read_snapshot);
        trace.record_elapsed("daemonHandoffRejected", total_start);
        let mut run = Box::pin(run_context_pack_attempt_inner(
            options,
            command,
            determinism,
            pack_record_persistence,
            control,
            fast_embedder_override,
            None,
            ContextPackAttempt {
                total_start,
                embedder_resolved_before,
                trace,
            },
            coalesced_out,
        ))
        .await?;
        push_search_degradations(
            &mut run.response.data.degraded,
            &[crate::core::search::SearchDegradation::daemon_fallback(
                "workspace changed after daemon retrieval (source, feedback, or retrieval policy)",
            )],
        );
        // Delivery fallback diagnostics must not change the finalized pack
        // hash or its already-persisted ledger. Include them in the performance
        // envelope as well, including when the local retry used the L2 cache.
        run.performance["data"]["fallbacks"] = serde_json::json!(
            run.response
                .data
                .degraded
                .iter()
                .map(context_degradation_json)
                .collect::<Vec<_>>()
        );
        return Ok(run);
    }

    let output_redaction_enabled =
        crate::config::workspace_output_redaction_enabled(&options.workspace_path);
    if !output_redaction_enabled {
        push_degradation(
            &mut degraded,
            "output_redaction_disabled",
            ContextResponseSeverity::Info,
            "Output-time redaction is disabled by workspace policy; context content may include secret-like values.",
            Some("Set policy.output_redaction.enabled = true in .ee/config.toml.".to_string()),
        );
    }
    // NOTE: the `context_profile_budget_capped` degradation is emitted later, after the
    // pack draft is assembled, so it only fires when the cap was actually *binding*
    // (content was omitted or the capped budget was filled). Emitting it here — whenever
    // a profile lowers the configured ceiling — falsely flags healthy packs that used a
    // tiny fraction of the budget as degraded. See the post-assembly emission below.

    let l2_cache_eligible = options.output_options.cache_json_response
        && fast_embedder_override.is_none()
        && search_provider.is_none();

    control.check()?;
    // Ordinary packs open their writer before search so retrieval audit and
    // the pack ledger share one connection. Account for that storage setup
    // even when persistence later reuses the writer; it is not retrieval work.
    // Coalesced assembly defers retrieval audit + pack persistence to each
    // caller so the shared pass never mutates SQLite.
    let (mut context_write_connection, context_write_connection_open) = if options.persist_pack
        && !matches!(
            pack_record_persistence,
            PackRecordPersistence::DeferredToCaller
        ) {
        let connection_open_start = Instant::now();
        let connection = DbConnection::open_file(&database_path).ok();
        (connection, connection_open_start.elapsed())
    } else {
        (None, Duration::ZERO)
    };
    let search_start = Instant::now();
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    let mut search_preloaded_memories = BTreeMap::new();
    let mut search_evidence = BTreeMap::new();
    let mut search_calibration_identity = None;
    let mut search_fusion_weights = None;
    let mut search_audit_facts = None;
    let mut pool_probe = control
        .why_not
        .map(why_not::WhyNotSelectionProbe::pool_probe);
    let decision_time;
    let mut search_report = if let Some(mut handoff) = remote_search.take() {
        decision_time = handoff.scoring_reference_time();
        search_preloaded_memories = handoff.revalidate_with_feedback(
            &search_options,
            read_connection,
            validated_handoff_feedback.as_ref(),
        );
        request.quality_scoring_policy = Some(handoff.quality_scoring_policy.clone());
        search_fusion_weights = Some(handoff.fusion_weights);
        search_calibration_identity = validated_handoff_feedback
            .as_ref()
            .map(|snapshot| snapshot.calibration_input_identity.clone());
        if let Some(connection) = &context_write_connection {
            handoff.record_audit(&search_options, connection);
        }
        handoff.report
    } else {
        match run_context_search_with_prepared_generation(
            control.cx,
            &search_options,
            read_connection,
            context_write_connection.as_ref(),
            Some(&SearchWorkspaceProbeState {
                runtime_profile: runtime_profile.clone(),
                output_redaction_enabled,
                isolated_workspace: control.isolated_workspace,
            }),
            determinism.shared_child("search.rerank"),
            fast_embedder_override.or_else(|| {
                embedder_preparation
                    .as_ref()
                    .map(|preparation| Arc::clone(&preparation.fast_embedder))
            }),
            prepared_generation,
            Some(crate::core::search::PackSearchOutputs {
                probe: pool_probe.as_mut(),
                evidence: read_snapshot.is_pinned().then_some(&mut search_evidence),
            }),
        )
        .await
        {
            Ok(context_search) => {
                decision_time = context_search.scoring_reference_time;
                request.quality_scoring_policy = Some(context_search.quality_scoring_policy);
                search_fusion_weights = Some(context_search.fusion_weights);
                search_calibration_identity = context_search.calibration_input_identity;
                search_preloaded_memories = context_search.preloaded_memories;
                search_audit_facts = context_search.audit_facts;
                trace.record_search_subspans(context_search.performance);
                context_search.report
            }
            Err(SearchError::NoIndex) => {
                decision_time = search_options.as_of.unwrap_or_else(Utc::now);
                missing_index_search_report(&search_options, runtime_profile.clone())
            }
            Err(SearchError::Cancelled(reason)) => {
                return Err(context_pack_cancellation_error(reason));
            }
            Err(error) => return Err(ContextPackError::Search(error)),
        }
    };
    drop(validated_handoff_feedback);
    trace.index_status_checks = trace.index_status_checks.saturating_add(1);
    trace.record_elapsed("search", search_start);
    control.check()?;

    push_search_degradations(&mut degraded, &search_report.degraded);
    let index_rebuild_request = match search_report.status {
        SearchStatus::IndexNotFound => Some((
            crate::core::index::IndexRebuildTrigger::IndexMissing,
            "context_lexical_fallback",
        )),
        SearchStatus::IndexError => Some((
            crate::core::index::IndexRebuildTrigger::IndexError,
            "context_lexical_fallback",
        )),
        SearchStatus::Success | SearchStatus::NoResults
            if search_report.source_mode_applied == SearchSourceMode::LexicalOnly
                && search_report
                    .degraded
                    .iter()
                    .any(|entry| entry.code == "index_missing")
                && search_report
                    .degraded
                    .iter()
                    .any(|entry| entry.code == "search_live_snapshot_lexical") =>
        {
            Some((
                crate::core::index::IndexRebuildTrigger::IndexMissing,
                "search_live_snapshot_lexical",
            ))
        }
        _ => None,
    };
    let needs_index_fallback = matches!(
        search_report.status,
        SearchStatus::IndexError | SearchStatus::IndexNotFound
    );
    if needs_index_fallback
        && search_options.strict_source_mode
        && search_options.execution_source_mode() != SearchSourceMode::LexicalOnly
    {
        return Err(ContextPackError::Search(
            SearchError::SourceModeUnavailable {
                requested: search_options.source_mode,
                reason:
                    "the search index is unavailable and stored-memory retrieval is lexical only"
                        .to_owned(),
            },
        ));
    }
    let can_add_tombstones = options.include_tombstoned
        && match search_options.execution_source_mode() {
            SearchSourceMode::LexicalOnly => true,
            SearchSourceMode::Hybrid => !options.strict_source_mode,
            SearchSourceMode::SemanticOnly => false,
        };
    if needs_index_fallback || can_add_tombstones {
        let fallback_options = SearchOptions {
            as_of: Some(decision_time),
            ..search_options.clone()
        };
        let existing_ids;
        let (selection, global_memories, global_feedback) = if needs_index_fallback {
            // A failed workspace index must not hide the separate global store.
            let (memories, feedback) = if control.isolated_workspace {
                (Vec::new(), None)
            } else {
                global_store_fallback_memories(
                    &fallback_options,
                    checked_context_read_snapshot(&read_pool, &read_snapshot)?,
                    &mut degraded,
                    &mut search_preloaded_memories,
                )?
            };
            (
                if options.include_tombstoned {
                    FallbackMemorySelection::All
                } else {
                    FallbackMemorySelection::NotTombstoned
                },
                memories,
                feedback,
            )
        } else {
            // Rebuilding a live generation removes tombstones. For an explicit
            // historical request, retrieve the omitted rows from this pack's
            // source snapshot and keep the live index matches.
            existing_ids = search_report
                .results
                .iter()
                .map(|hit| hit.doc_id.as_str())
                .collect();
            (
                FallbackMemorySelection::TombstonedExcept(&existing_ids),
                Vec::new(),
                None,
            )
        };
        let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
        let (fallback_hits, quality_policy) = quality_scored_lexical_memory_fallback_hits(
            read_connection,
            &search_options,
            decision_time,
            selection,
            global_memories,
            global_feedback.as_ref(),
            &mut degraded,
        )?;
        let fallback_count = fallback_hits.len();
        if needs_index_fallback || fallback_count > 0 {
            // Source fallback hits do not carry the complete calibration proof.
            search_calibration_identity = None;
            request.quality_scoring_policy = Some(quality_policy);
            if needs_index_fallback || search_report.results.is_empty() {
                // A source scan serves the entire result, even when it finds no
                // hits. Instant deliberately chooses lexical before retrieval.
                search_report.source_mode_applied = SearchSourceMode::LexicalOnly;
                search_report.source_mode_fallback =
                    search_options.execution_source_mode() != SearchSourceMode::LexicalOnly;
                search_report.embed_backend = EmbedBackend::HashFallback;
                search_fusion_weights = None;
            }
            if needs_index_fallback {
                push_degradation(
                    &mut degraded,
                    "context_lexical_fallback",
                    ContextResponseSeverity::Medium,
                    format!(
                        "Search index could not satisfy the context request; assembled context from {fallback_count} deterministic lexical memory match{}.",
                        plural_es(fallback_count)
                    ),
                    Some("ee index rebuild --workspace .".to_string()),
                );
                search_report.results = fallback_hits;
            } else {
                push_degradation(
                    &mut degraded,
                    "context_lexical_fallback",
                    ContextResponseSeverity::Medium,
                    format!(
                        "Retrieved {fallback_count} tombstoned memory match{} from the source snapshot using lexical scoring.",
                        plural_es(fallback_count)
                    ),
                    None,
                );
                search_report.results.extend(fallback_hits);
                crate::core::search::sort_search_hits_by_score_order(&mut search_report.results);
                search_report
                    .results
                    .truncate(usize::try_from(search_options.limit).unwrap_or(usize::MAX));
            }
            search_report.status = if search_report.results.is_empty() {
                SearchStatus::NoResults
            } else {
                SearchStatus::Success
            };
        }
        control.check()?;
    }

    // A successful source-only response still leaves its persisted index
    // missing. Preserve the repair request for both complete source retrieval
    // and the older memory fallback, including reusable daemon handoffs.
    // Missing embedding models do not qualify: rebuilding cannot supply one.
    // Read-only packs write nothing; the existing cooldown bounds writes from
    // concurrent packs without changing this response's pinned source snapshot.
    if options.persist_pack
        && let Some((trigger, degraded_code)) = index_rebuild_request
    {
        let outcome = crate::core::index::record_index_rebuild_request(
            &options.workspace_path,
            trigger,
            degraded_code,
            &chrono::Utc::now().to_rfc3339(),
            crate::core::index::DEFAULT_INDEX_REBUILD_REQUEST_COOLDOWN_SECS,
        );
        tracing::debug!(
            target: "ee::context::index_rebuild_request",
            outcome = %outcome.data_json(),
            "recorded index rebuild request for lexical source retrieval"
        );
        // bd-auto-index-rebuild-on-fallback-x35vi WORK item 1, "downgrade the
        // degradation text when enqueued". The text is the MESSAGE; `repair`
        // stays the bare runnable command, because repair strings are consumed
        // as commands (compared by exact equality in src/mesh/team.rs, and
        // asserted placeholder-free in src/mesh/foreground_cli.rs), so prose
        // there would break that contract and any command extraction.
        //
        // `leaves_request_pending` rather than `was_recorded`: during the
        // cooldown window nothing is written yet a request IS pending, and that
        // window is exactly the repeated-pack case the field reports describe.
        //
        // The sentence does not claim the rebuild HAS run, and it names BOTH
        // recovery paths, because they are different and an agent acts on the
        // difference. Under the interactive read bound a later search repairs
        // the index synchronously; over it, src/core/search.rs:11381-11389
        // returns early, and the steward's background scheduler is what acts —
        // `background_scheduler_job_types` pushes `JobType::IndexRebuild`
        // whenever `pending_index_rebuild_request` finds this marker, so the
        // marker IS the queue for a large corpus. Naming only the search path
        // would imply a large workspace needs manual repair when it does not.
        // Appended, so the substrings existing fixtures pin survive. Code and
        // severity are untouched: `degraded[]` must still say THIS response was
        // lexical-only.
        if outcome.leaves_request_pending()
            && let Some(entry) = degraded
                .iter_mut()
                .find(|entry| entry.code == degraded_code)
        {
            entry.message.push_str(
                " Repair scheduled: an index rebuild is queued; a later search performs it when the corpus is within the interactive read bound, and the steward rebuilds it in the background otherwise.",
            );
        }
    }

    if let Some(probe) = control.why_not {
        probe.initialize(
            checked_context_read_snapshot(&read_pool, &read_snapshot)?,
            options,
            &request,
            &effective_filters,
            &search_report,
            &search_preloaded_memories,
        )?;
        if let Some(result) = pool_probe {
            probe.observe_retrieval(result);
        }
    }

    // Apply metadata query filters to search results. Tag filters are applied
    // after memory tags have been batch-loaded during candidate resolution.
    if !effective_filters.filters.is_empty() {
        let pre_filter_count = search_report.results.len();
        trace.filter_input_count = pre_filter_count;
        search_report
            .results
            .retain(|hit| effective_filters.matches(hit.metadata.as_ref()));
        let filtered_count = pre_filter_count - search_report.results.len();
        trace.filtered_count = filtered_count;
        if filtered_count > 0 {
            push_degradation(
                &mut degraded,
                "context_filtered_results",
                ContextResponseSeverity::Low,
                format!(
                    "{} of {} search results excluded by query filters.",
                    filtered_count, pre_filter_count
                ),
                None,
            );
        }
    }
    if let Some(probe) = control.why_not {
        probe.observe_search(&search_report);
    }
    if search_report.status == SearchStatus::NoResults
        && !degraded
            .iter()
            .any(|entry| entry.code == "no_relevant_results")
    {
        push_degradation(
            &mut degraded,
            "context_no_results",
            ContextResponseSeverity::Low,
            "Search completed but returned no candidate memories.",
            Some("ee remember --workspace . --level procedural --kind rule \"...\"".to_string()),
        );
    }

    let mut adaptive_budget_decision = None;
    let explicit_or_profile_max_tokens = options.max_tokens.or_else(|| {
        request
            .named_profile()
            .and_then(|profile| profile.max_tokens_cap)
    });
    match adaptive_budget_decision_for_context(
        &options.workspace_path,
        explicit_or_profile_max_tokens,
        &request,
        &search_report,
        &runtime_profile,
    ) {
        Ok(Some(decision)) => {
            request.budget = crate::pack::TokenBudget::new(decision.computed_tokens)
                .map_err(|error| ContextPackError::Pack(error.to_string()))?;
            adaptive_budget_decision = Some(decision);
        }
        Ok(None) => {}
        Err(message) => push_degradation(
            &mut degraded,
            "context_config_unavailable",
            ContextResponseSeverity::Medium,
            message,
            Some("Fix or remove .ee/config.toml.".to_string()),
        ),
    }
    control.check()?;

    request.task_paths = task_paths::normalize(&options.workspace_path, &options.task_paths)?;
    // Scope membership is a selection input even when two scopes happen to
    // return the same items. Capture it before replay and reuse this exact
    // roster for the admission checks below.
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    let scope_context = MemoryScopeContext::for_workspace_with_connection(
        &options.workspace_path,
        options.memory_scope,
        options.strict_scope,
        Some(read_connection),
    );
    request.store_scope_identity = Some(context_store_scope_identity(
        options,
        &database_path,
        read_connection,
        &scope_context,
    )?);
    // Quality policy is captured by actual retrieval, including empty results
    // and daemon handoffs. Only now can a cache key bind the executed config.
    // L2 reuses assembly/rendering; retrieval and source admission still run.
    // Capture graph/admission/LOD controls once and reuse those exact values
    // below; equal selected items do not imply equal selection policies.
    let selection_settings = ContextSelectionSettings::resolve(options)?;
    if let Some(probe) = control.why_not {
        probe.observe_mmr_relevance_weight(selection_settings.mmr_relevance_weight);
    }
    request.effective_config_policy = Some(context_effective_config_policy_for_request(
        options,
        request.profile,
        request.named_profile(),
        &effective_filters,
        &selection_settings,
        &search_report,
        search_fusion_weights,
        output_redaction_enabled,
    ));
    // A config file may disappear after a captured read failure. Later path
    // absence cannot authorize replay that would suppress its pending diagnostic.
    let selection_config_available = [
        &selection_settings.memory_tier_admission,
        &selection_settings.ppr_enabled,
        &selection_settings.hits_profiles,
        &selection_settings.proximity,
    ]
    .iter()
    .all(|setting| setting.is_ok())
        && selection_settings.ppr_weight_error.is_none();
    // Link edits need not publish a new graph snapshot. The snapshot generation
    // in the L2 key therefore cannot attest live HITS inputs; validate them on
    // every request that asks graph scores to influence selection.
    let hits_weights = request.effective_hits_boost_weights();
    let live_hits_ranking = selection_settings.hits_profiles.as_ref() == Ok(&true)
        && hits_weights.authority + hits_weights.hub > 0.0;
    let l2_cache_context = if l2_cache_eligible && selection_config_available && !live_hits_ranking
    {
        let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
        let l2_context = context_pack_l2_prepare(
            options,
            read_connection,
            &request,
            &effective_filters,
            &runtime_profile,
            output_redaction_enabled,
            &search_report,
            search_calibration_identity.as_deref(),
            &mut degraded,
        );
        if let Some(context) = &l2_context
            && let Some(cached_run) = context_pack_l2_try_hit(
                context,
                command,
                options,
                &search_options,
                read_connection,
                &request,
                total_start,
                &mut trace,
                &mut degraded,
            )
        {
            control.check()?;
            return Ok(cached_run);
        }
        l2_context
    } else {
        None
    };
    // Bind the live instant only after hashing request policy and checking L2
    // eligibility. The requested temporal policy has no implicit timestamp.
    if let Some(validity) = effective_filters.temporal.validity.as_mut() {
        validity.reference_time = Some(decision_time);
    }
    let candidate_start = Instant::now();
    let candidate_filter_input_count = search_report.results.len();
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    // Memory-linked routing and native evidence selection share the exact
    // same hydrated source rows. Retain this batch only inside the held read
    // snapshot, then move its bodies into the direct-evidence lane below.
    let evidence_batch = preload_evidence_pack_hits_with_rows(
        read_connection,
        &options.workspace_path,
        &search_report,
        search_evidence,
        &mut degraded,
    );
    let mut direct_rule_hits = Vec::new();
    let (mut candidates, mut candidate_metrics) = candidates_from_search_for_task_paths(
        read_connection,
        &options.workspace_path,
        &search_report,
        &evidence_batch,
        &effective_filters,
        options.include_tombstoned,
        &mut degraded,
        Some(&search_preloaded_memories),
        &request.task_paths,
        Some(decision_time),
        &mut direct_rule_hits,
    );
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Filter);
        probe.observe_rule_sources(&direct_rule_hits, OmissionCause::RuleAdmission);
    }
    if candidate_metrics.tag_filtered_candidates > 0 {
        trace.filter_input_count = trace.filter_input_count.max(candidate_filter_input_count);
        trace.filtered_count = trace
            .filtered_count
            .saturating_add(candidate_metrics.tag_filtered_candidates);
        push_degradation(
            &mut degraded,
            "context_filtered_results",
            ContextResponseSeverity::Low,
            format!(
                "{} candidate memor{} excluded by query filters.",
                candidate_metrics.tag_filtered_candidates,
                if candidate_metrics.tag_filtered_candidates == 1 {
                    "y was"
                } else {
                    "ies were"
                }
            ),
            None,
        );
    }
    if candidate_metrics.temporal_filtered_candidates > 0 {
        trace.filter_input_count = trace.filter_input_count.max(candidate_filter_input_count);
        trace.filtered_count = trace
            .filtered_count
            .saturating_add(candidate_metrics.temporal_filtered_candidates);
        push_degradation(
            &mut degraded,
            "context_temporal_filtered_results",
            ContextResponseSeverity::Low,
            format!(
                "{} candidate memor{} excluded by temporal query filters.",
                candidate_metrics.temporal_filtered_candidates,
                if candidate_metrics.temporal_filtered_candidates == 1 {
                    "y was"
                } else {
                    "ies were"
                }
            ),
            None,
        );
    }
    if candidate_metrics.temporal_relaxed_candidates > 0 {
        push_degradation(
            &mut degraded,
            "context_temporal_validity_relaxed",
            ContextResponseSeverity::Low,
            format!(
                "{} temporally invalid candidate memor{} kept because temporalValidity.posture=relaxed.",
                candidate_metrics.temporal_relaxed_candidates,
                if candidate_metrics.temporal_relaxed_candidates == 1 {
                    "y was"
                } else {
                    "ies were"
                }
            ),
            Some(
                "Use temporalValidity.posture=strict to exclude expired or not-yet-valid memories."
                    .to_string(),
            ),
        );
    }
    control.check()?;
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    let graph_hint_start = Instant::now();
    let graph_metrics = apply_graph_hints(
        read_connection,
        &search_options,
        &effective_filters,
        options.include_tombstoned,
        &mut candidates,
        &mut degraded,
        Some(decision_time),
    )?;
    candidate_metrics.subspans.graph_hints = graph_hint_start.elapsed();
    candidate_metrics.graph_boosted_candidates = graph_metrics.boosted_candidates;
    candidate_metrics.graph_expanded_candidates = graph_metrics.expanded_candidates;
    candidate_metrics.graph_filtered_candidates = graph_metrics.filtered_candidates;
    candidate_metrics.graph_missing_seeds = graph_metrics.missing_seeds;
    candidate_metrics.graph_traversed_edges = graph_metrics.traversed_edges;
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Filter);
    }
    trace.record_elapsed("candidateResolution", candidate_start);
    control.check()?;

    let mut required_relevance_candidates = effective_filters
        .graph
        .seed_memories
        .iter()
        .filter_map(|seed| MemoryId::from_str(seed).ok())
        .collect::<BTreeSet<_>>();
    let focus_start = Instant::now();
    trace.focus_state_read_attempts = trace.focus_state_read_attempts.saturating_add(1);
    match read_active_focus_state(&options.workspace_path) {
        Ok(Some(focus_state)) => {
            trace.focus_state_hits = trace.focus_state_hits.saturating_add(1);
            let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
            let focus_workspace_ids =
                context_workspace_ids(read_connection, &options.workspace_path, &mut degraded)
                    .into_iter()
                    .collect::<BTreeSet<_>>();
            let mut focus_candidates = focus_candidates_from_state(
                read_connection,
                &options.workspace_path,
                &focus_state,
                options.include_tombstoned,
                context_include_expired(options, &effective_filters),
                context_include_future(options, &effective_filters),
                decision_time,
                &focus_workspace_ids,
                &effective_filters,
                &mut degraded,
            );
            // Focus is an input to retrieval, not an exemption from an explicit
            // ee.query.v1 graph neighborhood restriction. Graph admission has
            // already removed out-of-neighborhood search and expansion hits.
            if !effective_filters.graph.is_empty() && !effective_filters.graph.include_orphans {
                let graph_admitted_ids = candidates
                    .iter()
                    .map(|candidate| candidate.memory_id)
                    .collect::<BTreeSet<_>>();
                let before = focus_candidates.len();
                focus_candidates
                    .retain(|candidate| graph_admitted_ids.contains(&candidate.memory_id));
                let omitted = before.saturating_sub(focus_candidates.len());
                if omitted > 0 {
                    push_degradation(
                        &mut degraded,
                        "context_graph_orphans_filtered",
                        ContextResponseSeverity::Low,
                        format!(
                            "{omitted} passive-focus candidate(s) excluded by graph.includeOrphans=false."
                        ),
                        Some(
                            "Set graph.includeOrphans=true to include focused memories outside the graph neighborhood."
                                .to_string(),
                        ),
                    );
                }
            }
            if !focus_candidates.is_empty() {
                let focus_ids = focus_candidates
                    .iter()
                    .map(|candidate| candidate.memory_id.to_string())
                    .collect::<Vec<_>>();
                let focus_refs = focus_ids.iter().map(String::as_str).collect::<Vec<_>>();
                let (focus_memories, _) =
                    load_candidate_batch_maps(read_connection, &focus_refs, &mut degraded);
                quality_score_direct_memory_candidates(
                    read_connection,
                    &search_options,
                    Some(decision_time),
                    &focus_memories,
                    &mut focus_candidates,
                    "Passive-focus",
                    &mut degraded,
                )?;
            }
            trace.focus_candidate_count = focus_candidates.len();
            required_relevance_candidates
                .extend(focus_candidates.iter().map(|candidate| candidate.memory_id));
            candidates.extend(focus_candidates);
        }
        Ok(None) => {}
        Err(error) => push_degradation(
            &mut degraded,
            "context_focus_state_unavailable",
            ContextResponseSeverity::Low,
            format!("Passive focus state could not be read: {}", error.message()),
            Some("ee focus show --json".to_string()),
        ),
    }
    trace.record_elapsed("focusState", focus_start);
    control.check()?;

    let scope_filter_input_count =
        candidate_filter_input_count.saturating_add(trace.focus_candidate_count);
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    let global_store_memory_ids = global_store_search_memory_ids(&search_report);
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Filter);
    }
    let mut scope_stats = filter_candidates_by_memory_scope(
        read_connection,
        &mut candidates,
        &scope_context,
        &mut degraded,
        Some(&search_preloaded_memories),
        &global_store_memory_ids,
    );
    let rule_scope_stats = filter_native_rule_sources_by_scope(
        read_connection,
        &mut direct_rule_hits,
        &scope_context,
        &mut degraded,
    );
    scope_stats.merge(&rule_scope_stats);
    if scope_context.strict_scope && scope_stats.strict_violations > 0 {
        candidates.clear();
        direct_rule_hits.clear();
    }
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Scope);
        probe.observe_rule_sources(&direct_rule_hits, OmissionCause::Scope);
    }
    if scope_stats.candidates_excluded_by_scope > 0 {
        candidate_metrics.scope_filtered_candidates = candidate_metrics
            .scope_filtered_candidates
            .saturating_add(scope_stats.candidates_excluded_by_scope);
        trace.filter_input_count = trace.filter_input_count.max(scope_filter_input_count);
        trace.filtered_count = trace
            .filtered_count
            .saturating_add(scope_stats.candidates_excluded_by_scope);
    }
    // Every memory fan-in carries its complete admitted source body here.
    // Apply query semantics before cross-store quotas, LOD, and result limits
    // can spend space on material that retrieval deliberately excluded.
    let query_filter_input_count = candidates.len();
    let mut policy_omissions = filter_candidates_by_query_exclusions(
        query_exclusions.as_ref(),
        &mut candidates,
        &mut degraded,
    );
    if !policy_omissions.is_empty() {
        trace.filter_input_count = trace.filter_input_count.max(query_filter_input_count);
        trace.filtered_count = trace.filtered_count.saturating_add(policy_omissions.len());
    }
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Filter);
    }
    let global_fan_in_filtered = apply_global_store_pack_policy(
        &mut candidates,
        &global_store_memory_ids,
        request.budget.max_tokens(),
        &mut degraded,
    );
    if global_fan_in_filtered > 0 {
        trace.filter_input_count = trace.filter_input_count.max(scope_filter_input_count);
        trace.filtered_count = trace.filtered_count.saturating_add(global_fan_in_filtered);
    }
    apply_team_lane_pack_policy(&mut candidates, &global_store_memory_ids, &mut degraded);
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Policy);
    }

    let redaction_filter_input_count =
        candidate_filter_input_count.saturating_add(trace.focus_candidate_count);
    let redaction_filtered_candidates = filter_candidates_by_redaction_allow_categories(
        &mut candidates,
        &effective_filters.redaction,
    );
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Redaction);
    }
    if redaction_filtered_candidates > 0 {
        candidate_metrics.redaction_filtered_candidates = candidate_metrics
            .redaction_filtered_candidates
            .saturating_add(redaction_filtered_candidates);
    }
    if candidate_metrics.redaction_filtered_candidates > 0 {
        trace.filter_input_count = trace.filter_input_count.max(redaction_filter_input_count);
        trace.filtered_count = trace
            .filtered_count
            .saturating_add(candidate_metrics.redaction_filtered_candidates);
        push_degradation(
            &mut degraded,
            "context_redaction_filtered_results",
            ContextResponseSeverity::Low,
            format!(
                "{} candidate memor{} excluded by redaction.allowCategories.",
                candidate_metrics.redaction_filtered_candidates,
                if candidate_metrics.redaction_filtered_candidates == 1 {
                    "y was"
                } else {
                    "ies were"
                }
            ),
            Some(
                "Add the emitted redaction reason to redaction.allowCategories or omit the allow-list."
                    .to_string(),
            ),
        );
    }

    let tier_admission_start = Instant::now();
    match &selection_settings.memory_tier_admission {
        Ok(true) => {
            let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
            let tier_metrics = apply_memory_tier_candidate_admission(
                read_connection,
                &mut candidates,
                &mut degraded,
            );
            candidate_metrics.tier_boosted_candidates = tier_metrics.boosted_candidates;
            candidate_metrics.tier_cold_candidates = tier_metrics.cold_candidates;
            candidate_metrics.tier_required_cold_candidates = tier_metrics.required_cold_candidates;
        }
        Ok(false) => {}
        Err(message) => push_degradation(
            &mut degraded,
            "context_config_unavailable",
            ContextResponseSeverity::Medium,
            message.clone(),
            Some("Fix or remove .ee/config.toml.".to_string()),
        ),
    }
    trace.record_elapsed("memoryTierAdmission", tier_admission_start);

    let attempt_family_start = Instant::now();
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    annotate_attempt_family_multiplicity_in_current_snapshot(read_connection, &mut candidates)?;
    trace.record_elapsed("attemptFamilyAdmission", attempt_family_start);

    // Run after every memory fan-in, including graph, focus, and global lanes.
    // Stored trust and redaction opt-outs cannot authorize prompt overrides.
    let instruction_filter_input_count = candidates.len();
    let instruction_omissions =
        filter_candidates_by_instruction_authority(&mut candidates, &mut degraded);
    if !instruction_omissions.is_empty() {
        trace.filter_input_count = trace.filter_input_count.max(instruction_filter_input_count);
    }
    trace.filtered_count = trace
        .filtered_count
        .saturating_add(instruction_omissions.len());
    policy_omissions.extend(instruction_omissions);
    if options.require_fresh_sentinels {
        let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
        policy_omissions.extend(filter_candidates_by_required_fresh_sentinels(
            read_connection,
            &mut candidates,
            decision_time,
            &mut degraded,
        )?);
        filter_native_rule_sources_by_fresh_sentinels(
            read_connection,
            &mut direct_rule_hits,
            decision_time,
            &mut degraded,
        )?;
    }
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Policy);
        probe.observe_rule_sources(&direct_rule_hits, OmissionCause::Policy);
    }
    control.check()?;

    let ppr_rerank_start = Instant::now();
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    if let Some(message) = &selection_settings.ppr_weight_error {
        push_degradation(
            &mut degraded,
            "context_config_unavailable",
            ContextResponseSeverity::Medium,
            message.clone(),
            Some("Fix or remove .ee/config.toml.".to_string()),
        );
    }
    let ppr_metrics = apply_personalized_pagerank_rerank(
        read_connection,
        &options.workspace_path,
        &search_report,
        &mut candidates,
        selection_settings.ppr_weight,
        &selection_settings.ppr_enabled,
        &mut degraded,
    );
    trace.record_elapsed("pprRerank", ppr_rerank_start);
    candidate_metrics.graph_boosted_candidates = candidate_metrics
        .graph_boosted_candidates
        .saturating_add(ppr_metrics.reranked_candidates);
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    let hits_boost_metrics = apply_context_profile_hits_boost_weights(
        read_connection,
        &options.workspace_path,
        request.effective_profile_name(),
        request.effective_hits_boost_weights(),
        &mut candidates,
        &selection_settings.hits_profiles,
        &mut degraded,
    );
    candidate_metrics.graph_boosted_candidates = candidate_metrics
        .graph_boosted_candidates
        .saturating_add(hits_boost_metrics.boosted_candidates);
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    let proximity_metrics = apply_proximity_to_seed_scores(
        read_connection,
        &options.workspace_path,
        &search_report,
        &mut candidates,
        &selection_settings.proximity,
        &mut degraded,
    );
    candidate_metrics.graph_boosted_candidates = candidate_metrics
        .graph_boosted_candidates
        .saturating_add(proximity_metrics.annotated_candidates);
    let changed_symbol_metrics = apply_changed_symbol_context_boost(
        &options.workspace_path,
        &options.changed_symbols,
        options.changed_symbols_from_git,
        &mut candidates,
        &mut degraded,
    );
    candidate_metrics.graph_boosted_candidates = candidate_metrics
        .graph_boosted_candidates
        .saturating_add(changed_symbol_metrics.boosted_candidates);
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    let agent_profile =
        apply_agent_context_profile_bias(read_connection, &options.workspace_path, &mut candidates);
    let bead_affinity = bead_context.as_ref().map(|bead| {
        bead_affinity::apply(
            bead,
            read_connection,
            &mut candidates,
            read_snapshot_generation,
            &mut degraded,
        )
    });
    apply_attempt_family_multiplicity_discount(&mut candidates)?;
    control.check()?;

    let scoring_ordering_start = Instant::now();
    sort_context_candidates(&mut candidates);

    let mut evidence_candidates = collect_direct_evidence_pack_candidates_with_probe(
        read_connection,
        &options.workspace_path,
        &search_report,
        evidence_batch,
        &request,
        &effective_filters,
        query_exclusions.as_ref(),
        options.relevance_floor,
        &mut degraded,
        control.why_not,
    )?;
    let mut rule_candidates = direct_rule_pack_candidates_with_exclusions(
        direct_rule_hits,
        &request,
        &effective_filters,
        query_exclusions.as_ref(),
        output_redaction_enabled,
        &mut degraded,
    );
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Filter);
        probe.observe_native(
            &rule_candidates,
            &evidence_candidates,
            OmissionCause::Filter,
        );
    }
    // Every fan-in has joined and final ranking scores are known. Reject
    // below-floor items before they can consume a result slot or page offset.
    let mut relevance_excluded_evidence = evidence_candidates
        .iter()
        .map(|candidate| candidate.item.evidence_id.clone())
        .collect::<BTreeSet<_>>();
    policy_omissions.extend(filter_context_pack_candidates_by_query_relative_elbow(
        &request.query,
        &search_report.results,
        &required_relevance_candidates,
        &mut candidates,
        &mut rule_candidates,
        &mut evidence_candidates,
        options.relevance_floor,
        &mut degraded,
    ));
    for candidate in &evidence_candidates {
        relevance_excluded_evidence.remove(&candidate.item.evidence_id);
    }
    policy_omissions.extend(filter_context_pack_candidates_by_relevance_floor(
        &mut candidates,
        &mut rule_candidates,
        &mut evidence_candidates,
        options.relevance_floor,
        &mut degraded,
    )?);
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::ScoreFloor);
        probe.observe_native(
            &rule_candidates,
            &evidence_candidates,
            OmissionCause::ScoreFloor,
        );
    }
    let warning_reservation = native_warning_candidate_for_page(
        &candidates,
        &rule_candidates,
        &request,
        options.relevance_floor,
    );
    let pagination_info = apply_pagination_with_rules_and_probe(
        &mut candidates,
        &mut rule_candidates,
        &mut evidence_candidates,
        &options.pagination,
        request.max_results,
        warning_reservation,
        &mut degraded,
        control.why_not,
    );
    if let Some(probe) = control.why_not {
        probe.observe_memories(&candidates, OmissionCause::Pagination);
        probe.observe_native(
            &rule_candidates,
            &evidence_candidates,
            OmissionCause::Pagination,
        );
    }
    candidate_metrics.subspans.scoring_ordering = scoring_ordering_start.elapsed();
    trace.record_candidate_resolution_subspans(&candidate_metrics.subspans);
    trace.candidate_resolution = candidate_metrics;
    control.check()?;

    let pack_slot_acquisition = if options.persist_pack {
        try_acquire_pack_slot(
            &options.workspace_path,
            options.output_options.resource_profile,
        )
    } else {
        let admission = match probe_pack_slot_admission(
            &options.workspace_path,
            options.output_options.resource_profile,
        ) {
            Ok(admission) => Some(admission),
            Err(message) => {
                tracing::debug!(%message, "Read-only pack slot observation unavailable");
                None
            }
        };
        PackSlotAcquisition::Bypassed { admission }
    };
    let (pack_slot_guard, admission_posture, concurrent_limit_retry_after_ms) =
        match pack_slot_acquisition {
            PackSlotAcquisition::Acquired {
                guard,
                queue_depth,
                concurrent_pack_max,
            } => (
                Some(guard),
                Some(PackAdmissionPosture::admitted(
                    queue_depth,
                    concurrent_pack_max,
                )),
                None,
            ),
            PackSlotAcquisition::LimitReached {
                retry_after_ms,
                queue_depth,
                concurrent_pack_max,
            } => (
                None,
                Some(PackAdmissionPosture::backoff(
                    queue_depth,
                    concurrent_pack_max,
                    retry_after_ms,
                )),
                Some(retry_after_ms),
            ),
            PackSlotAcquisition::Unavailable { path, message } => {
                push_degradation(
                    &mut degraded,
                    "pack_slot_lock_unavailable",
                    ContextResponseSeverity::Low,
                    format!(
                        "Pack slot governance could not acquire a lock at {}: {message}",
                        path.display()
                    ),
                    Some("Check .ee/pack-slots permissions, then retry.".to_string()),
                );
                (None, None, None)
            }
            PackSlotAcquisition::Bypassed { admission } => (None, admission, None),
        };

    // A memory a cross-shard read selected from a peer workspace's shard has
    // no row in this workspace's `memories` table, exactly like a user-global
    // one, so the pack keeps it but its ledger cannot reference it (bd-zmctx).
    let cross_shard_memory_ids = candidates
        .iter()
        .filter(|candidate| {
            candidate
                .origin
                .as_ref()
                .is_some_and(|origin| origin.lane == crate::pack::PackItemOrigin::CROSS_SHARD_LANE)
        })
        .map(|candidate| candidate.memory_id.to_string())
        .collect::<BTreeSet<_>>();
    let non_ledger_memory_ids = global_store_memory_ids
        .union(&cross_shard_memory_ids)
        .cloned()
        .collect::<BTreeSet<_>>();
    let pack_start = Instant::now();
    control.check()?;
    let pack_candidates = if concurrent_limit_retry_after_ms.is_some() {
        Vec::new()
    } else {
        candidates
    };
    let mut draft = assemble_draft_with_resolved_profile_and_options_seeded(
        request.effective_selection_policy(),
        request.query.clone(),
        request.budget,
        pack_candidates,
        crate::pack::PackAssemblyOptions {
            redaction_level: options.redaction_level,
            include_coverage_fill: options.output_options.include_coverage_fill,
            include_anti_pattern_first: true,
            relevance_floor: options.relevance_floor,
            mmr_relevance_weight: selection_settings.mmr_relevance_weight,
            output_redaction_enabled,
            lod_budget_shares: selection_settings.lod_budget_shares,
            // bd-1prrl.7.3: arena mode is plumbed through the
            // `PackAssemblyOptions` surface. Context orchestration
            // selects `Disabled` for now — the parity-gated swap to
            // `RequestScoped` lands with bd-1prrl.7.4 once the
            // golden harness proves byte-identical output.
            arena_mode: crate::pack::ArenaMode::Disabled,
        },
        determinism,
    )
    .map_err(|error| ContextPackError::Pack(error.to_string()))?;
    apply_context_pack_contradiction_guard(read_connection, &mut draft);
    if concurrent_limit_retry_after_ms.is_none() {
        let considered_evidence = evidence_candidates
            .iter()
            .map(|candidate| candidate.item.evidence_id.clone())
            .collect::<BTreeSet<_>>();
        append_ranked_native_pack_items_with_probe(
            rule_candidates,
            evidence_candidates,
            &request,
            options.relevance_floor,
            &mut draft,
            &mut degraded,
            control.why_not,
        );
        if turn::permitted(options.pagination.as_ref(), options.relevance_floor) {
            turn::complete_selected_turns_with_exclusions(
                read_connection,
                &options.workspace_path,
                &request,
                &effective_filters,
                query_exclusions.as_ref(),
                &considered_evidence,
                &relevance_excluded_evidence,
                &mut draft,
                &mut degraded,
                control.why_not,
            );
        }
    }
    if !policy_omissions.is_empty() {
        let omitted_count = policy_omissions.len();
        draft.omitted.extend(policy_omissions);
        draft.selection_audit.candidate_count = draft
            .selection_audit
            .candidate_count
            .saturating_add(omitted_count);
        draft.selection_audit.omitted_count = draft
            .selection_audit
            .omitted_count
            .saturating_add(omitted_count);
        draft.hash = None;
    }
    let below_relevance_floor_count = draft
        .omitted
        .iter()
        .filter(|omission| omission.reason == PackOmissionReason::BelowRelevanceFloor)
        .count();
    push_coverage_fill_relevance_floor_degradation(
        &draft.omitted,
        options.relevance_floor,
        &mut degraded,
    );
    let candidate_token_costs_min = draft
        .selection_audit
        .steps
        .iter()
        .map(|step| step.token_cost)
        .chain(
            draft
                .omitted
                .iter()
                .map(|omission| omission.estimated_tokens),
        )
        .min();
    push_pack_budget_too_small_degradation(
        &mut degraded,
        draft
            .selection_audit
            .candidate_count
            .saturating_sub(below_relevance_floor_count),
        draft.selected_item_count(),
        draft.used_tokens,
        draft.budget.max_tokens(),
        candidate_token_costs_min,
    );
    // Only report that the operating profile capped the budget when the cap was actually
    // binding on this pack: either the (capped) token budget was filled, or the (capped)
    // candidate pool was the limiting factor. A profile lowering a ceiling that the pack
    // never came close to using is not a per-response degradation and must not flip the
    // advisory banner. (Fix: false "degraded" banner on healthy packs.)
    let budget_cap_was_binding = (tokens_capped && draft.used_tokens >= effective_max_tokens)
        || (candidate_pool_capped
            && draft.selection_audit.candidate_count >= effective_candidate_pool as usize);
    if (tokens_capped || candidate_pool_capped) && budget_cap_was_binding {
        push_degradation(
            &mut degraded,
            "context_profile_budget_capped",
            ContextResponseSeverity::Low,
            format!(
                "Context request budget was capped by the active {} operating profile and the cap limited this pack (the capped budget was filled or candidates were dropped).",
                runtime_profile.active_profile.as_str()
            ),
            Some("ee profile config plan --json".to_string()),
        );
    }
    let tombstoned_item_count = draft
        .items
        .iter()
        .filter(|item| item.tombstoned_at.is_some())
        .count();
    let memory_drift_start = Instant::now();
    let read_connection = checked_context_read_snapshot(&read_pool, &read_snapshot)?;
    push_selected_context_memory_drift_degradations(
        read_connection,
        &options.workspace_path,
        &search_preloaded_memories,
        &mut draft,
        &mut degraded,
    );
    trace.record_elapsed("selectedMemoryDrift", memory_drift_start);
    let read_pool_stats = read_pool.stats();
    let read_pool_request_ad_hoc_bypass_count = read_pool_stats
        .ad_hoc_bypass_count
        .saturating_sub(read_pool_ad_hoc_bypass_baseline);
    push_context_read_pool_degradations(
        &mut degraded,
        &read_pool_stats,
        read_pool_request_ad_hoc_bypass_count,
    );
    if options.include_tombstoned
        && tombstoned_item_count > 0
        && !degraded
            .iter()
            .any(|entry| entry.code == "tombstoned_in_results")
    {
        push_degradation(
            &mut degraded,
            "tombstoned_in_results",
            ContextResponseSeverity::Low,
            format!(
                "Context pack includes {tombstoned_item_count} tombstoned memor{suffix} because --include-tombstoned was requested.",
                suffix = if tombstoned_item_count == 1 {
                    "y"
                } else {
                    "ies"
                },
            ),
            None,
        );
    }

    let coordination = load_coordination_snapshot(options, &mut degraded);

    trace.record_elapsed("packAssembly", pack_start);
    control.check()?;
    // GH49 / bd-jikgj: classify the SLO against the elapsed time the CALLER
    // actually waited, not against the `packAssembly` phase alone.
    //
    // `packAssembly` is a minority of a pack request — profiling on this bead
    // measured candidateConstruction ~370ms, scopeVisibility ~252ms and
    // queryAssist ~247ms against a packAssembly of 92-250ms — so a pack could
    // blow the published 2s Standard failure threshold end to end and still
    // report `elapsedStatus: within_budget`, which is precisely the defect
    // this bead was filed for.
    //
    // Measured from `total_start` rather than read back via
    // `trace.elapsed_ms("total")`: the `"total"` span is not recorded until
    // after this point, and `elapsed_ms` answers 0 for an unknown span, so the
    // by-name form would silently restore the same false `within_budget`.
    // bd-reality-core-convergence-1azkt.56: one-time model load, pre-read
    // index reconciliation, and opening the persistence writer connection are
    // cold-start/storage setup costs, not pack assembly. Charging them made
    // `pack_assembly_elapsed_over_budget` fire on ordinary CLI packs. Everything
    // else the caller waited for still counts.
    let observed_elapsed_ms = pack_slo_observed_elapsed_ms(
        total_start.elapsed(),
        index_reconcile_elapsed,
        embedder_preparation.as_ref().map(|prep| prep.elapsed),
        crate::core::index::default_search_embedder_load_duration(),
        embedder_resolved_after_reconcile,
        context_write_connection_open,
    );
    let slo = if let Some(retry_after_ms) = concurrent_limit_retry_after_ms {
        let actuals = PackAssemblySloActuals::from_pack_run(
            &draft,
            0,
            trace.candidate_resolution.graph_traversed_edges,
            observed_elapsed_ms,
        );
        PackAssemblySlo::concurrent_limit_reached(
            options.output_options.resource_profile,
            actuals,
            retry_after_ms,
            admission_posture
                .map(|posture| posture.queue_depth)
                .unwrap_or_else(|| {
                    options
                        .output_options
                        .resource_profile
                        .budget_class()
                        .concurrent_pack_max
                }),
        )
    } else {
        let mut slo = pack_assembly_slo_for_run(
            options.output_options.resource_profile,
            &draft,
            &search_report,
            &trace,
            observed_elapsed_ms,
        );
        slo.admission = admission_posture;
        slo
    };
    let _pack_slot_guard = pack_slot_guard;

    let mut response_degraded = degraded.clone();
    response_degraded.extend(slo.context_degradations());
    let consensus_conflicts = crate::pack::analyze_pack_consensus_conflicts(&draft);
    // A pack of native evidence or rules has content even with no memories;
    // only an empty pack lacks a consensus neighborhood worth reporting.
    push_consensus_conflict_degradations(
        &mut response_degraded,
        &consensus_conflicts,
        draft.items.len() + draft.evidence_items.len() + draft.rule_items.len(),
    );
    if options.persist_pack {
        push_global_items_not_persisted_degradation(
            &mut response_degraded,
            &draft,
            &global_store_memory_ids,
        );
        push_cross_shard_items_not_persisted_degradation(
            &mut response_degraded,
            &draft,
            &cross_shard_memory_ids,
        );
    }
    let mut response = ContextResponse::new(request, draft, response_degraded)
        .map_err(|error| ContextPackError::Pack(error.to_string()))?;
    response.data.command = command;
    response.data.embed_backend = search_report.embed_backend;
    response.data.recency_reference_unix_minute =
        Some(crate::search::scoring::recency_unix_minute(decision_time));
    response.data.adaptive_budget = adaptive_budget_decision;
    response.data.agent_profile = agent_profile;
    response.data.bead_affinity = bead_affinity;
    response.data.slo = Some(slo);
    response.data.scope_stats = Some(scope_stats);
    response.data.consensus = consensus_conflicts.consensus;
    response.data.conflicts = consensus_conflicts.conflicts;
    response.data.coordination = coordination;
    if pagination_info.applied {
        response.data.pagination = Some(pagination_info.into_response());
    }
    if options.output_options.include_pack_dna {
        control.check()?;
        if let Some(config) =
            resolve_pack_dna_config_for_response(Some(&options.workspace_path), &mut response)
        {
            let mut explanation_budget =
                crate::core::explanation_latency_budget::ExplanationWorkBudget::for_workspace(
                    Some(&options.workspace_path),
                );
            attach_pack_dna_from_snapshot(
                checked_context_read_snapshot(&read_pool, &read_snapshot)?,
                &mut response,
                config,
                Instant::now(),
                &mut explanation_budget,
            );
            append_pack_explanation_budget_notices(
                &mut response,
                &mut explanation_budget,
                Some(&options.workspace_path),
                &database_path,
                Some(options),
            );
        }
        control.check()?;
    }
    finalize_context_response(
        &mut response,
        options.output_options,
        read_snapshot_generation,
        options.task_lens.as_ref(),
    );
    if matches!(
        pack_record_persistence,
        PackRecordPersistence::DeferredToCaller
    ) {
        if let Some(slot) = coalesced_out {
            *slot = Some(ContextPackCoalescedMeta {
                non_ledger_memory_ids,
                read_snapshot_generation,
                database_path: database_path.clone(),
                l2_cache_context,
                search_options,
                search_audit_facts,
            });
        }
        trace.record_read_snapshot(&read_snapshot, read_snapshot_generation);
        trace.record_elapsed("total", total_start);
        let performance = context_performance_json(
            command,
            options,
            &response.data.request,
            &search_report,
            &response.data.pack,
            &response.data.degraded,
            &trace,
            response
                .data
                .slo
                .as_ref()
                .expect("context response carries pack SLO before performance JSON"),
        );
        control.check()?;
        let search_advisory_snapshot =
            ContextSearchAdvisorySnapshot::from_search_report(&search_report);
        return Ok(ContextPackPerformanceRun {
            response,
            performance,
            search_report: Some(search_report),
            search_advisory_snapshot,
            l2_store_receipt: None,
        });
    }
    let persist_start = Instant::now();
    control.check()?;
    if options.persist_pack {
        trace.pack_record_writes = trace.pack_record_writes.saturating_add(1);
    }
    let mut pack_persistence = PackPersistenceSubspans {
        connection_open: context_write_connection_open,
        ..PackPersistenceSubspans::default()
    };
    let mut persist_connection = None;
    let persist_result = if options.persist_pack {
        match context_write_connection.take() {
            Some(connection) => {
                let result = match pack_record_persistence {
                    PackRecordPersistence::Ambient => persist_pack_record_measured(
                        &connection,
                        &options.workspace_path,
                        &response.data.request,
                        &response.data.pack,
                        &response.data.degraded,
                        &non_ledger_memory_ids,
                        options.task_lens.as_ref(),
                        options.baseline_write.as_ref(),
                        &mut pack_persistence,
                    )
                    .map(Some),
                    PackRecordPersistence::Seeded => persist_pack_record_seeded_measured(
                        &connection,
                        &options.workspace_path,
                        &response.data.request,
                        &response.data.pack,
                        &response.data.degraded,
                        &non_ledger_memory_ids,
                        determinism,
                        options.task_lens.as_ref(),
                        options.baseline_write.as_ref(),
                        &mut pack_persistence,
                    )
                    .map(Some),
                    PackRecordPersistence::SpeculativeL2Only
                    | PackRecordPersistence::DeferredToCaller => Ok(None),
                };
                persist_connection = Some(connection);
                result
            }
            None => {
                let connection_open_start = Instant::now();
                match DbConnection::open_file(&database_path) {
                    Ok(connection) => {
                        pack_persistence.connection_open = pack_persistence
                            .connection_open
                            .saturating_add(connection_open_start.elapsed());
                        let result = match pack_record_persistence {
                            PackRecordPersistence::Ambient => persist_pack_record_measured(
                                &connection,
                                &options.workspace_path,
                                &response.data.request,
                                &response.data.pack,
                                &response.data.degraded,
                                &non_ledger_memory_ids,
                                options.task_lens.as_ref(),
                                options.baseline_write.as_ref(),
                                &mut pack_persistence,
                            )
                            .map(Some),
                            PackRecordPersistence::Seeded => persist_pack_record_seeded_measured(
                                &connection,
                                &options.workspace_path,
                                &response.data.request,
                                &response.data.pack,
                                &response.data.degraded,
                                &non_ledger_memory_ids,
                                determinism,
                                options.task_lens.as_ref(),
                                options.baseline_write.as_ref(),
                                &mut pack_persistence,
                            )
                            .map(Some),
                            PackRecordPersistence::SpeculativeL2Only
                            | PackRecordPersistence::DeferredToCaller => Ok(None),
                        };
                        persist_connection = Some(connection);
                        result
                    }
                    Err(error) => {
                        pack_persistence.attempted = true;
                        pack_persistence.connection_open = pack_persistence
                            .connection_open
                            .saturating_add(connection_open_start.elapsed());
                        Err(error.to_string())
                    }
                }
            }
        }
    } else {
        Ok(None)
    };
    if options.persist_pack {
        run_after_pack_persistence_hook(control.cx, matches!(persist_result, Ok(Some(_))));
    }
    control.check()?;
    let persist_succeeded = matches!(persist_result, Ok(Some(_)));
    pack_persistence.succeeded = persist_succeeded;
    if let Err(persist_error) = &persist_result {
        // The "persisted without its global items" notice was added before
        // the write so the persisted record and hash include it. No pack was
        // persisted, so it would now contradict `context_pack_persist_failed`.
        response.data.degraded.retain(|entry| {
            entry.code != GLOBAL_ITEMS_NOT_PERSISTED_CODE
                && entry.code != CROSS_SHARD_ITEMS_NOT_PERSISTED_CODE
        });
        let (message, repair) = context_pack_persist_failed_message_and_repair(persist_error);
        push_degradation(
            &mut response.data.degraded,
            "context_pack_persist_failed",
            ContextResponseSeverity::Medium,
            message,
            Some(repair),
        );
        // No record was committed, so the nonpersisted response can safely
        // receive a new identity that includes the persistence failure.
        finalize_context_response(
            &mut response,
            options.output_options,
            read_snapshot_generation,
            options.task_lens.as_ref(),
        );
    }
    trace.pack_persistence = pack_persistence;
    // This phase includes the earlier writer open plus final persistence.
    // A retry open is already inside persist_start and must not be added twice.
    trace.record_duration(
        "packPersistence",
        context_write_connection_open.saturating_add(persist_start.elapsed()),
    );
    trace.record_read_snapshot(&read_snapshot, read_snapshot_generation);

    // GH49 / bd-jikgj: surface an elapsed-budget overrun in `degraded[]`, so a
    // pack that blew its published latency budget says so rather than carrying
    // it only in `slo.elapsedStatus`.
    //
    // Finalized prompt bytes and the persisted ledger exclude delivery
    // telemetry. The envelope still reports it without changing either.
    if let Some(slo) = &response.data.slo {
        response.data.degraded.extend(slo.timing_degradations());
    }

    control.check()?;
    // Bead bd-17c65.7.7 (G8): best-effort audit-log instrumentation for
    // pack assembly. One `pack.assembled` row per call + one
    // `pack.included_mem` row per selected item. Privacy: only the
    // BLAKE3 prefix of the query reaches the audit log. Failures are
    // swallowed so an audit append never blocks a successful pack.
    let audit_start = Instant::now();
    if options.persist_pack && persist_succeeded {
        if let Some(connection) = persist_connection.as_ref() {
            audit_context_pack_assembly_with_connection(
                connection,
                &options.workspace_path,
                &response,
            );
        } else {
            audit_context_pack_assembly(&database_path, &options.workspace_path, &response);
        }
    }
    trace.pack_persistence.audit = audit_start.elapsed();
    // A persisted call always performs its ledger and audit work. Only that
    // successful producer — or an explicit steward speculative pre-assembly
    // run — may populate L2; read-only foreground calls never write or repair
    // cache entries, even when their lookup misses.
    control.check()?;
    let mut l2_store_receipt = None;
    if persist_succeeded
        && !matches!(
            pack_record_persistence,
            PackRecordPersistence::SpeculativeL2Only
        )
        && let Some(l2_context) = &l2_cache_context
        && let Some(connection) = persist_connection.as_ref()
        && context_pack_l2_database_generation(connection, Some(&l2_context.key_input.workspace_id))
            .ok()
            == Some(l2_context.key_input.database_generation)
    {
        if let Some(stored_key) = context_pack_l2_store_with_mode(
            l2_context,
            options,
            &search_report,
            &mut response,
            false,
        ) {
            if options.filters.is_empty() {
                record_spec_pack_ring_from_foreground(
                    l2_context,
                    command,
                    options,
                    &response,
                    &stored_key,
                );
            }
            l2_store_receipt = Some(ContextPackL2StoreReceipt {
                key: stored_key,
                database_generation: l2_context.key_input.database_generation,
                index_generation: l2_context.key_input.index_generation,
                graph_generation: l2_context.key_input.graph_generation,
                personalization_generation: l2_context.key_input.personalization_generation,
                was_cache_hit: false,
            });
        }
    } else if matches!(
        pack_record_persistence,
        PackRecordPersistence::SpeculativeL2Only
    ) && !options.persist_pack
        && let Some(l2_context) = &l2_cache_context
        && let Ok(verify_conn) = DbConnection::open_file_read_only(&database_path)
        && context_pack_l2_database_generation(
            &verify_conn,
            Some(&l2_context.key_input.workspace_id),
        )
        .ok()
            == Some(l2_context.key_input.database_generation)
    {
        if let Some(stored_key) = context_pack_l2_store_with_mode(
            l2_context,
            options,
            &search_report,
            &mut response,
            true,
        ) {
            l2_store_receipt = Some(ContextPackL2StoreReceipt {
                key: stored_key,
                database_generation: l2_context.key_input.database_generation,
                index_generation: l2_context.key_input.index_generation,
                graph_generation: l2_context.key_input.graph_generation,
                personalization_generation: l2_context.key_input.personalization_generation,
                was_cache_hit: false,
            });
        }
    }
    // Attach only after cache publication. A later cache hit did not commit this row.
    response.data.ledger_pack_id = persist_result.ok().flatten();
    trace.record_pack_persistence_subspans();
    trace.record_elapsed("total", total_start);

    let performance = context_performance_json(
        command,
        options,
        &response.data.request,
        &search_report,
        &response.data.pack,
        &response.data.degraded,
        &trace,
        response
            .data
            .slo
            .as_ref()
            .expect("context response carries pack SLO before performance JSON"),
    );

    control.check()?;
    let search_advisory_snapshot =
        ContextSearchAdvisorySnapshot::from_search_report(&search_report);
    Ok(ContextPackPerformanceRun {
        response,
        performance,
        search_report: Some(search_report),
        search_advisory_snapshot,
        l2_store_receipt,
    })
}

fn audit_context_pack_assembly(
    database_path: &Path,
    workspace_path: &Path,
    response: &ContextResponse,
) {
    let Ok(conn) = DbConnection::open_file(database_path) else {
        return;
    };
    audit_context_pack_assembly_with_connection(&conn, workspace_path, response);
}

fn audit_context_pack_assembly_with_connection(
    conn: &DbConnection,
    workspace_path: &Path,
    response: &ContextResponse,
) {
    let canonical_workspace = workspace_path
        .canonicalize()
        .unwrap_or_else(|_| workspace_path.to_path_buf());
    let requested = crate::core::curate::stable_workspace_id(&canonical_workspace);
    let workspace_id = crate::core::workspace::bound_workspace_id_or_hash(
        conn,
        &requested,
        &[workspace_path, canonical_workspace.as_path()],
    )
    .unwrap_or(requested);
    if conn.get_workspace(&workspace_id).ok().flatten().is_none() {
        return;
    }
    let query_hash = crate::obs::audit_events::query_hash(&response.data.request.query);
    let pack_id_for_audit = response
        .data
        .pack
        .hash
        .clone()
        .unwrap_or_else(|| "pack_unhashed".to_owned());
    let assembled_details = serde_json::json!({
        "queryHash": &query_hash,
        "packId": &pack_id_for_audit,
        "algorithm_id": response.data.pack.selection_audit.algorithm_id,
        "algorithmId": response.data.pack.selection_audit.algorithm_id,
        "algorithmDescription": response.data.pack.selection_audit.algorithm_description,
        "objective": response.data.pack.selection_audit.objective.as_str(),
        "itemCount": response.data.pack.items.len(),
        "items_selected": response.data.pack.selection_audit.selected_count,
        "itemsSelected": response.data.pack.selection_audit.selected_count,
        "items_skipped": response.data.pack.selection_audit.omitted_count,
        "itemsSkipped": response.data.pack.selection_audit.omitted_count,
        "objective_value": response.data.pack.selection_audit.total_objective_value,
        "objectiveValue": response.data.pack.selection_audit.total_objective_value,
        "budget": response.data.pack.budget.max_tokens(),
        "usedTokens": response.data.pack.used_tokens,
        "adaptiveBudget": response.data.adaptive_budget.as_ref(),
    })
    .to_string();
    let assembled_input = crate::db::CreateAuditInput {
        workspace_id: Some(workspace_id.clone()),
        actor: None,
        action: crate::db::audit_actions::PACK_ASSEMBLED.to_owned(),
        target_type: Some("pack".to_owned()),
        target_id: Some(pack_id_for_audit.clone()),
        details: Some(assembled_details),
    };
    let redaction_count: usize = response
        .data
        .pack
        .items
        .iter()
        .map(|item| item.redactions.len())
        .sum();
    let mut audit_entries =
        Vec::with_capacity(1 + response.data.pack.items.len() + redaction_count);
    audit_entries.push((crate::db::generate_audit_id(), assembled_input));

    for (display_index, item) in response.data.pack.items.iter().enumerate() {
        let item_details = serde_json::json!({
            "queryHash": &query_hash,
            "packId": &pack_id_for_audit,
            "rank": item.rank,
            "displayIndex": (display_index + 1) as u32,
            "section": item.section.as_str(),
        })
        .to_string();
        let item_input = crate::db::CreateAuditInput {
            workspace_id: Some(workspace_id.clone()),
            actor: None,
            action: crate::db::audit_actions::PACK_INCLUDED_MEM.to_owned(),
            target_type: Some("memory".to_owned()),
            target_id: Some(item.memory_id.to_string()),
            details: Some(item_details),
        };
        audit_entries.push((crate::db::generate_audit_id(), item_input));

        for redaction in &item.redactions {
            let redaction_details = serde_json::json!({
                "queryHash": &query_hash,
                "packId": &pack_id_for_audit,
                "rank": item.rank,
                "displayIndex": (display_index + 1) as u32,
                "section": item.section.as_str(),
                "surface": "context",
                "memoryId": item.memory_id.to_string(),
                "detectedPattern": redaction.reason,
                "placeholder": &redaction.placeholder,
                "action": crate::db::audit_actions::REDACT_AT_OUTPUT,
            })
            .to_string();
            let redaction_input = crate::db::CreateAuditInput {
                workspace_id: Some(workspace_id.clone()),
                actor: None,
                action: crate::db::audit_actions::REDACT_AT_OUTPUT.to_owned(),
                target_type: Some("memory".to_owned()),
                target_id: Some(item.memory_id.to_string()),
                details: Some(redaction_details),
            };
            audit_entries.push((crate::db::generate_audit_id(), redaction_input));
        }
    }

    if conn.insert_audit_batch(&audit_entries).is_err() {
        for (audit_id, input) in audit_entries {
            let _ = conn.insert_audit(&audit_id, &input);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn context_performance_json(
    command: &'static str,
    options: &ContextPackOptions,
    request: &ContextRequest,
    search_report: &SearchReport,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    trace: &ContextPerformanceTrace,
    slo: &PackAssemblySlo,
) -> serde_json::Value {
    serde_json::json!({
        "schema": PERFORMANCE_EXPLAIN_SCHEMA_V1,
        "success": true,
        "data": {
            "command": command,
            "query": query_observation_json(&request.query),
            "queryPlan": {
                "retrievalMode": options.speed.as_str(),
                "requestedCandidatePool": request.candidate_pool,
                "maxResults": request.max_results,
                "effectiveCandidatePool": search_report.requested_limit,
                "maxTokens": draft.budget.max_tokens(),
                "profile": request.effective_profile_name(),
                "filtersApplied": !options.filters.is_empty()
                    || options.as_of.is_some()
                    || options.include_expired
                    || options.include_future
                    || options.include_stale,
                "sourceModeRequested": options.source_mode.as_str(),
                "sourceModeApplied": search_report.source_mode_applied.as_str(),
                "strictSourceMode": search_report.strict_source_mode,
                "fallbackApplied": search_report.source_mode_fallback,
                "memoryScope": options.memory_scope.as_str(),
                "strictScope": options.strict_scope,
            },
            "profileRuntime": search_report.runtime_profile.data_json(),
            "dbReads": context_db_reads_json(trace),
            "search": context_search_json(search_report, options.speed, &trace.search),
            "candidates": candidate_resolution_json(trace),
            "pack": context_pack_json(draft, slo, trace),
            "cache": {
                "status": "fallback",
                "reason": "pack_cache_governor_not_enabled_for_context_command",
                "selectedItemsUnaffected": true,
            },
            "graph": {
                "status": "not_used",
                "reason": "context_pack_did_not_request_graph_projection",
            },
            "timings": trace.timings.iter().map(performance_timing_json).collect::<Vec<_>>(),
            "fallbacks": degraded.iter().map(context_degradation_json).collect::<Vec<_>>(),
            "redaction": performance_redaction_json(),
        },
    })
}

/// Build the pack SLO for one run.
///
/// `observed_elapsed_ms` is the elapsed time the caller waited for the whole
/// request, and is supplied by the caller rather than looked up from `trace`
/// by span name: `ContextPerformanceTrace::elapsed_ms` answers 0 for a span it
/// does not hold, so a by-name lookup here would report a comfortable
/// `within_budget` for a request that had in fact blown its budget
/// (GH49 / bd-jikgj).
pub(crate) fn pack_slo_observed_elapsed_ms(
    total_elapsed: Duration,
    index_reconcile_elapsed: Duration,
    embedder_prepare_elapsed: Option<Duration>,
    default_embedder_load_elapsed: Option<Duration>,
    embedder_resolved_after_reconcile: bool,
    write_connection_open_elapsed: Duration,
) -> u64 {
    let observed_elapsed_ms = duration_millis_u64(total_elapsed);
    let index_reconcile_ms = duration_millis_u64(index_reconcile_elapsed);
    let embedder_prepare_ms = embedder_prepare_elapsed.map_or(0, duration_millis_u64);
    let default_load_ms = if embedder_resolved_after_reconcile {
        0
    } else {
        default_embedder_load_elapsed.map_or(0, duration_millis_u64)
    };
    let model_load_ms = embedder_prepare_ms.max(default_load_ms);
    let write_conn_open_ms = duration_millis_u64(write_connection_open_elapsed);
    let setup_ms = index_reconcile_ms
        .saturating_add(model_load_ms)
        .saturating_add(write_conn_open_ms);
    observed_elapsed_ms.saturating_sub(setup_ms)
}

fn pack_assembly_slo_for_run(
    profile: PackResourceProfile,
    draft: &crate::pack::PackDraft,
    search_report: &SearchReport,
    trace: &ContextPerformanceTrace,
    observed_elapsed_ms: u64,
) -> PackAssemblySlo {
    let scanned_count = trace
        .candidate_resolution
        .search_hits
        .max(search_report.results.len())
        .max(draft.selection_audit.candidate_count);
    let actuals = PackAssemblySloActuals::from_pack_run(
        draft,
        scanned_count,
        trace.candidate_resolution.graph_traversed_edges,
        observed_elapsed_ms,
    );
    PackAssemblySlo::evaluate(profile, actuals)
}

fn context_db_reads_json(trace: &ContextPerformanceTrace) -> serde_json::Value {
    serde_json::json!({
        "dbOpenCount": trace.db_open_count,
        "readSnapshot": context_read_snapshot_json(trace.read_snapshot.as_ref()),
        "indexStatusChecks": trace.index_status_checks,
        "memoryBatchReads": trace.candidate_resolution.memory_batch_reads,
        "tagBatchReads": trace.candidate_resolution.tag_batch_reads,
        "artifactLinkReads": trace.candidate_resolution.artifact_link_lookups,
        "focusStateReads": trace.focus_state_read_attempts,
        "packRecordWrites": trace.pack_record_writes,
    })
}

fn context_read_snapshot_json(snapshot: Option<&ReadSnapshotTrace>) -> serde_json::Value {
    match snapshot {
        Some(snapshot) => serde_json::json!({
            "surface": "read_snapshot",
            "pinned": snapshot.pinned,
            "slotId": snapshot.slot_id,
            "leaseHeldMs": snapshot.lease_held_ms,
            "expired": snapshot.expired,
            "poisoned": snapshot.poisoned,
            "snapshotGeneration": snapshot.snapshot_generation,
            "pageCacheHitRatio": null,
            "forkCostUs": null,
        }),
        None => serde_json::json!({
            "surface": "read_snapshot",
            "pinned": false,
            "slotId": null,
            "leaseHeldMs": 0,
            "expired": false,
            "poisoned": false,
            "snapshotGeneration": null,
            "pageCacheHitRatio": null,
            "forkCostUs": null,
        }),
    }
}

fn context_search_json(
    search_report: &SearchReport,
    speed: crate::search::SpeedMode,
    performance: &SearchPerformanceTrace,
) -> serde_json::Value {
    let metrics = search_report.retrieval_metrics();
    serde_json::json!({
        "status": search_report.status.as_str(),
        "embedBackend": search_report.embed_backend.as_str(),
        "requestedLimit": search_report.requested_limit,
        "candidateBudget": speed.candidate_limit(),
        "returnedHits": search_report.results.len(),
        "usesEmbeddings": speed.uses_embeddings(),
        "metrics": metrics.data_json(),
        "degraded": search_degraded_data_json("search", &search_report.degraded),
        "elapsed": elapsed_timing_json(search_report.elapsed_ms),
        "timings": performance.timings_json(),
    })
}

fn candidate_resolution_json(trace: &ContextPerformanceTrace) -> serde_json::Value {
    let metrics = &trace.candidate_resolution;
    serde_json::json!({
        "searchHits": metrics.search_hits,
        "resolvedMemoryIds": metrics.resolved_memory_ids,
        "uniqueMemoryIds": metrics.unique_memory_ids,
        "convertedCandidates": metrics.converted_candidates,
        "skippedCandidates": metrics.skipped_candidates,
        "tagFilteredCandidates": metrics.tag_filtered_candidates,
        "trustFilteredCandidates": metrics.trust_filtered_candidates,
        "scopeFilteredCandidates": metrics.scope_filtered_candidates,
        "redactionFilteredCandidates": metrics.redaction_filtered_candidates,
        "temporalFilteredCandidates": metrics.temporal_filtered_candidates,
        "temporalRelaxedCandidates": metrics.temporal_relaxed_candidates,
        "graphBoostedCandidates": metrics.graph_boosted_candidates,
        "graphExpandedCandidates": metrics.graph_expanded_candidates,
        "graphFilteredCandidates": metrics.graph_filtered_candidates,
        "graphMissingSeeds": metrics.graph_missing_seeds,
        "graphTraversedEdges": metrics.graph_traversed_edges,
        "tierBoostedCandidates": metrics.tier_boosted_candidates,
        "tierColdCandidates": metrics.tier_cold_candidates,
        "tierRequiredColdCandidates": metrics.tier_required_cold_candidates,
        "filteredBeforeResolution": trace.filtered_count,
        "filterInputCount": trace.filter_input_count,
        "focusStateHits": trace.focus_state_hits,
        "focusCandidateCount": trace.focus_candidate_count,
        "subspans": candidate_resolution_subspans_json(&metrics.subspans),
    })
}

fn candidate_resolution_subspans_json(subspans: &CandidateResolutionSubspans) -> serde_json::Value {
    serde_json::json!({
        "hitIdResolution": duration_timing_json(subspans.hit_id_resolution),
        "memoryIdDedupe": duration_timing_json(subspans.memory_id_dedupe),
        "memoryTagBatchLoad": duration_timing_json(subspans.memory_tag_batch_load),
        "filtering": duration_timing_json(subspans.filtering),
        "freshnessProvenance": duration_timing_json(subspans.freshness_provenance),
        "candidateConstruction": duration_timing_json(subspans.candidate_construction),
        "graphHints": duration_timing_json(subspans.graph_hints),
        "scoringOrdering": duration_timing_json(subspans.scoring_ordering),
    })
}

fn context_pack_json(
    draft: &crate::pack::PackDraft,
    slo: &PackAssemblySlo,
    trace: &ContextPerformanceTrace,
) -> serde_json::Value {
    let quality = draft.quality_metrics();
    let producer = crate::models::ProducerMetadata::context_pack(None, None);
    serde_json::json!({
        "profile": draft.selection_audit.profile.as_str(),
        "objective": draft.selection_audit.objective.as_str(),
        "algorithmId": draft.selection_audit.algorithm_id,
        "algorithmDescription": draft.selection_audit.algorithm_description,
        "producer": producer,
        "candidateCount": draft.selection_audit.candidate_count,
        "selectedCount": draft.selection_audit.selected_count,
        "omittedCount": draft.selection_audit.omitted_count,
        "selectionSteps": draft.selection_audit.steps.len(),
        "coverageFillCount": draft.coverage_fill_count(),
        "tokenBudget": {
            "limit": draft.selection_audit.budget_limit,
            "used": draft.selection_audit.budget_used,
            "utilization": quality.budget_utilization,
        },
        "pruning": {
            "tokenBudgetExceeded": quality.omissions.token_budget_exceeded,
            "redundantCandidates": quality.omissions.redundant_candidates,
        },
        "slo": pack_assembly_slo_json(slo),
        "persistence": pack_persistence_json(trace),
        "hashPresent": draft.hash.is_some(),
    })
}

fn pack_persistence_json(trace: &ContextPerformanceTrace) -> serde_json::Value {
    let subspans = &trace.pack_persistence;
    serde_json::json!({
        "attempted": subspans.attempted,
        "succeeded": subspans.succeeded,
        "packRecordWrites": trace.pack_record_writes,
        "itemCount": subspans.item_count,
        "omissionCount": subspans.omission_count,
        "itemWriteBatches": subspans.item_write_batches,
        "omissionWriteBatches": subspans.omission_write_batches,
        "subspans": {
            "connectionOpen": duration_timing_json(subspans.connection_open),
            "workspaceLookup": duration_timing_json(subspans.workspace_lookup),
            "packHash": duration_timing_json(subspans.pack_hash),
            "degradedSerialization": duration_timing_json(subspans.degraded_serialization),
            "itemInputBuild": duration_timing_json(subspans.item_input_build),
            "omissionInputBuild": duration_timing_json(subspans.omission_input_build),
            "ledgerSerialization": duration_timing_json(subspans.ledger_serialization),
            "recordWrite": duration_timing_json(subspans.record_write),
            "itemWrites": duration_timing_json(subspans.item_writes),
            "omissionWrites": duration_timing_json(subspans.omission_writes),
            "transaction": duration_timing_json(subspans.transaction),
            "transactionOverhead": duration_timing_json(subspans.transaction_overhead()),
            "audit": duration_timing_json(subspans.audit),
        },
    })
}

fn pack_assembly_slo_json(slo: &PackAssemblySlo) -> serde_json::Value {
    serde_json::json!({
        "schema": slo.schema,
        "profile": slo.profile.as_str(),
        "budgetClass": {
            "candidatesScannedMax": slo.budget_class.candidates_scanned_max,
            "graphTraversalMaxEdges": slo.budget_class.graph_traversal_max_edges,
            "elapsedMsTarget": slo.budget_class.elapsed_ms_target,
            "elapsedMsWarning": slo.budget_class.elapsed_ms_warning,
            "elapsedMsFailure": slo.budget_class.elapsed_ms_failure,
            "concurrentPackMax": slo.budget_class.concurrent_pack_max,
        },
        "admission": slo.admission.map(|admission| {
            serde_json::json!({
                "outcome": admission.outcome.as_str(),
                "queueDepth": admission.queue_depth,
                "concurrentPackMax": admission.concurrent_pack_max,
                "retryAfterMs": admission.retry_after_ms,
                "waitedMs": admission.waited_ms,
            })
        }),
        "actuals": {
            "candidateCount": slo.actuals.candidate_count,
            "scannedCount": slo.actuals.scanned_count,
            "indexGeneration": slo.actuals.index_generation,
            "graphGeneration": slo.actuals.graph_generation,
            "graphEdgesTraversed": slo.actuals.graph_edges_traversed,
            "elapsedMs": slo.actuals.elapsed_ms,
            "memoryBytesPeak": slo.actuals.memory_bytes_peak,
        },
        "resourceStatus": slo.resource_status.as_str(),
        "elapsedStatus": slo.elapsed_status.as_str(),
        "status": slo.status.as_str(),
        "degradations": slo.degradations.iter().map(|entry| {
            serde_json::json!({
                "code": entry.code,
                "severity": entry.severity.as_str(),
                "message": &entry.message,
                "repair": &entry.repair,
            })
        }).collect::<Vec<_>>(),
    })
}

fn performance_timing_json(timing: &PerformanceTiming) -> serde_json::Value {
    duration_timing_json(timing.elapsed)
        .as_object()
        .map(|elapsed| {
            let mut object = serde_json::Map::new();
            object.insert(
                "name".to_string(),
                serde_json::Value::String(timing.name.to_string()),
            );
            for (key, value) in elapsed {
                object.insert(key.clone(), value.clone());
            }
            serde_json::Value::Object(object)
        })
        .unwrap_or_else(|| {
            serde_json::json!({
                "name": timing.name,
                "elapsedMs": 0.0,
                "elapsedMsBucket": "lt_1ms",
                "nondeterministic": true,
            })
        })
}

fn duration_timing_json(duration: Duration) -> serde_json::Value {
    elapsed_timing_json(duration.as_secs_f64() * 1000.0)
}

fn context_degradation_json(degraded: &ContextResponseDegradation) -> serde_json::Value {
    serde_json::json!({
        "code": &degraded.code,
        "severity": degraded.severity.as_str(),
        "message": &degraded.message,
        "repair": &degraded.repair,
    })
}

fn missing_index_search_report(
    options: &SearchOptions,
    runtime_profile: RuntimeProfileReport,
) -> SearchReport {
    SearchReport {
        index_freshness: None,
        status: SearchStatus::IndexNotFound,
        embed_backend: EmbedBackend::HashFallback,
        query: options.query.clone(),
        requested_limit: options.limit,
        results: Vec::new(),
        elapsed_ms: 0.0,
        errors: vec!["Search index not found".to_owned()],
        degraded: vec![SearchDegradation {
            code: "index_missing".to_owned(),
            severity: "medium".to_owned(),
            message: "Search index metadata or files are missing; context used stored memories directly where possible."
                .to_owned(),
            repair: Some("ee index rebuild --workspace .".to_owned()),
        }],
        runtime_profile,
        rerank_configured_mode: crate::config::SearchRerankMode::Auto,
        rerank_configured_top_k: 50,
        rerank_runtime_available: false,
        relevance_floor_applied: None,
        candidates_below_floor: 0,
        query_assist: None,
        source_mode_requested: options.source_mode,
        source_mode_applied: options.execution_source_mode(),
        source_mode_fallback: false,
        strict_source_mode: options.strict_source_mode,
        memory_scope: options.memory_scope,
        strict_scope: options.strict_scope,
        scope_stats: MemoryScopeStats::new(options.memory_scope, options.strict_scope, None, 0),
    }
}

fn push_search_degradations(
    degraded: &mut Vec<ContextResponseDegradation>,
    search_degraded: &[SearchDegradation],
) {
    for entry in search_degraded.iter().filter(|entry| !entry.is_permanent()) {
        let severity = ContextResponseSeverity::parse_lossy(entry.severity.as_str());
        push_degradation(
            degraded,
            &entry.code,
            severity,
            entry.message.clone(),
            entry.repair.clone(),
        );
    }
}

/// Attach the internal search's structured reranker posture to a context
/// response while sharing the long-lived transport's delivery reservation.
///
/// The search renderer also owns large-gap episode accounting. Replace that
/// advisory with its delivery-filtered view while retaining the context's
/// per-response stale-index fact. All other context degradations, including
/// transient reranker load failures, remain visible on every affected response.
pub(crate) fn attach_context_search_advisories_for_delivery(
    response: &mut serde_json::Value,
    search_report: &SearchReport,
    session: &mut SearchAdvisorySession,
    workspace_id: &str,
    reservation: &mut SearchAdvisoryDeliveryReservation,
) {
    let search_data = search_report.data_json_with_advisory_delivery_reservation(
        session,
        workspace_id,
        reservation,
    );
    attach_context_search_advisory_data(response, &search_data);
}

fn attach_context_search_advisory_data(
    response: &mut serde_json::Value,
    search_data: &serde_json::Value,
) {
    if let Some(rerank) = search_data.get("rerank").cloned()
        && let Some(data) = response
            .get_mut("data")
            .and_then(serde_json::Value::as_object_mut)
    {
        data.insert("rerank".to_owned(), rerank);
    }

    let search_stale_entries = search_data
        .get("degraded")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| {
            matches!(
                entry.get("code").and_then(serde_json::Value::as_str),
                Some("search_index_stale" | "search_index_large_gap")
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    for pointer in ["/degraded", "/data/degraded"] {
        let Some(entries) = response
            .pointer_mut(pointer)
            .and_then(serde_json::Value::as_array_mut)
        else {
            continue;
        };
        // The context renderer already records whether this pack used a
        // stale index. Search's once-per-episode warning suppression must not
        // erase that per-response fact. Only the large-gap advisory is
        // replaced with the session's delivery decision.
        entries.retain(|entry| {
            entry.get("code").and_then(serde_json::Value::as_str) != Some("search_index_large_gap")
        });
        for entry in &search_stale_entries {
            if !entries
                .iter()
                .any(|existing| existing.get("code") == entry.get("code"))
            {
                entries.push(entry.clone());
            }
        }
    }
}

pub(crate) fn attach_context_cached_search_advisories_for_delivery(
    response: &mut serde_json::Value,
    snapshot: &ContextSearchAdvisorySnapshot,
    session: &mut SearchAdvisorySession,
    workspace_id: &str,
    reservation: &mut SearchAdvisoryDeliveryReservation,
) {
    let search_data =
        snapshot.data_json_with_delivery_reservation(session, workspace_id, reservation);
    attach_context_search_advisory_data(response, &search_data);
}

fn push_selected_context_memory_drift_degradations(
    connection: &DbConnection,
    workspace_path: &Path,
    preloaded_memories: &BTreeMap<String, StoredMemory>,
    draft: &mut PackDraft,
    degraded: &mut Vec<ContextResponseDegradation>,
) {
    if draft.items.is_empty() {
        return;
    }
    // Context callers may opt out of the outer source snapshot. Canonical
    // anchors and durable locators still need one coherent view; borrow an
    // existing read/write transaction without ending the caller's ownership.
    let snapshot = match crate::core::search::RevisionReadSnapshot::begin_or_borrow(connection) {
        Ok(snapshot) => snapshot,
        Err(_) => {
            push_degradation(
                degraded,
                "memory_drift_source_unverifiable",
                ContextResponseSeverity::Medium,
                "Context pack could not pin selected code-anchor freshness inputs.".to_owned(),
                Some("ee doctor --json".to_owned()),
            );
            return;
        }
    };
    let mut hints = Vec::new();
    let mut read_errors = 0usize;
    let local_workspace_id = crate::core::workspace::bound_workspace_id_or_hash(
        connection,
        &crate::core::workspace::stable_workspace_id(workspace_path),
        &[workspace_path],
    )
    .ok();
    let memory_ids = draft
        .items
        .iter()
        .map(|item| item.memory_id.to_string())
        .collect::<BTreeSet<_>>();
    let mut memories = BTreeMap::new();
    let mut unavailable_memories = BTreeSet::new();
    for memory_id in &memory_ids {
        // Only reuse preloaded rows belonging to the local workspace; global-store
        // memories are absent from the local connection and must stay skipped to
        // match `connection.get_memory(&memory_id)` semantics.
        let preloaded = preloaded_memories.get(memory_id).filter(|memory| {
            local_workspace_id
                .as_deref()
                .is_some_and(|workspace_id| memory.workspace_id == workspace_id)
        });
        let memory = if let Some(preloaded) = preloaded {
            std::borrow::Cow::Borrowed(preloaded)
        } else {
            match connection.get_memory(memory_id) {
                Ok(Some(memory)) => std::borrow::Cow::Owned(memory),
                Ok(None) => continue,
                Err(_) => {
                    unavailable_memories.insert(memory_id.as_str());
                    continue;
                }
            }
        };
        let Some(workspace_id) = local_workspace_id.as_deref() else {
            unavailable_memories.insert(memory_id.as_str());
            continue;
        };
        // Apply ownership after either source path: a shared database can
        // return a foreign row even when it was absent from preloaded rows.
        if memory.workspace_id != workspace_id {
            continue;
        }
        memories.insert(memory_id.as_str(), memory);
    }
    let selected_memory_refs = memories.keys().copied().collect::<Vec<_>>();
    // Query only selected source rows. The ordinary anchor-free pack needs one
    // bounded read, while a damaged batch still uses isolated reads so healthy
    // memories retain their hints and each unavailable item stays diagnostic.
    let mut anchors = connection
        .list_memory_anchors_batch(&selected_memory_refs)
        .ok();
    let mut code_sources = connection
        .list_memory_code_anchor_sources_batch(&selected_memory_refs)
        .ok();
    // GH #49: share git facts and computed hints for duplicate selected items.
    let git = GitDriftProbe::new(workspace_path);
    let mut selected_hints = BTreeMap::new();
    for (memory_id, memory) in &memories {
        let hint = if let (Some(anchors), Some(code_sources)) =
            (anchors.as_mut(), code_sources.as_mut())
        {
            Ok(memory_drift_selection_hint_for_memory_with_anchors(
                &git,
                memory,
                anchors.remove(*memory_id).unwrap_or_default(),
                &code_sources.remove(*memory_id).unwrap_or_default(),
            ))
        } else {
            memory_drift_selection_hint_for_memory(connection, &git, memory)
        };
        selected_hints.insert(*memory_id, hint);
    }
    for item in &mut draft.items {
        let memory_id = item.memory_id.to_string();
        if unavailable_memories.contains(memory_id.as_str()) {
            read_errors = read_errors.saturating_add(1);
            continue;
        }
        match selected_hints.get(memory_id.as_str()) {
            Some(Ok(Some(hint))) => {
                item.freshness_facets
                    .push(pack_freshness_facet_from_memory_drift_hint(hint));
                hints.push(hint.clone());
            }
            Some(Err(_)) => read_errors = read_errors.saturating_add(1),
            Some(Ok(None)) | None => {}
        }
    }

    if let Some(hint) = highest_risk_context_memory_drift_hint(&hints) {
        push_degradation(
            degraded,
            hint.degraded_code
                .as_deref()
                .unwrap_or("memory_drift_source_unverifiable"),
            context_severity_for_memory_drift_hint(hint),
            format!(
                "Context pack selected {count} memor{suffix} with stale provenance evidence; highest-risk status={} memoryId={} reason={} evidenceCount={}.",
                hint.drift_status.as_str(),
                hint.memory_id,
                hint.top_reason,
                hint.evidence_count,
                count = hints.len(),
                suffix = if hints.len() == 1 { "y" } else { "ies" },
            ),
            Some(hint.revalidation_command.clone()),
        );
    }

    if read_errors > 0 {
        push_degradation(
            degraded,
            "memory_drift_source_unverifiable",
            ContextResponseSeverity::Medium,
            format!(
                "Context pack could not inspect provenance drift status for {read_errors} selected memor{suffix}.",
                suffix = if read_errors == 1 { "y" } else { "ies" },
            ),
            Some("ee doctor --json".to_owned()),
        );
    }
    if snapshot.finish().is_err() {
        push_degradation(
            degraded,
            "memory_drift_source_unverifiable",
            ContextResponseSeverity::Medium,
            "Context pack could not release its freshness source snapshot.".to_owned(),
            Some("ee doctor --json".to_owned()),
        );
    }
}

fn pack_freshness_facet_from_memory_drift_hint(
    hint: &MemoryDriftSelectionHint,
) -> PackFreshnessFacet {
    PackFreshnessFacet {
        kind: if hint.stale_anchor {
            "stale_anchor".to_owned()
        } else {
            "memory_drift".to_owned()
        },
        freshness: hint.freshness.clone(),
        stale_anchor: hint.stale_anchor,
        drift_status: hint.drift_status.as_str().to_owned(),
        severity: hint.severity.clone(),
        top_reason: hint.top_reason.clone(),
        degraded_code: hint.degraded_code.clone(),
        revalidation_command: hint.revalidation_command.clone(),
        captured_at_commit: hint.captured_at_commit.clone(),
        current_commit: hint.current_commit.clone(),
        commit_distance: hint.commit_distance,
        changed_regions: hint.changed_regions.clone(),
        anchors: hint
            .anchors
            .iter()
            .map(|anchor| PackFreshnessAnchorFacet {
                anchor_kind: anchor.anchor_kind.clone(),
                anchor_value_hash: anchor.anchor_value_hash.clone(),
                redacted_anchor_value: anchor.redacted_anchor_value.clone(),
                captured_span_hash: anchor.captured_span_hash.clone(),
                freshness_state: anchor.freshness_state.clone(),
                freshness: anchor.freshness.clone(),
                generation: anchor.generation,
                stale_anchor: anchor.stale_anchor,
            })
            .collect(),
    }
}

fn highest_risk_context_memory_drift_hint(
    hints: &[MemoryDriftSelectionHint],
) -> Option<&MemoryDriftSelectionHint> {
    hints.iter().max_by_key(|hint| {
        (
            hint.drift_status.severity_rank(),
            std::cmp::Reverse(hint.memory_id.as_str()),
        )
    })
}

fn context_severity_for_memory_drift_hint(
    hint: &MemoryDriftSelectionHint,
) -> ContextResponseSeverity {
    ContextResponseSeverity::parse_lossy(hint.severity.as_str())
}

/// Keep the degraded lexical path on the same quality policy as indexed and
/// unpublished-source search. Score a bounded pool before the final limit so
/// a healthier candidate can displace the first lexical match.
fn quality_scored_lexical_memory_fallback_hits(
    connection: &DbConnection,
    options: &SearchOptions,
    reference_time: DateTime<Utc>,
    selection: FallbackMemorySelection<'_>,
    global_memories: Vec<StoredMemory>,
    global_feedback: Option<&crate::core::search::GlobalMemoryFeedbackSnapshot>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Result<(Vec<SearchHit>, String), ContextPackError> {
    let config = crate::core::search::resolved_search_scoring_config(&options.workspace_path)
        .map_err(ContextPackError::Search)?;
    // Keep the admission clock pinned while preserving explicit historical
    // intent in options; a current fallback may consume present anchor state.
    let global_ids = global_memories
        .iter()
        .map(|memory| memory.id.clone())
        .collect();
    let preloaded = global_memories
        .iter()
        .map(|memory| (memory.id.clone(), memory.clone()))
        .collect();
    let mut hits = lexical_memory_fallback_hits(
        connection,
        &options.workspace_path,
        &options.query,
        crate::core::search::quality_scoring_candidate_limit(options.limit, options.speed),
        selection,
        Some(reference_time),
        options.include_expired,
        options.include_future,
        options.include_stale,
        global_memories,
        degraded,
    );
    let mut search_degraded = Vec::new();
    crate::core::search::apply_quality_scoring_with_feedback(
        options,
        &mut hits,
        config,
        reference_time,
        Some(connection),
        Some(&preloaded),
        Some(&global_ids),
        None,
        global_feedback,
        &mut search_degraded,
    );
    push_search_degradations(degraded, &search_degraded);
    hits.truncate(usize::try_from(options.limit).unwrap_or(usize::MAX));
    Ok((hits, config.policy_hash()))
}

#[allow(clippy::too_many_arguments)]
fn lexical_memory_fallback_hits(
    connection: &DbConnection,
    workspace_path: &Path,
    query: &str,
    limit: u32,
    selection: FallbackMemorySelection<'_>,
    as_of: Option<DateTime<Utc>>,
    include_expired: bool,
    include_future: bool,
    include_stale: bool,
    global_memories: Vec<StoredMemory>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Vec<SearchHit> {
    let query_terms = lexical_terms(query);
    if query_terms.is_empty() {
        return Vec::new();
    }
    let reference_time = as_of.unwrap_or_else(Utc::now);

    let (memories, global_ids) = fallback_memories_for_workspace(
        connection,
        workspace_path,
        selection,
        as_of,
        include_expired,
        include_future,
        include_stale,
        global_memories,
        degraded,
    );
    // Only local rows belong to this snapshot. Global rows were admitted by
    // their owning store before hydration and must not be checked against the
    // local connection.
    let local_ids = memories
        .keys()
        .filter(|id| !global_ids.contains(*id))
        .map(String::as_str)
        .collect();
    let mut search_degraded = Vec::new();
    let admitted = crate::core::search::admit_local_memory_ids(
        connection,
        &local_ids,
        reference_time,
        &mut search_degraded,
    );
    push_search_degradations(degraded, &search_degraded);
    let mut scored: Vec<(StoredMemory, f32)> = memories
        .into_values()
        .filter(|memory| global_ids.contains(&memory.id) || admitted.contains(&memory.id))
        .filter_map(|memory| {
            lexical_memory_score(&memory, &query_terms).map(|score| (memory, score))
        })
        .collect();
    sort_scored_memories_by_score_then_memory_id(&mut scored);

    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    scored
        .into_iter()
        .take(limit)
        .map(|(memory, score)| SearchHit {
            doc_id: memory.id.clone(),
            score,
            source: ScoreSource::Lexical,
            fast_score: None,
            quality_score: None,
            // `lexicalScore` is contractually the raw engine BM25 value that
            // the normalized `relevanceScore` was projected from (README,
            // "Explainable Retrieval"). This path never reaches Frankensearch
            // — it is a direct database scan used when the index cannot serve
            // the request — so there is no BM25 value to report. Echoing the
            // coverage ratio here, as this did before
            // bd-fallback-relevance-floor-labeling-dlr6a, dressed a
            // term-overlap fraction up as an engine score and invited agents
            // to compare it against genuinely min-max-normalized BM25 pools.
            // Reporting no raw score is the truthful answer.
            lexical_score: None,
            rerank_score: None,
            // Global rows carry the same `storeLane=global` metadata the
            // indexed global lane emits, so persistence and provenance treat
            // them as global items (GH #57).
            metadata: Some(if global_ids.contains(&memory.id) {
                crate::core::search::global_store_search_metadata(&memory, reference_time)
            } else {
                public_memory_fallback_metadata(&memory, reference_time)
            }),
            explanation: None,
        })
        .collect()
}

/// User-global rows for the lexical fallback, preloaded so candidate
/// hydration never looks for them in the workspace database.
fn global_store_fallback_memories(
    search_options: &SearchOptions,
    local_connection: &DbConnection,
    degraded: &mut Vec<ContextResponseDegradation>,
    preloaded: &mut BTreeMap<String, StoredMemory>,
) -> Result<
    (
        Vec<StoredMemory>,
        Option<crate::core::search::GlobalMemoryFeedbackSnapshot>,
    ),
    ContextPackError,
> {
    let mut search_degraded = Vec::new();
    let (memories, feedback) = crate::core::search::global_store_fallback_memories(
        search_options,
        local_connection,
        &mut search_degraded,
    )
    .map_err(ContextPackError::Search)?;
    push_search_degradations(degraded, &search_degraded);
    for memory in &memories {
        preloaded
            .entry(memory.id.clone())
            .or_insert_with(|| memory.clone());
    }
    Ok((memories, feedback))
}

fn sort_scored_memories_by_score_then_memory_id(scored: &mut Vec<(StoredMemory, f32)>) {
    scored.sort_by(|(_, left_score), (_, right_score)| right_score.total_cmp(left_score));
    let mut score_run_start = 0_usize;
    while score_run_start < scored.len() {
        let mut score_run_end = score_run_start + 1;
        while score_run_end < scored.len()
            && scored[score_run_start]
                .1
                .total_cmp(&scored[score_run_end].1)
                == std::cmp::Ordering::Equal
        {
            score_run_end += 1;
        }
        sort_scored_memory_score_tie_by_workspace_then_memory_id(
            &mut scored[score_run_start..score_run_end],
        );
        score_run_start = score_run_end;
    }
}

fn sort_scored_memory_score_tie_by_workspace_then_memory_id(scored: &mut [(StoredMemory, f32)]) {
    scored.sort_by(|(left, _), (right, _)| left.workspace_id.cmp(&right.workspace_id));
    let mut run_start = 0_usize;
    while run_start < scored.len() {
        let mut run_end = run_start + 1;
        while run_end < scored.len()
            && scored[run_start].0.workspace_id == scored[run_end].0.workspace_id
        {
            run_end += 1;
        }
        sort_slice_by_ulid_payload_or_lexical(&mut scored[run_start..run_end], |(memory, _)| {
            memory.id.as_str()
        });
        run_start = run_end;
    }
}

enum FallbackMemorySelection<'a> {
    All,
    NotTombstoned,
    TombstonedExcept(&'a BTreeSet<&'a str>),
}

#[allow(clippy::too_many_arguments)]
fn fallback_memories_for_workspace(
    connection: &DbConnection,
    workspace_path: &Path,
    selection: FallbackMemorySelection<'_>,
    as_of: Option<DateTime<Utc>>,
    include_expired: bool,
    include_future: bool,
    include_stale: bool,
    global_memories: Vec<StoredMemory>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> (BTreeMap<String, StoredMemory>, BTreeSet<String>) {
    let mut memories = BTreeMap::new();
    let mut global_ids = BTreeSet::new();
    let reference_time = as_of.unwrap_or_else(Utc::now);
    let mut expired_filtered = 0usize;
    let mut future_filtered = 0usize;
    let mut malformed_filtered = 0usize;
    let mut total_seen = 0usize;
    let mut rows_by_lane = Vec::new();
    for workspace_id in context_workspace_ids(connection, workspace_path, degraded) {
        let rows = match selection {
            FallbackMemorySelection::TombstonedExcept(_) => {
                connection.list_tombstoned_memories_for_retrieval_with_global(&workspace_id)
            }
            FallbackMemorySelection::All | FallbackMemorySelection::NotTombstoned => connection
                .list_memories_for_retrieval_with_global(
                    &workspace_id,
                    None,
                    matches!(selection, FallbackMemorySelection::All),
                ),
        };
        match rows {
            Ok(rows) => rows_by_lane.push((false, rows)),
            Err(error) => push_degradation(
                degraded,
                "context_lexical_fallback_workspace_read_failed",
                ContextResponseSeverity::Low,
                format!("Stored memories for workspace {workspace_id} could not be read: {error}"),
                Some("ee doctor --json".to_owned()),
            ),
        }
    }
    // Workspace rows first: a workspace row keeps its id if the global store
    // ever holds the same one.
    rows_by_lane.push((true, global_memories));
    for (global_lane, rows) in rows_by_lane {
        for memory in rows {
            if let FallbackMemorySelection::TombstonedExcept(existing_ids) = selection
                && existing_ids.contains(memory.id.as_str())
            {
                continue;
            }
            if global_lane && memories.contains_key(&memory.id) {
                continue;
            }
            total_seen = total_seen.saturating_add(1);
            match fallback_memory_validity_visibility(
                &memory,
                reference_time,
                include_expired,
                include_future,
                include_stale,
            ) {
                FallbackMemoryVisibility::Visible => {}
                FallbackMemoryVisibility::Expired => {
                    expired_filtered = expired_filtered.saturating_add(1);
                    continue;
                }
                FallbackMemoryVisibility::Future => {
                    future_filtered = future_filtered.saturating_add(1);
                    continue;
                }
                FallbackMemoryVisibility::Malformed => {
                    malformed_filtered = malformed_filtered.saturating_add(1);
                    continue;
                }
            }
            if global_lane {
                global_ids.insert(memory.id.clone());
            }
            memories.insert(memory.id.clone(), memory);
        }
    }
    let total_filtered = expired_filtered
        .saturating_add(future_filtered)
        .saturating_add(malformed_filtered);
    if total_filtered > 0 && total_filtered.saturating_mul(2) >= total_seen {
        push_degradation(
            degraded,
            "validity_filtered_significant_recall_drop",
            ContextResponseSeverity::Low,
            format!(
                "Validity window filtering removed {total_filtered} fallback candidate{}; {} candidate{} remain.",
                if total_filtered == 1 { "" } else { "s" },
                memories.len(),
                if memories.len() == 1 { "" } else { "s" },
            ),
            Some("Consider --as-of, --include-expired, --include-future, or --include-stale when historic or inactive memories are expected.".to_owned()),
        );
    }
    (memories, global_ids)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FallbackMemoryVisibility {
    Visible,
    Expired,
    Future,
    Malformed,
}

fn fallback_memory_validity_visibility(
    memory: &StoredMemory,
    reference_time: DateTime<Utc>,
    include_expired: bool,
    include_future: bool,
    _include_stale: bool,
) -> FallbackMemoryVisibility {
    if let Some(valid_from) = memory.valid_from.as_deref() {
        let Some(valid_from) = parse_stored_memory_timestamp(valid_from) else {
            return FallbackMemoryVisibility::Malformed;
        };
        if valid_from > reference_time && !include_future {
            return FallbackMemoryVisibility::Future;
        }
    }

    if let Some(valid_to) = memory.valid_to.as_deref() {
        let Some(valid_to) = parse_stored_memory_timestamp(valid_to) else {
            return FallbackMemoryVisibility::Malformed;
        };
        if valid_to < reference_time && !include_expired {
            return FallbackMemoryVisibility::Expired;
        }
    }

    FallbackMemoryVisibility::Visible
}

fn context_effective_filters(options: &ContextPackOptions) -> crate::models::QueryFilters {
    let mut filters = options.filters.clone();
    let reference_time = context_validity_reference_time(options, &filters);
    filters.temporal.as_of = filters
        .temporal
        .as_of
        .or(options.as_of)
        .map(crate::pack::canonical_pack_reference_time);
    if let Some(validity) = filters.temporal.validity.as_mut() {
        // Search, candidate admission and lifecycle explanations must agree
        // when --as-of overrides the query-file validity clock.
        validity.reference_time = reference_time;
    }
    filters
}

fn context_validity_reference_time(
    options: &ContextPackOptions,
    filters: &crate::models::QueryFilters,
) -> Option<DateTime<Utc>> {
    options
        .as_of
        .or_else(|| {
            filters
                .temporal
                .validity
                .as_ref()
                .and_then(|v| v.reference_time)
        })
        .or(filters.temporal.as_of)
        .map(crate::pack::canonical_pack_reference_time)
}

fn context_include_expired(
    options: &ContextPackOptions,
    filters: &crate::models::QueryFilters,
) -> bool {
    options.include_expired
        || matches!(
            filters
                .temporal
                .validity
                .as_ref()
                .map(|validity| validity.posture),
            Some(
                crate::models::QueryTemporalValidityPosture::Relaxed
                    | crate::models::QueryTemporalValidityPosture::Ignore
            )
        )
}

fn context_include_future(
    options: &ContextPackOptions,
    filters: &crate::models::QueryFilters,
) -> bool {
    options.include_future
        || matches!(
            filters
                .temporal
                .validity
                .as_ref()
                .map(|validity| validity.posture),
            Some(
                crate::models::QueryTemporalValidityPosture::Relaxed
                    | crate::models::QueryTemporalValidityPosture::Ignore
            )
        )
}

fn context_include_stale(
    options: &ContextPackOptions,
    filters: &crate::models::QueryFilters,
) -> bool {
    options.include_stale
        || matches!(
            filters
                .temporal
                .validity
                .as_ref()
                .map(|validity| validity.posture),
            Some(crate::models::QueryTemporalValidityPosture::Ignore)
        )
}

fn context_workspace_ids(
    connection: &DbConnection,
    workspace_path: &Path,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Vec<String> {
    let mut ids = BTreeSet::new();

    for path in context_workspace_path_keys(workspace_path) {
        ids.insert(stable_context_workspace_id(&path));
    }

    let requested = crate::core::workspace::stable_workspace_id(workspace_path);
    match crate::core::workspace::select_existing_workspace_row(
        connection,
        &requested,
        &[workspace_path],
    ) {
        Ok(Some(workspace)) => {
            ids.insert(workspace.id);
        }
        Ok(None) => {}
        Err(error) => push_degradation(
            degraded,
            "context_lexical_fallback_workspace_lookup_failed",
            ContextResponseSeverity::Low,
            format!(
                "Workspace lookup for {} failed: {}",
                workspace_path.display(),
                error.message()
            ),
            Some("ee doctor --json".to_owned()),
        ),
    }

    ids.into_iter().collect()
}

fn context_workspace_path_keys(workspace_path: &Path) -> BTreeSet<PathBuf> {
    let mut path_keys = BTreeSet::new();
    let absolute = if workspace_path.is_absolute() {
        workspace_path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(workspace_path)
    };
    path_keys.insert(workspace_path.to_path_buf());
    path_keys.insert(absolute.clone());
    if let Ok(canonical) = absolute.canonicalize() {
        path_keys.insert(canonical);
    }
    path_keys
}

fn stable_context_workspace_id(path: &Path) -> String {
    crate::core::workspace::stable_workspace_id(path)
}

fn lexical_terms(text: &str) -> BTreeSet<String> {
    // Indexed admission also retains a joined identifier as an alias. Coverage
    // must count its component words only once, so request_timeout and
    // "request timeout" have the same denominator on this fallback path.
    crate::core::search::normalized_lexical_terms(&text.replace('_', " "))
}

/// Term-coverage score for the degraded, index-free memory fallback
/// (bd-fallback-relevance-floor-labeling-dlr6a).
///
/// Two earlier behaviours made this number mean far more than it measured,
/// which is how an unrelated ticker's episodic note reached a UCU pack at
/// `0.60` and was rendered under `evidence`:
///
/// 1. The haystack was `"{level} {kind} {content}"`. `level` and `kind` are
///    structural facets, not evidence that a memory is about the query, so any
///    query containing a taxonomy word — `decision`, `rule`, `fact`, `risk`,
///    `episodic` — scored full term credit against *every* memory carrying
///    that facet. Only `content` is scored now.
/// 2. Matching was `haystack.contains(term)`, an unanchored substring test, so
///    a short query term like `ucu` matched `document` and `succumb`. Both
///    sides are now tokenized with [`lexical_terms`] and compared as whole
///    content words using the same stemming as indexed lexical admission.
///    Otherwise an index failure loses matches such as `releasing`/`release`
///    while admitting unrelated memories that only share question scaffolding.
///
/// The result stays a plain matched/total ratio in `0.0..=1.0`. It is a
/// coverage fraction, not BM25 and not a calibrated probability — see
/// [`lexical_memory_fallback_hits`] for why no BM25 value is reported
/// alongside it.
fn lexical_memory_score(memory: &StoredMemory, query_terms: &BTreeSet<String>) -> Option<f32> {
    let content_terms = lexical_terms(&memory.content);
    let matched = query_terms
        .iter()
        .filter(|term| content_terms.contains(term.as_str()))
        .count();
    if matched == 0 {
        return None;
    }
    Some(matched as f32 / query_terms.len() as f32)
}

fn memory_fallback_metadata(
    memory: &StoredMemory,
    reference_time: DateTime<Utc>,
) -> serde_json::Value {
    serde_json::json!({
        "source": "memory",
        "memoryId": &memory.id,
        "workspaceId": &memory.workspace_id,
        "level": &memory.level,
        "kind": &memory.kind,
        "confidence": memory.confidence,
        "utility": memory.utility,
        "importance": memory.importance,
        "provenanceUri": &memory.provenance_uri,
        "createdAt": &memory.created_at,
        "updatedAt": &memory.updated_at,
        "valid_from": &memory.valid_from,
        "valid_to": &memory.valid_to,
        "validity_status": validity_status_for_memory(memory, reference_time),
        "validity_window_kind": validity_window_kind(memory.valid_from.as_deref(), memory.valid_to.as_deref()),
    })
}

fn public_memory_fallback_metadata(
    memory: &StoredMemory,
    reference_time: DateTime<Utc>,
) -> serde_json::Value {
    let mut metadata = memory_fallback_metadata(memory, reference_time);
    if let Some(provenance_uri) = memory.provenance_uri.as_deref() {
        metadata["provenanceUri"] =
            serde_json::Value::String(redact_context_public_source_ref(provenance_uri));
    }
    metadata
}

fn redact_context_public_source_ref(value: &str) -> String {
    let secret_redacted = crate::policy::redact_secret_like_content(value).content;
    redact_context_public_path_like_segments(&secret_redacted)
}

fn redact_context_public_path_like_segments(value: &str) -> String {
    // bd-redactor-prefix-divergence-lsy52: the eleven-prefix list that used to
    // sit here was one of twenty hand-copied copies. The shared predicate also
    // recognises Windows drive paths and UNC shares, which this walker could
    // never reach because it only scanned for '/'. The boundary stays local:
    // context renders prose, so a path ends at whitespace.
    crate::util::redact_path_like_segments(value, context_public_source_path_boundary)
}

fn context_public_source_path_boundary(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '?' | '#' | '"' | '\'' | ')' | ']' | '}' | ',' | ';')
}

/// Plural suffix for `match`.
const fn plural_es(count: usize) -> &'static str {
    if count == 1 { "" } else { "es" }
}

/// Plural suffix for `candidate` and `connection`.
const fn plural_s(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn graph_expanded_candidates_message(expanded: usize) -> String {
    format!(
        "{expanded} graph-neighborhood candidate{} added to the context candidate pool.",
        plural_s(expanded)
    )
}

fn scope_strict_excluded_message(scope: MemoryScope, excluded: usize) -> String {
    format!(
        "Strict memory scope `{}` found {excluded} relevant candidate{} outside the requested trust lane; returning no scoped results.",
        scope.as_str(),
        plural_s(excluded),
    )
}

fn scope_excluded_message(scope: MemoryScope, excluded: usize) -> String {
    format!(
        "Memory scope `{}` excluded {excluded} candidate{} outside the requested trust lane.",
        scope.as_str(),
        plural_s(excluded),
    )
}

/// Pagination info returned after applying pagination to candidates.
#[derive(Clone, Debug, Default)]
pub struct PaginationInfo {
    /// Whether pagination was applied.
    pub applied: bool,
    /// Offset used for this page.
    pub offset: u32,
    /// Page size limit.
    pub limit: u32,
    /// Number of items in this page.
    pub page_size: u32,
    /// Total candidates before pagination was applied.
    pub total: u32,
    /// Whether there are more results after this page.
    pub has_more: bool,
    /// Next cursor token (if has_more is true).
    pub next_cursor: Option<String>,
}

impl PaginationInfo {
    fn into_response(self) -> ContextResponsePagination {
        ContextResponsePagination {
            offset: self.offset,
            limit: self.limit,
            total: self.total,
            page_size: self.page_size,
            has_more: self.has_more,
            next_cursor: self.next_cursor,
        }
    }
}

#[cfg(test)]
fn apply_pagination(
    candidates: &mut Vec<PackCandidate>,
    evidence_candidates: &mut Vec<DirectEvidencePackCandidate>,
    pagination: &Option<ContextPagination>,
    max_results: Option<u32>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> PaginationInfo {
    apply_pagination_with_rules(
        candidates,
        &mut Vec::new(),
        evidence_candidates,
        pagination,
        max_results,
        None,
        degraded,
    )
}

/// A comparison key keeps native kinds distinct even when an identifier is
/// represented as a string at the existing pack boundary.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum ContextPackEntityKey {
    Memory(MemoryId),
    Rule(String),
    Evidence(String),
}

#[derive(Clone, Debug)]
struct ContextPackPriority {
    relevance: UnitScore,
    utility: UnitScore,
    entity: ContextPackEntityKey,
}

fn compare_context_pack_priority(
    left: &ContextPackPriority,
    right: &ContextPackPriority,
) -> std::cmp::Ordering {
    right
        .relevance
        .into_inner()
        .total_cmp(&left.relevance.into_inner())
        .then_with(|| {
            right
                .utility
                .into_inner()
                .total_cmp(&left.utility.into_inner())
        })
        .then_with(|| left.entity.cmp(&right.entity))
}

#[derive(Clone, Copy)]
enum ContextPackCandidateSlot {
    Memory(usize),
    Rule(usize),
    Evidence(usize),
}

/// Keep the warning reservation reachable through a hard result cap. Native
/// warnings compete with an eligible memory warning for one slot; ordinary
/// rules retain their relevance ordering. Explicit pages traverse that stable
/// population once instead of repeating the warning on every page.
fn native_warning_candidate_for_page(
    memories: &[PackCandidate],
    rules: &[crate::pack::PackRuleItem],
    request: &ContextRequest,
    relevance_floor: Option<f32>,
) -> Option<ContextPackEntityKey> {
    let floor = crate::pack::PackAssemblyOptions {
        relevance_floor,
        ..crate::pack::PackAssemblyOptions::default()
    }
    .effective_relevance_floor();
    let selection_policy = request.effective_selection_policy();
    let quotas = crate::pack::SectionQuotas::for_resolved_policy(
        selection_policy,
        request.budget.max_tokens(),
    );
    let native = rules
        .iter()
        .filter(|item| {
            item.section == PackSection::Failures
                && item.relevance.into_inner() >= floor
                && quotas.has_room(PackSection::Failures, 0, item.estimated_tokens)
                && item.estimated_tokens <= request.budget.max_tokens()
        })
        .map(|item| ContextPackPriority {
            relevance: item.relevance,
            utility: item.utility,
            entity: ContextPackEntityKey::Rule(item.rule_id.clone()),
        })
        .min_by(compare_context_pack_priority)?;
    memories
        .iter()
        .filter(|item| {
            item.section == PackSection::Failures
                && item.relevance.into_inner() >= floor
                // MMR needs positive relevance on its first step; facility
                // coverage can also gain from a candidate's positive utility.
                && (item.relevance.into_inner() > 0.0
                    || (selection_policy.objective == ContextProfileObjective::FacilityLocation
                        && item.utility.into_inner() > 0.0))
                && quotas.has_room(PackSection::Failures, 0, item.estimated_tokens)
                && item.estimated_tokens <= request.budget.max_tokens()
        })
        .map(|item| ContextPackPriority {
            relevance: item.relevance,
            utility: item.utility,
            entity: ContextPackEntityKey::Memory(item.memory_id),
        })
        .chain(std::iter::once(native))
        .min_by(compare_context_pack_priority)
        .map(|priority| priority.entity)
}

/// Apply result caps and page offsets to one ranked candidate population.
/// Native evidence and rules must not lose their places merely because their
/// source kind used to follow every memory in an implicit concatenation.
#[cfg(test)]
fn apply_pagination_with_rules(
    candidates: &mut Vec<PackCandidate>,
    rule_candidates: &mut Vec<crate::pack::PackRuleItem>,
    evidence_candidates: &mut Vec<DirectEvidencePackCandidate>,
    pagination: &Option<ContextPagination>,
    max_results: Option<u32>,
    warning_reservation: Option<ContextPackEntityKey>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> PaginationInfo {
    apply_pagination_with_rules_and_probe(
        candidates,
        rule_candidates,
        evidence_candidates,
        pagination,
        max_results,
        warning_reservation,
        degraded,
        None,
    )
}

fn apply_pagination_with_rules_and_probe(
    candidates: &mut Vec<PackCandidate>,
    rule_candidates: &mut Vec<crate::pack::PackRuleItem>,
    evidence_candidates: &mut Vec<DirectEvidencePackCandidate>,
    pagination: &Option<ContextPagination>,
    max_results: Option<u32>,
    warning_reservation: Option<ContextPackEntityKey>,
    degraded: &mut Vec<ContextResponseDegradation>,
    why_not: Option<&why_not::WhyNotSelectionProbe>,
) -> PaginationInfo {
    if pagination.is_none() && max_results.is_none() {
        return PaginationInfo::default();
    }

    // A linked memory and its evidence are alternative representations.
    // Memory-only scoring (such as an attempt-family discount) can make the
    // source evidence stronger, so do not discard it merely for having a link.
    // Choose the best member before caps and pages, independent of page offset.
    let memory_ids = candidates
        .iter()
        .map(|candidate| candidate.memory_id)
        .collect::<BTreeSet<_>>();
    let linked_memory_ids = evidence_candidates
        .iter()
        .filter_map(|candidate| {
            candidate
                .linked_memory_id
                .as_deref()
                .and_then(|id| MemoryId::from_str(id).ok())
                .filter(|id| memory_ids.contains(id))
        })
        .collect::<BTreeSet<_>>();
    let mut ranked = candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            (
                ContextPackPriority {
                    relevance: candidate.relevance,
                    utility: candidate.utility,
                    entity: ContextPackEntityKey::Memory(candidate.memory_id),
                },
                ContextPackCandidateSlot::Memory(index),
            )
        })
        .chain(rule_candidates.iter().enumerate().map(|(index, item)| {
            (
                ContextPackPriority {
                    relevance: item.relevance,
                    utility: item.utility,
                    entity: ContextPackEntityKey::Rule(item.rule_id.clone()),
                },
                ContextPackCandidateSlot::Rule(index),
            )
        }))
        .chain(
            evidence_candidates
                .iter()
                .enumerate()
                .map(|(index, candidate)| {
                    (
                        ContextPackPriority {
                            relevance: candidate.item.relevance,
                            utility: candidate.item.utility,
                            entity: ContextPackEntityKey::Evidence(
                                candidate.item.evidence_id.clone(),
                            ),
                        },
                        ContextPackCandidateSlot::Evidence(index),
                    )
                }),
        )
        .collect::<Vec<_>>();
    if !rule_candidates.is_empty() || !evidence_candidates.is_empty() {
        ranked.sort_by(|(left, _), (right, _)| {
            let left_reserved = warning_reservation.as_ref() == Some(&left.entity);
            let right_reserved = warning_reservation.as_ref() == Some(&right.entity);
            right_reserved
                .cmp(&left_reserved)
                .then_with(|| compare_context_pack_priority(left, right))
        });
    }
    let mut represented_links = BTreeSet::new();
    let mut representative_entities = BTreeMap::new();
    ranked.retain(|(priority, slot)| {
        let group = match slot {
            ContextPackCandidateSlot::Memory(index) => {
                Some(candidates[*index].memory_id).filter(|id| linked_memory_ids.contains(id))
            }
            ContextPackCandidateSlot::Evidence(index) => evidence_candidates[*index]
                .linked_memory_id
                .as_deref()
                .and_then(|id| MemoryId::from_str(id).ok())
                .filter(|id| linked_memory_ids.contains(id)),
            ContextPackCandidateSlot::Rule(_) => None,
        };
        let keep = group.is_none_or(|id| represented_links.insert(id));
        if let Some(probe) = why_not
            && let Some(id) = group
        {
            if keep {
                representative_entities.insert(id, priority.entity.clone());
            } else if probe.matches(&priority.entity)
                && let Some(representative) = representative_entities.get(&id)
            {
                probe.represented_by_key(representative, OmissionCause::Duplicate);
            }
        }
        keep
    });
    if let Some(max_results) = max_results {
        let mut memory_trimmed = 0_usize;
        let mut rule_trimmed = 0_usize;
        let mut evidence_trimmed = 0_usize;
        for (priority, slot) in ranked.iter().skip(max_results as usize) {
            if let Some(probe) = why_not.filter(|probe| probe.matches(&priority.entity)) {
                probe.reject(OmissionCause::ResultLimit);
            }
            match slot {
                ContextPackCandidateSlot::Memory(_) => memory_trimmed += 1,
                ContextPackCandidateSlot::Rule(_) => rule_trimmed += 1,
                ContextPackCandidateSlot::Evidence(_) => evidence_trimmed += 1,
            }
        }
        ranked.truncate(max_results as usize);
        if memory_trimmed > 0 {
            let noun = if memory_trimmed == 1 {
                "candidate"
            } else {
                "candidates"
            };
            push_degradation(
                degraded,
                "context_query_max_results_applied",
                ContextResponseSeverity::Low,
                format!(
                    "{memory_trimmed} context {noun} excluded by query-file budget.maxResults."
                ),
                Some(
                    "Increase budget.maxResults or budget.candidatePool in the query file."
                        .to_owned(),
                ),
            );
        }
        push_direct_rule_result_limit_degradation(degraded, rule_trimmed);
        push_direct_evidence_result_limit_degradation(degraded, evidence_trimmed);
    }
    let total = ranked.len();
    let offset = pagination.as_ref().map_or(0, |page| page.offset as usize);
    let limit = pagination
        .as_ref()
        .map_or(total, |page| page.limit as usize);
    let remaining = total.saturating_sub(offset);
    let page_size = remaining.min(limit);
    let has_more = remaining > limit;
    if let Some(probe) = why_not {
        for (index, (priority, _)) in ranked.iter().enumerate() {
            if (index < offset || index >= offset.saturating_add(page_size))
                && probe.matches(&priority.entity)
            {
                probe.reject(OmissionCause::Pagination);
            }
        }
    }
    let page_slots = ranked
        .iter()
        .skip(offset)
        .take(page_size)
        .map(|(_, slot)| *slot)
        .collect::<Vec<_>>();
    *candidates = page_slots
        .iter()
        .filter_map(|slot| match slot {
            ContextPackCandidateSlot::Memory(index) => candidates.get(*index).cloned(),
            _ => None,
        })
        .collect();
    *rule_candidates = page_slots
        .iter()
        .filter_map(|slot| match slot {
            ContextPackCandidateSlot::Rule(index) => rule_candidates.get(*index).cloned(),
            _ => None,
        })
        .collect();
    *evidence_candidates = page_slots
        .iter()
        .filter_map(|slot| match slot {
            ContextPackCandidateSlot::Evidence(index) => evidence_candidates.get(*index).cloned(),
            _ => None,
        })
        .collect();

    let Some(pagination) = pagination else {
        return PaginationInfo::default();
    };

    let next_cursor = if has_more {
        let next_offset = offset.saturating_add(limit);
        let cursor = crate::models::PaginationCursor::new(
            u32::try_from(next_offset).unwrap_or(u32::MAX),
            pagination.query_hash.clone(),
        );
        Some(cursor.encode())
    } else {
        None
    };

    if offset < total && (offset > 0 || has_more) {
        push_degradation(
            degraded,
            "context_pagination_applied",
            ContextResponseSeverity::Low,
            format!(
                "Pagination applied: showing {} of {} candidates (offset {}).",
                page_size, total, offset
            ),
            None,
        );
    }

    PaginationInfo {
        applied: true,
        offset: pagination.offset,
        limit: pagination.limit,
        page_size: u32::try_from(page_size).unwrap_or(u32::MAX),
        total: u32::try_from(total).unwrap_or(u32::MAX),
        has_more,
        next_cursor,
    }
}

fn sort_context_candidates(candidates: &mut [PackCandidate]) {
    candidates.sort_by(|left, right| {
        right
            .relevance
            .into_inner()
            .total_cmp(&left.relevance.into_inner())
            .then_with(|| {
                right
                    .utility
                    .into_inner()
                    .total_cmp(&left.utility.into_inner())
            })
            .then_with(|| {
                compare_optional_f32_desc(left.proximity_to_seed, right.proximity_to_seed)
            })
            .then_with(|| left.section.cmp(&right.section))
            .then_with(|| left.memory_id.cmp(&right.memory_id))
    });
}

fn annotate_attempt_family_multiplicity_in_current_snapshot(
    connection: &DbConnection,
    candidates: &mut [PackCandidate],
) -> Result<(), ContextPackError> {
    if candidates.is_empty() {
        return Ok(());
    }
    // Ordinary imported corpora have no attempt families. Do not run the
    // candidate join and its per-candidate revision subqueries merely to
    // rediscover that absence on every pack (GH #87). Both authoritative
    // membership sources must be empty in the same database view:
    // declarations alone do not bind a memory, but legacy pointers do, even
    // when there is no declaration or ledger row. The pointer probe can use
    // V094's sparse idx_memories_attempt_family index and reads no bodies.
    // One statement also keeps the absence proof coherent when a local pack
    // explicitly disables request-wide snapshot pinning.
    // An unavailable probe is not evidence of absence; retain the existing
    // loader and its error behavior in that case.
    let memberships_absent = connection
        .query(
            "SELECT 1 WHERE EXISTS (SELECT 1 FROM attempt_family_members LIMIT 1) \
             OR EXISTS (SELECT 1 FROM memories WHERE attempt_family_id IS NOT NULL LIMIT 1)",
            &[],
        )
        .is_ok_and(|rows| rows.is_empty());
    if memberships_absent {
        for candidate in candidates {
            candidate.attempt_family_multiplicity = None;
        }
        return Ok(());
    }
    let memory_ids = candidates
        .iter()
        .map(|candidate| candidate.memory_id.to_string())
        .collect::<Vec<_>>();
    let batch = connection
        .get_attempt_family_membership_snapshots_for_memory_ids_in_current_snapshot(&memory_ids)
        .map_err(|error| {
            ContextPackError::Pack(format!(
                "failed to batch-resolve authoritative attempt-family membership: {error}"
            ))
        })?;
    for candidate in candidates {
        let memory_id = candidate.memory_id.to_string();
        candidate.attempt_family_multiplicity = batch
            .by_memory_id
            .get(&memory_id)
            .and_then(pack_attempt_family_multiplicity_snapshot);
    }
    Ok(())
}

fn pack_attempt_family_multiplicity_snapshot(
    snapshot: &crate::db::AttemptFamilyMembershipSnapshot,
) -> Option<PackAttemptFamilyMultiplicitySnapshot> {
    if snapshot.families.is_empty() {
        return None;
    }

    let overall_posture = snapshot.promotion_posture()?;
    let mut effective_discount_factor = 1.0_f32;
    let mut memberships = snapshot
        .families
        .iter()
        .map(|family| {
            let multiplicity = family.multiplicity();
            let dispositions = family
                .ledger_members
                .iter()
                .filter(|member| member.memory_logical_id == snapshot.memory_logical_id)
                .map(|member| member.disposition.as_str())
                .collect::<BTreeSet<_>>();
            let pointer_only = family
                .pointer_only_logical_ids
                .iter()
                .any(|logical_id| logical_id == &snapshot.memory_logical_id);
            let member_disposition = if dispositions.len() == 1
                && dispositions.contains("selected")
                && !pointer_only
            {
                "selected"
            } else if dispositions.len() == 1 && dispositions.contains("rejected") && !pointer_only
            {
                "rejected"
            } else if dispositions.is_empty() && pointer_only {
                "unslotted"
            } else {
                "conflicted"
            };
            let discount_disposition = dispositions
                .contains("selected")
                .then_some("selected")
                .or_else(|| dispositions.contains("rejected").then_some("rejected"));
            let member_discount_factor = multiplicity.member_discount_factor(discount_disposition);
            effective_discount_factor = effective_discount_factor.min(member_discount_factor);
            let posture = multiplicity.promotion_posture();
            PackAttemptFamilyMembershipSnapshot {
                family_alias: crate::models::public_attempt_family_alias(&family.family_id),
                member_disposition: member_disposition.to_owned(),
                member_discount_factor,
                declared_size: multiplicity.declared_size,
                recorded_slots: multiplicity.recorded_slots,
                selected_count: multiplicity.selected_count,
                rejected_count: multiplicity.rejected_count,
                unslotted_count: multiplicity.unslotted_count,
                duplicate_slot_count: multiplicity.duplicate_slot_count,
                duplicate_member_count: multiplicity.duplicate_member_count,
                out_of_range_slot_count: multiplicity.out_of_range_slot_count,
                unrecorded_count: multiplicity.unrecorded_count(),
                promotion_posture: posture.as_str().to_owned(),
                promotion_reason: posture.reason().to_owned(),
            }
        })
        .collect::<Vec<_>>();
    memberships.sort_by(|left, right| left.family_alias.cmp(&right.family_alias));

    Some(PackAttemptFamilyMultiplicitySnapshot {
        schema: PACK_ATTEMPT_FAMILY_MULTIPLICITY_SCHEMA_V1,
        effective_discount_factor,
        promotion_posture: overall_posture.as_str().to_owned(),
        promotion_reason: overall_posture.reason().to_owned(),
        memberships,
    })
}

fn pack_attempt_family_multiplicity_json(
    snapshot: &PackAttemptFamilyMultiplicitySnapshot,
) -> serde_json::Value {
    serde_json::json!({
        "schema": snapshot.schema,
        "effectiveDiscountFactor": snapshot.effective_discount_factor,
        "promotionPosture": snapshot.promotion_posture,
        "promotionReason": snapshot.promotion_reason,
        "memberships": snapshot.memberships.iter().map(|membership| serde_json::json!({
            "familyAlias": membership.family_alias,
            "memberDisposition": membership.member_disposition,
            "memberDiscountFactor": membership.member_discount_factor,
            "declaredSize": membership.declared_size,
            "recordedSlots": membership.recorded_slots,
            "selectedCount": membership.selected_count,
            "rejectedCount": membership.rejected_count,
            "unslottedCount": membership.unslotted_count,
            "duplicateSlotCount": membership.duplicate_slot_count,
            "duplicateMemberCount": membership.duplicate_member_count,
            "outOfRangeSlotCount": membership.out_of_range_slot_count,
            "unrecordedCount": membership.unrecorded_count,
            "promotionPosture": membership.promotion_posture,
            "promotionReason": membership.promotion_reason,
        })).collect::<Vec<_>>(),
    })
}

fn apply_attempt_family_multiplicity_discount(
    candidates: &mut [PackCandidate],
) -> Result<(), ContextPackError> {
    for candidate in candidates {
        let Some(snapshot) = &candidate.attempt_family_multiplicity else {
            continue;
        };
        let factor = snapshot.effective_discount_factor;
        candidate.relevance = UnitScore::parse(candidate.relevance.into_inner() * factor)
            .map_err(|error| ContextPackError::Pack(error.to_string()))?;
        candidate.utility = UnitScore::parse(candidate.utility.into_inner() * factor)
            .map_err(|error| ContextPackError::Pack(error.to_string()))?;
        if let Some(score_breakdown) = &mut candidate.score_breakdown {
            score_breakdown.combined_score =
                (score_breakdown.combined_score * factor).clamp(0.0, 1.0);
        }
    }
    Ok(())
}

fn apply_global_store_pack_policy(
    candidates: &mut Vec<PackCandidate>,
    global_store_memory_ids: &BTreeSet<String>,
    max_tokens: u32,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> usize {
    if candidates.is_empty() || global_store_memory_ids.is_empty() {
        return 0;
    }

    let conflicts = global_lane_conflicts_for_candidates(candidates, global_store_memory_ids);
    annotate_global_lane_conflicts(candidates, &conflicts);
    push_global_lane_conflict_degradation(degraded, &conflicts);

    let protected_global_ids = conflicts
        .iter()
        .map(|conflict| conflict.global_id.clone())
        .collect::<BTreeSet<_>>();
    let global_positions = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            let memory_id = candidate.memory_id.to_string();
            global_store_memory_ids.contains(&memory_id)
                && !protected_global_ids.contains(&memory_id)
        })
        .map(|(index, candidate)| (index, u64::from(candidate.estimated_tokens)))
        .collect::<Vec<_>>();
    if global_positions.is_empty() {
        return 0;
    }

    let costs = global_positions
        .iter()
        .map(|(_, cost)| *cost)
        .collect::<Vec<_>>();
    let fan_in = crate::core::global_store::bounded_global_fan_in(
        &costs,
        u64::from(max_tokens),
        crate::core::global_store::DEFAULT_GLOBAL_FAN_IN_BASIS_POINTS,
        false,
    );
    let selected_positions = fan_in
        .selected
        .iter()
        .filter_map(|selected| global_positions.get(*selected).map(|(index, _)| *index))
        .collect::<BTreeSet<_>>();
    if selected_positions.len() == global_positions.len() {
        return 0;
    }

    let total_global_candidates = global_positions.len();
    let selected_global_candidates = selected_positions.len();
    let before = candidates.len();
    let mut index = 0_usize;
    candidates.retain(|candidate| {
        let current = index;
        index = index.saturating_add(1);
        let memory_id = candidate.memory_id.to_string();
        !global_store_memory_ids.contains(&memory_id)
            || protected_global_ids.contains(&memory_id)
            || selected_positions.contains(&current)
    });
    let removed = before.saturating_sub(candidates.len());
    if removed > 0 {
        let total_suffix = if total_global_candidates == 1 {
            ""
        } else {
            "s"
        };
        let removed_suffix = if removed == 1 { "" } else { "s" };
        push_degradation(
            degraded,
            "global_lane_fan_in_limited",
            ContextResponseSeverity::Low,
            format!(
                "Global memory fan-in kept {selected_global_candidates}/{total_global_candidates} non-conflict global candidate{total_suffix} within the {} token cap; {removed} global candidate{removed_suffix} omitted before pack selection.",
                fan_in.cap_tokens,
            ),
            Some(
                "Use a narrower query or raise the global fan-in quota before relying on more global memories."
                    .to_string(),
            ),
        );
    }
    removed
}

fn global_lane_conflicts_for_candidates(
    candidates: &[PackCandidate],
    global_store_memory_ids: &BTreeSet<String>,
) -> Vec<crate::core::global_store::LaneConflict> {
    if candidates.is_empty() || global_store_memory_ids.is_empty() {
        return Vec::new();
    }
    let saw_workspace = candidates
        .iter()
        .any(|candidate| !global_store_memory_ids.contains(&candidate.memory_id.to_string()));
    let saw_global = candidates
        .iter()
        .any(|candidate| global_store_memory_ids.contains(&candidate.memory_id.to_string()));
    if !saw_workspace || !saw_global {
        return Vec::new();
    }

    let lane_candidates = candidates
        .iter()
        .map(|candidate| {
            let id = candidate.memory_id.to_string();
            crate::core::global_store::LaneCandidate {
                lane: if global_store_memory_ids.contains(&id) {
                    crate::core::global_store::MemoryLane::Global
                } else {
                    crate::core::global_store::MemoryLane::Workspace
                },
                conflict_key: global_lane_conflict_key(candidate),
                content_hash: global_lane_content_hash(&candidate.content),
                id,
            }
        })
        .collect::<Vec<_>>();
    crate::core::global_store::surface_lane_conflicts(&lane_candidates)
}

fn global_lane_conflict_key(candidate: &PackCandidate) -> String {
    if let Some(token) = first_global_lane_subject_token(&candidate.content) {
        return format!("{}:{token}", candidate.section.as_str());
    }
    candidate
        .diversity_key
        .clone()
        .unwrap_or_else(|| format!("{}:{}", candidate.section.as_str(), candidate.memory_id))
}

fn first_global_lane_subject_token(content: &str) -> Option<String> {
    content
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .map(str::trim)
        .filter(|token| token.len() >= 3)
        .map(str::to_ascii_lowercase)
        .find(|token| !global_lane_subject_stopword(token))
}

fn global_lane_subject_stopword(token: &str) -> bool {
    matches!(
        token,
        "about"
            | "after"
            | "again"
            | "agent"
            | "always"
            | "before"
            | "current"
            | "global"
            | "memory"
            | "must"
            | "never"
            | "policy"
            | "project"
            | "repo"
            | "rule"
            | "shared"
            | "should"
            | "that"
            | "this"
            | "when"
            | "with"
            | "without"
            | "workspace"
    )
}

fn global_lane_content_hash(content: &str) -> String {
    let normalized = content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    blake3::hash(normalized.as_bytes()).to_hex().to_string()
}

fn annotate_global_lane_conflicts(
    candidates: &mut [PackCandidate],
    conflicts: &[crate::core::global_store::LaneConflict],
) {
    if conflicts.is_empty() {
        return;
    }
    let mut by_memory_id: BTreeMap<String, Vec<&crate::core::global_store::LaneConflict>> =
        BTreeMap::new();
    for conflict in conflicts {
        by_memory_id
            .entry(conflict.workspace_id.clone())
            .or_default()
            .push(conflict);
        by_memory_id
            .entry(conflict.global_id.clone())
            .or_default()
            .push(conflict);
    }
    for candidate in candidates {
        let memory_id = candidate.memory_id.to_string();
        let Some(conflicts) = by_memory_id.get(&memory_id) else {
            continue;
        };
        let markers = conflicts
            .iter()
            .map(|conflict| {
                format!(
                    "key={} kind={} workspaceId={} globalId={} bothSurfaced={} workspaceOverrides={}",
                    conflict.conflict_key,
                    conflict.kind.as_str(),
                    conflict.workspace_id,
                    conflict.global_id,
                    conflict.both_surfaced,
                    conflict.workspace_overrides,
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        candidate.why = format!("{} globalLane={markers}.", candidate.why);
    }
}

fn push_global_lane_conflict_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    conflicts: &[crate::core::global_store::LaneConflict],
) {
    let contradiction_keys = conflicts
        .iter()
        .filter(|conflict| {
            matches!(
                conflict.kind,
                crate::core::global_store::LaneConflictKind::Contradiction
            )
        })
        .map(|conflict| conflict.conflict_key.clone())
        .collect::<BTreeSet<_>>();
    if contradiction_keys.is_empty() {
        return;
    }
    let keys = contradiction_keys
        .iter()
        .take(5)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let subject_suffix = if contradiction_keys.len() == 1 {
        ""
    } else {
        "s"
    };
    push_degradation(
        degraded,
        "global_lane_conflict_deferred",
        ContextResponseSeverity::Info,
        format!(
            "Global/workspace lane contradiction detected for {} subject{subject_suffix} ({keys}); both sides remain in the pack candidate pool with globalLane markers.",
            contradiction_keys.len(),
        ),
        Some(
            "Review the conflicting workspace/global memories and tombstone or revise the stale lane row."
                .to_string(),
        ),
    );
}

const TEAM_LANE_CONFLICT_DEFERRED_CODE: &str = "team_lane_conflict_deferred";
const TEAM_LANE_CONFLICT_UNASSESSED_CODE: &str = "team_lane_conflict_unassessed";
const TEAM_LANE_CORROBORATION_DEMOTE: f32 = 0.85;
const TEAM_PEER_CONFLICT_OBSERVED_AT: &str = "1970-01-01T00:00:00Z";

fn apply_team_lane_pack_policy(
    candidates: &mut [PackCandidate],
    global_store_memory_ids: &BTreeSet<String>,
    degraded: &mut Vec<ContextResponseDegradation>,
) {
    if candidates.len() < 2 {
        return;
    }
    let lane_candidates = team_lane_candidates(candidates, global_store_memory_ids);
    if !lane_candidates
        .iter()
        .any(|candidate| candidate.lane == crate::core::global_store::MemoryLane::Team)
    {
        return;
    }

    let conflicts = crate::core::global_store::surface_precedence_conflicts(&lane_candidates);
    annotate_precedence_conflicts(candidates, &conflicts);
    isolate_contradiction_diversity(candidates, &conflicts);
    demote_less_specific_corroborations(candidates, &conflicts);

    let unassessed = apply_team_peer_conflict_detector(candidates, &lane_candidates);
    push_team_lane_conflict_degradation(degraded, &conflicts);
    if unassessed > 0 {
        let suffix = if unassessed == 1 { "" } else { "s" };
        push_degradation(
            degraded,
            TEAM_LANE_CONFLICT_UNASSESSED_CODE,
            ContextResponseSeverity::Info,
            format!(
                "Team-lane peer conflict detector left {unassessed} memory{suffix} unassessed because the body is missing or sealed."
            ),
            Some(
                "Fetch or reveal the team body before treating absence of a conflict as agreement."
                    .to_string(),
            ),
        );
    }
}

fn team_lane_candidates(
    candidates: &[PackCandidate],
    global_store_memory_ids: &BTreeSet<String>,
) -> Vec<crate::core::global_store::LaneCandidate> {
    candidates
        .iter()
        .map(|candidate| crate::core::global_store::LaneCandidate {
            lane: pack_candidate_memory_lane(candidate, global_store_memory_ids),
            conflict_key: global_lane_conflict_key(candidate),
            content_hash: global_lane_content_hash(&candidate.content),
            id: candidate.memory_id.to_string(),
        })
        .collect()
}

fn pack_candidate_memory_lane(
    candidate: &PackCandidate,
    global_store_memory_ids: &BTreeSet<String>,
) -> crate::core::global_store::MemoryLane {
    let id = candidate.memory_id.to_string();
    if global_store_memory_ids.contains(&id) {
        crate::core::global_store::MemoryLane::Global
    } else if candidate.trust.class == TrustClass::PeerHumanAttested {
        crate::core::global_store::MemoryLane::Team
    } else {
        crate::core::global_store::MemoryLane::Workspace
    }
}

fn annotate_precedence_conflicts(
    candidates: &mut [PackCandidate],
    conflicts: &[crate::core::global_store::PrecedenceConflict],
) {
    if conflicts.is_empty() {
        return;
    }
    let mut by_memory_id: BTreeMap<String, Vec<&crate::core::global_store::PrecedenceConflict>> =
        BTreeMap::new();
    for conflict in conflicts {
        by_memory_id
            .entry(conflict.more_specific_id.clone())
            .or_default()
            .push(conflict);
        by_memory_id
            .entry(conflict.less_specific_id.clone())
            .or_default()
            .push(conflict);
    }
    for candidate in candidates {
        let memory_id = candidate.memory_id.to_string();
        let Some(conflicts) = by_memory_id.get(&memory_id) else {
            continue;
        };
        let markers = conflicts
            .iter()
            .map(|conflict| {
                format!(
                    "key={} kind={} moreSpecificLane={} moreSpecificId={} lessSpecificLane={} lessSpecificId={} bothSurfaced={} moreSpecificOverrides={}",
                    conflict.conflict_key,
                    conflict.kind.as_str(),
                    conflict.more_specific_lane.as_str(),
                    conflict.more_specific_id,
                    conflict.less_specific_lane.as_str(),
                    conflict.less_specific_id,
                    conflict.both_surfaced,
                    conflict.more_specific_overrides,
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        candidate.why = format!("{} teamLane={markers}.", candidate.why);
    }
}

fn isolate_contradiction_diversity(
    candidates: &mut [PackCandidate],
    conflicts: &[crate::core::global_store::PrecedenceConflict],
) {
    let contradiction_ids = conflicts
        .iter()
        .filter(|conflict| {
            matches!(
                conflict.kind,
                crate::core::global_store::LaneConflictKind::Contradiction
            )
        })
        .flat_map(|conflict| {
            [
                conflict.more_specific_id.as_str(),
                conflict.less_specific_id.as_str(),
            ]
        })
        .collect::<BTreeSet<_>>();
    if contradiction_ids.is_empty() {
        return;
    }
    for candidate in candidates {
        let memory_id = candidate.memory_id.to_string();
        if contradiction_ids.contains(memory_id.as_str()) {
            candidate.diversity_key = Some(format!("lane-conflict:{memory_id}"));
        }
    }
}

fn demote_less_specific_corroborations(
    candidates: &mut [PackCandidate],
    conflicts: &[crate::core::global_store::PrecedenceConflict],
) {
    let demote_ids = conflicts
        .iter()
        .filter(|conflict| conflict.more_specific_overrides)
        .map(|conflict| conflict.less_specific_id.as_str())
        .collect::<BTreeSet<_>>();
    if demote_ids.is_empty() {
        return;
    }
    for candidate in candidates {
        if !demote_ids.contains(candidate.memory_id.to_string().as_str()) {
            continue;
        }
        let demoted = candidate.relevance.into_inner() * TEAM_LANE_CORROBORATION_DEMOTE;
        if let Ok(score) = UnitScore::parse(demoted) {
            candidate.relevance = score;
        }
    }
}

fn apply_team_peer_conflict_detector(
    candidates: &mut [PackCandidate],
    lane_candidates: &[crate::core::global_store::LaneCandidate],
) -> usize {
    let mut unassessed = 0_usize;
    let mut facts = Vec::new();
    for candidate in candidates.iter() {
        if !pack_candidate_body_assessable(candidate) {
            if matches!(
                pack_candidate_lane_from_id(&candidate.memory_id.to_string(), lane_candidates),
                Some(crate::core::global_store::MemoryLane::Team)
            ) {
                unassessed = unassessed.saturating_add(1);
            }
            continue;
        }
        let memory_id = candidate.memory_id.to_string();
        facts.push(TeamPeerConflictFact {
            memory_id: memory_id.clone(),
            memory_hash: crate::core::memory::peer_conflict_hash("memory", &memory_id),
            content_hash: crate::core::memory::peer_conflict_content_hash(&candidate.content),
            content: candidate.content.clone(),
            simhash: crate::search::simhash::simhash_128(&candidate.content),
            trust_class: candidate.trust.class.as_str().to_owned(),
            lane: pack_candidate_lane_from_id(&memory_id, lane_candidates)
                .unwrap_or(crate::core::global_store::MemoryLane::Workspace),
        });
    }

    let workspace_facts = facts
        .iter()
        .filter(|fact| fact.lane == crate::core::global_store::MemoryLane::Workspace)
        .collect::<Vec<_>>();
    let team_facts = facts
        .iter()
        .filter(|fact| fact.lane == crate::core::global_store::MemoryLane::Team)
        .collect::<Vec<_>>();
    if workspace_facts.is_empty() || team_facts.is_empty() {
        return unassessed;
    }

    let workspace_hash = crate::core::memory::peer_conflict_hash("workspace", "pack");
    let options = crate::core::memory::PeerConflictDetectionOptions::new(
        &workspace_hash,
        TEAM_PEER_CONFLICT_OBSERVED_AT,
    );
    let mut events_by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut contradiction_ids = BTreeSet::new();
    for primary in &workspace_facts {
        let primary_view = crate::core::memory::PeerConflictMemory::new(
            &primary.memory_hash,
            &primary.content_hash,
            &primary.content,
            primary.simhash,
            &primary.trust_class,
        );
        let peer_views = team_facts
            .iter()
            .map(|peer| {
                crate::core::memory::PeerConflictMemory::new(
                    &peer.memory_hash,
                    &peer.content_hash,
                    &peer.content,
                    peer.simhash,
                    &peer.trust_class,
                )
            })
            .collect::<Vec<_>>();
        for event in
            crate::core::memory::detect_peer_memory_conflicts(&primary_view, &peer_views, &options)
        {
            let marker = format!(
                "kind={} verdict={} policy={}",
                event.kind, event.detector_verdict, event.rendering_policy
            );
            events_by_id
                .entry(primary.memory_id.clone())
                .or_default()
                .push(marker.clone());
            if event.detector_verdict == "contradiction" {
                contradiction_ids.insert(primary.memory_id.clone());
            }
            for peer in &team_facts {
                if event
                    .peer_memory_hashes
                    .iter()
                    .any(|hash| hash == &peer.memory_hash)
                {
                    events_by_id
                        .entry(peer.memory_id.clone())
                        .or_default()
                        .push(marker.clone());
                    if event.detector_verdict == "contradiction" {
                        contradiction_ids.insert(peer.memory_id.clone());
                    }
                }
            }
        }
    }

    for candidate in candidates.iter_mut() {
        let memory_id = candidate.memory_id.to_string();
        if let Some(markers) = events_by_id.get(&memory_id) {
            let joined = markers.join("; ");
            candidate.why = format!("{} peerConflict={joined}.", candidate.why);
        }
        if contradiction_ids.contains(&memory_id) {
            candidate.diversity_key = Some(format!("lane-conflict:{memory_id}"));
        }
    }
    unassessed
}

fn pack_candidate_lane_from_id(
    memory_id: &str,
    lane_candidates: &[crate::core::global_store::LaneCandidate],
) -> Option<crate::core::global_store::MemoryLane> {
    lane_candidates
        .iter()
        .find(|candidate| candidate.id == memory_id)
        .map(|candidate| candidate.lane)
}

fn pack_candidate_body_assessable(candidate: &PackCandidate) -> bool {
    let content = candidate.content.trim();
    !content.is_empty()
        && content != crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT
        && !content.eq_ignore_ascii_case("[metadata-only]")
        && !content.starts_with("[body unavailable]")
}

fn push_team_lane_conflict_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    conflicts: &[crate::core::global_store::PrecedenceConflict],
) {
    let contradiction_keys = conflicts
        .iter()
        .filter(|conflict| {
            matches!(
                conflict.kind,
                crate::core::global_store::LaneConflictKind::Contradiction
            )
        })
        .map(|conflict| conflict.conflict_key.clone())
        .collect::<BTreeSet<_>>();
    if contradiction_keys.is_empty() {
        return;
    }
    let keys = contradiction_keys
        .iter()
        .take(5)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let subject_suffix = if contradiction_keys.len() == 1 {
        ""
    } else {
        "s"
    };
    push_degradation(
        degraded,
        TEAM_LANE_CONFLICT_DEFERRED_CODE,
        ContextResponseSeverity::Info,
        format!(
            "Team/workspace/global lane contradiction detected for {} subject{subject_suffix} ({keys}); both sides remain in the pack candidate pool with teamLane markers and are not resolved by rank.",
            contradiction_keys.len(),
        ),
        Some(
            "Review the conflicting local and teammate memories and tombstone or revise the stale lane row."
                .to_string(),
        ),
    );
}

struct TeamPeerConflictFact {
    memory_id: String,
    memory_hash: String,
    content_hash: String,
    content: String,
    simhash: crate::search::simhash::SimHash128,
    trust_class: String,
    lane: crate::core::global_store::MemoryLane,
}

#[derive(Clone, Debug, PartialEq)]
struct AppliedAgentProfileBias {
    memory_id: String,
    bias: f64,
    counts: AgentContextProfileCounts,
    last_seen_at: String,
}

fn apply_agent_context_profile_bias(
    connection: &DbConnection,
    workspace_path: &Path,
    candidates: &mut [PackCandidate],
) -> Option<serde_json::Value> {
    let agent_name = crate::core::memory_scope::current_agent_name()?;
    let workspace_id =
        resolve_context_profile_workspace_id(connection, workspace_path, candidates)?;
    let profiles = connection
        .list_agent_context_profiles_for_pack(&workspace_id, &agent_name)
        .ok()?;
    if profiles.is_empty() {
        return None;
    }

    let summary =
        summarize_agent_context_profiles(&agent_name, &workspace_id, profiles, candidates);
    Some(summary.into_json())
}

fn resolve_context_profile_workspace_id(
    connection: &DbConnection,
    workspace_path: &Path,
    candidates: &[PackCandidate],
) -> Option<String> {
    let requested = crate::core::curate::stable_workspace_id(workspace_path);
    if let Ok(Some(workspace)) = crate::core::workspace::select_existing_workspace_row(
        connection,
        &requested,
        &[workspace_path],
    ) {
        return Some(workspace.id);
    }

    candidates.iter().find_map(|candidate| {
        connection
            .get_memory(&candidate.memory_id.to_string())
            .ok()
            .flatten()
            .map(|memory| memory.workspace_id)
    })
}

#[derive(Clone, Debug, PartialEq)]
struct AgentContextProfileSummary {
    agent_name: String,
    workspace_id: String,
    counts: AgentContextProfileCounts,
    bias_magnitude: f64,
    memory_bias_applied: u32,
    cold_start: bool,
    top_biases: Vec<AppliedAgentProfileBias>,
}

impl AgentContextProfileSummary {
    fn into_json(self) -> serde_json::Value {
        let agent_name_hash = agent_context_profile_agent_hash(&self.agent_name);
        let top_biases = self
            .top_biases
            .iter()
            .map(|bias| {
                serde_json::json!({
                    "memoryId": bias.memory_id,
                    "bias": score_json_f64(bias.bias),
                    "helpfulCount": bias.counts.helpful_count,
                    "harmfulCount": bias.counts.harmful_count,
                    "ignoredCount": bias.counts.ignored_count,
                    "lastSeenAt": bias.last_seen_at,
                })
            })
            .collect::<Vec<_>>();

        serde_json::json!({
            "schema": AGENT_CONTEXT_PROFILE_SCHEMA_V1,
            "agentName": self.agent_name,
            "agentNameHash": agent_name_hash.clone(),
            "workspaceId": self.workspace_id,
            "observedOutcomes": self.counts.observed_outcomes(),
            "helpfulCount": self.counts.helpful_count,
            "harmfulCount": self.counts.harmful_count,
            "ignoredCount": self.counts.ignored_count,
            "biasMagnitude": score_json_f64(self.bias_magnitude),
            "maxBiasMagnitude": AGENT_PROFILE_BIAS_CAP,
            "memoryBiasApplied": self.memory_bias_applied,
            "coldStart": self.cold_start,
            "coldStartThreshold": AGENT_PROFILE_COLD_START_OUTCOMES,
            "halfLifeDays": serde_json::Value::Null,
            "determinismKey": {
                "workspaceGeneration": 0,
                "profileGeneration": self.counts.observed_outcomes(),
                "agentNameHash": agent_name_hash,
                "basePackHash": serde_json::Value::Null,
            },
            "topBiases": top_biases,
            "degraded": [],
        })
    }
}

fn summarize_agent_context_profiles(
    agent_name: &str,
    workspace_id: &str,
    profiles: Vec<StoredAgentContextProfileForPack>,
    candidates: &mut [PackCandidate],
) -> AgentContextProfileSummary {
    let mut counts = AgentContextProfileCounts::default();
    let mut by_memory = HashMap::with_capacity(profiles.len());
    for profile in profiles {
        counts = AgentContextProfileCounts::new(
            counts
                .helpful_count
                .saturating_add(profile.counts.helpful_count),
            counts
                .harmful_count
                .saturating_add(profile.counts.harmful_count),
            counts
                .ignored_count
                .saturating_add(profile.counts.ignored_count),
        );
        by_memory.insert(profile.memory_id.clone(), profile);
    }

    let mut top_biases = Vec::new();
    let mut memory_bias_applied = 0_u32;
    let mut bias_magnitude = 0.0_f64;
    for candidate in candidates {
        let memory_id = candidate.memory_id.to_string();
        let Some(profile) = by_memory.get(&memory_id) else {
            continue;
        };
        let bias = profile.counts.bias();
        if bias.cold_start || bias.weight == 0.0 {
            continue;
        }

        let base_relevance = candidate.relevance.into_inner();
        let adjusted_relevance = if bias.weight.is_nan() {
            base_relevance
        } else {
            (f64::from(base_relevance) + bias.weight).clamp(0.0, 1.0) as f32
        };
        if let Ok(relevance) = UnitScore::parse(adjusted_relevance) {
            candidate.relevance = relevance;
            memory_bias_applied = memory_bias_applied.saturating_add(1);
            bias_magnitude = bias_magnitude.max(bias.weight.abs());
            top_biases.push(AppliedAgentProfileBias {
                memory_id,
                bias: bias.weight,
                counts: profile.counts,
                last_seen_at: profile.last_seen_at.clone(),
            });
        }
    }

    top_biases.sort_by(|left, right| {
        right
            .bias
            .abs()
            .total_cmp(&left.bias.abs())
            .then_with(|| left.memory_id.cmp(&right.memory_id))
    });
    top_biases.truncate(8);

    AgentContextProfileSummary {
        agent_name: agent_name.to_owned(),
        workspace_id: workspace_id.to_owned(),
        counts,
        bias_magnitude,
        memory_bias_applied,
        cold_start: memory_bias_applied == 0,
        top_biases,
    }
}

fn set_agent_profile_base_pack_hash(profile: &mut serde_json::Value, pack_hash: Option<&str>) {
    if let Some(determinism_key) = profile
        .get_mut("determinismKey")
        .and_then(serde_json::Value::as_object_mut)
    {
        determinism_key.insert(
            "basePackHash".to_owned(),
            pack_hash.map_or(serde_json::Value::Null, |hash| {
                serde_json::Value::String(hash.to_owned())
            }),
        );
    }
}

fn agent_context_profile_agent_hash(agent_name: &str) -> String {
    let digest = blake3::hash(agent_name.as_bytes()).to_hex().to_string();
    format!("blake3:{}", &digest[..12])
}

fn score_json_f64(value: f64) -> serde_json::Value {
    if value.is_finite() {
        serde_json::json!((value * 1000.0).round() / 1000.0)
    } else {
        serde_json::Value::Null
    }
}

fn compare_optional_f32_desc(left: Option<f32>, right: Option<f32>) -> std::cmp::Ordering {
    match (left, right) {
        (Some(left), Some(right)) => right.total_cmp(&left),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

#[cfg(test)]
fn persist_pack_record(
    connection: &DbConnection,
    workspace_path: &Path,
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
) -> Result<(), String> {
    let mut subspans = PackPersistenceSubspans::default();
    persist_pack_record_measured(
        connection,
        workspace_path,
        request,
        draft,
        degraded,
        &BTreeSet::new(),
        None,
        None,
        &mut subspans,
    )
    .map(|_| ())
}

fn persist_pack_record_measured(
    connection: &DbConnection,
    workspace_path: &Path,
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    global_store_memory_ids: &BTreeSet<String>,
    task_lens: Option<&ContextTaskLens>,
    baseline: Option<&PackBaselineWrite>,
    subspans: &mut PackPersistenceSubspans,
) -> Result<String, String> {
    persist_pack_record_with_pack_id(
        connection,
        workspace_path,
        request,
        draft,
        degraded,
        global_store_memory_ids,
        task_lens,
        baseline,
        PackId::now(),
        subspans,
    )
}

#[allow(dead_code, reason = "N4.3 staged token-threaded pack ID helper")]
fn persist_pack_record_seeded(
    connection: &DbConnection,
    workspace_path: &Path,
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    determinism: &Deterministic<Seed>,
) -> Result<String, String> {
    let mut subspans = PackPersistenceSubspans::default();
    persist_pack_record_seeded_measured(
        connection,
        workspace_path,
        request,
        draft,
        degraded,
        &BTreeSet::new(),
        determinism,
        None,
        None,
        &mut subspans,
    )
}

fn persist_pack_record_seeded_measured(
    connection: &DbConnection,
    workspace_path: &Path,
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    global_store_memory_ids: &BTreeSet<String>,
    determinism: &Deterministic<Seed>,
    task_lens: Option<&ContextTaskLens>,
    baseline: Option<&PackBaselineWrite>,
    subspans: &mut PackPersistenceSubspans,
) -> Result<String, String> {
    let mut pack_id_token = determinism.shared_child("ulid.pack");
    persist_pack_record_with_pack_id(
        connection,
        workspace_path,
        request,
        draft,
        degraded,
        global_store_memory_ids,
        task_lens,
        baseline,
        PackId::now_seeded(&mut pack_id_token),
        subspans,
    )
}

const GLOBAL_ITEMS_NOT_PERSISTED_CODE: &str = "context_pack_global_items_not_persisted";

/// GH #57: user-global memories (ADR 0083) live in a separate database, so a
/// persisted pack's workspace ledger cannot reference them. Say so instead of
/// letting `ee outcome --pack <hash> --item <n>` fail later for those ranks
/// without an explanation.
fn push_global_items_not_persisted_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    draft: &crate::pack::PackDraft,
    global_store_memory_ids: &BTreeSet<String>,
) {
    if global_store_memory_ids.is_empty() {
        return;
    }
    let global_ranks = draft
        .items
        .iter()
        .filter(|item| global_store_memory_ids.contains(&item.memory_id.to_string()))
        .map(|item| item.rank.to_string())
        .collect::<Vec<_>>();
    let global_omissions = draft
        .omitted
        .iter()
        .filter(|omission| global_store_memory_ids.contains(&omission.memory_id.to_string()))
        .count();
    if global_ranks.is_empty() && global_omissions == 0 {
        return;
    }
    let selected = if global_ranks.is_empty() {
        "no selected items".to_owned()
    } else {
        format!(
            "selected item rank{} {}",
            if global_ranks.len() == 1 { "" } else { "s" },
            global_ranks.join(", ")
        )
    };
    push_degradation(
        degraded,
        GLOBAL_ITEMS_NOT_PERSISTED_CODE,
        ContextResponseSeverity::Low,
        format!(
            "Pack persisted without its user-global memories ({selected}; {global_omissions} omission{}): they live in the user-global store, not this workspace's database, so this workspace's pack ledger does not record them.",
            if global_omissions == 1 { "" } else { "s" }
        ),
        Some(
            "Grade this workspace's own items with `ee outcome --pack <hash> --item <n>`; the global ranks listed here are not addressable that way. Set `memory.include_global = false` to keep the global lane out of packs."
                .to_owned(),
        ),
    );
}

const CROSS_SHARD_ITEMS_NOT_PERSISTED_CODE: &str = "context_pack_cross_shard_items_not_persisted";

/// bd-zmctx: a memory a cross-shard read selected from a peer workspace lives
/// in that workspace's shard, so this workspace's pack ledger cannot reference
/// it. The pack keeps the item; the ledger records the rest, and the response
/// names each excluded memory and the workspace it came from, instead of the
/// whole write failing as "pack references a missing memory".
fn push_cross_shard_items_not_persisted_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    draft: &crate::pack::PackDraft,
    cross_shard_memory_ids: &BTreeSet<String>,
) {
    if cross_shard_memory_ids.is_empty() {
        return;
    }
    let selected = draft
        .items
        .iter()
        .filter(|item| cross_shard_memory_ids.contains(&item.memory_id.to_string()))
        .map(|item| {
            let origin = item
                .origin
                .as_ref()
                .map_or("unknown", |origin| origin.workspace_id.as_str());
            format!("rank {} {} from {origin}", item.rank, item.memory_id)
        })
        .collect::<Vec<_>>();
    let omissions = draft
        .omitted
        .iter()
        .filter(|omission| cross_shard_memory_ids.contains(&omission.memory_id.to_string()))
        .count();
    if selected.is_empty() && omissions == 0 {
        return;
    }
    let selected = if selected.is_empty() {
        "no selected items".to_owned()
    } else {
        selected.join("; ")
    };
    push_degradation(
        degraded,
        CROSS_SHARD_ITEMS_NOT_PERSISTED_CODE,
        ContextResponseSeverity::Low,
        format!(
            "Pack persisted without its cross-shard memories ({selected}; {omissions} omission{}): they live in another workspace's shard, so this workspace's pack ledger does not record them.",
            if omissions == 1 { "" } else { "s" }
        ),
        Some(
            "Grade this workspace's own items with `ee outcome --pack <hash> --item <n>`; record outcomes for a cross-shard memory from its origin workspace."
                .to_owned(),
        ),
    );
}

/// Persist the pack record, items, omissions and replay ledger.
///
/// `global_store_memory_ids` names memories read from the separate
/// user-global store (ADR 0083). They have no row in this workspace's
/// `memories` table, so `pack_items` / `pack_omissions` (foreign keys to
/// `memories`) cannot reference them; they are left out of the workspace
/// ledger while every workspace item keeps its rank, so the pack still
/// persists and `ee outcome --pack <hash> --item <n>` resolves the
/// workspace's own items (GH #57). The response reports the exclusion via
/// `context_pack_global_items_not_persisted`. Peer-shard memories selected by
/// cross-shard read are excluded the same way (bd-zmctx) and reported via
/// `context_pack_cross_shard_items_not_persisted`.
fn persist_pack_record_with_pack_id(
    connection: &DbConnection,
    workspace_path: &Path,
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    global_store_memory_ids: &BTreeSet<String>,
    task_lens: Option<&ContextTaskLens>,
    baseline: Option<&PackBaselineWrite>,
    pack_id: PackId,
    subspans: &mut PackPersistenceSubspans,
) -> Result<String, String> {
    let is_workspace_memory =
        |memory_id: &MemoryId| !global_store_memory_ids.contains(&memory_id.to_string());
    let ledger_items = draft
        .items
        .iter()
        .filter(|item| is_workspace_memory(&item.memory_id))
        .collect::<Vec<_>>();
    let ledger_omissions = draft
        .omitted
        .iter()
        .filter(|omission| is_workspace_memory(&omission.memory_id))
        .collect::<Vec<_>>();
    let excluded_item_tokens = draft
        .items
        .iter()
        .filter(|item| !is_workspace_memory(&item.memory_id))
        .map(|item| item.estimated_tokens)
        .fold(0_u32, u32::saturating_add);
    subspans.attempted = true;
    subspans.item_count = ledger_items
        .len()
        .saturating_add(draft.rule_items.len())
        .saturating_add(draft.evidence_items.len());
    subspans.omission_count = ledger_omissions.len();

    // Bead bd-17c65.1.9 (A9). Pre-overhaul this surface emitted
    // `context_pack_persist_failed: workspace not found` on every call
    // because the lookup used the raw path. `ee init` / `ee remember`
    // canonicalize before registering, so on macOS `/tmp/...` queries
    // miss the registered `/private/tmp/...` row. Try the raw form
    // first (for tests / pre-registered raw paths), then the canonical
    // (symlink-resolved) form. Matches the pattern in G1's
    // resolve_workspace_id_with_fallback.
    let workspace_lookup_start = Instant::now();
    let requested = crate::core::curate::stable_workspace_id(workspace_path);
    let workspace = crate::core::workspace::select_existing_workspace_row(
        connection,
        &requested,
        &[workspace_path],
    )
    .map_err(|error| format!("workspace lookup failed: {}", error.message()))?
    .ok_or_else(|| "workspace not found".to_string())?;
    subspans.workspace_lookup = workspace_lookup_start.elapsed();

    let pack_hash_start = Instant::now();
    let pack_hash = draft
        .hash
        .clone()
        .unwrap_or_else(|| compute_pack_hash(request, draft, degraded));
    subspans.pack_hash = pack_hash_start.elapsed();

    let degraded_serialization_start = Instant::now();
    let degraded_json = if degraded.is_empty() {
        None
    } else {
        serde_json::to_string(
            &degraded
                .iter()
                .map(|d| {
                    serde_json::json!({
                        "code": d.code,
                        "severity": d.severity.as_str(),
                        "message": d.message,
                        "repair": d.repair,
                    })
                })
                .collect::<Vec<_>>(),
        )
        .ok()
    };
    subspans.degraded_serialization = degraded_serialization_start.elapsed();

    let input = CreatePackRecordInput {
        task_paths: request.task_paths.clone(),
        workspace_id: workspace.id.clone(),
        query: request.query.clone(),
        profile: request.profile.as_str().to_string(),
        max_tokens: request.budget.max_tokens(),
        used_tokens: draft.used_tokens.saturating_sub(excluded_item_tokens),
        item_count: u32::try_from(
            ledger_items
                .len()
                .saturating_add(draft.rule_items.len())
                .saturating_add(draft.evidence_items.len()),
        )
        .unwrap_or(u32::MAX),
        omitted_count: u32::try_from(ledger_omissions.len()).unwrap_or(u32::MAX),
        pack_hash,
        degraded_json,
        created_by: Some("ee context".to_string()),
    };

    let item_input_start = Instant::now();
    let items: Vec<CreatePackItemInput> = ledger_items
        .iter()
        .map(|item| CreatePackItemInput {
            pack_id: pack_id.to_string(),
            memory_id: item.memory_id.to_string(),
            rank: item.rank,
            section: item.section.as_str().to_string(),
            estimated_tokens: item.estimated_tokens,
            relevance: item.relevance.into_inner(),
            utility: item.utility.into_inner(),
            combined_score: item.score_breakdown.map(|score| score.combined_score),
            attempt_family_multiplicity: item
                .attempt_family_multiplicity
                .as_ref()
                .map(pack_attempt_family_multiplicity_json),
            why: item.why.clone(),
            diversity_key: item.diversity_key.clone(),
            provenance_json: pack_item_provenance_json(&item.provenance),
            trust_class: item.trust.class.as_str().to_string(),
            trust_subclass: item.trust.subclass.clone(),
        })
        .collect();
    let evidence_items: Vec<CreatePackEvidenceItemInput> = draft
        .evidence_items
        .iter()
        .map(|item| CreatePackEvidenceItemInput {
            pack_id: pack_id.to_string(),
            evidence_id: item.evidence_id.clone(),
            entity_revision: item.entity_revision.clone(),
            rank: item.rank,
            section: item.section.as_str().to_owned(),
            estimated_tokens: item.estimated_tokens,
            relevance: item.relevance.into_inner(),
            utility: item.utility.into_inner(),
            why: item.why.clone(),
            provenance_json: pack_item_provenance_json(&item.provenance),
            trust_class: item.trust.class.as_str().to_owned(),
            trust_subclass: item.trust.subclass.clone(),
        })
        .collect();
    let rule_items: Vec<crate::db::CreatePackRuleItemInput> = draft
        .rule_items
        .iter()
        .map(|item| crate::db::CreatePackRuleItemInput {
            pack_id: pack_id.to_string(),
            rule_id: item.rule_id.clone(),
            entity_revision: item.entity_revision.clone(),
            rank: item.rank,
            section: item.section.as_str().to_owned(),
            estimated_tokens: item.estimated_tokens,
            relevance: item.relevance.into_inner(),
            utility: item.utility.into_inner(),
            why: item.why.clone(),
            provenance_json: pack_item_provenance_json(&item.provenance),
            trust_class: item.trust.class.as_str().to_owned(),
            trust_subclass: item.trust.subclass.clone(),
        })
        .collect();
    subspans.item_input_build = item_input_start.elapsed();

    let omission_input_start = Instant::now();
    let omissions: Vec<CreatePackOmissionInput> = ledger_omissions
        .iter()
        .map(|omission| CreatePackOmissionInput {
            pack_id: pack_id.to_string(),
            memory_id: omission.memory_id.to_string(),
            estimated_tokens: omission.estimated_tokens,
            reason: omission.reason.as_str().to_string(),
            attempt_family_multiplicity: omission
                .attempt_family_multiplicity
                .as_ref()
                .map(pack_attempt_family_multiplicity_json),
        })
        .collect();
    subspans.omission_input_build = omission_input_start.elapsed();

    let db_task_lens = task_lens.map(|task_lens| CreatePackTaskLensInput {
        id: task_lens.id.clone(),
        version: task_lens.version,
        lens_hash: task_lens.lens_hash.clone(),
    });
    let db_context_profile =
        request
            .named_profile()
            .map(|profile| crate::db::CreatePackContextProfileInput {
                name: profile.name.clone(),
                origin_kind: profile.origin.kind.as_str().to_owned(),
                origin_source: profile.origin.source.clone(),
                policy_digest: profile.policy_digest.clone(),
            });

    connection
        .insert_pack_record_with_native_items_and_profile(
            &pack_id.to_string(),
            &input,
            &items,
            &rule_items,
            &evidence_items,
            &omissions,
            db_task_lens.as_ref(),
            db_context_profile.as_ref(),
        )
        .map(|timings| subspans.apply_insert_timings(&timings))
        .map_err(|e| format!("insert failed: {e}"))?;

    // bd-7lvbg.6: record the per-agent `--since last` baseline. The pack
    // record above is the durable outcome; a ledger failure must not
    // unwind it, so this is warn-and-continue rather than an error path.
    if let Some(baseline) = baseline {
        let max_rows = context_workspace_config(workspace_path, "Pack baseline ledger")
            .ok()
            .flatten()
            .and_then(|config| config.pack.baseline_ledger_max_rows)
            .and_then(|rows| u32::try_from(rows).ok())
            .unwrap_or(DEFAULT_PACK_BASELINE_LEDGER_MAX_ROWS);
        if let Err(error) = connection.insert_pack_baseline(
            &CreatePackBaselineInput {
                workspace_id: workspace.id.clone(),
                agent_name: baseline.agent_name.clone(),
                task_key: baseline.task_key.clone(),
                pack_id: pack_id.to_string(),
                pack_hash: input.pack_hash.clone(),
            },
            max_rows,
            Some(baseline.agent_name.as_str()),
        ) {
            tracing::warn!(
                target: "ee::pack::baseline",
                pack_id = %pack_id,
                agent = %baseline.agent_name,
                %error,
                "pack baseline ledger write failed; --since last will not see this pack"
            );
        }
    }
    Ok(pack_id.to_string())
}

fn load_coordination_snapshot(
    options: &ContextPackOptions,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<PackCoordinationSnapshot> {
    let path = options.coordination_snapshot_path.as_ref()?;
    match read_coordination_snapshot_contents(path) {
        Ok(contents) => match PackCoordinationSnapshot::from_json_str(
            &contents,
            options.coordination_stale_after_ms,
        ) {
            Ok(snapshot) => {
                crate::obs::log_event(
                    crate::obs::TestEvent::new(
                        crate::obs::test_id_or("coordination_snapshot"),
                        crate::obs::EventKind::Note,
                    )
                    .with_field(
                        "kind",
                        serde_json::Value::String("coordination_snapshot".to_owned()),
                    )
                    .with_field(
                        "source_count",
                        serde_json::Value::Number(snapshot.summary.source_count.into()),
                    )
                    .with_field(
                        "active_conflict_count",
                        serde_json::Value::Number(snapshot.summary.active_conflict_count.into()),
                    ),
                );
                push_coordination_snapshot_degradations(degraded, &snapshot);
                Some(snapshot)
            }
            Err(message) => {
                push_degradation(
                    degraded,
                    "coordination_snapshot_unavailable",
                    ContextResponseSeverity::Low,
                    message,
                    Some("Regenerate the redacted coordination snapshot JSON.".to_owned()),
                );
                None
            }
        },
        Err(error) => {
            push_degradation(
                degraded,
                "coordination_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!(
                    "Coordination snapshot at {} could not be read: {error}",
                    path.display()
                ),
                Some("Check --coordination-snapshot path and permissions.".to_owned()),
            );
            None
        }
    }
}

fn read_coordination_snapshot_contents(path: &Path) -> Result<String, String> {
    if let Some(symlink_path) = first_existing_context_path_symlink_component(path)? {
        return Err(format!(
            "path traverses symbolic link '{}'",
            symlink_path.display()
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => return Err("path is not a regular file".to_string()),
        Err(error) => return Err(format!("failed to inspect path: {error}")),
    }
    read_context_file_to_string_no_follow(path).map_err(|error| error.to_string())
}

fn read_context_file_to_string_no_follow(path: &Path) -> io::Result<String> {
    let mut file = open_context_file_for_read_no_follow(path)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

fn open_context_file_for_read_no_follow(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    configure_context_file_read_options(&mut options);
    options.open(path)
}

#[cfg(all(unix, not(any(target_os = "espidf", target_os = "horizon"))))]
fn configure_context_file_read_options(options: &mut OpenOptions) {
    use std::os::unix::fs::OpenOptionsExt;

    options
        .custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32);
}

#[cfg(not(all(unix, not(any(target_os = "espidf", target_os = "horizon")))))]
fn configure_context_file_read_options(_options: &mut OpenOptions) {}

fn push_coordination_snapshot_degradations(
    degraded: &mut Vec<ContextResponseDegradation>,
    snapshot: &PackCoordinationSnapshot,
) {
    if snapshot.summary.stale_source_count > 0 {
        push_degradation(
            degraded,
            "coordination_source_stale",
            ContextResponseSeverity::Low,
            "Coordination snapshot contains stale sources.",
            Some(
                "Regenerate the redacted coordination snapshot before relying on coordination posture."
                    .to_owned(),
            ),
        );
    }
    if snapshot.summary.unavailable_source_count > 0 {
        push_degradation(
            degraded,
            "coordination_source_unavailable",
            ContextResponseSeverity::Medium,
            "Coordination snapshot contains unavailable sources.",
            Some("Provide fresh redacted coordination sources or rerun ee swarm brief.".to_owned()),
        );
    }
}

#[derive(Clone, Debug)]
struct ContextPackL2Context {
    cache: PackL2Cache,
    key: String,
    key_input: PackL2CacheKeyInput,
    session_exclusion_state_hash: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ContextPackL2SourceModeMetadata {
    requested: SearchSourceMode,
    applied: SearchSourceMode,
    strict: bool,
    fallback: bool,
}

impl ContextPackL2SourceModeMetadata {
    fn from_options(options: &ContextPackOptions) -> Self {
        Self {
            requested: options.source_mode,
            applied: options.source_mode,
            strict: options.strict_source_mode,
            fallback: false,
        }
    }

    fn from_search_report(report: &SearchReport) -> Self {
        Self {
            requested: report.source_mode_requested,
            applied: report.source_mode_applied,
            strict: report.strict_source_mode,
            fallback: report.source_mode_fallback,
        }
    }
}

struct ContextPackL2HitCacheMetadata<'a> {
    key: &'a str,
    byte_len: u64,
    compression: Option<&'a PackL2CompressionHit>,
    source_mode: ContextPackL2SourceModeMetadata,
}

fn context_pack_l2_path_is_definitely_absent(path: &Path) -> bool {
    matches!(
        fs::symlink_metadata(path),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
    )
}

fn context_pack_l2_bypass_reason(
    options: &ContextPackOptions,
    filters: &crate::models::QueryFilters,
) -> Option<&'static str> {
    if options.bead_id.is_some() {
        return Some("bead_context_requires_live_snapshot");
    }
    if read_env_bool(EnvVar::L2PackCacheDisable) == Some(true) {
        return Some("disabled_by_environment");
    }
    if context_validity_reference_time(options, filters).is_none() {
        return Some("implicit_validity_reference_time");
    }
    if options.output_options.include_pack_dna {
        return Some("pack_dna_requires_live_snapshot");
    }
    if options.coordination_snapshot_path.is_some() {
        return Some("coordination_snapshot");
    }
    if !options.task_paths.is_empty() {
        return Some("task_paths_require_live_admission");
    }
    if options.task_lens.is_some() {
        return Some("task_lens");
    }
    if options.require_fresh_sentinels {
        return Some("fresh_sentinel_filter");
    }
    if options.no_lod {
        return Some("lod_disabled");
    }
    if options.changed_symbols_from_git {
        return Some("git_derived_changed_symbols");
    }
    if options.baseline_write.is_some() {
        return Some("baseline_write");
    }
    // There is no immutable store UUID in the current schema. Explicit paths
    // can address divergent stores that intentionally share a workspace ID and
    // generation, so a canonical path alone is not sufficient authorization
    // to reuse cached content for them.
    if options.database_path.is_some()
        || env_var_is_set(EnvVar::DatabasePath)
        || env_var_is_set(EnvVar::IndexDir)
    {
        return Some("explicit_database_path");
    }
    if options.source_mode != SearchSourceMode::LexicalOnly {
        return Some("runtime_search_backend_state");
    }
    if crate::core::memory_scope::current_agent_name().is_some() {
        return Some("current_agent_identity");
    }
    if !cfg!(unix) {
        return Some("platform_file_identity_unavailable");
    }

    context_pack_l2_mutable_state_bypass_reason(options)
}

fn context_pack_l2_side_effect_bypass_reason(options: &ContextPackOptions) -> Option<&'static str> {
    if options.output_options.include_pack_dna {
        return Some("pack_dna_requires_live_snapshot");
    }
    // A cache hit returns before pack-record persistence, baseline ledger
    // writes, and the per-invocation audit. Until those side effects can be
    // replayed from a structured cache payload, write-bearing requests must
    // always assemble normally.
    if options.persist_pack {
        return Some("pack_persistence");
    }
    options.baseline_write.as_ref().map(|_| "baseline_write")
}

fn context_pack_l2_mutable_state_bypass_reason(
    options: &ContextPackOptions,
) -> Option<&'static str> {
    if options.output_options.include_pack_dna {
        return Some("pack_dna_requires_live_snapshot");
    }
    // These mutable files are consumed after the cache lookup. Absence is
    // rechecked on every request, so a newly-created file forces a fresh run;
    // any present, unreadable, or unsafe path bypasses replay entirely.
    let workspace_config_path = options.workspace_path.join(".ee").join("config.toml");
    if !context_pack_l2_path_is_definitely_absent(&workspace_config_path) {
        return Some("workspace_config_state");
    }
    if !context_pack_l2_path_is_definitely_absent(&focus_state_path(&options.workspace_path)) {
        return Some("focus_state");
    }

    // When `--no-global` is active, the global store is never read and
    // `no_global = true` is bound into the L2 feature-flags hash, so an
    // existing user-global database cannot alter the pack.
    if !options.no_global
        && matches!(
            options.memory_scope,
            MemoryScope::Swarm | MemoryScope::Workspace | MemoryScope::Global
        )
    {
        let Ok(paths) = crate::core::global_store::default_global_store_paths_from_env() else {
            return Some("global_store_path_unavailable");
        };
        if !context_pack_l2_path_is_definitely_absent(&paths.database_path) {
            return Some("global_store_state");
        }
    }

    None
}

fn context_pack_l2_requires_live_freshness(connection: &DbConnection) -> bool {
    let external_freshness = connection.query(
        "SELECT EXISTS(SELECT 1 FROM memories WHERE provenance_uri LIKE 'file:%'), \
                EXISTS(SELECT 1 FROM memory_anchors), \
                EXISTS(SELECT 1 FROM memory_code_anchor_sources)",
        &[],
    );
    // Durable locators survive projection loss. Their unknown freshness must
    // be observed on assembly too; a lost anchor row cannot authorize replay.
    // Missing/older tables and unreadable state conservatively bypass L2.
    !external_freshness.is_ok_and(|rows| {
        rows.first().is_some_and(|row| {
            row.get(0).and_then(SqlValue::as_i64) == Some(0)
                && row.get(1).and_then(SqlValue::as_i64) == Some(0)
                && row.get(2).and_then(SqlValue::as_i64) == Some(0)
        })
    })
}

fn context_pack_l2_prepare(
    options: &ContextPackOptions,
    connection: &DbConnection,
    request: &ContextRequest,
    filters: &crate::models::QueryFilters,
    runtime_profile: &RuntimeProfileReport,
    output_redaction_enabled: bool,
    search_report: &SearchReport,
    calibration_input_identity: Option<&str>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<ContextPackL2Context> {
    if let Some(reason) = context_pack_l2_bypass_reason(options, filters) {
        tracing::debug!(
            target: "ee::pack_l2",
            event = "pack_l2_cache_bypassed",
            reason,
        );
        return None;
    }
    let Some(calibration_input_identity) = calibration_input_identity else {
        tracing::debug!(target: "ee::pack_l2", event = "pack_l2_cache_bypassed", reason = "feedback_identity_unavailable");
        return None;
    };
    // File-backed evidence and live code anchors are checked during assembly,
    // independently of database generations. Do not replay their freshness
    // until those external inputs have a bounded cache identity as well.
    if context_pack_l2_requires_live_freshness(connection) {
        tracing::debug!(target: "ee::pack_l2", event = "pack_l2_cache_bypassed", reason = "external_evidence_freshness");
        return None;
    }
    let index_generation = match context_pack_l2_index_generation(options) {
        Ok(generation) => generation,
        Err(reason) => {
            tracing::debug!(target: "ee::pack_l2", event = "pack_l2_cache_bypassed", reason = %reason);
            return None;
        }
    };
    if index_generation != 0 {
        let index_options = crate::core::index::IndexStatusOptions {
            workspace_path: options.workspace_path.clone(),
            database_path: options.database_path.clone(),
            index_dir: options.index_dir.clone(),
        };
        let index_ready = if options.source_mode == SearchSourceMode::LexicalOnly {
            crate::core::index::get_index_status_for_lexical_search(
                &index_options,
                Some(connection),
                true,
            )
        } else {
            crate::core::index::get_index_status_in_current_snapshot(&index_options, connection)
        }
        .is_ok_and(|status| status.health == crate::core::index::IndexHealth::Ready);
        if !index_ready {
            tracing::debug!(target: "ee::pack_l2", event = "pack_l2_cache_bypassed", reason = "index_not_ready");
            return None;
        }
    }
    let database_identity = match context_pack_l2_database_identity(options) {
        Ok(identity) => identity,
        Err(message) => {
            push_pack_l2_unavailable(degraded, message);
            return None;
        }
    };
    let workspace_id = context_pack_l2_workspace_id(connection, &options.workspace_path);
    let cache = match context_pack_l2_cache(&options.workspace_path, &workspace_id) {
        Ok(Some(cache)) => cache,
        Ok(None) => return None,
        Err(message) => {
            push_pack_l2_unavailable(degraded, message);
            return None;
        }
    };
    let database_generation =
        match context_pack_l2_database_generation(connection, Some(&workspace_id)) {
            Ok(generation) => generation,
            Err(message) => {
                push_pack_l2_unavailable(
                    degraded,
                    format!(
                        "L2 pack cache key generation could not read database posture: {message}"
                    ),
                );
                return None;
            }
        };
    let graph_generation = match context_pack_l2_graph_generation(connection) {
        Ok(generation) => generation,
        Err(message) => {
            push_pack_l2_unavailable(
                degraded,
                format!("L2 pack cache key generation could not read graph posture: {message}"),
            );
            return None;
        }
    };
    let personalization_generation = match context_pack_l2_personalization_generation(connection) {
        Ok(generation) => generation,
        Err(message) => {
            push_pack_l2_unavailable(
                degraded,
                format!(
                    "L2 pack cache key generation could not read personalization posture: {message}"
                ),
            );
            return None;
        }
    };
    let session_exclusion_state_hash = match connection
        .active_session_exclusions_state_hash(&workspace_id)
    {
        Ok(hash) => hash,
        Err(error) => {
            push_pack_l2_unavailable(
                degraded,
                format!(
                    "L2 pack cache key generation could not read session exclusion posture: {error}"
                ),
            );
            return None;
        }
    };
    let key_input = PackL2CacheKeyInput {
        workspace_id,
        database_identity,
        database_generation,
        index_generation,
        graph_generation,
        // L2 reuses assembly after retrieval. Match the backend that served
        // this search, even if a previous hybrid request loaded a different
        // process default before a lexical-only request.
        embed_backend: search_report.embed_backend,
        redaction_level: options.redaction_level,
        request: request.clone(),
        output_options: options.output_options,
        include_legacy_selection_certificate: env_var_is_set(EnvVar::LegacySelectionCertificate),
        memory_scope: options.memory_scope,
        strict_scope: options.strict_scope,
        source_mode: options.source_mode,
        strict_source_mode: options.strict_source_mode,
        context_feature_flags_hash: context_pack_l2_feature_flags_hash(
            options,
            filters,
            runtime_profile,
            output_redaction_enabled,
            search_report,
            calibration_input_identity,
            &session_exclusion_state_hash,
        ),
        personalization_generation,
    };
    let key = compute_pack_l2_cache_key(&key_input);

    Some(ContextPackL2Context {
        cache,
        key,
        key_input,
        session_exclusion_state_hash,
    })
}

fn context_pack_l2_try_hit(
    l2_context: &ContextPackL2Context,
    command: &'static str,
    options: &ContextPackOptions,
    search_options: &SearchOptions,
    connection: &DbConnection,
    request: &ContextRequest,
    total_start: Instant,
    trace: &mut ContextPerformanceTrace,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<ContextPackPerformanceRun> {
    if !degraded.is_empty() {
        return None;
    }
    if let Some(reason) = context_pack_l2_side_effect_bypass_reason(options) {
        tracing::debug!(
            target: "ee::pack_l2",
            event = "pack_l2_cache_hit_bypassed",
            command,
            reason,
        );
        return None;
    }
    let lookup_start = Instant::now();
    match l2_context.cache.peek(&l2_context.key) {
        Ok(PackL2CacheLookup::Hit(hit)) => {
            if context_pack_l2_mutable_state_bypass_reason(options).is_some()
                || context_pack_l2_index_generation(options).ok()
                    != Some(l2_context.key_input.index_generation)
                || context_pack_l2_database_generation(
                    connection,
                    Some(&l2_context.key_input.workspace_id),
                )
                .ok()
                    != Some(l2_context.key_input.database_generation)
                || connection
                    .active_session_exclusions_state_hash(&l2_context.key_input.workspace_id)
                    .ok()
                    .as_deref()
                    != Some(l2_context.session_exclusion_state_hash.as_str())
            {
                tracing::debug!(target: "ee::pack_l2", event = "pack_l2_cache_hit_ignored", reason = "source_state_changed");
                return None;
            }
            match context_pack_l2_cached_response_json(
                &hit.pack_json,
                command,
                l2_context.key_input.embed_backend,
                options.output_options,
            ) {
                Ok(cached_json) => {
                    let mut search_advisory_snapshot =
                        match context_pack_l2_cached_search_advisory_snapshot(&hit.pack_json) {
                            Ok(snapshot) => snapshot,
                            Err(message) => {
                                push_pack_l2_corruption(degraded, &l2_context.key, message);
                                trace.record_elapsed("packL2Lookup", lookup_start);
                                tracing::warn!(
                                    target: "ee::pack_l2",
                                    event = "pack_l2_cache_corruption",
                                    command,
                                    key = %l2_context.key,
                                    path = %hit.path.display(),
                                    reason = "search_advisory_snapshot_invalid",
                                );
                                return None;
                            }
                        };
                    let source_mode_metadata =
                        context_pack_l2_cached_source_mode_metadata(&hit.pack_json, options);
                    if source_mode_metadata.fallback {
                        trace.record_elapsed("packL2Lookup", lookup_start);
                        tracing::debug!(
                            target: "ee::pack_l2",
                            event = "pack_l2_cache_hit_ignored",
                            command,
                            key = %l2_context.key,
                            path = %hit.path.display(),
                            reason = "cached_source_mode_fallback",
                        );
                        return None;
                    }
                    let current_rerank_posture =
                        ContextSearchAdvisorySnapshot::from_current_rerank_posture(
                            resolve_search_rerank_runtime_posture(
                                search_options,
                                // The cache key is derived from the current
                                // request, so the live request is authoritative
                                // for whether reranking was explicitly disabled.
                                // A synthetic missing-index report may not retain
                                // that source-mode detail in its cached payload.
                                options.source_mode
                                    == crate::core::search::SearchSourceMode::LexicalOnly,
                                Some(connection),
                            ),
                        );
                    search_advisory_snapshot.refresh_rerank_posture_from(&current_rerank_posture);
                    trace.record_elapsed("packL2Lookup", lookup_start);
                    trace.record_elapsed("total", total_start);
                    tracing::info!(
                        target: "ee::pack_l2",
                        event = "pack_l2_cache_hit",
                        command,
                        key = %l2_context.key,
                        path = %hit.path.display(),
                        byte_len = hit.byte_len,
                        compressed_bytes = hit.compression.as_ref().map(|compression| compression.compressed_bytes).unwrap_or(0),
                        uncompressed_bytes = hit.compression.as_ref().map(|compression| compression.uncompressed_bytes).unwrap_or(hit.byte_len),
                        decompression_latency_ms = hit.compression.as_ref().map(|compression| compression.decompression_latency_ms).unwrap_or(0),
                        dictionary_id = hit.compression.as_ref().and_then(|compression| compression.dictionary_id.as_deref()).unwrap_or("none"),
                        stored_at_epoch_seconds = hit.stored_at_epoch_seconds,
                    );
                    let mut response = ContextResponse::from_cached_json_with_command(
                        request.clone(),
                        cached_json,
                        command,
                    );
                    response.data.finalized_text = hit
                        .pack_json
                        .get("canonicalText")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned);
                    return Some(ContextPackPerformanceRun {
                        response,
                        performance: context_pack_l2_hit_performance_json(
                            command,
                            options,
                            request,
                            trace,
                            ContextPackL2HitCacheMetadata {
                                key: &l2_context.key,
                                byte_len: hit.byte_len,
                                compression: hit.compression.as_ref(),
                                source_mode: source_mode_metadata,
                            },
                        ),
                        search_report: None,
                        search_advisory_snapshot,
                        l2_store_receipt: Some(ContextPackL2StoreReceipt {
                            key: l2_context.key.clone(),
                            database_generation: l2_context.key_input.database_generation,
                            index_generation: l2_context.key_input.index_generation,
                            graph_generation: l2_context.key_input.graph_generation,
                            personalization_generation: l2_context
                                .key_input
                                .personalization_generation,
                            was_cache_hit: true,
                        }),
                    });
                }
                Err(message) => {
                    push_pack_l2_corruption(degraded, &l2_context.key, message);
                    tracing::warn!(
                        target: "ee::pack_l2",
                        event = "pack_l2_cache_corruption",
                        command,
                        key = %l2_context.key,
                        path = %hit.path.display(),
                    );
                }
            }
        }
        Ok(PackL2CacheLookup::Miss(miss)) => {
            // The lookup already ended in the `corruption` phase for this miss.
            if pack_l2_miss_is_corruption(&miss) {
                push_pack_l2_corruption_degradation(
                    degraded,
                    format!(
                        "L2 pack cache entry {} was rejected: {}",
                        miss.path.display(),
                        pack_l2_miss_reason(&miss.reason)
                    ),
                );
            }
            tracing::debug!(
                target: "ee::pack_l2",
                event = "pack_l2_cache_miss",
                command,
                key = %l2_context.key,
                reason = %pack_l2_miss_reason(&miss.reason),
                fallback_reason = %pack_l2_miss_reason(&miss.reason),
            );
        }
        Err(error) => {
            push_pack_l2_cache_error(degraded, error);
        }
    }
    trace.record_elapsed("packL2Lookup", lookup_start);
    None
}

#[cfg(test)]
fn context_pack_l2_store(
    l2_context: &ContextPackL2Context,
    options: &ContextPackOptions,
    search_report: &SearchReport,
    response: &mut ContextResponse,
) -> Option<String> {
    context_pack_l2_store_with_mode(l2_context, options, search_report, response, false)
}

fn context_pack_l2_store_with_mode(
    l2_context: &ContextPackL2Context,
    options: &ContextPackOptions,
    search_report: &SearchReport,
    response: &mut ContextResponse,
    allow_speculative_store: bool,
) -> Option<String> {
    if !options.persist_pack && !allow_speculative_store {
        return None;
    }
    if response.data.finalized_text.is_none() || response.data.pack_hash_components.is_none() {
        tracing::debug!(
            target: "ee::pack_l2",
            event = "pack_l2_cache_write_skipped",
            reason = "unfinalized_response",
        );
        return None;
    }
    if let Some(reason) = context_pack_l2_mutable_state_bypass_reason(options) {
        tracing::debug!(
            target: "ee::pack_l2",
            event = "pack_l2_cache_write_skipped",
            reason,
        );
        return None;
    }
    if context_pack_l2_index_generation(options).ok() != Some(l2_context.key_input.index_generation)
    {
        tracing::debug!(target: "ee::pack_l2", event = "pack_l2_cache_write_skipped", reason = "index_changed_during_assembly");
        return None;
    }
    if let Some(code) = response
        .data
        .degraded
        .iter()
        .map(|entry| entry.code.as_str())
        .find(|code| {
            matches!(
                *code,
                "context_pack_persist_failed"
                    | "pack_concurrent_limit_reached"
                    | "pack_slot_lock_unavailable"
                    | "read_pool_acquire_timeout"
                    | "read_pool_undersized"
            )
        })
    {
        tracing::debug!(
            target: "ee::pack_l2",
            event = "pack_l2_cache_write_skipped",
            reason = "transient_response_degradation",
            degraded_code = code,
        );
        return None;
    }
    let source_mode_metadata = ContextPackL2SourceModeMetadata::from_search_report(search_report);
    let mut store_key_input = l2_context.key_input.clone();
    store_key_input.embed_backend = response.data.embed_backend;
    let store_key = compute_pack_l2_cache_key(&store_key_input);
    if source_mode_metadata.fallback {
        tracing::debug!(
            target: "ee::pack_l2",
            event = "pack_l2_cache_write_skipped",
            key = %store_key,
            reason = "source_mode_fallback",
        );
        return None;
    }
    let rendered = crate::output::render_context_response_json_with_options(
        response,
        crate::output::ContextJsonRenderOptions::from(options.output_options),
    );
    let search_advisory_snapshot =
        ContextSearchAdvisorySnapshot::from_search_report(search_report).cache_json();
    let payload = serde_json::json!({
        "schema": PACK_L2_CONTEXT_RESPONSE_SCHEMA_V4,
        "responseJson": rendered,
        "canonicalText": response.data.finalized_text,
        "searchAdvisorySnapshot": search_advisory_snapshot,
        "sourceMode": {
            "requested": source_mode_metadata.requested.as_str(),
            "applied": source_mode_metadata.applied.as_str(),
            "strict": source_mode_metadata.strict,
            "fallback": source_mode_metadata.fallback,
        },
    });

    let workspace_dictionary =
        crate::cache::pack_l2::load_workspace_compression_dictionary(&options.workspace_path);
    let write_result = match l2_context.cache.put_compressed_with_dictionary(
        &store_key,
        &payload,
        workspace_dictionary.as_ref(),
    ) {
        Err(crate::cache::pack_l2::PackL2CacheError::Compression { .. }) => {
            l2_context.cache.put(&store_key, &payload)
        }
        Ok(report)
            if matches!(
                report.outcome,
                crate::cache::pack_l2::PackL2WriteOutcome::SkippedTooLarge { .. }
            ) && workspace_dictionary.is_some() =>
        {
            l2_context.cache.put(&store_key, &payload)
        }
        other => other,
    };
    match write_result {
        Ok(report) => {
            tracing::info!(
                target: "ee::pack_l2",
                event = "pack_l2_cache_write",
                key = %store_key,
                path = %report.path.display(),
                byte_len = report.byte_len,
                compressed_bytes = report.compression.as_ref().map(|compression| compression.compressed_bytes).unwrap_or(0),
                uncompressed_bytes = report.uncompressed_byte_len,
                compression_latency_ms = report.compression.as_ref().map(|compression| compression.compression_latency_ms).unwrap_or(0),
                dictionary_id = report.compression.as_ref().and_then(|compression| compression.dictionary_id.as_deref()).unwrap_or("none"),
                outcome = %pack_l2_write_outcome(&report.outcome),
                evicted = report.eviction.removed,
                bytes_removed = report.eviction.bytes_removed,
            );
            matches!(report.outcome, PackL2WriteOutcome::Stored).then_some(store_key)
        }
        Err(error) => {
            push_pack_l2_cache_error(&mut response.data.degraded, error);
            None
        }
    }
}

fn record_spec_pack_ring_from_foreground(
    l2_context: &ContextPackL2Context,
    command: &'static str,
    options: &ContextPackOptions,
    response: &ContextResponse,
    stored_key: &str,
) {
    // Named context profiles come from caller-approved external/workspace
    // definitions; never enqueue them for background speculative replay under
    // a built-in profile name.
    if response.data.request.named_profile().is_some() {
        return;
    }
    let ring_path =
        crate::steward::spec_pack::spec_pack_ring_path_for_cache_root(l2_context.cache.root());
    let observed_at_ms = u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0);
    let shape = crate::steward::spec_pack::RecentQueryShape::new(
        l2_context.key_input.workspace_id.clone(),
        options.query.clone(),
        options.bead_id.clone(),
        response.data.pack.budget.max_tokens(),
        response.data.request.profile.as_str(),
        crate::core::memory_scope::current_agent_name(),
    );
    let observation = crate::steward::spec_pack::RecentQueryObservation::new(
        shape,
        u64::from(response.data.pack.used_tokens),
        observed_at_ms,
    );
    let request = crate::steward::spec_pack::SpecPackReplayRequest::from_context_pack_options(
        command,
        options,
        l2_context.key_input.database_generation,
        l2_context.key_input.index_generation,
        l2_context.key_input.graph_generation,
        l2_context.key_input.personalization_generation,
        Some(stored_key.to_owned()),
    );
    let entry = crate::steward::spec_pack::DurableSpecPackEntry {
        observation,
        request,
    };
    if let Err(error) = crate::steward::spec_pack::record_durable_spec_pack_entry(
        &ring_path,
        entry,
        &crate::steward::spec_pack::SpecPackConfig::default(),
    ) {
        tracing::debug!(
            target: "ee::pack_l2",
            event = "spec_pack_ring_record_skipped",
            path = %ring_path.display(),
            error = %error,
        );
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SpeculativePackRunOutcome {
    pub pack_hash: Option<String>,
    pub tokens_used: u64,
    pub l2_cache_hit: bool,
    pub stored_l2_key: Option<String>,
    pub database_generation: u64,
    pub index_generation: u64,
    pub graph_generation: Option<u64>,
    pub personalization_generation: Option<u64>,
}

pub(crate) fn spec_pack_ring_path(
    workspace_path: &Path,
    database_path: Option<&Path>,
) -> Result<Option<(String, PathBuf)>, String> {
    let resolved_db =
        crate::core::config_surface::resolve_workspace_database_path(workspace_path, database_path)
            .map_err(|error| format!("Resolve spec-pack database path: {error}"))?;
    let workspace_id = match DbConnection::open_file_read_only(&resolved_db) {
        Ok(connection) => context_pack_l2_workspace_id(&connection, workspace_path),
        Err(_) => crate::core::workspace::stable_workspace_id(workspace_path),
    };
    let Some(cache) = context_pack_l2_cache(workspace_path, &workspace_id)? else {
        return Ok(None);
    };
    Ok(Some((
        workspace_id,
        crate::steward::spec_pack::spec_pack_ring_path_for_cache_root(cache.root()),
    )))
}

pub(crate) fn spec_pack_ring_has_entries(
    workspace_path: &Path,
    database_path: Option<&Path>,
) -> bool {
    let Ok(Some((_workspace_id, ring_path))) = spec_pack_ring_path(workspace_path, database_path)
    else {
        return false;
    };
    crate::steward::spec_pack::load_durable_spec_pack_ring(&ring_path)
        .is_ok_and(|ring| !ring.is_empty())
}

pub(crate) fn probe_spec_pack_entry_freshness(
    workspace_path: &Path,
    database_path: Option<&Path>,
    entry: &crate::steward::spec_pack::DurableSpecPackEntry,
) -> crate::steward::spec_pack::SpecPackCacheFreshness {
    let Ok(resolved_db) =
        crate::core::config_surface::resolve_workspace_database_path(workspace_path, database_path)
    else {
        return crate::steward::spec_pack::SpecPackCacheFreshness::Missing;
    };
    let Ok(connection) = DbConnection::open_file_read_only(&resolved_db) else {
        return crate::steward::spec_pack::SpecPackCacheFreshness::Missing;
    };
    let workspace_id = context_pack_l2_workspace_id(&connection, workspace_path);
    let Ok(Some(cache)) = context_pack_l2_cache(workspace_path, &workspace_id) else {
        return crate::steward::spec_pack::SpecPackCacheFreshness::Missing;
    };
    let options = entry
        .request
        .to_speculative_context_pack_options(workspace_path.to_path_buf());
    let current_db_gen = context_pack_l2_database_generation(&connection, Some(&workspace_id)).ok();
    let current_index_gen = context_pack_l2_index_generation(&options).ok();
    let current_graph_gen = context_pack_l2_graph_generation(&connection).ok();
    let current_pers_gen = context_pack_l2_personalization_generation(&connection).ok();
    let generations_match = current_db_gen == Some(entry.request.last_database_generation)
        && current_index_gen == Some(entry.request.last_index_generation)
        && current_graph_gen == Some(entry.request.last_graph_generation)
        && current_pers_gen == Some(entry.request.last_personalization_generation);
    if !generations_match {
        return crate::steward::spec_pack::SpecPackCacheFreshness::Stale;
    }
    if let Some(ref key) = entry.request.last_l2_key
        && matches!(cache.peek(key), Ok(PackL2CacheLookup::Hit(_)))
    {
        return crate::steward::spec_pack::SpecPackCacheFreshness::Fresh;
    }
    crate::steward::spec_pack::SpecPackCacheFreshness::Missing
}

pub(crate) fn run_speculative_context_pack(
    workspace_path: &Path,
    request: &crate::steward::spec_pack::SpecPackReplayRequest,
    cancellation_flag: Option<&AtomicBool>,
    deadline: Option<Duration>,
) -> Result<SpeculativePackRunOutcome, ContextPackError> {
    let options = request.to_speculative_context_pack_options(workspace_path.to_path_buf());
    let command = request.static_command();
    let mut determinism = Deterministic::from_seed(0);
    let run =
        crate::core::run_cli_with_cx(deadline.unwrap_or(PACK_COMMAND_TIMEOUT), |cx| async move {
            run_context_pack_with_performance_inner(
                &options,
                command,
                &mut determinism,
                PackRecordPersistence::SpeculativeL2Only,
                ContextPackControl::new(&cx, deadline, cancellation_flag),
                None,
                None,
            )
            .await
        })
        .map_err(|error| {
            ContextPackError::Pack(format!("Failed to start speculative pack runtime: {error}"))
        })??;

    let tokens_used = u64::from(run.response.data.pack.used_tokens);
    let pack_hash = run.response.data.pack.hash.clone();
    if let Some(receipt) = run.l2_store_receipt {
        Ok(SpeculativePackRunOutcome {
            pack_hash,
            tokens_used,
            l2_cache_hit: receipt.was_cache_hit,
            stored_l2_key: Some(receipt.key),
            database_generation: receipt.database_generation,
            index_generation: receipt.index_generation,
            graph_generation: receipt.graph_generation,
            personalization_generation: receipt.personalization_generation,
        })
    } else {
        Ok(SpeculativePackRunOutcome {
            pack_hash,
            tokens_used,
            l2_cache_hit: false,
            stored_l2_key: None,
            database_generation: request.last_database_generation,
            index_generation: request.last_index_generation,
            graph_generation: request.last_graph_generation,
            personalization_generation: request.last_personalization_generation,
        })
    }
}

fn context_pack_l2_cache(
    workspace_path: &Path,
    workspace_id: &str,
) -> Result<Option<PackL2Cache>, String> {
    let Some(config) = context_pack_l2_config(workspace_path)? else {
        return Ok(None);
    };
    let root = if config.root.as_os_str().is_empty() {
        context_pack_l2_default_root()
    } else {
        config.root
    };
    let workspace_root = root.join(pack_l2_workspace_component(workspace_id));
    Ok(Some(PackL2Cache::new(
        workspace_root,
        PackL2CacheOptions::new(config.max_bytes, config.max_age)
            .with_max_entry_bytes(config.max_entry_bytes),
    )))
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ContextPackL2Config {
    root: PathBuf,
    max_bytes: u64,
    max_entry_bytes: u64,
    max_age: Duration,
}

fn context_pack_l2_config(workspace_path: &Path) -> Result<Option<ContextPackL2Config>, String> {
    let project = context_workspace_config(workspace_path, "L2 pack cache")?;
    let project_l2 = project.as_ref().map(|config| &config.cache.pack_l2);
    let disabled_by_env = read_env_bool(EnvVar::L2PackCacheDisable).unwrap_or(false);
    let enabled = !disabled_by_env && project_l2.and_then(|config| config.enabled).unwrap_or(true);
    if !enabled {
        return Ok(None);
    }

    let root = read_env_var(EnvVar::L2PackCacheDir)
        .map(PathBuf::from)
        .or_else(|| project_l2.and_then(|config| config.directory.clone()))
        .unwrap_or_default();
    let max_bytes = read_env_u64(EnvVar::L2PackCacheBytes)
        .or_else(|| project_l2.and_then(|config| config.max_bytes))
        .unwrap_or(PACK_L2_DEFAULT_MAX_BYTES);
    let max_age_days = project_l2
        .and_then(|config| config.max_age_days)
        .unwrap_or(30);

    Ok(Some(ContextPackL2Config {
        root,
        max_bytes,
        max_entry_bytes: crate::cache::pack_l2::DEFAULT_MAX_ENTRY_BYTES,
        max_age: Duration::from_secs(max_age_days.saturating_mul(24 * 60 * 60)),
    }))
}

fn context_pack_l2_default_root() -> PathBuf {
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

fn context_pack_l2_workspace_id(connection: &DbConnection, workspace_path: &Path) -> String {
    let requested = crate::core::workspace::stable_workspace_id(workspace_path);
    crate::core::workspace::bound_workspace_id_or_hash(connection, &requested, &[workspace_path])
        .unwrap_or(requested)
}

#[cfg(not(unix))]
fn context_pack_l2_database_identity(_options: &ContextPackOptions) -> Result<Vec<u8>, String> {
    Err("L2 pack cache requires a stable filesystem file identity on this platform".to_owned())
}

#[cfg(unix)]
fn context_pack_l2_database_identity(options: &ContextPackOptions) -> Result<Vec<u8>, String> {
    let database_path = crate::core::config_surface::resolve_workspace_database_path(
        &options.workspace_path,
        options.database_path.as_deref(),
    )
    .map_err(|error| format!("L2 pack cache could not resolve storage.database_path: {error}"))?;
    let canonical = database_path.canonicalize().map_err(|error| {
        format!(
            "L2 pack cache could not resolve the addressed database {}: {error}",
            database_path.display()
        )
    })?;
    let metadata = canonical.metadata().map_err(|error| {
        format!(
            "L2 pack cache could not inspect the addressed database {}: {error}",
            canonical.display()
        )
    })?;
    let mut identity = Vec::new();
    let path_bytes = canonical.as_os_str().as_encoded_bytes();
    identity.extend_from_slice(
        &u64::try_from(path_bytes.len())
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    );
    identity.extend_from_slice(path_bytes);
    // The source generation tracks logical content. File size and mtime also
    // change when this request persists its pack and audit, so they cannot be
    // part of the addressed-store identity shared with a read-only consumer.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        identity.extend_from_slice(&metadata.dev().to_le_bytes());
        identity.extend_from_slice(&metadata.ino().to_le_bytes());
    }
    let created_nanos = metadata
        .created()
        .ok()
        .and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(u128::MAX, |duration| duration.as_nanos());
    identity.extend_from_slice(&created_nanos.to_le_bytes());
    Ok(identity)
}

fn pack_l2_workspace_component(workspace_id: &str) -> String {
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

fn context_read_snapshot_generation(connection: &DbConnection) -> Result<u64, String> {
    context_pack_l2_database_generation(connection, None)
}

fn context_pack_l2_database_generation(
    connection: &DbConnection,
    workspace_id: Option<&str>,
) -> Result<u64, String> {
    if let Some(generation) = context_pack_l2_workspace_generation(connection, workspace_id)? {
        return Ok(generation);
    }

    context_pack_l2_query_generation(
        connection,
        "SELECT \
            (SELECT COUNT(*) FROM workspaces), \
            (SELECT COALESCE(MAX(updated_at), '') FROM workspaces), \
            (SELECT COUNT(*) FROM memories), \
            (SELECT COALESCE(MAX(updated_at), '') FROM memories), \
            (SELECT COUNT(*) FROM memory_links), \
            (SELECT COALESCE(MAX(created_at), '') FROM memory_links)",
    )
}

fn context_pack_l2_workspace_generation(
    connection: &DbConnection,
    workspace_id: Option<&str>,
) -> Result<Option<u64>, String> {
    let rows = if let Some(workspace_id) = workspace_id {
        connection.query(
            "SELECT generation FROM workspace_generations WHERE workspace_id = ?1",
            &[SqlValue::Text(workspace_id.to_string())],
        )
    } else {
        connection.query(
            "SELECT COALESCE(MAX(generation), 0) FROM workspace_generations",
            &[],
        )
    }
    .map_err(|error| error.to_string())?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let Some(value) = row.get(0).and_then(|value| value.as_i64()) else {
        return Ok(None);
    };
    u64::try_from(value)
        .map(Some)
        .map_err(|_| "workspace generation must fit u64".to_string())
}

fn context_pack_l2_graph_generation(connection: &DbConnection) -> Result<Option<u64>, String> {
    let generation = context_pack_l2_query_generation(
        connection,
        "SELECT \
            COUNT(*), \
            COALESCE(MAX(snapshot_version), 0), \
            COALESCE(MAX(source_generation), 0), \
            COALESCE(MAX(created_at), '') \
         FROM graph_snapshots \
         WHERE status = 'valid'",
    )?;
    Ok((generation != 0).then_some(generation))
}

fn context_pack_l2_personalization_generation(
    connection: &DbConnection,
) -> Result<Option<u64>, String> {
    let generation = context_pack_l2_query_generation(
        connection,
        "SELECT \
            COUNT(*), \
            COALESCE(MAX(last_seen_at), '') \
         FROM agent_context_profiles",
    )?;
    Ok((generation != 0).then_some(generation))
}

fn context_pack_l2_query_generation(connection: &DbConnection, sql: &str) -> Result<u64, String> {
    let rows = connection
        .query(sql, &[])
        .map_err(|error| error.to_string())?;
    let mut hasher = blake3::Hasher::new();
    hash_labeled_u64(&mut hasher, "row_count", rows.len() as u64);
    for row in rows {
        for index in 0..8 {
            if let Some(value) = row.get(index) {
                hash_labeled_bytes(
                    &mut hasher,
                    &format!("column_{index}"),
                    format!("{value:?}").as_bytes(),
                );
            }
        }
    }
    Ok(blake3_u64(hasher))
}

fn context_pack_l2_index_generation(options: &ContextPackOptions) -> Result<u64, String> {
    let started = Instant::now();
    // Result-cache admission needs the actual published bytes, not directory
    // timestamps or a manifest-only digest that misses segment corruption.
    // Larger indexes still assemble normally; never hash a truncated prefix.
    const MAX_BYTES: u64 = 64 * 1024 * 1024;
    const MAX_ENTRIES: usize = 4096;
    let resolved_db = crate::core::config_surface::resolve_workspace_database_path(
        &options.workspace_path,
        options.database_path.as_deref(),
    )
    .map_err(|error| format!("failed to resolve storage.database_path: {error}"))?;
    let index_dir = crate::core::config_surface::resolve_workspace_index_dir(
        &options.workspace_path,
        Some(&resolved_db),
        options.index_dir.as_deref(),
    )
    .map_err(|error| format!("failed to resolve storage.index_dir: {error}"))?;
    crate::core::index::ensure_index_path_has_no_symlinks(
        &index_dir,
        "fingerprint pack cache index",
    )
    .map_err(|error| error.to_string())?;
    if context_pack_l2_path_is_definitely_absent(&index_dir) {
        return Ok(0);
    }
    let mut pending = vec![index_dir.clone()];
    let mut entries = Vec::new();
    while let Some(directory) = pending.pop() {
        if !fs::symlink_metadata(&directory)
            .map_err(|error| error.to_string())?
            .file_type()
            .is_dir()
        {
            return Err("index fingerprint requires regular directories".to_owned());
        }
        for entry in fs::read_dir(&directory).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            if entries.len() == MAX_ENTRIES {
                return Err("index fingerprint exceeds 4096 entries".to_owned());
            }
            let path = entry.path();
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            if kind.is_dir() {
                pending.push(path.clone());
            } else if !kind.is_file() {
                return Err("index fingerprint rejects symlinks and special files".to_owned());
            }
            entries.push((path, kind.is_dir()));
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hasher = blake3::Hasher::new();
    hash_labeled_bytes(&mut hasher, "index_fingerprint", b"bounded-content-v1");
    hash_labeled_bytes(
        &mut hasher,
        "index_dir",
        index_dir.as_os_str().as_encoded_bytes(),
    );
    let mut total_bytes = 0_u64;
    let mut buffer = [0_u8; 16 * 1024];
    let entry_count = entries.len();
    for (path, is_directory) in entries {
        crate::core::index::ensure_index_path_has_no_symlinks(
            &path,
            "fingerprint pack cache index",
        )
        .map_err(|error| error.to_string())?;
        let relative = path
            .strip_prefix(&index_dir)
            .map_err(|error| error.to_string())?;
        hash_labeled_bytes(&mut hasher, "path", relative.as_os_str().as_encoded_bytes());
        hash_labeled_bool(&mut hasher, "directory", is_directory);
        if is_directory {
            continue;
        }
        let mut file =
            open_context_file_for_read_no_follow(&path).map_err(|error| error.to_string())?;
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        if !metadata.file_type().is_file() || metadata.len() > MAX_BYTES - total_bytes {
            return Err("index fingerprint exceeds 64 MiB or contains a special file".to_owned());
        }
        hash_labeled_u64(&mut hasher, "length", metadata.len());
        let mut file_bytes = 0_u64;
        loop {
            let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            total_bytes += read as u64;
            file_bytes += read as u64;
            if total_bytes > MAX_BYTES {
                return Err("index fingerprint grew beyond 64 MiB".to_owned());
            }
            hasher.update(&buffer[..read]);
        }
        if file_bytes != metadata.len() {
            return Err("index file changed while computing its fingerprint".to_owned());
        }
    }
    tracing::debug!(
        target: "ee::pack_l2",
        event = "pack_l2_index_fingerprint",
        bytes_read = total_bytes,
        entry_count,
        elapsed_us = started.elapsed().as_micros() as u64,
    );
    Ok(blake3_u64(hasher).max(1))
}

fn context_pack_l2_feature_flags_hash(
    options: &ContextPackOptions,
    filters: &crate::models::QueryFilters,
    runtime_profile: &RuntimeProfileReport,
    output_redaction_enabled: bool,
    search_report: &SearchReport,
    calibration_input_identity: &str,
    session_exclusion_state_hash: &str,
) -> String {
    let mut hasher = blake3::Hasher::new();
    // Feedback can change ranking without changing the memory row. Bind the
    // actually scored candidate pool before reusing assembly.
    hash_pack_quality_candidates(&mut hasher, &search_report.results);
    if options.no_global {
        hash_labeled_bool(&mut hasher, "no_global", true);
    }
    // Incident cards can be discovered only during assembly. Their feedback
    // can change without altering the retrieved hits or workspace generation.
    // Reuse the complete ledger proof already consumed by this retrieval.
    hash_labeled_bytes(
        &mut hasher,
        "calibration_input_identity",
        calibration_input_identity.as_bytes(),
    );
    // Durable session exclusions must invalidate cached packs even if a stale
    // L2 artifact predates the exclusion or carries an old generation.
    hash_labeled_bytes(
        &mut hasher,
        "session_exclusion_state_hash",
        session_exclusion_state_hash.as_bytes(),
    );
    // Packs produced before the authority guard must never bypass it via L2.
    hash_labeled_bytes(&mut hasher, "instruction_authority_policy", b"v1");
    // Cached source-memory hydration predating native rule filters and
    // advisory posture must be reassembled under the current admission policy.
    // v3 preserves native anti-pattern section semantics and the warning
    // reservation. Older packs can contain the same rule as ordinary advice,
    // or omit it despite an explicit failure-section request.
    hash_labeled_bytes(&mut hasher, "procedural_rule_admission_policy", b"v3");
    // Older responses classify elapsed breaches as within_budget and include
    // elapsed time in signed resource warnings. They cannot satisfy this policy.
    hash_labeled_bytes(&mut hasher, "pack_slo_diagnostics_policy", b"v2");
    // Old cached prose and Pack DNA can retain score noise even when numeric
    // hash inputs already occupy the same fixed-point bin.
    hash_labeled_bytes(&mut hasher, "pack_score_explanation_policy", b"q20_12.v1");
    // Reassemble older packs under full-body lexical admission and consistent
    // per-source heuristics that preserve lexical evidence for the task's subject.
    // v5: default coverage fill records its below-floor omissions at selection
    // and reports them. Older packs recorded them at the candidate filter.
    hash_labeled_bytes(&mut hasher, "pack_relevance_floor_policy", b"v5");
    // Older selectors and consensus projections erased non-ASCII words.
    // Reassemble cached packs with the Unicode-aware similarity projection.
    hash_labeled_bytes(
        &mut hasher,
        "pack_similarity_text_policy",
        b"unicode_nfc.v1",
    );
    // Older packs can reintroduce excluded text through graph/focus fan-in,
    // incident-card replacement, or conversational completion.
    hash_labeled_bytes(&mut hasher, "pack_query_exclusion_policy", b"v1");
    // Reassemble adjacency-only packs so verified command-tool interludes can
    // supply the opposite native message under the current admission policy.
    hash_labeled_bytes(&mut hasher, "conversation_turn_completion_policy", b"v2");
    // Graph expansion now uses the canonical quality scorer; older cached
    // packs did not apply confidence or harmful-feedback penalties to graph hints.
    hash_labeled_bytes(&mut hasher, "graph_hint_quality_policy", b"v1");
    // Focus inputs now respect query filters and quality penalties.
    hash_labeled_bytes(&mut hasher, "passive_focus_admission_policy", b"v1");
    // Native sources share memory's budget and warning reservation. Cached
    // packs from before native warnings had priority must be reassembled.
    hash_labeled_bytes(&mut hasher, "mixed_source_budget_policy", b"v2");
    if options.pagination.is_some() {
        // Offsets and maxResults operate on one ranked native-entity union.
        hash_labeled_bytes(&mut hasher, "native_evidence_pagination_policy", b"v2");
    }
    hash_labeled_bool(
        &mut hasher,
        "output_redaction_enabled",
        output_redaction_enabled,
    );
    hash_labeled_bytes(&mut hasher, "speed", options.speed.as_str().as_bytes());
    hash_labeled_bytes(
        &mut hasher,
        "runtime_profile",
        runtime_profile.active_profile.as_str().as_bytes(),
    );
    hash_labeled_bytes(
        &mut hasher,
        "runtime_profile_source",
        runtime_profile.source.as_bytes(),
    );
    hash_labeled_bool(
        &mut hasher,
        "include_tombstoned",
        options.include_tombstoned,
    );
    hash_labeled_bool(&mut hasher, "include_expired", options.include_expired);
    hash_labeled_bool(&mut hasher, "include_future", options.include_future);
    hash_labeled_bool(&mut hasher, "include_stale", options.include_stale);
    hash_labeled_bytes(
        &mut hasher,
        "as_of",
        options
            .as_of
            .map(|timestamp| timestamp.to_rfc3339())
            .unwrap_or_default()
            .as_bytes(),
    );
    hash_labeled_bytes(&mut hasher, "filters", format!("{filters:?}").as_bytes());
    hash_labeled_bytes(
        &mut hasher,
        "requested_max_tokens",
        format!("{:?}", options.max_tokens).as_bytes(),
    );
    hash_labeled_bytes(
        &mut hasher,
        "requested_candidate_pool",
        format!("{:?}", options.candidate_pool).as_bytes(),
    );
    // An omitted floor retains the default coverage heuristic; explicit zero
    // disables that floor, so the two requests must not reuse the same pack.
    hash_labeled_optional_u64(
        &mut hasher,
        "relevance_floor",
        options
            .relevance_floor
            .map(|floor| u64::from(floor.to_bits())),
    );
    hash_labeled_bytes(
        &mut hasher,
        "ppr_weight",
        options
            .ppr_weight
            .map(|weight| weight.to_bits().to_string())
            .unwrap_or_default()
            .as_bytes(),
    );
    hash_labeled_bool(
        &mut hasher,
        "changed_symbols_from_git",
        options.changed_symbols_from_git,
    );
    hash_labeled_bytes(
        &mut hasher,
        "changed_symbols",
        options.changed_symbols.join("\n").as_bytes(),
    );
    hash_labeled_bytes(
        &mut hasher,
        "pagination",
        format!("{:?}", options.pagination).as_bytes(),
    );
    hash_labeled_bytes(
        &mut hasher,
        "coordination_snapshot",
        options
            .coordination_snapshot_path
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default()
            .as_bytes(),
    );
    hash_labeled_u64(
        &mut hasher,
        "coordination_stale_after_ms",
        options.coordination_stale_after_ms,
    );
    finalize_blake3(hasher)
}

fn hash_pack_quality_candidates(hasher: &mut blake3::Hasher, hits: &[SearchHit]) {
    hash_labeled_count(hasher, "quality_candidate.count", hits.len());
    for hit in hits {
        hash_labeled_bytes(hasher, "quality_candidate.id", hit.doc_id.as_bytes());
        hash_labeled_bytes(
            hasher,
            "quality_candidate.source",
            hit.source.as_str().as_bytes(),
        );
        hash_labeled_bytes(
            hasher,
            "quality_candidate.ranking_score",
            &hit.ranking_score().to_bits().to_le_bytes(),
        );
        hash_labeled_bytes(
            hasher,
            "quality_candidate.pack_relevance",
            &hit.ranking_relevance_score().to_bits().to_le_bytes(),
        );
    }
}

fn context_pack_l2_cached_response_json(
    payload: &serde_json::Value,
    command: &'static str,
    expected_embed_backend: EmbedBackend,
    output_options: ContextPackOutputOptions,
) -> Result<String, String> {
    let schema = payload
        .get("schema")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "L2 pack cache payload is missing schema".to_string())?;
    if schema != PACK_L2_CONTEXT_RESPONSE_SCHEMA_V4 {
        return Err(format!(
            "L2 pack cache payload has unexpected schema {schema}"
        ));
    }
    let response_json = payload
        .get("responseJson")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "L2 pack cache payload is missing responseJson".to_string())?;
    let parsed = serde_json::from_str::<serde_json::Value>(response_json)
        .map_err(|error| format!("L2 pack cache responseJson is malformed: {error}"))?;
    let command_matches = parsed
        .pointer("/data/command")
        .and_then(serde_json::Value::as_str)
        == Some(command);
    let pack_schema_matches = parsed
        .pointer("/data/pack/schema")
        .and_then(serde_json::Value::as_str)
        == Some(PACK_SCHEMA_V2);
    let cached_embed_backend = parsed
        .pointer("/data/embed_backend")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| value.parse::<EmbedBackend>().ok());
    let Some(cached_embed_backend) = cached_embed_backend else {
        return Err("L2 pack cache responseJson is missing a valid data.embed_backend".to_string());
    };
    if cached_embed_backend != expected_embed_backend {
        return Err(format!(
            "L2 pack cache responseJson embed backend {} does not match cache key backend {}",
            cached_embed_backend.as_str(),
            expected_embed_backend.as_str()
        ));
    }
    let canonical_text = payload
        .get("canonicalText")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "L2 pack cache payload is missing canonicalText".to_owned())?;
    validate_cached_context_finalization(&parsed, canonical_text, output_options)?;
    if command_matches && pack_schema_matches {
        return Ok(response_json.to_owned());
    }
    let mut adjusted = parsed;
    let Some(data) = adjusted
        .get_mut("data")
        .and_then(serde_json::Value::as_object_mut)
    else {
        return Err("L2 pack cache responseJson is missing data.command".to_string());
    };
    if !command_matches {
        data.insert(
            "command".to_string(),
            serde_json::Value::String(command.to_string()),
        );
    }
    if !pack_schema_matches {
        let Some(pack) = data
            .get_mut("pack")
            .and_then(serde_json::Value::as_object_mut)
        else {
            return Err("L2 pack cache responseJson is missing data.pack".to_string());
        };
        pack.insert(
            "schema".to_string(),
            serde_json::Value::String(PACK_SCHEMA_V2.to_string()),
        );
    }
    serde_json::to_string(&adjusted)
        .map_err(|error| format!("L2 pack cache responseJson rewrite failed: {error}"))
}

fn validate_cached_context_finalization(
    parsed: &serde_json::Value,
    canonical_text: &str,
    output_options: ContextPackOutputOptions,
) -> Result<(), String> {
    let identity = parsed.pointer("/data/pack/snapshotIdentity");
    let hash = parsed
        .pointer("/data/pack/hash")
        .and_then(serde_json::Value::as_str);
    if hash.is_none()
        || identity
            .and_then(|value| value.get("version"))
            .and_then(serde_json::Value::as_u64)
            != Some(u64::from(crate::pack::PACK_SNAPSHOT_IDENTITY_VERSION))
        || identity
            .and_then(|value| value.get("inputSchema"))
            .and_then(serde_json::Value::as_str)
            != Some(crate::pack::PACK_HASH_INPUT_SCHEMA_V7)
        || identity
            .and_then(|value| value.get("digest"))
            .and_then(serde_json::Value::as_str)
            != hash
    {
        return Err("L2 pack cache responseJson is missing a finalized v7 identity".to_owned());
    }
    match (
        output_options.include_rendered_text,
        parsed.pointer("/data/pack/text"),
    ) {
        (true, Some(serde_json::Value::String(text))) if text == canonical_text => {}
        (false, None) => {}
        _ => {
            return Err(
                "L2 pack cache responseJson text does not match its finalized output policy"
                    .to_owned(),
            );
        }
    }
    let components = identity
        .and_then(|value| value.get("components"))
        .ok_or_else(|| "L2 pack cache v7 identity is missing component digests".to_owned())?;
    let read_digest = |name| -> Result<String, String> {
        components
            .get(name)
            .and_then(serde_json::Value::as_str)
            .filter(|value| {
                value.strip_prefix("blake3:").is_some_and(|hex| {
                    hex.len() == 64
                        && hex
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                })
            })
            .map(str::to_owned)
            .ok_or_else(|| "L2 pack cache v7 identity has an invalid component digest".to_owned())
    };
    let digests = crate::pack::PackHashComponentDigests {
        request: read_digest("request")?,
        reference_time: read_digest("referenceTime")?,
        quality_scoring: read_digest("qualityScoring")?,
        items: read_digest("items")?,
        omitted: read_digest("omitted")?,
        degraded: read_digest("degraded")?,
        coordination: read_digest("coordination")?,
        rendered_text: read_digest("renderedText")?,
        effective_config: read_digest("effectiveConfig")?,
        store_scopes: read_digest("storeScopes")?,
    };
    let composite = compute_pack_hash_composite(&digests, output_options.include_skipped);
    if Some(composite.as_str()) != hash {
        return Err("L2 pack cache v7 composite does not match its component digests".to_owned());
    }
    // `composite` equals the stored hash here, so it names the footer.
    let footer = crate::pack::context_markdown_identity_footer(
        crate::models::RESPONSE_SCHEMA_V2,
        &composite,
    );
    let body = canonical_text
        .strip_suffix(&footer)
        .ok_or_else(|| "L2 pack cache canonical text has an invalid identity footer".to_owned())?;
    // Only the terminal footer produced by the typed renderer is replaced.
    // Identical-looking strings inside query or memory text are untouched.
    let canonical_text = format!(
        "{body}{}",
        crate::pack::context_markdown_identity_footer(
            crate::models::RESPONSE_SCHEMA_V2,
            crate::pack::PACK_HASH_TEXT_FOOTER_PLACEHOLDER,
        )
    );
    let mut hasher = pack_hash_component_hasher("rendered_text");
    hash_labeled_bytes(&mut hasher, "text", canonical_text.as_bytes());
    let digest = finalize_blake3(hasher);
    if digests.rendered_text != digest {
        return Err("L2 pack cache canonical text does not match its v7 text digest".to_owned());
    }
    Ok(())
}

fn context_pack_l2_cached_search_advisory_snapshot(
    payload: &serde_json::Value,
) -> Result<ContextSearchAdvisorySnapshot, String> {
    let snapshot = payload
        .get("searchAdvisorySnapshot")
        .ok_or_else(|| "L2 pack cache payload is missing searchAdvisorySnapshot".to_owned())?;
    ContextSearchAdvisorySnapshot::from_cache_json(snapshot)
}

fn context_pack_l2_cached_source_mode_metadata(
    payload: &serde_json::Value,
    options: &ContextPackOptions,
) -> ContextPackL2SourceModeMetadata {
    let Some(source_mode) = payload.get("sourceMode") else {
        return ContextPackL2SourceModeMetadata::from_options(options);
    };
    let requested = source_mode
        .get("requested")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_cached_search_source_mode)
        .unwrap_or(options.source_mode);
    let applied = source_mode
        .get("applied")
        .and_then(serde_json::Value::as_str)
        .and_then(parse_cached_search_source_mode)
        .unwrap_or(requested);
    let strict = source_mode
        .get("strict")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(options.strict_source_mode);
    let fallback = source_mode
        .get("fallback")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(requested != applied);
    ContextPackL2SourceModeMetadata {
        requested,
        applied,
        strict,
        fallback,
    }
}

fn parse_cached_search_source_mode(value: &str) -> Option<SearchSourceMode> {
    match value {
        "lexical_only" => Some(SearchSourceMode::LexicalOnly),
        "semantic_only" => Some(SearchSourceMode::SemanticOnly),
        "hybrid" => Some(SearchSourceMode::Hybrid),
        _ => None,
    }
}

fn context_pack_l2_hit_performance_json(
    command: &'static str,
    options: &ContextPackOptions,
    request: &ContextRequest,
    trace: &ContextPerformanceTrace,
    cache_hit: ContextPackL2HitCacheMetadata<'_>,
) -> serde_json::Value {
    serde_json::json!({
        "schema": PERFORMANCE_EXPLAIN_SCHEMA_V1,
        "success": true,
        "data": {
            "command": command,
            "query": query_observation_json(&request.query),
            "queryPlan": {
                "retrievalMode": options.speed.as_str(),
                "requestedCandidatePool": request.candidate_pool,
                "maxResults": request.max_results,
                "effectiveCandidatePool": request.candidate_pool,
                "maxTokens": request.budget.max_tokens(),
                "profile": request.effective_profile_name(),
                "filtersApplied": !options.filters.is_empty()
                    || options.as_of.is_some()
                    || options.include_expired
                    || options.include_future
                    || options.include_stale,
                "sourceModeRequested": cache_hit.source_mode.requested.as_str(),
                "sourceModeApplied": cache_hit.source_mode.applied.as_str(),
                "strictSourceMode": cache_hit.source_mode.strict,
                "fallbackApplied": cache_hit.source_mode.fallback,
                "memoryScope": options.memory_scope.as_str(),
                "strictScope": options.strict_scope,
            },
            "dbReads": context_db_reads_json(trace),
            "cache": {
                "status": "hit",
                "tier": "l2",
                "key": cache_hit.key,
                "byteLen": cache_hit.byte_len,
                "compressed": cache_hit.compression.is_some(),
                "compressedBytes": cache_hit.compression.map(|compression| compression.compressed_bytes),
                "uncompressedBytes": cache_hit.compression
                    .map(|compression| compression.uncompressed_bytes)
                    .unwrap_or(cache_hit.byte_len),
                "dictionaryId": cache_hit.compression
                    .and_then(|compression| compression.dictionary_id.as_deref()),
                "decompressionLatencyMs": cache_hit.compression
                    .map(|compression| compression.decompression_latency_ms),
                "selectedItemsUnaffected": true,
            },
            "timings": trace.timings.iter().map(performance_timing_json).collect::<Vec<_>>(),
            "fallbacks": [],
            "redaction": performance_redaction_json(),
        },
    })
}

/// The lookup's `corruption` phase and this code use the same rule
/// ([`PackL2CacheMissReason::is_corruption`]), so they cannot disagree.
const fn pack_l2_miss_is_corruption(miss: &PackL2CacheMiss) -> bool {
    miss.reason.is_corruption()
}

fn pack_l2_miss_reason(reason: &PackL2CacheMissReason) -> String {
    match reason {
        PackL2CacheMissReason::NotFound => "not_found".to_string(),
        PackL2CacheMissReason::Expired {
            stored_at_epoch_seconds,
        } => format!("expired stored_at_epoch_seconds={stored_at_epoch_seconds}"),
        PackL2CacheMissReason::Corrupt(message) => format!("corrupt {message}"),
        PackL2CacheMissReason::BodyHashMismatch { expected, actual } => {
            format!("body_hash_mismatch expected={expected} actual={actual}")
        }
        PackL2CacheMissReason::KeyMismatch { stored_key } => {
            format!("key_mismatch stored_key={stored_key}")
        }
        PackL2CacheMissReason::TooLarge {
            byte_len,
            max_entry_bytes,
        } => format!("too_large byte_len={byte_len} max_entry_bytes={max_entry_bytes}"),
        PackL2CacheMissReason::CompressionDictionaryMissing { dictionary_id } => {
            format!("compression_dictionary_missing dictionary_id={dictionary_id}")
        }
        PackL2CacheMissReason::CompressionDictionaryCorrupt {
            dictionary_id,
            message,
        } => {
            format!("compression_dictionary_corrupt dictionary_id={dictionary_id} {message}")
        }
        PackL2CacheMissReason::CompressionDecode { message } => {
            format!("compression_decode {message}")
        }
    }
}

fn pack_l2_write_outcome(outcome: &PackL2WriteOutcome) -> &'static str {
    match outcome {
        PackL2WriteOutcome::Stored => "stored",
        PackL2WriteOutcome::SkippedTooLarge { .. } => "skipped_too_large",
    }
}

/// A lookup or write error from the cache module. That module has already
/// emitted the matching `unavailable` phase, so this adds only the code.
fn push_pack_l2_cache_error(
    degraded: &mut Vec<ContextResponseDegradation>,
    error: PackL2CacheError,
) {
    push_pack_l2_unavailable_degradation(
        degraded,
        format!("L2 pack cache was unavailable; assembled fresh context instead: {error}"),
    );
}

/// `l2_pack_cache_unavailable` for a failure the cache module never saw (key
/// preparation), with its own `phase=unavailable` event (bd-ndzfg.4). The
/// cache key is not known yet at that point, so the event's key is empty.
fn push_pack_l2_unavailable(degraded: &mut Vec<ContextResponseDegradation>, message: String) {
    crate::cache::pack_l2::trace_pack_l2("unavailable", "", &message);
    push_pack_l2_unavailable_degradation(degraded, message);
}

fn push_pack_l2_unavailable_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    message: String,
) {
    let message = if message.contains("assembled fresh context") {
        message
    } else {
        format!("{message}; assembled fresh context instead.")
    };
    push_degradation(
        degraded,
        "l2_pack_cache_unavailable",
        ContextResponseSeverity::Low,
        message,
        Some("Check [cache.pack_l2] configuration and cache directory permissions.".to_string()),
    );
}

/// `l2_pack_cache_corruption` for a hit this module rejects AFTER the lookup,
/// with its own `phase=corruption` event (bd-ndzfg.4). The lookup's terminal
/// phase was `hit`, and it stays the only terminal phase of that lookup.
fn push_pack_l2_corruption(
    degraded: &mut Vec<ContextResponseDegradation>,
    key: &str,
    message: String,
) {
    crate::cache::pack_l2::trace_pack_l2("corruption", key, &message);
    push_pack_l2_corruption_degradation(degraded, message);
}

fn push_pack_l2_corruption_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    message: String,
) {
    let message = if message.contains("rejected") {
        message
    } else {
        format!("L2 pack cache entry rejected: {message}")
    };
    push_degradation(
        degraded,
        "l2_pack_cache_corruption",
        ContextResponseSeverity::Low,
        message,
        Some("Remove the corrupt cache entry or lower the L2 cache TTL.".to_string()),
    );
}

fn blake3_u64(hasher: blake3::Hasher) -> u64 {
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest.as_bytes()[..8]);
    u64::from_le_bytes(bytes)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PackL2CacheKeyInput {
    pub(crate) workspace_id: String,
    pub(crate) database_identity: Vec<u8>,
    pub(crate) database_generation: u64,
    pub(crate) index_generation: u64,
    pub(crate) graph_generation: Option<u64>,
    pub(crate) embed_backend: EmbedBackend,
    pub(crate) redaction_level: RedactionLevel,
    pub(crate) request: ContextRequest,
    pub(crate) output_options: ContextPackOutputOptions,
    pub(crate) include_legacy_selection_certificate: bool,
    pub(crate) memory_scope: MemoryScope,
    pub(crate) strict_scope: bool,
    pub(crate) source_mode: crate::core::search::SearchSourceMode,
    pub(crate) strict_source_mode: bool,
    pub(crate) context_feature_flags_hash: String,
    pub(crate) personalization_generation: Option<u64>,
}

pub(crate) fn compute_pack_l2_cache_key(input: &PackL2CacheKeyInput) -> String {
    let mut hasher = blake3::Hasher::new();
    hash_labeled_bytes(
        &mut hasher,
        "schema",
        PACK_L2_CACHE_KEY_SCHEMA_V12.as_bytes(),
    );
    hash_labeled_bytes(&mut hasher, "workspace_id", input.workspace_id.as_bytes());
    hash_labeled_bytes(&mut hasher, "database_identity", &input.database_identity);
    hash_labeled_u64(
        &mut hasher,
        "database_generation",
        input.database_generation,
    );
    hash_labeled_u64(&mut hasher, "index_generation", input.index_generation);
    hash_labeled_optional_u64(&mut hasher, "graph_generation", input.graph_generation);
    hash_labeled_bytes(
        &mut hasher,
        "embed_backend",
        input.embed_backend.as_str().as_bytes(),
    );
    hash_labeled_bytes(
        &mut hasher,
        "redaction_level",
        input.redaction_level.as_str().as_bytes(),
    );
    hash_labeled_bytes(&mut hasher, "query", input.request.query.as_bytes());
    hash_pack_reference_time(&mut hasher, input.request.reference_time);
    hash_labeled_optional_bytes(
        &mut hasher,
        "quality_scoring_policy",
        input
            .request
            .quality_scoring_policy
            .as_deref()
            .map(str::as_bytes),
    );
    if let Some(identity) = &input.request.bead_affinity_identity {
        hash_labeled_bytes(&mut hasher, "bead_affinity", identity.as_bytes());
    }
    hash_labeled_bytes(
        &mut hasher,
        "effective_config",
        compute_pack_effective_config_digest(&input.request).as_bytes(),
    );
    hash_labeled_bytes(
        &mut hasher,
        "store_scopes",
        compute_pack_store_scopes_digest(&input.request).as_bytes(),
    );
    hash_labeled_bytes(
        &mut hasher,
        "context_profile",
        input.request.profile.as_str().as_bytes(),
    );
    if let Some(named) = input.request.named_profile() {
        hash_labeled_bytes(
            &mut hasher,
            "named_context_profile.name",
            named.name.as_bytes(),
        );
        hash_labeled_bytes(
            &mut hasher,
            "named_context_profile.policy_digest",
            named.policy_digest.as_bytes(),
        );
    }
    hash_labeled_u64(
        &mut hasher,
        "max_tokens",
        u64::from(input.request.budget.max_tokens()),
    );
    hash_labeled_u64(
        &mut hasher,
        "candidate_pool",
        u64::from(input.request.candidate_pool),
    );
    hash_labeled_optional_u64(
        &mut hasher,
        "max_results",
        input.request.max_results.map(u64::from),
    );
    task_paths::hash(&mut hasher, &input.request.task_paths);
    hash_labeled_u64(
        &mut hasher,
        "section_count",
        input.request.sections.len() as u64,
    );
    for section in &input.request.sections {
        hash_labeled_bytes(&mut hasher, "section", section.as_str().as_bytes());
    }
    hash_labeled_bytes(
        &mut hasher,
        "output_profile",
        input.output_options.profile.as_str().as_bytes(),
    );
    hash_labeled_bytes(
        &mut hasher,
        "resource_profile",
        input.output_options.resource_profile.as_str().as_bytes(),
    );
    hash_labeled_bool(
        &mut hasher,
        "cache_json_response",
        input.output_options.cache_json_response,
    );
    hash_labeled_bool(
        &mut hasher,
        "include_coverage_fill",
        input.output_options.include_coverage_fill,
    );
    hash_labeled_bool(
        &mut hasher,
        "include_rendered_text",
        input.output_options.include_rendered_text,
    );
    hash_labeled_bool(
        &mut hasher,
        "include_skipped",
        input.output_options.include_skipped,
    );
    hash_labeled_bool(
        &mut hasher,
        "include_meta",
        input.output_options.include_meta,
    );
    hash_labeled_bool(
        &mut hasher,
        "include_verbose_meta",
        input.output_options.include_verbose_meta,
    );
    hash_labeled_bool(
        &mut hasher,
        "include_non_affecting_degradations",
        input.output_options.include_non_affecting_degradations,
    );
    hash_labeled_bool(
        &mut hasher,
        "include_legacy_selection_certificate",
        input.include_legacy_selection_certificate,
    );
    hash_labeled_bytes(
        &mut hasher,
        "memory_scope",
        input.memory_scope.as_str().as_bytes(),
    );
    hash_labeled_bool(&mut hasher, "strict_scope", input.strict_scope);
    hash_labeled_bytes(
        &mut hasher,
        "source_mode",
        input.source_mode.as_str().as_bytes(),
    );
    hash_labeled_bool(&mut hasher, "strict_source_mode", input.strict_source_mode);
    hash_labeled_bytes(
        &mut hasher,
        "context_feature_flags_hash",
        input.context_feature_flags_hash.as_bytes(),
    );
    hash_labeled_optional_u64(
        &mut hasher,
        "personalization_generation",
        input.personalization_generation,
    );
    finalize_blake3(hasher)
}

#[allow(dead_code, reason = "staged for bd-ndzfg.3 L2 cache wiring")]
fn hash_labeled_bytes(hasher: &mut blake3::Hasher, label: &str, value: &[u8]) {
    hasher.update(&(label.len() as u64).to_le_bytes());
    hasher.update(label.as_bytes());
    hasher.update(&(value.len() as u64).to_le_bytes());
    hasher.update(value);
}

#[allow(dead_code, reason = "staged for bd-ndzfg.3 L2 cache wiring")]
fn hash_labeled_u64(hasher: &mut blake3::Hasher, label: &str, value: u64) {
    hash_labeled_bytes(hasher, label, &value.to_le_bytes());
}

#[allow(dead_code, reason = "staged for bd-ndzfg.3 L2 cache wiring")]
fn hash_labeled_optional_u64(hasher: &mut blake3::Hasher, label: &str, value: Option<u64>) {
    match value {
        Some(value) => {
            hash_labeled_bool(hasher, &format!("{label}.present"), true);
            hash_labeled_u64(hasher, label, value);
        }
        None => {
            hash_labeled_bool(hasher, &format!("{label}.present"), false);
        }
    }
}

#[allow(dead_code, reason = "staged for bd-ndzfg.3 L2 cache wiring")]
fn hash_labeled_bool(hasher: &mut blake3::Hasher, label: &str, value: bool) {
    hash_labeled_bytes(hasher, label, &[u8::from(value)]);
}

/// Compute the canonical context-pack hash for a draft + request +
/// degraded set, using default output options.
///
/// Exposed (bd-8k08y) so the arena parity harness in
/// `tests/arena_parity_golden.rs` can drive the response/hash path
/// directly rather than only asserting `PackDraft` and
/// `render_context_markdown` byte-equality. The hash is deterministic
/// over `(request, draft, degraded, default ContextPackOutputOptions,
/// no coordination, no read snapshot)`; arena allocation strategy does
/// not participate in any of those inputs. Its renderer uses the default
/// hash-fallback backend and no analysis or DNA; production finalizes the
/// actual response metadata before persistence instead.
pub fn compute_pack_hash(
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
) -> String {
    compute_pack_hash_with_output_options(
        request,
        draft,
        degraded,
        ContextPackOutputOptions::default(),
    )
}

fn compute_pack_hash_with_output_options(
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    output_options: ContextPackOutputOptions,
) -> String {
    compute_pack_hash_with_output_options_and_coordination(
        request,
        draft,
        degraded,
        output_options,
        None,
    )
}

fn compute_pack_hash_with_output_options_and_coordination(
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    output_options: ContextPackOutputOptions,
    coordination: Option<&PackCoordinationSnapshot>,
) -> String {
    compute_pack_hash_with_output_options_coordination_and_snapshot(
        request,
        draft,
        degraded,
        output_options,
        coordination,
        None,
    )
}

fn compute_pack_hash_with_output_options_coordination_and_snapshot(
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    output_options: ContextPackOutputOptions,
    coordination: Option<&PackCoordinationSnapshot>,
    read_snapshot_generation: Option<u64>,
) -> String {
    compute_pack_hash_with_output_options_coordination_snapshot_and_lens(
        request,
        draft,
        degraded,
        output_options,
        coordination,
        read_snapshot_generation,
        None,
    )
}

fn compute_pack_hash_with_output_options_coordination_snapshot_and_lens(
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    output_options: ContextPackOutputOptions,
    coordination: Option<&PackCoordinationSnapshot>,
    read_snapshot_generation: Option<u64>,
    task_lens: Option<&ContextTaskLens>,
) -> String {
    let components = compute_pack_hash_components(
        request,
        draft,
        degraded,
        output_options,
        coordination,
        read_snapshot_generation,
        task_lens,
    );
    log_pack_hash_components(&components);
    components.composite_hash
}

/// Freeze the complete canonical prompt and its v7 identity together. All
/// canonical attachments must be present before this boundary. Later delivery
/// notices may extend the envelope but cannot change the persisted prompt.
fn finalize_context_response(
    response: &mut ContextResponse,
    output_options: ContextPackOutputOptions,
    read_snapshot_generation: Option<u64>,
    task_lens: Option<&ContextTaskLens>,
) {
    let components = compute_context_pack_hash_components(
        &crate::pack::ContextMarkdownInput::from(&*response),
        output_options,
        read_snapshot_generation,
        task_lens,
    );
    log_pack_hash_components(&components);
    let PackHashComponents {
        digests,
        composite_hash,
        rendered_text: mut finalized_text,
    } = components;
    response.data.pack.hash = Some(composite_hash.clone());
    response.data.pack_hash_components = Some(digests);
    let placeholder_footer = crate::pack::context_markdown_identity_footer(
        response.schema,
        crate::pack::PACK_HASH_TEXT_FOOTER_PLACEHOLDER,
    );
    // Hashing has already rendered the complete canonical prompt. Replace only
    // its typed terminal footer, preserving identical-looking source text and
    // avoiding a second pass over every item, provenance entry and DNA block.
    if let Some(body_len) = finalized_text
        .strip_suffix(&placeholder_footer)
        .map(str::len)
    {
        finalized_text.truncate(body_len);
        finalized_text.push_str(&crate::pack::context_markdown_identity_footer(
            response.schema,
            &composite_hash,
        ));
    } else {
        // Keep the established renderer as a correctness fallback if a future
        // rendering attachment no longer preserves the terminal footer.
        finalized_text = crate::output::render_context_markdown_for_finalization(
            &crate::pack::ContextMarkdownInput::from(&*response),
            output_options.include_non_affecting_degradations,
            &composite_hash,
        );
    }
    response.data.finalized_text = Some(finalized_text);
    if let Some(profile) = response.data.agent_profile.as_mut() {
        set_agent_profile_base_pack_hash(profile, response.data.pack.hash.as_deref());
    }
}

#[derive(Debug)]
struct PackHashComponents {
    digests: crate::pack::PackHashComponentDigests,
    composite_hash: String,
    rendered_text: String,
}

/// Default metadata for the public draft-hash builder. Production finalizes
/// the full response through `compute_context_pack_hash_components` instead.
fn compute_pack_hash_components(
    request: &ContextRequest,
    draft: &crate::pack::PackDraft,
    degraded: &[ContextResponseDegradation],
    output_options: ContextPackOutputOptions,
    coordination: Option<&PackCoordinationSnapshot>,
    read_snapshot_generation: Option<u64>,
    task_lens: Option<&ContextTaskLens>,
) -> PackHashComponents {
    compute_context_pack_hash_components(
        &crate::pack::ContextMarkdownInput {
            schema: crate::models::RESPONSE_SCHEMA_V2,
            request,
            pack: draft,
            degraded,
            embed_backend: EmbedBackend::HashFallback,
            consensus: &[],
            conflicts: &[],
            coordination,
            pack_dna: None,
        },
        output_options,
        read_snapshot_generation,
        task_lens,
    )
}

/// The v7 pack hash (ADR 0087 §4, §7, §8).
///
/// Each component is its own blake3 hasher, opened with the input schema tag
/// and the component name, over labeled, length-prefixed fields only
/// (`hash_labeled_*`), so no two field sequences can feed the same bytes. The
/// composite hashes the schema tag and the tagged component digests, never raw
/// fields, which is what lets a differing composite name the component that
/// differs. The actual output renderer binds its backend, analysis, DNA and
/// filtered degradations, with only the typed footer hash value replaced by
/// the declared placeholder. Text is bound even when JSON omits `pack.text`:
/// the same canonical prompt remains available to Markdown consumers.
fn compute_context_pack_hash_components(
    input: &crate::pack::ContextMarkdownInput<'_>,
    output_options: ContextPackOutputOptions,
    read_snapshot_generation: Option<u64>,
    task_lens: Option<&ContextTaskLens>,
) -> PackHashComponents {
    let request = input.request;
    let draft = input.pack;
    let canonical_degraded = canonical_pack_hash_degraded(input.degraded);

    let mut request_hasher = pack_hash_component_hasher("request");
    hash_labeled_bytes(&mut request_hasher, "query", request.query.as_bytes());
    hash_labeled_bytes(
        &mut request_hasher,
        "profile",
        request.profile.as_str().as_bytes(),
    );
    if let Some(named) = request.named_profile() {
        hash_labeled_bytes(
            &mut request_hasher,
            "named_context_profile.name",
            named.name.as_bytes(),
        );
        hash_labeled_bytes(
            &mut request_hasher,
            "named_context_profile.policy_digest",
            named.policy_digest.as_bytes(),
        );
    }
    hash_labeled_u64(
        &mut request_hasher,
        "budget.max_tokens",
        u64::from(request.budget.max_tokens()),
    );
    hash_labeled_bytes(
        &mut request_hasher,
        "output.profile",
        output_options.profile.as_str().as_bytes(),
    );
    hash_labeled_bytes(
        &mut request_hasher,
        "output.resource_profile",
        output_options.resource_profile.as_str().as_bytes(),
    );
    for (label, value) in [
        (
            "output.include_coverage_fill",
            output_options.include_coverage_fill,
        ),
        (
            "output.include_rendered_text",
            output_options.include_rendered_text,
        ),
        ("output.include_skipped", output_options.include_skipped),
        ("output.include_meta", output_options.include_meta),
        (
            "output.include_verbose_meta",
            output_options.include_verbose_meta,
        ),
        (
            "output.include_non_affecting_degradations",
            output_options.include_non_affecting_degradations,
        ),
        ("output.include_pack_dna", output_options.include_pack_dna),
    ] {
        hash_labeled_bool(&mut request_hasher, label, value);
    }
    hash_labeled_optional_u64(
        &mut request_hasher,
        "read_snapshot_generation",
        read_snapshot_generation,
    );
    hash_context_task_lens(&mut request_hasher, task_lens);
    task_paths::hash(&mut request_hasher, &request.task_paths);
    // Do not add an absent marker: requests without bead context retain their
    // exact historical hash. Opt-in requests bind the captured scoring inputs.
    if let Some(identity) = &request.bead_affinity_identity {
        hash_labeled_bytes(&mut request_hasher, "bead_affinity", identity.as_bytes());
    }

    let mut reference_time_hasher = pack_hash_component_hasher("reference_time");
    hash_pack_reference_time(&mut reference_time_hasher, request.reference_time);

    let mut quality_scoring_hasher = pack_hash_component_hasher("quality_scoring");
    hash_labeled_optional_bytes(
        &mut quality_scoring_hasher,
        "policy",
        request.quality_scoring_policy.as_deref().map(str::as_bytes),
    );

    let mut items_hasher = pack_hash_component_hasher("items");
    hash_labeled_u64(
        &mut items_hasher,
        "used_tokens",
        u64::from(draft.used_tokens),
    );
    hash_labeled_count(&mut items_hasher, "item.count", draft.items.len());
    for item in &draft.items {
        hash_pack_hash_item(&mut items_hasher, item);
    }
    hash_labeled_count(
        &mut items_hasher,
        "evidence.count",
        draft.evidence_items.len(),
    );
    for item in &draft.evidence_items {
        hash_pack_hash_evidence_item(&mut items_hasher, item);
    }
    // Packs without native rules keep their historical hash bytes.
    if !draft.rule_items.is_empty() {
        hash_labeled_count(&mut items_hasher, "rule.count", draft.rule_items.len());
        for item in &draft.rule_items {
            hash_pack_hash_rule_item(&mut items_hasher, item);
        }
    }

    let mut omitted_hasher = pack_hash_component_hasher("omitted");
    hash_labeled_count(&mut omitted_hasher, "omission.count", draft.omitted.len());
    for omission in &draft.omitted {
        hash_labeled_bytes(
            &mut omitted_hasher,
            "omission.memory_id",
            omission.memory_id.to_string().as_bytes(),
        );
        hash_labeled_u64(
            &mut omitted_hasher,
            "omission.estimated_tokens",
            u64::from(omission.estimated_tokens),
        );
        hash_labeled_bytes(
            &mut omitted_hasher,
            "omission.reason",
            omission.reason.as_str().as_bytes(),
        );
        hash_attempt_family_multiplicity(
            &mut omitted_hasher,
            omission.attempt_family_multiplicity.as_ref(),
        );
    }

    let mut degraded_hasher = pack_hash_component_hasher("degraded");
    hash_labeled_count(
        &mut degraded_hasher,
        "degradation.count",
        canonical_degraded.len(),
    );
    for degradation in &canonical_degraded {
        hash_labeled_bytes(
            &mut degraded_hasher,
            "degradation.code",
            degradation.code.as_bytes(),
        );
        hash_labeled_bytes(
            &mut degraded_hasher,
            "degradation.severity",
            degradation.severity.as_str().as_bytes(),
        );
        hash_labeled_bytes(
            &mut degraded_hasher,
            "degradation.message",
            degradation.message.as_bytes(),
        );
        hash_labeled_optional_bytes(
            &mut degraded_hasher,
            "degradation.repair",
            degradation.repair.as_deref().map(str::as_bytes),
        );
    }

    let mut coordination_hasher = pack_hash_component_hasher("coordination");
    let coordination_input = input.coordination.map(coordination_snapshot_hash_input);
    hash_labeled_optional_bytes(
        &mut coordination_hasher,
        "coordination.snapshot",
        coordination_input.as_deref().map(str::as_bytes),
    );

    let rendered_text = crate::output::render_context_markdown_for_finalization(
        input,
        output_options.include_non_affecting_degradations,
        crate::pack::PACK_HASH_TEXT_FOOTER_PLACEHOLDER,
    );
    let mut rendered_text_hasher = pack_hash_component_hasher("rendered_text");
    hash_labeled_bytes(&mut rendered_text_hasher, "text", rendered_text.as_bytes());

    let digests = crate::pack::PackHashComponentDigests {
        request: finalize_blake3(request_hasher),
        reference_time: finalize_blake3(reference_time_hasher),
        quality_scoring: finalize_blake3(quality_scoring_hasher),
        items: finalize_blake3(items_hasher),
        omitted: finalize_blake3(omitted_hasher),
        degraded: finalize_blake3(degraded_hasher),
        coordination: finalize_blake3(coordination_hasher),
        rendered_text: finalize_blake3(rendered_text_hasher),
        effective_config: compute_pack_effective_config_digest(request),
        store_scopes: compute_pack_store_scopes_digest(request),
    };

    PackHashComponents {
        composite_hash: compute_pack_hash_composite(&digests, output_options.include_skipped),
        digests,
        rendered_text,
    }
}

/// Fresh assembly and L2 replay share exactly the same component membership.
fn compute_pack_hash_composite(
    digests: &crate::pack::PackHashComponentDigests,
    include_skipped: bool,
) -> String {
    let mut composite_hasher = blake3::Hasher::new();
    hash_labeled_bytes(
        &mut composite_hasher,
        "schema",
        crate::pack::PACK_HASH_INPUT_SCHEMA_V7.as_bytes(),
    );
    hash_labeled_bytes(&mut composite_hasher, "request", digests.request.as_bytes());
    hash_labeled_bytes(
        &mut composite_hasher,
        "reference_time",
        digests.reference_time.as_bytes(),
    );
    hash_labeled_bytes(
        &mut composite_hasher,
        "quality_scoring",
        digests.quality_scoring.as_bytes(),
    );
    hash_labeled_bytes(&mut composite_hasher, "items", digests.items.as_bytes());
    if include_skipped {
        hash_labeled_bytes(&mut composite_hasher, "omitted", digests.omitted.as_bytes());
    }
    hash_labeled_bytes(
        &mut composite_hasher,
        "degraded",
        digests.degraded.as_bytes(),
    );
    hash_labeled_bytes(
        &mut composite_hasher,
        "coordination",
        digests.coordination.as_bytes(),
    );
    hash_labeled_bytes(
        &mut composite_hasher,
        "rendered_text",
        digests.rendered_text.as_bytes(),
    );
    hash_labeled_bytes(
        &mut composite_hasher,
        "effective_config",
        digests.effective_config.as_bytes(),
    );
    hash_labeled_bytes(
        &mut composite_hasher,
        "store_scopes",
        digests.store_scopes.as_bytes(),
    );

    finalize_blake3(composite_hasher)
}

/// The degraded set the pack hash binds (ADR 0087 §4): non-canonical
/// telemetry codes are dropped, the rest sorted by (code, severity, message,
/// repair) with exact duplicates removed. Emission order and repetition are
/// presentation, and timing is telemetry, so neither can fork `pack.hash`,
/// whichever finalization call site passes them in.
fn canonical_pack_hash_degraded(
    degraded: &[ContextResponseDegradation],
) -> Vec<ContextResponseDegradation> {
    let mut canonical: Vec<ContextResponseDegradation> = degraded
        .iter()
        .filter(|entry| !crate::pack::is_non_canonical_telemetry_degradation_code(&entry.code))
        .map(|entry| ContextResponseDegradation {
            code: entry.code.clone(),
            severity: entry.severity,
            message: entry.pack_message().to_owned(),
            repair: entry.repair.clone(),
        })
        .collect();
    canonical.sort_by(|left, right| {
        left.code
            .cmp(&right.code)
            .then_with(|| left.severity.as_str().cmp(right.severity.as_str()))
            .then_with(|| left.message.cmp(&right.message))
            .then_with(|| left.repair.cmp(&right.repair))
    });
    canonical.dedup();
    canonical
}

fn pack_hash_component_hasher(component: &str) -> blake3::Hasher {
    let mut hasher = blake3::Hasher::new();
    hash_labeled_bytes(
        &mut hasher,
        "schema",
        crate::pack::PACK_HASH_INPUT_SCHEMA_V7.as_bytes(),
    );
    hash_labeled_bytes(&mut hasher, "component", component.as_bytes());
    hasher
}

fn hash_labeled_count(hasher: &mut blake3::Hasher, label: &str, count: usize) {
    hash_labeled_u64(hasher, label, u64::try_from(count).unwrap_or(u64::MAX));
}

fn hash_pack_reference_time(hasher: &mut blake3::Hasher, reference_time: Option<DateTime<Utc>>) {
    if let Some(instant) = reference_time {
        hash_labeled_bytes(hasher, "mode", b"explicit");
        let canonical = crate::pack::canonical_pack_reference_time(instant)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        hash_labeled_bytes(hasher, "instant", canonical.as_bytes());
    } else {
        hash_labeled_bytes(hasher, "mode", b"wall_clock");
    }
}

fn hash_labeled_optional_bytes(hasher: &mut blake3::Hasher, label: &str, value: Option<&[u8]>) {
    hash_labeled_bool(hasher, &format!("{label}.present"), value.is_some());
    if let Some(value) = value {
        hash_labeled_bytes(hasher, label, value);
    }
}

/// S1 binds addressed stores and scope eligibility independently of selected
/// content. Only digests reach the response; paths and producer names do not.
fn compute_pack_store_scopes_digest(request: &ContextRequest) -> String {
    let mut hasher = pack_hash_component_hasher("store_scopes");
    hash_labeled_optional_bytes(
        &mut hasher,
        "runtime_scopes",
        request.store_scope_identity.as_deref().map(str::as_bytes),
    );
    if let Some(authz) = &request.authz_capability_identity {
        hash_labeled_bytes(&mut hasher, "authz_capability", authz.as_bytes());
    }
    finalize_blake3(hasher)
}

#[derive(Clone, Debug)]
struct ContextStoreScopeBinding {
    address_digest: String,
    workspace_address_digest: String,
    workspace_id: Option<String>,
    binding_available: bool,
}

fn context_store_address_digest(path: &Path) -> String {
    // Address identity survives ordinary writes and resolvable path aliases.
    // Size, mtime and inode are deliberately absent: this is not a content root
    // or the stronger, process-local L2 replacement guard.
    let canonical = path
        .canonicalize()
        .unwrap_or_else(|_| std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()));
    let mut hasher = blake3::Hasher::new();
    hash_labeled_bytes(&mut hasher, "schema", b"ee.pack.store_address.v1");
    hash_labeled_bytes(
        &mut hasher,
        "path",
        canonical.as_os_str().as_encoded_bytes(),
    );
    finalize_blake3(hasher)
}

fn context_store_scope_identity(
    options: &ContextPackOptions,
    database_path: &Path,
    connection: &DbConnection,
    scope: &MemoryScopeContext,
) -> Result<String, ContextPackError> {
    let workspace = crate::core::workspace::addressed_workspace_row(
        connection,
        &options.workspace_path,
        database_path,
    )
    .map_err(|error| ContextPackError::Storage(error.to_string()))?;
    let workspace = ContextStoreScopeBinding {
        address_digest: context_store_address_digest(database_path),
        workspace_address_digest: context_store_address_digest(&options.workspace_path),
        workspace_id: workspace.map(|row| row.id),
        binding_available: true,
    };
    let (global_posture, global) = context_global_store_scope(options);
    Ok(hash_context_store_scopes(
        &workspace,
        scope,
        global_posture,
        global.as_ref(),
    ))
}

fn context_global_store_scope(
    options: &ContextPackOptions,
) -> (&'static str, Option<ContextStoreScopeBinding>) {
    if !matches!(
        options.memory_scope,
        MemoryScope::Swarm | MemoryScope::Workspace | MemoryScope::Global
    ) {
        return ("outside_scope", None);
    }
    let Ok(paths) = crate::core::global_store::default_global_store_paths_from_env() else {
        return ("path_unavailable", None);
    };
    let Ok(policy) = crate::config::workspace_memory_policy(&options.workspace_path) else {
        return ("policy_unavailable", None);
    };
    context_global_store_scope_for_paths(&paths, &policy, options.no_global)
}

fn context_global_store_scope_for_paths(
    paths: &crate::core::global_store::GlobalStorePaths,
    policy: &crate::config::MemoryConfig,
    no_global: bool,
) -> (&'static str, Option<ContextStoreScopeBinding>) {
    let inclusion = crate::core::global_store::resolve_global_inclusion(
        &crate::core::global_store::GlobalInclusionInput {
            store_present: paths.database_path.exists(),
            participating: policy.participate.unwrap_or(true),
            config_enabled: policy.include_global.unwrap_or(true),
            no_global_flag: no_global,
        },
    );
    if !inclusion.included {
        // Disabled tiers do not identify or open an unrelated store.
        return (inclusion.reason.as_str(), None);
    }
    // Custom workspace IDs are legal in the global store. Observe its actual
    // binding rather than guessing an ID from the root. This is a metadata
    // observation, not an attestation of the earlier global content snapshot.
    // Read failure remains distinct from a successfully observed empty store.
    let binding = DbConnection::open_file_read_only(&paths.database_path)
        .map_err(|_| ())
        .and_then(|connection| {
            crate::core::workspace::addressed_workspace_row(
                &connection,
                &paths.root,
                &paths.database_path,
            )
            .map(|row| row.map(|row| row.id))
            .map_err(|_| ())
        });
    let binding_available = binding.is_ok();
    (
        inclusion.reason.as_str(),
        Some(ContextStoreScopeBinding {
            address_digest: context_store_address_digest(&paths.database_path),
            workspace_address_digest: context_store_address_digest(&paths.root),
            workspace_id: binding.ok().flatten(),
            binding_available,
        }),
    )
}

fn hash_context_store_scopes(
    workspace: &ContextStoreScopeBinding,
    scope: &MemoryScopeContext,
    global_posture: &str,
    global: Option<&ContextStoreScopeBinding>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hash_labeled_bytes(&mut hasher, "schema", b"ee.pack.store_scopes.v1");
    hash_labeled_bytes(
        &mut hasher,
        "authz.capability_policy",
        crate::pack::PACK_AUTHZ_CAPABILITY_POLICY_V1.as_bytes(),
    );
    hash_context_store_binding(&mut hasher, "workspace", workspace);
    hash_labeled_bytes(&mut hasher, "scope", scope.scope.as_str().as_bytes());
    hash_labeled_bool(&mut hasher, "strict_scope", scope.strict_scope);
    if matches!(scope.scope, MemoryScope::SelfOnly | MemoryScope::Team) {
        hash_labeled_optional_bytes(
            &mut hasher,
            "current_agent",
            scope.current_agent.as_deref().map(str::as_bytes),
        );
    }
    if scope.scope == MemoryScope::Team {
        hash_labeled_bool(
            &mut hasher,
            "team_roster_available",
            scope.team_roster_read_error.is_none(),
        );
        hash_policy_string_set(
            &mut hasher,
            "team_members",
            scope.team_members.iter().map(String::as_str),
        );
    }
    hash_labeled_bytes(&mut hasher, "global.posture", global_posture.as_bytes());
    hash_labeled_bool(&mut hasher, "global.present", global.is_some());
    if let Some(global) = global {
        hash_context_store_binding(&mut hasher, "global", global);
    }
    finalize_blake3(hasher)
}

fn hash_context_store_binding(
    hasher: &mut blake3::Hasher,
    tier: &str,
    binding: &ContextStoreScopeBinding,
) {
    hash_labeled_bytes(
        hasher,
        &format!("{tier}.address"),
        binding.address_digest.as_bytes(),
    );
    hash_labeled_bytes(
        hasher,
        &format!("{tier}.workspace_address"),
        binding.workspace_address_digest.as_bytes(),
    );
    hash_labeled_bool(
        hasher,
        &format!("{tier}.binding_available"),
        binding.binding_available,
    );
    hash_labeled_optional_bytes(
        hasher,
        &format!("{tier}.workspace_id"),
        binding.workspace_id.as_deref().map(str::as_bytes),
    );
}

/// S6: bind effective limits even when they happen to select the same items.
/// Sections are an admission set, so spelling order and duplicates are inert.
fn compute_pack_effective_config_digest(request: &ContextRequest) -> String {
    let mut hasher = pack_hash_component_hasher("effective_config");
    hash_labeled_u64(
        &mut hasher,
        "candidate_pool",
        u64::from(request.candidate_pool),
    );
    hash_labeled_optional_u64(
        &mut hasher,
        "max_results",
        request.max_results.map(u64::from),
    );
    hash_policy_string_set(
        &mut hasher,
        "sections",
        request.sections.iter().map(|section| section.as_str()),
    );
    hash_labeled_optional_bytes(
        &mut hasher,
        "runtime_policy",
        request
            .effective_config_policy
            .as_deref()
            .map(str::as_bytes),
    );
    if let Some(epochs) = &request.policy_epochs_identity {
        hash_labeled_bytes(&mut hasher, "policy_epochs", epochs.as_bytes());
    }
    if let Some(exec_domain) = &request.execution_domain_identity {
        hash_labeled_bytes(&mut hasher, "execution_domain", exec_domain.as_bytes());
    }
    if let Some(unicode_policy) = &request.unicode_tokenizer_policy_identity {
        hash_labeled_bytes(
            &mut hasher,
            "unicode_tokenizer_policy",
            unicode_policy.as_bytes(),
        );
    }
    finalize_blake3(hasher)
}

/// Values are resolved once and reused by the actual selectors. Error text
/// remains a degradation; it is never mistaken for a configuration value.
#[derive(Clone, Debug)]
struct ContextSelectionSettings {
    mmr_relevance_weight: f32,
    memory_tier_admission: Result<bool, String>,
    ppr_enabled: Result<bool, String>,
    ppr_weight: f32,
    ppr_weight_error: Option<String>,
    hits_profiles: Result<bool, String>,
    proximity: Result<bool, String>,
    lod_budget_shares: Option<crate::pack::PackLodBudgetShares>,
}

impl ContextSelectionSettings {
    fn resolve(options: &ContextPackOptions) -> Result<Self, ContextPackError> {
        let workspace = &options.workspace_path;
        let configured_ppr = if options.ppr_weight.is_some() {
            Ok(None)
        } else {
            configured_context_ppr_weight(workspace)
        };
        Ok(Self {
            mmr_relevance_weight: resolved_mmr_relevance_weight(options)?,
            memory_tier_admission: context_memory_tier_admission_enabled(workspace),
            ppr_enabled: context_ppr_feature_enabled(workspace),
            ppr_weight: effective_context_ppr_weight(
                options.ppr_weight,
                configured_ppr.as_ref().ok().copied().flatten(),
            ),
            ppr_weight_error: configured_ppr.err(),
            hits_profiles: context_hits_profiles_feature_enabled(workspace),
            proximity: context_proximity_feature_enabled(workspace),
            lod_budget_shares: if options.no_lod {
                None
            } else {
                context_lod_budget_shares(workspace)
                    .ok()
                    .flatten()
                    .or(crate::pack::PackAssemblyOptions::default().lod_budget_shares)
            },
        })
    }
}

/// The runtime slice contains selection policy, never persistence paths,
/// elapsed time, cache-hit state, diagnostics, or random audit/record IDs.
/// Changing an input that selected no different items still changes S6.
#[cfg(test)]
fn context_effective_config_policy(
    options: &ContextPackOptions,
    profile: ContextPackProfile,
    filters: &crate::models::QueryFilters,
    settings: &ContextSelectionSettings,
    search: &SearchReport,
    fusion_weights: Option<crate::core::search::SearchFusionWeights>,
    output_redaction_enabled: bool,
) -> String {
    context_effective_config_policy_for_request(
        options,
        profile,
        None,
        filters,
        settings,
        search,
        fusion_weights,
        output_redaction_enabled,
    )
}

#[allow(clippy::too_many_arguments)]
fn context_effective_config_policy_for_request(
    options: &ContextPackOptions,
    profile: ContextPackProfile,
    named_profile: Option<&ResolvedContextProfile>,
    filters: &crate::models::QueryFilters,
    settings: &ContextSelectionSettings,
    search: &SearchReport,
    fusion_weights: Option<crate::core::search::SearchFusionWeights>,
    output_redaction_enabled: bool,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hash_labeled_bytes(&mut hasher, "schema", b"ee.pack.effective_config.v1");
    if options.no_global {
        hash_labeled_bool(&mut hasher, "no_global", true);
    }
    let exec_domain = crate::pack::PackExecutionDomain::current().portable_domain_key();
    for (label, value) in [
        ("speed", options.speed.as_str()),
        ("source.requested", options.source_mode.as_str()),
        ("source.applied", search.source_mode_applied.as_str()),
        ("memory_scope", options.memory_scope.as_str()),
        ("redaction.level", options.redaction_level.as_str()),
        ("rerank.mode", search.rerank_configured_mode.as_str()),
        (
            "policy.trust_version",
            crate::pack::PACK_TRUST_POLICY_VERSION_V1,
        ),
        (
            "policy.redaction_version",
            crate::pack::PACK_REDACTION_POLICY_VERSION_V1,
        ),
        ("policy.security_epoch", crate::pack::PACK_SECURITY_EPOCH_V1),
        ("execution.domain", exec_domain.as_str()),
        (
            "tokenizer.identity",
            crate::pack::PACK_TOKENIZER_IDENTITY_V1,
        ),
        (
            "unicode.query_policy",
            crate::pack::PACK_QUERY_UNICODE_POLICY_V1,
        ),
        (
            "unicode.content_policy",
            crate::pack::PACK_CONTENT_UNICODE_POLICY_V1,
        ),
        ("locale.policy", crate::pack::PACK_LOCALE_POLICY_V1),
    ] {
        hash_labeled_bytes(&mut hasher, label, value.as_bytes());
    }
    for (label, value) in [
        ("source.strict", options.strict_source_mode),
        ("scope.strict", options.strict_scope),
        ("visibility.tombstoned", options.include_tombstoned),
        (
            "visibility.expired",
            context_include_expired(options, filters),
        ),
        (
            "visibility.future",
            context_include_future(options, filters),
        ),
        ("visibility.stale", context_include_stale(options, filters)),
        ("redaction.output_enabled", output_redaction_enabled),
        ("sentinels.require_fresh", options.require_fresh_sentinels),
        ("symbols.from_git", options.changed_symbols_from_git),
        (
            "memory_tier_admission",
            matches!(settings.memory_tier_admission, Ok(true)),
        ),
        (
            "graph.ppr_enabled",
            matches!(settings.ppr_enabled, Ok(true)),
        ),
        (
            "graph.hits_profiles",
            matches!(settings.hits_profiles, Ok(true)),
        ),
        ("graph.proximity", matches!(settings.proximity, Ok(true))),
    ] {
        hash_labeled_bool(&mut hasher, label, value);
    }
    // None is the selector's automatic policy, not an explicit zero floor.
    hash_labeled_bool(
        &mut hasher,
        "relevance_floor.explicit",
        options.relevance_floor.is_some(),
    );
    if let Some(floor) = options.relevance_floor {
        hash_policy_f32(&mut hasher, "relevance_floor", floor);
    }
    hash_policy_f32(
        &mut hasher,
        "graph.ppr_weight",
        if matches!(settings.ppr_enabled, Ok(true)) {
            settings.ppr_weight
        } else {
            0.0
        },
    );
    // The historical selector always used 0.75. Omit that default's marker
    // so existing packs retain their identity; every effective override binds
    // S6 and the L2 key even if it happens to select the same items. Facility
    // location has its own objective and does not consume the MMR weight.
    // `profile` is the resolved one: a configured default can be submodular.
    let uses_facility_location = named_profile
        .map_or(profile == ContextPackProfile::Submodular, |resolved| {
            resolved.objective == ContextProfileObjective::FacilityLocation
        });
    if !uses_facility_location
        && settings.mmr_relevance_weight != crate::pack::DEFAULT_MMR_RELEVANCE_WEIGHT
    {
        hash_policy_f32(
            &mut hasher,
            "pack.mmr_lambda",
            settings.mmr_relevance_weight,
        );
    }
    if let Some(named) = named_profile {
        hash_labeled_bytes(
            &mut hasher,
            "named_context_profile.name",
            named.name.as_bytes(),
        );
        hash_labeled_bytes(
            &mut hasher,
            "named_context_profile.origin.kind",
            named.origin.kind.as_str().as_bytes(),
        );
        hash_labeled_optional_bytes(
            &mut hasher,
            "named_context_profile.origin.source",
            named.origin.source.as_deref().map(str::as_bytes),
        );
        hash_labeled_bytes(
            &mut hasher,
            "named_context_profile.policy_digest",
            named.policy_digest.as_bytes(),
        );
    }
    if search.rerank_configured_mode == crate::config::SearchRerankMode::Auto {
        hash_labeled_count(&mut hasher, "rerank.top_k", search.rerank_configured_top_k);
    }
    if search.source_mode_applied == SearchSourceMode::Hybrid {
        hash_labeled_bool(&mut hasher, "fusion.available", fusion_weights.is_some());
        if let Some(weights) = fusion_weights {
            let (lexical, semantic) = weights.upstream_rrf_weights();
            hash_labeled_bytes(
                &mut hasher,
                "fusion.lexical",
                &lexical.to_bits().to_le_bytes(),
            );
            hash_labeled_bytes(
                &mut hasher,
                "fusion.semantic",
                &semantic.to_bits().to_le_bytes(),
            );
        }
    }
    let symbols = options
        .changed_symbols
        .iter()
        .filter_map(|symbol| normalize_symbol_selector(symbol))
        .collect::<Vec<_>>();
    hash_policy_string_set(&mut hasher, "symbols", symbols.iter().map(String::as_str));
    hash_labeled_bool(
        &mut hasher,
        "pagination.enabled",
        options.pagination.is_some(),
    );
    if let Some(pagination) = &options.pagination {
        hash_labeled_u64(&mut hasher, "pagination.limit", u64::from(pagination.limit));
        hash_labeled_u64(
            &mut hasher,
            "pagination.offset",
            u64::from(pagination.offset),
        );
    }
    hash_labeled_bool(
        &mut hasher,
        "coordination.enabled",
        options.coordination_snapshot_path.is_some(),
    );
    if options.coordination_snapshot_path.is_some() {
        hash_labeled_u64(
            &mut hasher,
            "coordination.stale_after_ms",
            options.coordination_stale_after_ms,
        );
    }
    hash_labeled_bool(
        &mut hasher,
        "lod.enabled",
        settings.lod_budget_shares.is_some(),
    );
    if let Some(shares) = settings.lod_budget_shares {
        let mut weights = [
            shares.full_basis_points,
            shares.truncated_preview_basis_points,
            shares.link_only_basis_points,
        ];
        let divisor = weights.iter().copied().fold(0, |mut a, mut b| {
            while b != 0 {
                (a, b) = (b, a % b);
            }
            a
        });
        if divisor == 0 {
            weights = [1, 0, 0];
        } else {
            weights.iter_mut().for_each(|weight| *weight /= divisor);
        }
        for (label, weight) in ["lod.full", "lod.preview", "lod.link"]
            .into_iter()
            .zip(weights)
        {
            hash_labeled_u64(&mut hasher, label, u64::from(weight));
        }
    }
    hash_context_filter_policy(
        &mut hasher,
        filters,
        context_validity_reference_time(options, filters),
    );
    finalize_blake3(hasher)
}

fn hash_policy_f32(hasher: &mut blake3::Hasher, label: &str, value: f32) {
    // Preserve threshold precision; Q20.12 is for emitted scores, not controls.
    let value = if value == 0.0 { 0.0 } else { value };
    hash_labeled_bytes(hasher, label, &value.to_bits().to_le_bytes());
}

fn hash_policy_string_set<'a>(
    hasher: &mut blake3::Hasher,
    label: &str,
    values: impl IntoIterator<Item = &'a str>,
) {
    let values = values.into_iter().collect::<BTreeSet<_>>();
    hash_labeled_count(hasher, &format!("{label}.count"), values.len());
    for value in values {
        hash_labeled_bytes(hasher, label, value.as_bytes());
    }
}

fn hash_context_filter_policy(
    hasher: &mut blake3::Hasher,
    filters: &crate::models::QueryFilters,
    reference_time: Option<DateTime<Utc>>,
) {
    use crate::models::{FilterOperator, QueryTemporalValidityPosture};
    // All metadata predicates are conjunctive. Their grouping/order is inert.
    let mut predicates = BTreeSet::new();
    for filter in &filters.filters {
        for predicate in &filter.predicates {
            let mut atom = blake3::Hasher::new();
            hash_labeled_bytes(&mut atom, "field", filter.field.as_bytes());
            let operator = match predicate.operator {
                FilterOperator::Eq => "eq",
                FilterOperator::Neq => "neq",
                FilterOperator::In => "in",
                FilterOperator::NotIn => "not_in",
                FilterOperator::Gt => "gt",
                FilterOperator::Gte => "gte",
                FilterOperator::Lt => "lt",
                FilterOperator::Lte => "lte",
                FilterOperator::Exists => "exists",
                FilterOperator::StartsWith => "starts_with",
                FilterOperator::EndsWith => "ends_with",
                FilterOperator::Contains => "contains",
            };
            hash_labeled_bytes(&mut atom, "operator", operator.as_bytes());
            hash_filter_policy_value(&mut atom, &predicate.value);
            predicates.insert(finalize_blake3(atom));
        }
    }
    hash_policy_string_set(hasher, "filters", predicates.iter().map(String::as_str));
    for (label, values) in [
        ("tags.require", &filters.tags.require),
        ("tags.require_any", &filters.tags.require_any),
        ("tags.exclude", &filters.tags.exclude),
        ("trust.exclude", &filters.trust.exclude_classes),
        (
            "redaction.allow_categories",
            &filters.redaction.allow_categories,
        ),
    ] {
        hash_policy_string_set(hasher, label, values.iter().map(String::as_str));
    }
    let min_trust = filters.trust.min_class.as_deref().map(|value| {
        value
            .parse::<crate::models::TrustClass>()
            .map(|class| class.as_str().to_owned())
            .unwrap_or_else(|_| "invalid".to_owned())
    });
    hash_labeled_optional_bytes(
        hasher,
        "trust.minimum",
        min_trust.as_deref().map(str::as_bytes),
    );
    hash_labeled_optional_bytes(
        hasher,
        "trust.posture",
        filters.trust.require_posture.as_deref().map(str::as_bytes),
    );
    hash_labeled_bool(
        hasher,
        "redaction.bypass",
        filters.redaction.requests_bypass(),
    );
    for (label, value) in [
        ("temporal.after", filters.temporal.after),
        ("temporal.before", filters.temporal.before),
    ] {
        let value = value.map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true));
        hash_labeled_optional_bytes(hasher, label, value.as_deref().map(str::as_bytes));
    }
    // A row cutoff that uses the lifecycle clock already gets its instant from
    // referenceTime. A query may also supply a separate row cutoff or no cutoff.
    let row_cutoff = filters.temporal.as_of.map(|cutoff| {
        if Some(cutoff) == reference_time {
            "referenceTime".to_owned()
        } else {
            cutoff.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
        }
    });
    hash_labeled_optional_bytes(
        hasher,
        "temporal.as_of",
        row_cutoff.as_deref().map(str::as_bytes),
    );
    let validity = match filters
        .temporal
        .validity
        .as_ref()
        .map(|value| value.posture)
    {
        Some(QueryTemporalValidityPosture::Strict) => "strict",
        Some(QueryTemporalValidityPosture::Relaxed) => "relaxed",
        Some(QueryTemporalValidityPosture::Ignore) | None => "ignore",
    };
    hash_labeled_bytes(hasher, "temporal.validity", validity.as_bytes());
    // Effective lifecycle clock is already bound by referenceTime. Dormant
    // graph options have no effect while graph expansion is disabled.
    hash_labeled_bool(hasher, "graph.enabled", filters.graph.enabled);
    if filters.graph.enabled {
        hash_policy_string_set(
            hasher,
            "graph.seeds",
            filters.graph.seed_memories.iter().map(String::as_str),
        );
        hash_policy_string_set(
            hasher,
            "graph.link_types",
            filters.graph.link_types.iter().map(String::as_str),
        );
        hash_labeled_bytes(
            hasher,
            "graph.traversal",
            filters.graph.traversal.as_str().as_bytes(),
        );
        hash_labeled_u64(hasher, "graph.max_hops", u64::from(filters.graph.max_hops));
        hash_labeled_bool(
            hasher,
            "graph.include_orphans",
            filters.graph.include_orphans,
        );
    }
}

fn hash_filter_policy_value(hasher: &mut blake3::Hasher, value: &crate::models::FilterValue) {
    use crate::models::FilterValue;
    match value {
        FilterValue::String(value) => hash_labeled_bytes(hasher, "string", value.as_bytes()),
        FilterValue::Number(value) => {
            let value = if *value == 0.0 { 0.0 } else { *value };
            hash_labeled_bytes(hasher, "f64", &value.to_bits().to_le_bytes());
        }
        FilterValue::SignedInteger(value) => {
            hash_labeled_bytes(hasher, "i64", &value.to_le_bytes())
        }
        FilterValue::UnsignedInteger(value) => hash_labeled_u64(hasher, "u64", *value),
        FilterValue::Bool(value) => hash_labeled_bool(hasher, "bool", *value),
        FilterValue::Null => hash_labeled_bytes(hasher, "null", &[]),
        FilterValue::List(values) => {
            let digests = values
                .iter()
                .map(|value| {
                    let mut atom = blake3::Hasher::new();
                    hash_filter_policy_value(&mut atom, value);
                    finalize_blake3(atom)
                })
                .collect::<BTreeSet<_>>();
            hash_policy_string_set(hasher, "list", digests.iter().map(String::as_str));
        }
    }
}

fn hash_labeled_q20_12(hasher: &mut blake3::Hasher, label: &str, value: f32) {
    hash_labeled_bytes(hasher, label, &crate::pack::q20_12_le_bytes(value));
}

fn hash_pack_hash_provenance(
    hasher: &mut blake3::Hasher,
    label: &str,
    provenance: &[crate::pack::PackProvenance],
) {
    hash_labeled_count(hasher, &format!("{label}.count"), provenance.len());
    for entry in provenance {
        hash_labeled_bytes(
            hasher,
            &format!("{label}.uri"),
            entry.uri.to_string().as_bytes(),
        );
        hash_labeled_bytes(hasher, &format!("{label}.note"), entry.note.as_bytes());
    }
}

fn hash_pack_hash_item(hasher: &mut blake3::Hasher, item: &crate::pack::PackDraftItem) {
    hash_labeled_bytes(
        hasher,
        "item.memory_id",
        item.memory_id.to_string().as_bytes(),
    );
    hash_labeled_u64(hasher, "item.rank", u64::from(item.rank));
    hash_labeled_bytes(hasher, "item.section", item.section.as_str().as_bytes());
    hash_labeled_bytes(hasher, "item.content", item.content.as_bytes());
    hash_labeled_u64(
        hasher,
        "item.estimated_tokens",
        u64::from(item.estimated_tokens),
    );
    hash_labeled_q20_12(hasher, "item.relevance", item.relevance.into_inner());
    hash_labeled_q20_12(hasher, "item.utility", item.utility.into_inner());
    hash_labeled_bool(
        hasher,
        "item.proximity_to_seed.present",
        item.proximity_to_seed.is_some(),
    );
    if let Some(proximity_to_seed) = item.proximity_to_seed {
        hash_labeled_q20_12(hasher, "item.proximity_to_seed", proximity_to_seed);
    }
    hash_labeled_bool(
        hasher,
        "item.score_breakdown.present",
        item.score_breakdown.is_some(),
    );
    if let Some(score_breakdown) = item.score_breakdown {
        hash_labeled_q20_12(
            hasher,
            "item.score_breakdown.text_score",
            score_breakdown.text_score,
        );
        hash_labeled_q20_12(
            hasher,
            "item.score_breakdown.ppr_score",
            score_breakdown.ppr_score,
        );
        hash_labeled_q20_12(
            hasher,
            "item.score_breakdown.combined_score",
            score_breakdown.combined_score,
        );
    }
    hash_attempt_family_multiplicity(hasher, item.attempt_family_multiplicity.as_ref());
    hash_labeled_bytes(hasher, "item.why", item.why.as_bytes());
    hash_labeled_bytes(
        hasher,
        "item.selected_in",
        item.selected_in.as_str().as_bytes(),
    );
    hash_pack_hash_provenance(hasher, "item.provenance", &item.provenance);
    hash_labeled_optional_bytes(
        hasher,
        "item.diversity_key",
        item.diversity_key.as_deref().map(str::as_bytes),
    );
    hash_labeled_bytes(
        hasher,
        "item.trust.class",
        item.trust.class.as_str().as_bytes(),
    );
    if item.trust.subclass.as_deref() == Some("procedural_rule") {
        // Bind changed authority semantics even when rendered text
        // is omitted; old authoritative rule packs have another hash.
        hash_labeled_bytes(hasher, "procedural_rule_posture_policy", b"advisory.v1");
    }
    hash_labeled_optional_bytes(
        hasher,
        "item.trust.subclass",
        item.trust.subclass.as_deref().map(str::as_bytes),
    );
    hash_labeled_optional_bytes(
        hasher,
        "item.tombstoned_at",
        item.tombstoned_at.as_deref().map(str::as_bytes),
    );
    hash_labeled_bool(hasher, "item.lifecycle.present", item.lifecycle.is_some());
    if let Some(lifecycle) = &item.lifecycle {
        hash_labeled_bytes(
            hasher,
            "item.lifecycle.validity_status",
            lifecycle.validity_status.as_bytes(),
        );
        hash_labeled_bytes(
            hasher,
            "item.lifecycle.validity_window_kind",
            lifecycle.validity_window_kind.as_bytes(),
        );
        hash_labeled_optional_bytes(
            hasher,
            "item.lifecycle.valid_from",
            lifecycle.valid_from.as_deref().map(str::as_bytes),
        );
        hash_labeled_optional_bytes(
            hasher,
            "item.lifecycle.valid_to",
            lifecycle.valid_to.as_deref().map(str::as_bytes),
        );
    }
    hash_labeled_count(hasher, "item.redaction.count", item.redactions.len());
    for redaction in &item.redactions {
        hash_labeled_bytes(hasher, "item.redaction.reason", redaction.reason.as_bytes());
        hash_labeled_bytes(
            hasher,
            "item.redaction.placeholder",
            redaction.placeholder.as_bytes(),
        );
    }
    hash_labeled_count(
        hasher,
        "item.freshness_facet.count",
        item.freshness_facets.len(),
    );
    for facet in &item.freshness_facets {
        for (label, value) in [
            ("facet.kind", facet.kind.as_str()),
            ("facet.freshness", facet.freshness.as_str()),
            ("facet.drift_status", facet.drift_status.as_str()),
            ("facet.severity", facet.severity.as_str()),
            ("facet.top_reason", facet.top_reason.as_str()),
            (
                "facet.revalidation_command",
                facet.revalidation_command.as_str(),
            ),
        ] {
            hash_labeled_bytes(hasher, label, value.as_bytes());
        }
        hash_labeled_bool(hasher, "facet.stale_anchor", facet.stale_anchor);
        for (label, value) in [
            ("facet.degraded_code", facet.degraded_code.as_deref()),
            (
                "facet.captured_at_commit",
                facet.captured_at_commit.as_deref(),
            ),
            ("facet.current_commit", facet.current_commit.as_deref()),
        ] {
            hash_labeled_optional_bytes(hasher, label, value.map(str::as_bytes));
        }
        hash_labeled_optional_u64(
            hasher,
            "facet.commit_distance",
            facet.commit_distance.map(u64::from),
        );
        hash_labeled_count(
            hasher,
            "facet.changed_region.count",
            facet.changed_regions.len(),
        );
        for changed_region in &facet.changed_regions {
            hash_labeled_bytes(hasher, "facet.changed_region", changed_region.as_bytes());
        }
        hash_labeled_count(hasher, "facet.anchor.count", facet.anchors.len());
        for anchor in &facet.anchors {
            for (label, value) in [
                ("anchor.kind", anchor.anchor_kind.as_str()),
                ("anchor.value_hash", anchor.anchor_value_hash.as_str()),
                (
                    "anchor.redacted_value",
                    anchor.redacted_anchor_value.as_str(),
                ),
                (
                    "anchor.captured_span_hash",
                    anchor.captured_span_hash.as_str(),
                ),
                ("anchor.freshness_state", anchor.freshness_state.as_str()),
                ("anchor.freshness", anchor.freshness.as_str()),
            ] {
                hash_labeled_bytes(hasher, label, value.as_bytes());
            }
            hash_labeled_bytes(
                hasher,
                "anchor.generation",
                &anchor.generation.to_le_bytes(),
            );
            hash_labeled_bool(hasher, "anchor.stale_anchor", anchor.stale_anchor);
        }
    }
}

fn hash_pack_hash_rule_item(hasher: &mut blake3::Hasher, item: &crate::pack::PackRuleItem) {
    hash_labeled_bytes(hasher, "rule.rule_id", item.rule_id.as_bytes());
    hash_labeled_bytes(
        hasher,
        "rule.entity_revision",
        item.entity_revision.as_bytes(),
    );
    hash_labeled_u64(hasher, "rule.rank", u64::from(item.rank));
    hash_labeled_bytes(hasher, "rule.section", item.section.as_str().as_bytes());
    hash_labeled_bytes(hasher, "rule.content", item.content.as_bytes());
    hash_labeled_u64(
        hasher,
        "rule.estimated_tokens",
        u64::from(item.estimated_tokens),
    );
    hash_labeled_q20_12(hasher, "rule.relevance", item.relevance.into_inner());
    hash_labeled_q20_12(hasher, "rule.utility", item.utility.into_inner());
    hash_labeled_bytes(hasher, "rule.why", item.why.as_bytes());
    hash_labeled_bytes(
        hasher,
        "rule.trust.class",
        item.trust.class.as_str().as_bytes(),
    );
    hash_labeled_optional_bytes(
        hasher,
        "rule.trust.subclass",
        item.trust.subclass.as_deref().map(str::as_bytes),
    );
    hash_pack_hash_provenance(hasher, "rule.provenance", &item.provenance);
}

fn hash_pack_hash_evidence_item(hasher: &mut blake3::Hasher, item: &crate::pack::PackEvidenceItem) {
    for (label, value) in [
        ("evidence.evidence_id", item.evidence_id.as_str()),
        ("evidence.entity_revision", item.entity_revision.as_str()),
        ("evidence.session_id", item.session_id.as_str()),
    ] {
        hash_labeled_bytes(hasher, label, value.as_bytes());
    }
    hash_labeled_u64(hasher, "evidence.start_line", u64::from(item.start_line));
    hash_labeled_u64(hasher, "evidence.end_line", u64::from(item.end_line));
    hash_labeled_u64(hasher, "evidence.rank", u64::from(item.rank));
    hash_labeled_bytes(hasher, "evidence.section", item.section.as_str().as_bytes());
    hash_labeled_bytes(hasher, "evidence.content", item.content.as_bytes());
    hash_labeled_u64(
        hasher,
        "evidence.estimated_tokens",
        u64::from(item.estimated_tokens),
    );
    // v1 fed these as raw f32 bytes; v2 quantizes every hashed score.
    hash_labeled_q20_12(hasher, "evidence.relevance", item.relevance.into_inner());
    hash_labeled_q20_12(hasher, "evidence.utility", item.utility.into_inner());
    hash_labeled_bytes(hasher, "evidence.why", item.why.as_bytes());
    hash_labeled_bytes(
        hasher,
        "evidence.trust.class",
        item.trust.class.as_str().as_bytes(),
    );
    hash_labeled_optional_bytes(
        hasher,
        "evidence.trust.subclass",
        item.trust.subclass.as_deref().map(str::as_bytes),
    );
    hash_pack_hash_provenance(hasher, "evidence.provenance", &item.provenance);
}

fn hash_attempt_family_multiplicity(
    hasher: &mut blake3::Hasher,
    snapshot: Option<&PackAttemptFamilyMultiplicitySnapshot>,
) {
    hash_labeled_bool(
        hasher,
        "attempt_family_multiplicity.present",
        snapshot.is_some(),
    );
    let Some(snapshot) = snapshot else {
        return;
    };
    hash_labeled_bytes(
        hasher,
        "attempt_family_multiplicity.schema",
        snapshot.schema.as_bytes(),
    );
    hash_labeled_bytes(
        hasher,
        "attempt_family_multiplicity.effective_discount_factor",
        &crate::pack::q20_12_le_bytes(snapshot.effective_discount_factor),
    );
    hash_labeled_bytes(
        hasher,
        "attempt_family_multiplicity.promotion_posture",
        snapshot.promotion_posture.as_bytes(),
    );
    hash_labeled_bytes(
        hasher,
        "attempt_family_multiplicity.promotion_reason",
        snapshot.promotion_reason.as_bytes(),
    );
    hash_labeled_u64(
        hasher,
        "attempt_family_multiplicity.membership_count",
        u64::try_from(snapshot.memberships.len()).unwrap_or(u64::MAX),
    );
    for (index, membership) in snapshot.memberships.iter().enumerate() {
        let prefix = format!("attempt_family_multiplicity.membership.{index}");
        hash_labeled_bytes(
            hasher,
            &format!("{prefix}.family_alias"),
            membership.family_alias.as_bytes(),
        );
        hash_labeled_bytes(
            hasher,
            &format!("{prefix}.member_disposition"),
            membership.member_disposition.as_bytes(),
        );
        hash_labeled_bytes(
            hasher,
            &format!("{prefix}.member_discount_factor"),
            &crate::pack::q20_12_le_bytes(membership.member_discount_factor),
        );
        hash_labeled_optional_u64(
            hasher,
            &format!("{prefix}.declared_size"),
            membership.declared_size.map(u64::from),
        );
        for (label, count) in [
            ("recorded_slots", membership.recorded_slots),
            ("selected_count", membership.selected_count),
            ("rejected_count", membership.rejected_count),
            ("unslotted_count", membership.unslotted_count),
            ("duplicate_slot_count", membership.duplicate_slot_count),
            ("duplicate_member_count", membership.duplicate_member_count),
            (
                "out_of_range_slot_count",
                membership.out_of_range_slot_count,
            ),
            ("unrecorded_count", membership.unrecorded_count),
        ] {
            hash_labeled_u64(hasher, &format!("{prefix}.{label}"), u64::from(count));
        }
        hash_labeled_bytes(
            hasher,
            &format!("{prefix}.promotion_posture"),
            membership.promotion_posture.as_bytes(),
        );
        hash_labeled_bytes(
            hasher,
            &format!("{prefix}.promotion_reason"),
            membership.promotion_reason.as_bytes(),
        );
    }
}

fn hash_context_task_lens(hasher: &mut blake3::Hasher, task_lens: Option<&ContextTaskLens>) {
    hash_labeled_bool(hasher, "task_lens.present", task_lens.is_some());
    if let Some(task_lens) = task_lens {
        hash_labeled_bytes(hasher, "task_lens.id", task_lens.id.as_bytes());
        hash_labeled_u64(hasher, "task_lens.version", u64::from(task_lens.version));
        hash_labeled_bytes(
            hasher,
            "task_lens.lens_hash",
            task_lens.lens_hash.as_bytes(),
        );
    }
}

fn coordination_snapshot_hash_input(coordination: &PackCoordinationSnapshot) -> String {
    serde_json::to_string(coordination)
        .unwrap_or_else(|error| format!("ee_coordination_snapshot_serialization_error:{error}"))
}

fn finalize_blake3(hasher: blake3::Hasher) -> String {
    format!("blake3:{}", hasher.finalize().to_hex())
}

/// Record the component digests without exposing their request/body preimages.
fn log_pack_hash_components(components: &PackHashComponents) {
    let run_index = PACK_HASH_LOG_RUN_INDEX.fetch_add(1, Ordering::Relaxed) + 1;
    crate::obs::log_event(
        crate::obs::TestEvent::new(
            crate::obs::test_id_or("pack_hash_components"),
            crate::obs::EventKind::PackHashComponents,
        )
        .with_field(
            "pack_request_hash",
            serde_json::Value::String(components.digests.request.clone()),
        )
        .with_field(
            "reference_time_hash",
            serde_json::Value::String(components.digests.reference_time.clone()),
        )
        .with_field(
            "draft_items_hash",
            serde_json::Value::String(components.digests.items.clone()),
        )
        .with_field(
            "degraded_summary_hash",
            serde_json::Value::String(components.digests.degraded.clone()),
        )
        .with_field(
            "rendered_text_hash",
            serde_json::Value::String(components.digests.rendered_text.clone()),
        )
        .with_field(
            "effective_config_hash",
            serde_json::Value::String(components.digests.effective_config.clone()),
        )
        .with_field(
            "store_scopes_hash",
            serde_json::Value::String(components.digests.store_scopes.clone()),
        )
        .with_field(
            "composite_hash",
            serde_json::Value::String(components.composite_hash.clone()),
        )
        .with_field("run_index", serde_json::Value::from(run_index)),
    );
}

#[allow(clippy::type_complexity)]
#[cfg(test)]
fn candidates_from_search_with_metrics(
    connection: &DbConnection,
    workspace_path: &Path,
    search_report: &crate::core::search::SearchReport,
    filters: &crate::models::QueryFilters,
    include_tombstoned: bool,
    degraded: &mut Vec<ContextResponseDegradation>,
    preloaded_memories: Option<&BTreeMap<String, StoredMemory>>,
) -> (Vec<PackCandidate>, CandidateResolutionMetrics) {
    let evidence_batch =
        preload_evidence_pack_hits(connection, workspace_path, search_report, degraded);
    candidates_from_search_for_task_paths(
        connection,
        workspace_path,
        search_report,
        &evidence_batch,
        filters,
        include_tombstoned,
        degraded,
        preloaded_memories,
        &[],
        filters
            .temporal
            .validity
            .as_ref()
            .and_then(|validity| validity.reference_time)
            .or(filters.temporal.as_of)
            .map(crate::pack::canonical_pack_reference_time),
        &mut Vec::new(),
    )
}

#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn candidates_from_search_for_task_paths(
    connection: &DbConnection,
    workspace_path: &Path,
    search_report: &crate::core::search::SearchReport,
    evidence_batch: &EvidencePackHitBatch,
    filters: &crate::models::QueryFilters,
    include_tombstoned: bool,
    degraded: &mut Vec<ContextResponseDegradation>,
    preloaded_memories: Option<&BTreeMap<String, StoredMemory>>,
    targets: &[String],
    reference_time: Option<DateTime<Utc>>,
    direct_rules: &mut Vec<(SearchHit, RuleIndexProjection)>,
) -> (Vec<PackCandidate>, CandidateResolutionMetrics) {
    let requested = crate::core::workspace::stable_workspace_id(workspace_path);
    let bound_workspace_id = crate::core::workspace::bound_workspace_id_or_hash(
        connection,
        &requested,
        &[workspace_path],
    )
    .ok();
    let mut metrics = CandidateResolutionMetrics {
        search_hits: search_report.results.len(),
        ..CandidateResolutionMetrics::default()
    };

    // Phase 1: Resolve all memory IDs from hits (including artifact links).
    // This still does per-hit artifact link lookups but avoids O(k) memory/tag lookups.
    let hit_resolution_start = Instant::now();
    let mut mesh_blocked_hits = 0usize;
    // Keep the exact live rule projection admitted during ID resolution.
    // A second row lookup could detach the selected body from its checked
    // revision, tags and scope while its parent passes source admission.
    let mut rules_map: BTreeMap<String, RuleIndexProjection> = BTreeMap::new();
    let mut evidence_workspaces = BTreeMap::new();
    let mut hit_resolutions: Vec<(
        &crate::core::search::SearchHit,
        Option<(MemoryId, Option<String>)>,
        Option<MeshDisplayProvenance>,
    )> = Vec::new();
    let rule_projections = crate::core::search::load_pack_rule_projections(
        connection,
        workspace_path,
        bound_workspace_id.as_deref(),
        &search_report.results,
    );
    for hit in &search_report.results {
        let mesh_provenance = match mesh_query_visibility(hit.metadata.as_ref()) {
            MeshQueryVisibility::Local => None,
            MeshQueryVisibility::Allowed(provenance) => Some(provenance),
            MeshQueryVisibility::Blocked => {
                metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                mesh_blocked_hits = mesh_blocked_hits.saturating_add(1);
                continue;
            }
        };
        // A live, undistilled CASS span belongs to the direct-evidence lane.
        // Deferring it is successful resolution, not a failed memory lookup;
        // the native admission boundary below owns its selection and denial.
        let evidence_resolution =
            resolve_evidence_pack_hit(connection, evidence_batch, hit, degraded);
        if matches!(
            evidence_resolution.as_ref(),
            Some(EvidencePackHitResolution::Direct)
        ) {
            continue;
        }
        let direct_rules_before = direct_rules.len();
        let resolution = match MemoryId::from_str(&hit.doc_id) {
            Ok(id) => Some((id, None)),
            Err(_) => {
                metrics.artifact_link_lookups = metrics.artifact_link_lookups.saturating_add(1);
                artifact_linked_memory_id(connection, hit, degraded)
                    // Sourced rules share the existing batched parent
                    // admission, then enter the native rule lane.
                    .or_else(|| {
                        let resolution =
                            rule_linked_memory_id(&rule_projections, targets, hit, degraded);
                        match resolution {
                            Some(RuleHitResolution::Linked(memory_id, projection)) => {
                                let rule_id = projection.rule().id.clone();
                                rules_map.insert(rule_id.clone(), projection);
                                Some((memory_id, Some(rule_id)))
                            }
                            Some(RuleHitResolution::Direct(projection)) => {
                                direct_rules.push((hit.clone(), projection));
                                None
                            }
                            None => None,
                        }
                    })
                    .or(match evidence_resolution {
                        Some(EvidencePackHitResolution::Linked {
                            memory_id,
                            evidence_id,
                            workspace_id,
                        }) => {
                            evidence_workspaces.insert(evidence_id.clone(), workspace_id);
                            Some((memory_id, Some(evidence_id)))
                        }
                        Some(EvidencePackHitResolution::Direct) | None => None,
                    })
            }
        };
        if direct_rules.len() > direct_rules_before {
            // Selected by the direct-rule lane; not an unresolved memory hit.
            continue;
        }
        if resolution.is_some() {
            metrics.resolved_memory_ids = metrics.resolved_memory_ids.saturating_add(1);
        }
        hit_resolutions.push((hit, resolution, mesh_provenance));
    }
    metrics.subspans.hit_id_resolution = hit_resolution_start.elapsed();
    if mesh_blocked_hits > 0 {
        push_degradation(
            degraded,
            "mesh_workspace_scope_filtered",
            ContextResponseSeverity::Low,
            format!(
                "Filtered {mesh_blocked_hits} mesh-derived search hit{plural} because the indexed workspace-scope decision was not an explicit allow for this workspace.",
                plural = if mesh_blocked_hits == 1 { "" } else { "s" },
            ),
            Some(
                "Review the mesh peer-group binding and import ledger before authorizing remote workspace material."
                    .to_string(),
            ),
        );
    }

    // Hydrate every required rule parent, not only the representative used to
    // route its hit. Shared parents and independently matched memories use the
    // same source snapshot and batch, regardless of source-ID ordering.
    let memory_id_dedupe_start = Instant::now();
    let memory_ids: Vec<String> = hit_resolutions
        .iter()
        .filter_map(|(_, res, _)| res.as_ref().map(|(mid, _)| mid.to_string()))
        .chain(
            rules_map
                .values()
                .flat_map(|projection| projection.source_memory_ids().iter().cloned()),
        )
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    metrics.unique_memory_ids = memory_ids.len();
    let memory_ids_refs: Vec<&str> = memory_ids.iter().map(|s| s.as_str()).collect();
    metrics.subspans.memory_id_dedupe = memory_id_dedupe_start.elapsed();

    // Phase 2: Batch load all memories and tags.
    let batch_load_start = Instant::now();
    let preloaded_local_hit_ids = hit_resolutions.iter().filter_map(|(hit, resolution, _)| {
        resolution
            .as_ref()
            .filter(|(_, artifact_id)| {
                artifact_id.is_none() && !search_hit_is_global_store_lane(hit)
            })
            .map(|_| hit.doc_id.as_str())
    });
    let (memories, tags_map, used_preloaded_memories) = load_candidate_batch_maps_with_preloaded(
        connection,
        &memory_ids_refs,
        preloaded_memories,
        preloaded_local_hit_ids,
        degraded,
    );
    metrics.subspans.memory_tag_batch_load = batch_load_start.elapsed();
    metrics.memory_batch_reads =
        usize::from(!memory_ids_refs.is_empty() && !used_preloaded_memories);
    metrics.tag_batch_reads = usize::from(!memory_ids_refs.is_empty());
    // Phase 3: Build candidates from preloaded data.
    let hot_path_filter = hot_path_allowed_candidate_indices(
        &filters.tags,
        hit_resolutions
            .iter()
            .enumerate()
            .filter_map(|(idx, (_, resolution, _))| {
                let (memory_id, artifact_id) = resolution.as_ref()?;
                let promoted_rule = artifact_id.as_deref().and_then(|id| rules_map.get(id));
                let tags = promoted_rule.map_or_else(
                    || {
                        tags_map
                            .get(&memory_id.to_string())
                            .map(Vec::as_slice)
                            .unwrap_or(&[])
                    },
                    RuleIndexProjection::tags,
                );
                Some((idx as u64, tags))
            }),
    );
    if let Some((ref allowed_ids, ref diagnostics)) = hot_path_filter {
        tracing::debug!(
            target: "ee::pack::hot_path",
            tags = diagnostics.tags,
            negation_prefilter = diagnostics.negation_prefilter,
            scoring = diagnostics.scoring,
            candidate_count = diagnostics.candidate_count,
            allowed_count = allowed_ids.len(),
            "applied search hot-path tag bitmap filter"
        );
    }
    let mut candidates = Vec::new();
    let mut freshness_file_cache = crate::core::memory::EvidenceFreshnessFileCache::default();
    // Ordinary memory hits and shared rule parents need the same effective
    // seal authority, including their revision roots. Batch it once; malformed
    // rows fall back to isolated reads so one invalid lineage or sidecar cannot
    // suppress unrelated eligible memories.
    let mut bodies = crate::mesh::team::TeamBodyVisibility::default();
    let mut candidate_seals = connection
        .get_effective_memory_seals_batch(&memory_ids_refs)
        .map(|seals| {
            memory_ids
                .iter()
                .map(|id| {
                    let admission = if seals
                        .get(id)
                        .is_some_and(crate::models::MemorySeal::is_sealed)
                    {
                        ContextMemorySealAdmission::Sealed
                    } else if memories
                        .get(id)
                        .is_some_and(|m| !bodies.allows(connection, m))
                    {
                        ContextMemorySealAdmission::LookupUnavailable
                    } else {
                        ContextMemorySealAdmission::Admit
                    };
                    (id.clone(), admission)
                })
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    for (idx, (hit, resolution, mesh_provenance)) in hit_resolutions.into_iter().enumerate() {
        match resolution {
            Some((memory_id, artifact_id)) => {
                let memory_key = memory_id.to_string();
                let promoted_rule = artifact_id.as_deref().and_then(|id| rules_map.get(id));
                let filtering_start = Instant::now();
                if let Some(evidence_id) = artifact_id.as_deref()
                    && let Some(workspace_id) = evidence_workspaces.get(evidence_id)
                    && !linked_evidence_memory_admitted(
                        &memories,
                        &memory_key,
                        workspace_id,
                        evidence_id,
                        degraded,
                    )
                {
                    metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                    metrics.subspans.filtering += filtering_start.elapsed();
                    continue;
                }
                if let Some(mesh_provenance) = mesh_provenance.as_ref()
                    && let Some(memory) = memories.get(&memory_key)
                    && memory.trust_class == TrustClass::HumanExplicit.as_str()
                {
                    metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                    push_mesh_peer_human_explicit_filtered_degradation(
                        degraded,
                        memory,
                        mesh_provenance,
                    );
                    metrics.subspans.filtering += filtering_start.elapsed();
                    continue;
                }
                if !filters.tags.is_empty() {
                    if hot_path_filter
                        .as_ref()
                        .is_some_and(|(allowed_ids, _)| !allowed_ids.contains(&(idx as u64)))
                    {
                        metrics.tag_filtered_candidates =
                            metrics.tag_filtered_candidates.saturating_add(1);
                        metrics.subspans.filtering += filtering_start.elapsed();
                        continue;
                    }
                    let tags = promoted_rule.map_or_else(
                        || tags_map.get(&memory_key).map(Vec::as_slice).unwrap_or(&[]),
                        RuleIndexProjection::tags,
                    );
                    if !filters.matches_tags(tags) {
                        metrics.tag_filtered_candidates =
                            metrics.tag_filtered_candidates.saturating_add(1);
                        metrics.subspans.filtering += filtering_start.elapsed();
                        continue;
                    }
                }
                let rule_source_temporal = if let Some(projection) = promoted_rule {
                    let Some(outcome) = rule_sources_admission(
                        connection,
                        projection,
                        &memories,
                        &filters.temporal,
                        include_tombstoned,
                        &mut candidate_seals,
                        degraded,
                    ) else {
                        metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                        metrics.subspans.filtering += filtering_start.elapsed();
                        continue;
                    };
                    outcome
                } else {
                    TemporalCandidateOutcome::Include
                };
                if promoted_rule.is_none()
                    && let Some(memory) = memories.get(&memory_key)
                {
                    let seal = *candidate_seals
                        .entry(memory_key.clone())
                        .or_insert_with(|| {
                            context_memory_seal_admission(
                                connection,
                                memory,
                                degraded,
                                "context_candidate_memory_batch_unavailable",
                                ContextResponseSeverity::Medium,
                                "Search-hit candidate admission",
                            )
                        });
                    match seal {
                        ContextMemorySealAdmission::Admit => {}
                        ContextMemorySealAdmission::Sealed => {
                            metrics.skipped_candidates =
                                metrics.skipped_candidates.saturating_add(1);
                            push_degradation(
                                degraded,
                                "context_candidate_sealed",
                                ContextResponseSeverity::Info,
                                format!(
                                    "Memory {} is sealed (content committed by hash, not yet revealed) and was excluded from the pack.",
                                    hit.doc_id
                                ),
                                Some(format!(
                                    "ee memory reveal {} --content-file <path> --json",
                                    hit.doc_id
                                )),
                            );
                            metrics.subspans.filtering += filtering_start.elapsed();
                            continue;
                        }
                        ContextMemorySealAdmission::LookupUnavailable => {
                            metrics.skipped_candidates =
                                metrics.skipped_candidates.saturating_add(1);
                            metrics.subspans.filtering += filtering_start.elapsed();
                            continue;
                        }
                    }
                }
                if !filters.temporal.is_empty() {
                    let Some(memory) = memories.get(&memory_key) else {
                        metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                        push_degradation(
                            degraded,
                            "context_candidate_skipped",
                            ContextResponseSeverity::Low,
                            format!(
                                "Search hit {} could not be converted into a pack candidate.",
                                hit.doc_id
                            ),
                            Some("ee index rebuild --workspace .".to_string()),
                        );
                        metrics.subspans.filtering += filtering_start.elapsed();
                        continue;
                    };
                    if memory.tombstoned_at.is_some() && !include_tombstoned {
                        metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                        push_degradation(
                            degraded,
                            "context_candidate_skipped",
                            ContextResponseSeverity::Low,
                            format!(
                                "Search hit {} could not be converted into a pack candidate.",
                                hit.doc_id
                            ),
                            Some("ee index rebuild --workspace .".to_string()),
                        );
                        metrics.subspans.filtering += filtering_start.elapsed();
                        continue;
                    }
                    // The rule body has its own creation/revision time. Its
                    // required source memories still have to satisfy the
                    // existing validity window. Aggregate once per rule so
                    // relaxed diagnostics count candidates, not parent rows.
                    let temporal = if let Some(projection) = promoted_rule {
                        let rule = projection.rule();
                        if temporal_record_matches(
                            &rule.created_at,
                            &rule.updated_at,
                            &filters.temporal,
                        ) {
                            rule_source_temporal
                        } else {
                            TemporalCandidateOutcome::Exclude
                        }
                    } else {
                        temporal_memory_outcome(memory, &filters.temporal)
                    };
                    match temporal {
                        TemporalCandidateOutcome::Include => {}
                        TemporalCandidateOutcome::Exclude => {
                            metrics.temporal_filtered_candidates =
                                metrics.temporal_filtered_candidates.saturating_add(1);
                            metrics.subspans.filtering += filtering_start.elapsed();
                            continue;
                        }
                        TemporalCandidateOutcome::IncludeRelaxedInvalid => {
                            metrics.temporal_relaxed_candidates =
                                metrics.temporal_relaxed_candidates.saturating_add(1);
                        }
                    }
                }
                if !filters.trust.is_empty() {
                    let Some(memory) = memories.get(&memory_key) else {
                        metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                        metrics.subspans.filtering += filtering_start.elapsed();
                        continue;
                    };
                    let (trust_class, posture) = promoted_rule.map_or_else(
                        || {
                            (
                                memory.trust_class.as_str(),
                                posture_for_trust_class(&memory.trust_class),
                            )
                        },
                        |projection| {
                            (
                                projection.rule().trust_class.as_str(),
                                PackTrustPosture::Advisory.as_str(),
                            )
                        },
                    );
                    if !filters.trust.matches(trust_class, posture) {
                        metrics.trust_filtered_candidates =
                            metrics.trust_filtered_candidates.saturating_add(1);
                        metrics.subspans.filtering += filtering_start.elapsed();
                        continue;
                    }
                }
                if !filters.redaction.allow_categories.is_empty() {
                    let Some(memory) = memories.get(&memory_key) else {
                        metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                        metrics.subspans.filtering += filtering_start.elapsed();
                        continue;
                    };
                    let content = promoted_rule.map_or(memory.content.as_str(), |projection| {
                        projection.rule().content.as_str()
                    });
                    if !redaction_allow_categories(content, &filters.redaction) {
                        metrics.redaction_filtered_candidates =
                            metrics.redaction_filtered_candidates.saturating_add(1);
                        metrics.subspans.filtering += filtering_start.elapsed();
                        continue;
                    }
                }
                metrics.subspans.filtering += filtering_start.elapsed();
                if let Some(projection) = promoted_rule {
                    // Every parent remains an admission dependency, never the
                    // selected identity or body. Preserve freshness diagnostics
                    // for all admitted sources before selecting the native rule.
                    let sources_have_provenance =
                        projection.source_memory_ids().iter().all(|source_id| {
                            let (Some(memory), Ok(source_memory_id)) =
                                (memories.get(source_id), MemoryId::from_str(source_id))
                            else {
                                return false;
                            };
                            provenance_for_memory_cached(
                                memory,
                                source_memory_id,
                                workspace_path,
                                bound_workspace_id.as_deref(),
                                false,
                                degraded,
                                &mut freshness_file_cache,
                            )
                            .is_some()
                        });
                    if !sources_have_provenance {
                        metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                        continue;
                    }
                    direct_rules.push((hit.clone(), projection.clone()));
                    metrics.converted_candidates = metrics.converted_candidates.saturating_add(1);
                    continue;
                }
                let preloaded = PreloadedCandidateSource {
                    memories: &memories,
                    tags_map: &tags_map,
                    workspace_path,
                    bound_workspace_id: bound_workspace_id.as_deref(),
                    query: &search_report.query,
                    validity_reference_time: reference_time,
                    include_tombstoned,
                    freshness_file_cache: &mut freshness_file_cache,
                };
                match candidate_from_hit_preloaded(
                    preloaded,
                    hit,
                    &memory_key,
                    memory_id,
                    artifact_id,
                    degraded,
                    &mut metrics.subspans,
                ) {
                    Some(candidate) => {
                        metrics.converted_candidates =
                            metrics.converted_candidates.saturating_add(1);
                        candidates.push(candidate);
                    }
                    None => {
                        metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                        push_degradation(
                            degraded,
                            "context_candidate_skipped",
                            ContextResponseSeverity::Low,
                            format!(
                                "Search hit {} could not be converted into a pack candidate.",
                                hit.doc_id
                            ),
                            Some("ee index rebuild --workspace .".to_string()),
                        );
                    }
                }
            }
            None => {
                metrics.skipped_candidates = metrics.skipped_candidates.saturating_add(1);
                push_degradation(
                    degraded,
                    "context_candidate_skipped",
                    ContextResponseSeverity::Low,
                    format!(
                        "Search hit {} could not be converted into a pack candidate.",
                        hit.doc_id
                    ),
                    Some("ee index rebuild --workspace .".to_string()),
                );
            }
        }
    }
    // Sourceless rules resolve in phase 1; sourced rules pass their parent
    // admission in phase 3. Their native selection order must still be the
    // original search order before result caps, pagination and token spending.
    let hit_order: BTreeMap<&str, usize> = search_report
        .results
        .iter()
        .enumerate()
        .map(|(index, hit)| (hit.doc_id.as_str(), index))
        .collect();
    direct_rules.sort_by_key(|(hit, _)| {
        hit_order
            .get(hit.doc_id.as_str())
            .copied()
            .unwrap_or(usize::MAX)
    });
    (candidates, metrics)
}

fn push_mesh_peer_human_explicit_filtered_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    memory: &StoredMemory,
    provenance: &MeshDisplayProvenance,
) {
    push_degradation(
        degraded,
        "mesh_peer_human_explicit_filtered",
        ContextResponseSeverity::Medium,
        format!(
            "Mesh-derived memory {} was excluded because peer material must not appear as local human_explicit; cachedMaterialId={}, originWorkspaceAlias={}, producerPeer={}, importDecisionRef={}, trustLane={}, redactionPosture={}.",
            memory.id,
            provenance.cached_material_id,
            provenance.origin_workspace_alias,
            provenance.producer_peer,
            provenance.import_decision_ref,
            provenance.trust_lane,
            provenance.redaction_posture
        ),
        Some(
            "Re-import the peer material with a peer policy import_trust_class such as agent_assertion or agent_validated, then rebuild the index."
                .to_string(),
        ),
    );
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct GraphHintApplicationMetrics {
    boosted_candidates: usize,
    expanded_candidates: usize,
    filtered_candidates: usize,
    missing_seeds: usize,
    traversed_edges: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct PersonalizedPageRankRerankMetrics {
    reranked_candidates: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ProximityToSeedMetrics {
    annotated_candidates: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct MemoryTierCandidateAdmissionMetrics {
    boosted_candidates: usize,
    cold_candidates: usize,
    required_cold_candidates: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct GraphHintEvidence {
    seed_memory_id: String,
    depth: u32,
    relation: Option<String>,
    traversal: crate::models::QueryGraphTraversal,
}

fn apply_memory_tier_candidate_admission(
    connection: &DbConnection,
    candidates: &mut [PackCandidate],
    degraded: &mut Vec<ContextResponseDegradation>,
) -> MemoryTierCandidateAdmissionMetrics {
    if candidates.is_empty() {
        return MemoryTierCandidateAdmissionMetrics::default();
    }

    let memory_ids = candidates
        .iter()
        .map(|candidate| candidate.memory_id.to_string())
        .collect::<BTreeSet<_>>();
    let memory_id_refs = memory_ids.iter().map(String::as_str).collect::<Vec<_>>();
    let memories = match connection.get_memories_batch(&memory_id_refs) {
        Ok(memories) => memories,
        Err(error) => {
            push_degradation(
                degraded,
                "context_candidate_memory_batch_unavailable",
                ContextResponseSeverity::Medium,
                format!("Memory tier admission could not batch-load candidate memories: {error}"),
                Some("ee status --json".to_string()),
            );
            return MemoryTierCandidateAdmissionMetrics::default();
        }
    };

    apply_memory_tier_candidate_admission_from_memories(
        candidates,
        &memories,
        MemoryTierPolicyConfig::default_swarm(),
    )
}

fn apply_memory_tier_candidate_admission_from_memories(
    candidates: &mut [PackCandidate],
    memories: &BTreeMap<String, StoredMemory>,
    policy: MemoryTierPolicyConfig,
) -> MemoryTierCandidateAdmissionMetrics {
    if candidates.is_empty() || memories.is_empty() {
        return MemoryTierCandidateAdmissionMetrics::default();
    }

    let inputs = candidates
        .iter()
        .filter_map(|candidate| {
            memories
                .get(&candidate.memory_id.to_string())
                .map(|memory| memory_tier_input_for_candidate(candidate, memory))
        })
        .collect::<Vec<_>>();
    if inputs.is_empty() {
        return MemoryTierCandidateAdmissionMetrics::default();
    }

    let assignments = assign_memory_storage_tiers(inputs, policy)
        .into_iter()
        .map(|assignment| (assignment.memory_id.clone(), assignment))
        .collect::<BTreeMap<_, _>>();
    let mut metrics = MemoryTierCandidateAdmissionMetrics::default();
    for candidate in candidates.iter_mut() {
        let Some(assignment) = assignments.get(&candidate.memory_id.to_string()) else {
            continue;
        };
        apply_memory_tier_assignment_to_candidate(candidate, assignment, &mut metrics);
    }
    metrics
}

fn memory_tier_input_for_candidate(
    candidate: &PackCandidate,
    memory: &StoredMemory,
) -> MemoryTierInput {
    MemoryTierInput::from_normalized_scores(
        memory.id.clone(),
        memory.workspace_id.clone(),
        f64::from(memory.confidence),
        f64::from(memory.utility),
        f64::from(memory.importance),
        1.0,
    )
    .with_trust_class(memory.trust_class.clone())
    .with_explicit_query_match(memory_tier_explicit_query_match(candidate))
    .with_safety_or_failure_evidence(memory_tier_safety_or_failure_evidence(&memory.kind))
}

fn memory_tier_explicit_query_match(candidate: &PackCandidate) -> bool {
    candidate.why.starts_with("matched '")
}

fn memory_tier_safety_or_failure_evidence(kind: &str) -> bool {
    let normalized = kind.trim().to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "failure" | "risk" | "anti-pattern" | "anti_pattern" | "safety" | "security"
    )
}

fn apply_memory_tier_assignment_to_candidate(
    candidate: &mut PackCandidate,
    assignment: &MemoryTierAssignment,
    metrics: &mut MemoryTierCandidateAdmissionMetrics,
) {
    if assignment.tier == MemoryStorageTier::Cold {
        metrics.cold_candidates = metrics.cold_candidates.saturating_add(1);
        if assignment.required_evidence_preserved {
            metrics.required_cold_candidates = metrics.required_cold_candidates.saturating_add(1);
        }
    }

    let boost = match assignment.tier {
        MemoryStorageTier::Hot => CONTEXT_MEMORY_TIER_HOT_BOOST,
        MemoryStorageTier::Warm => CONTEXT_MEMORY_TIER_WARM_BOOST,
        MemoryStorageTier::Cold => 0.0,
    };
    let base = candidate.relevance.into_inner();
    let adjusted = unit_score(base + boost).unwrap_or(candidate.relevance);
    if adjusted.into_inner() > base {
        candidate.relevance = adjusted;
        metrics.boosted_candidates = metrics.boosted_candidates.saturating_add(1);
    }

    candidate.why = format!(
        "{} tierAdmission tier={} tierScore={} boost={:.4} requiredEvidencePreserved={} noFilter=true policy={} advisoryOnly=true.",
        candidate.why,
        assignment.tier.as_str(),
        assignment.tier_score,
        canonical_pack_explanation_delta(adjusted.into_inner() - base),
        assignment.required_evidence_preserved,
        assignment.policy_version,
    );
}

fn apply_personalized_pagerank_rerank(
    connection: &DbConnection,
    workspace_path: &Path,
    search_report: &SearchReport,
    candidates: &mut [PackCandidate],
    ppr_weight: f32,
    feature_enabled: &Result<bool, String>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> PersonalizedPageRankRerankMetrics {
    let ppr_weight = if ppr_weight.is_nan() {
        0.0
    } else {
        ppr_weight.clamp(0.0, 1.0)
    };
    if candidates.is_empty() || ppr_weight == 0.0 {
        return PersonalizedPageRankRerankMetrics::default();
    }
    match feature_enabled {
        Ok(true) => {}
        Ok(false) => {
            push_ppr_feature_disabled_degradation(degraded);
            return PersonalizedPageRankRerankMetrics::default();
        }
        Err(message) => {
            push_degradation(
                degraded,
                "context_config_unavailable",
                ContextResponseSeverity::Medium,
                message.clone(),
                Some("Fix or remove .ee/config.toml.".to_string()),
            );
            return PersonalizedPageRankRerankMetrics::default();
        }
    }

    let Some(source_snapshot) = context_graph_read_snapshot(connection, degraded, "PPR rerank")
    else {
        return PersonalizedPageRankRerankMetrics::default();
    };
    let workspace_ids = graph_context_workspace_ids(connection, workspace_path, degraded);
    let Some(snapshot) = latest_valid_memory_links_snapshot(connection, &workspace_ids, degraded)
    else {
        return PersonalizedPageRankRerankMetrics::default();
    };
    // Validate the exact admitted source projection before consulting PPR's
    // result cache. Equal link counts and a stored `valid` flag cannot detect
    // a review hold, an endpoint edit, or an old snapshot with unknown filters.
    let links = match crate::graph::inspect_memory_link_sources(
        connection,
        &snapshot.workspace_id,
        Some(&snapshot),
    ) {
        Ok((inspection, links))
            if inspection.source_selection_known && inspection.validation.is_usable() =>
        {
            links
        }
        Ok((inspection, _)) => {
            let posture = if inspection.source_selection_known {
                inspection.validation.result.as_str()
            } else {
                "source_selection_unknown"
            };
            push_degradation(
                degraded,
                GRAPH_PPR_SNAPSHOT_STALE_CODE,
                ContextResponseSeverity::Medium,
                format!(
                    "PPR rerank skipped because graph snapshot {} is {posture}; its scores do not establish current admitted source links.",
                    snapshot.id
                ),
                Some("ee graph snapshot refresh --workspace .".to_string()),
            );
            return PersonalizedPageRankRerankMetrics::default();
        }
        Err(error) => {
            push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!(
                    "PPR rerank skipped because graph source authority could not be checked: {error}"
                ),
                Some("ee graph centrality-refresh".to_string()),
            );
            return PersonalizedPageRankRerankMetrics::default();
        }
    };

    let seed_map = personalized_pagerank_seed_map(search_report, candidates);
    if seed_map.is_empty() {
        push_degradation(
            degraded,
            GRAPH_PPR_EMPTY_SEED_SET_CODE,
            ContextResponseSeverity::Low,
            "PPR rerank skipped because the graph seed set was empty.",
            Some(
                "Broaden the query or lower the relevance floor before enabling PPR reranking."
                    .to_string(),
            ),
        );
        return PersonalizedPageRankRerankMetrics::default();
    }

    // PPR is FrankenNetworkX's personalized_pagerank (graph::ppr), so the
    // production pack runs it (bd-reality-core-convergence-1azkt.82).
    let seed_weights = seed_map
        .iter()
        .map(|(memory_id, weight)| (memory_id.to_string(), *weight))
        .collect::<BTreeMap<_, _>>();
    let policy = crate::graph::ppr::PersonalizedPageRankPolicy::default();
    let mut ppr_params =
        crate::graph::ppr::personalized_pagerank_cache_params(policy, &seed_weights);
    // Typed edges are derived from live memory fields. An edit can change
    // the graph while leaving both explicit links and review holds unchanged.
    let scope = BTreeSet::from([snapshot.workspace_id.clone()]);
    let typed_edges = match crate::graph::typed_memory_graph_edges(connection, Some(&scope)) {
        Ok(edges) => edges,
        Err(error) => {
            push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!("PPR rerank skipped because typed graph edges could not be read: {error}"),
                Some("ee doctor --json".to_owned()),
            );
            return PersonalizedPageRankRerankMetrics::default();
        }
    };
    let mut digest = blake3::Hasher::new();
    if let Err(error) = serde_json::to_writer(&mut digest, &typed_edges) {
        push_degradation(
            degraded,
            "context_graph_snapshot_unavailable",
            ContextResponseSeverity::Low,
            format!(
                "PPR rerank skipped because typed edge identity could not be computed: {error}"
            ),
            Some("ee doctor --json".to_owned()),
        );
        return PersonalizedPageRankRerankMetrics::default();
    }
    ppr_params["typedEdgesHash"] = serde_json::json!(digest.finalize().to_hex().as_str());
    if !finish_context_graph_read_snapshot(source_snapshot, degraded, "PPR rerank") {
        return PersonalizedPageRankRerankMetrics::default();
    }
    let cache_spec = crate::graph::algorithms::AlgorithmResultCacheSpec {
        conn: connection,
        workspace_id: &snapshot.workspace_id,
        snapshot_id: &snapshot.id,
        snapshot_content_hash: &snapshot.content_hash,
        algorithm: "personalized_pagerank",
        params: &ppr_params,
        ttl_seconds: 300,
    };
    let ppr_start = Instant::now();
    let cache_run = match crate::graph::ppr::compute_personalized_pagerank_result_cached_with_graph(
        &cache_spec,
        &seed_weights,
        policy,
        || {
            crate::graph::build_memory_graph_from_links_and_typed_edges(&links, &typed_edges, 0)
                .map(|projection| projection.graph)
        },
    ) {
        Ok(result) => result,
        Err(error) => {
            push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!(
                    "Personalized PageRank rerank skipped because PPR computation failed: {error}"
                ),
                Some("ee graph centrality-refresh".to_string()),
            );
            return PersonalizedPageRankRerankMetrics::default();
        }
    };
    let elapsed_ms = u64::try_from(ppr_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let result = cache_run.result;
    // `ee context` is a read-only command (src/core/effect.rs), and on a
    // read-only connection the witness write can only fail. The result cache
    // keeps to the same rule (graph::algorithms::persistent_cache_is_writable).
    if !cache_run.cache_hit && connection.mode() == crate::db::DatabaseOpenMode::ReadWrite {
        match crate::graph::ppr::emit_personalized_pagerank_witness(
            &crate::graph::ppr::PersonalizedPageRankWitnessSpec {
                conn: connection,
                workspace_id: &snapshot.workspace_id,
                snapshot_id: &snapshot.id,
                snapshot_version: u64::from(snapshot.snapshot_version),
                params: &ppr_params,
                elapsed_ms,
            },
            &result,
        ) {
            Ok(()) => {}
            Err(error) => {
                tracing::debug!(
                    algorithm = "personalized_pagerank",
                    snapshot_id = %snapshot.id,
                    error = %error,
                    "context PPR witness emission failed"
                );
            }
        }
    }
    let scores = result
        .scores
        .iter()
        .filter_map(|score| {
            MemoryId::from_str(&score.node)
                .ok()
                .map(|memory_id| (memory_id, score.score))
        })
        .collect::<HashMap<_, _>>();

    let mut reranked_candidates = 0_usize;
    for candidate in candidates {
        let base = candidate.relevance.into_inner();
        let raw_ppr = scores.get(&candidate.memory_id).copied().unwrap_or(0.0);
        let ppr_score = if raw_ppr.is_nan() {
            0.0
        } else {
            raw_ppr.clamp(0.0, 1.0) as f32
        };
        let blended = (ppr_weight * ppr_score) + ((1.0 - ppr_weight) * base);
        let Some(score) = unit_score(blended) else {
            continue;
        };
        candidate.relevance = score;
        candidate.score_breakdown =
            Some(PackScoreBreakdown::ppr(base, ppr_score, score.into_inner()));
        candidate.why = format!(
            "{} Personalized PageRank rerank blended base={:.4}, ppr={:.4}, weight={:.2}, snapshot={}.",
            candidate.why,
            canonical_pack_explanation_score(base),
            canonical_pack_explanation_score(ppr_score),
            ppr_weight,
            snapshot.id
        );
        reranked_candidates = reranked_candidates.saturating_add(1);
    }

    PersonalizedPageRankRerankMetrics {
        reranked_candidates,
    }
}

fn context_ppr_feature_enabled(workspace_path: &Path) -> Result<bool, String> {
    let config = context_workspace_config(workspace_path, "Personalized PageRank rerank")?;
    Ok(config
        .and_then(|config| config.graph.feature.ppr_enabled)
        .unwrap_or(false))
}

fn context_memory_tier_admission_enabled(workspace_path: &Path) -> Result<bool, String> {
    let config = context_workspace_config(workspace_path, "Memory tier candidate admission")?;
    Ok(config
        .and_then(|config| config.pack.memory_tier_admission)
        .unwrap_or(false))
}

/// Read the `[pack]` telescoping-LOD tier ratios (bd-1n0np.5.2). Returns an
/// override only when all three basis points are configured AND fit `u16`;
/// otherwise `None`, so the caller keeps the in-code 70/20/10 default.
fn context_lod_budget_shares(
    workspace_path: &Path,
) -> Result<Option<crate::pack::PackLodBudgetShares>, String> {
    let Some(config) = context_workspace_config(workspace_path, "Pack LOD tier ratios")? else {
        return Ok(None);
    };
    let (Some(full), Some(preview), Some(link)) = (
        config.pack.lod_full_basis_points,
        config.pack.lod_truncated_preview_basis_points,
        config.pack.lod_link_only_basis_points,
    ) else {
        return Ok(None);
    };
    // Basis points are bounded to u16; out-of-range config falls back to the
    // in-code default rather than silently truncating.
    match (
        u16::try_from(full),
        u16::try_from(preview),
        u16::try_from(link),
    ) {
        (Ok(full), Ok(preview), Ok(link)) => Ok(Some(crate::pack::PackLodBudgetShares::new(
            full, preview, link,
        ))),
        _ => Ok(None),
    }
}

fn adaptive_budget_decision_for_context(
    workspace_path: &Path,
    explicit_max_tokens: Option<u32>,
    request: &ContextRequest,
    search_report: &SearchReport,
    runtime_profile: &RuntimeProfileReport,
) -> Result<Option<AdaptiveBudgetDecision>, String> {
    if explicit_max_tokens.is_some() {
        return Ok(None);
    }
    let Some(config) = context_workspace_config(workspace_path, "Adaptive pack budget")? else {
        return Ok(None);
    };
    if !config.pack.adaptive_budget.unwrap_or(false) {
        return Ok(None);
    }
    // The request budget already holds `pack.default_max_tokens` merged across
    // every layer. Re-reading the project file here ranked it above the
    // environment and skipped the user layer.
    let configured_max_tokens = request.budget.max_tokens();
    let (effective_max_tokens, _) = runtime_profile.cap_pack_max_tokens(configured_max_tokens);
    let retrieval_scores = search_report
        .results
        .iter()
        .map(SearchHit::relevance_score)
        .collect::<Vec<_>>();
    Ok(Some(classify_adaptive_budget(
        AdaptiveBudgetInput::new(&request.query, &retrieval_scores, 0.0)
            .with_max_tokens(effective_max_tokens),
    )))
}

/// Upper bound on `.ee/config.toml` reads from the `ee pack` / `ee context`
/// hot path. Real configs are kilobytes to low tens of KiB; 4 MiB is a very
/// generous ceiling that matches the parallel cap `WORKSPACE_CONFIG_MAX_BYTES`
/// in `core::memory` (e1499deb), the operating-profile apply cap (31be37fd),
/// the `ee config get/set` surface cap (47d6b07c), the structural-decay
/// feature-check cap (0fe4a339), and the `load_team_members` cap (696d0324).
/// Without the cap, a peer-planted multi-GB `.ee/config.toml` (accidental
/// — `cat /dev/urandom > .ee/config.toml` — or hostile in a shared
/// multi-agent checkout) would pin a matching allocation on every
/// `ee pack` / `ee context` invocation through eight distinct sub-paths
/// (Pack DNA, L2 pack cache, PPR rerank, memory-tier admission, adaptive
/// pack budget, read-pool snapshot pin, proximity-to-seed scoring, PPR
/// weight). The blast radius is amplified by `ee pack` being the canonical
/// agent surface — one bad config silently OOMs every other agent's
/// pack/context calls for the workspace.
const CONTEXT_WORKSPACE_CONFIG_MAX_BYTES: u64 = 4 * 1024 * 1024;

fn context_workspace_config(
    workspace_path: &Path,
    surface: &str,
) -> Result<Option<ConfigFile>, String> {
    let config_path = workspace_path.join(".ee").join("config.toml");
    match context_config_path_is_regular_file_no_symlinks(&config_path) {
        Ok(false) => return Ok(None),
        Ok(true) => {}
        Err(message) => {
            return Err(format!(
                "{surface} skipped because workspace config {} could not be read: {message}",
                config_path.display()
            ));
        }
    }
    // Three layers of defense against an oversized `.ee/config.toml`,
    // matching the `read_workspace_config_if_present` shape landed in
    // e1499deb for the parallel `ee remember` hot path:
    //  1. `symlink_metadata().len()` pre-check at stat time, before any
    //     allocation. Refuses with a structured error naming the path
    //     and the ceiling.
    //  2. No-follow open plus opened-metadata checks close the leaf-symlink
    //     and race-grown-file windows between stat and read.
    //  3. `file.take(LIMIT + 1).read_to_end(...)` for the actual read,
    //     bounding allocation if the opened file grows while being read.
    //     Post-read length re-check
    //     converts the bounded read to a TOCTOU-specific error.
    if let Ok(metadata) = fs::symlink_metadata(&config_path) {
        if metadata.len() > CONTEXT_WORKSPACE_CONFIG_MAX_BYTES {
            return Err(format!(
                "{surface} skipped because workspace config {} is {} bytes, exceeding the {CONTEXT_WORKSPACE_CONFIG_MAX_BYTES}-byte ceiling.",
                config_path.display(),
                metadata.len()
            ));
        }
    }
    let mut file = match open_context_file_for_read_no_follow(&config_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "{surface} skipped because workspace config {} could not be read: {error}",
                config_path.display()
            ));
        }
    };
    let opened_metadata = file.metadata().map_err(|error| {
        format!(
            "{surface} skipped because workspace config {} could not be inspected after open: {error}",
            config_path.display()
        )
    })?;
    if !opened_metadata.file_type().is_file() {
        return Err(format!(
            "{surface} skipped because workspace config {} is not a regular file after open.",
            config_path.display()
        ));
    }
    if opened_metadata.len() > CONTEXT_WORKSPACE_CONFIG_MAX_BYTES {
        return Err(format!(
            "{surface} skipped because workspace config {} grew past the {CONTEXT_WORKSPACE_CONFIG_MAX_BYTES}-byte cap after open.",
            config_path.display()
        ));
    }
    let mut bytes = Vec::new();
    if let Err(error) = (&mut file)
        .take(CONTEXT_WORKSPACE_CONFIG_MAX_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
    {
        return Err(format!(
            "{surface} skipped because workspace config {} could not be read: {error}",
            config_path.display()
        ));
    }
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > CONTEXT_WORKSPACE_CONFIG_MAX_BYTES {
        return Err(format!(
            "{surface} skipped because workspace config {} grew past the {CONTEXT_WORKSPACE_CONFIG_MAX_BYTES}-byte cap after the metadata check (TOCTOU).",
            config_path.display()
        ));
    }
    let contents = match String::from_utf8(bytes) {
        Ok(contents) => contents,
        Err(error) => {
            return Err(format!(
                "{surface} skipped because workspace config {} contents are not valid UTF-8: {error}",
                config_path.display()
            ));
        }
    };
    ConfigFile::parse(&contents)
        .map_err(|error| {
            format!(
                "{surface} skipped because workspace config {} could not be parsed: {error}",
                config_path.display()
            )
        })
        .map(Some)
}

fn context_config_path_is_regular_file_no_symlinks(path: &Path) -> Result<bool, String> {
    if let Some(symlink_path) = first_existing_context_path_symlink_component(path)? {
        return Err(format!(
            "path traverses symbolic link '{}'",
            symlink_path.display()
        ));
    }
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(true),
        Ok(_) => Err("path is not a regular file".to_string()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("failed to inspect path: {error}")),
    }
}

fn first_existing_context_path_symlink_component(path: &Path) -> Result<Option<PathBuf>, String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Ok(Some(current)),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(None);
            }
            Err(error) => {
                return Err(format!(
                    "failed to inspect path component '{}': {error}",
                    current.display()
                ));
            }
        }
    }
    Ok(None)
}

fn context_read_pool_config(
    workspace_path: &Path,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> (PoolConfig, bool) {
    match context_workspace_config(workspace_path, "Read-pool snapshot pin") {
        Ok(config) => {
            let read_pool = config
                .map(|config| config.storage.read_pool)
                .unwrap_or_default();
            context_read_pool_config_from_values(read_pool, ContextReadPoolEnv::current())
        }
        Err(message) => {
            push_degradation(
                degraded,
                "context_config_unavailable",
                ContextResponseSeverity::Medium,
                message,
                Some("Fix or remove .ee/config.toml.".to_string()),
            );
            (PoolConfig::default_single(), true)
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ContextReadPoolEnv {
    size: Option<u64>,
    idle_timeout_seconds: Option<u64>,
    max_pin_duration_seconds: Option<u64>,
    acquire_timeout_ms: Option<u64>,
    disable_pin: Option<bool>,
}

impl ContextReadPoolEnv {
    fn current() -> Self {
        Self {
            size: read_env_u64(EnvVar::ReadPoolSize),
            idle_timeout_seconds: read_env_u64(EnvVar::ReadPoolIdleTimeoutSeconds),
            max_pin_duration_seconds: read_env_u64(EnvVar::ReadPoolMaxPinSeconds),
            acquire_timeout_ms: read_env_u64(EnvVar::ReadPoolAcquireTimeoutMs),
            disable_pin: read_env_bool(EnvVar::ReadPoolDisablePin),
        }
    }
}

fn context_read_pool_config_from_values(
    read_pool: ReadPoolConfig,
    env: ContextReadPoolEnv,
) -> (PoolConfig, bool) {
    let max_size = env
        .size
        .or(read_pool.size)
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or(1);
    let idle_timeout_seconds = env
        .idle_timeout_seconds
        .or(read_pool.idle_timeout_seconds)
        .unwrap_or(30);
    let max_pin_duration_seconds = env
        .max_pin_duration_seconds
        .or(read_pool.max_pin_duration_seconds)
        .unwrap_or(30);
    let acquire_timeout_ms = env
        .acquire_timeout_ms
        .or(read_pool.acquire_timeout_ms)
        .unwrap_or(5000);
    let pin_snapshot = env
        .disable_pin
        .map(|disabled| !disabled)
        .or(read_pool.pin_snapshot)
        .unwrap_or(true);

    (
        PoolConfig::new(max_size, Duration::from_secs(idle_timeout_seconds))
            .with_max_pin_duration(Duration::from_secs(max_pin_duration_seconds))
            .with_acquire_timeout(Duration::from_millis(acquire_timeout_ms)),
        pin_snapshot,
    )
}

fn context_snapshot_pin_metadata(request: &ContextRequest) -> SnapshotPinMetadata {
    SnapshotPinMetadata {
        workflow_id: Some("context".to_owned()),
        request_id: Some(crate::obs::audit_events::query_hash(&request.query)),
    }
}

fn read_env_u64(var: EnvVar) -> Option<u64> {
    read_env_var(var).and_then(|raw| raw.parse::<u64>().ok())
}

fn read_env_bool(var: EnvVar) -> Option<bool> {
    read_env_var(var).and_then(|raw| parse_env_bool_flag(&raw))
}

fn checked_context_read_snapshot<'snapshot>(
    read_pool: &ReadConnectionPool,
    read_snapshot: &'snapshot SnapshotPin<'_>,
) -> Result<&'snapshot DbConnection, ContextPackError> {
    read_pool.expire_stale_pins();
    read_snapshot
        .checked_connection()
        .map_err(|error| ContextPackError::Storage(format!("Read snapshot unavailable: {error}")))
}

fn push_context_read_pool_degradations(
    degraded: &mut Vec<ContextResponseDegradation>,
    stats: &PoolStats,
    request_ad_hoc_bypass_count: u64,
) {
    if request_ad_hoc_bypass_count > 0
        && !degraded
            .iter()
            .any(|entry| entry.code == READ_POOL_ACQUIRE_TIMEOUT_CODE)
    {
        push_degradation(
            degraded,
            READ_POOL_ACQUIRE_TIMEOUT_CODE,
            ContextResponseSeverity::Medium,
            format!(
                "Read pool acquire timeout opened {} ad-hoc read connection{} for this request.",
                request_ad_hoc_bypass_count,
                plural_s(request_ad_hoc_bypass_count as usize)
            ),
            Some("increase storage.read_pool.size".to_string()),
        );
    }

    if read_pool_stats_indicate_undersized(stats)
        && !degraded
            .iter()
            .any(|entry| entry.code == READ_POOL_UNDERSIZED_CODE)
    {
        push_degradation(
            degraded,
            READ_POOL_UNDERSIZED_CODE,
            ContextResponseSeverity::Low,
            format!(
                "Read pool appears undersized: acquire wait p99={}ns over {} samples.",
                stats.acquire_wait.p99_ns, stats.acquire_wait.samples
            ),
            Some("increase storage.read_pool.size".to_string()),
        );
    }
}

fn read_pool_stats_indicate_undersized(stats: &PoolStats) -> bool {
    stats.acquire_wait.samples >= READ_POOL_UNDERSIZED_SAMPLE_FLOOR
        && stats.acquire_wait.p99_ns >= READ_POOL_UNDERSIZED_P99_THRESHOLD.as_nanos()
}

fn push_ppr_feature_disabled_degradation(degraded: &mut Vec<ContextResponseDegradation>) {
    push_degradation(
        degraded,
        "graph_feature_disabled",
        ContextResponseSeverity::Medium,
        format!("Personalized PageRank rerank is disabled by {GRAPH_FEATURE_PPR_ENABLED_KEY}."),
        Some(format!(
            "ee config set {GRAPH_FEATURE_PPR_ENABLED_KEY} true"
        )),
    );
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ContextProfileHitsBoostMetrics {
    boosted_candidates: usize,
}

fn context_hits_profiles_feature_enabled(workspace_path: &Path) -> Result<bool, String> {
    let config = context_workspace_config(workspace_path, "Context profile HITS boost")?;
    Ok(config
        .and_then(|config| config.graph.feature.hits_profiles_enabled)
        .unwrap_or(false))
}

fn push_hits_profiles_feature_disabled_degradation(degraded: &mut Vec<ContextResponseDegradation>) {
    push_degradation(
        degraded,
        "graph_feature_disabled",
        ContextResponseSeverity::Medium,
        format!(
            "Context profile HITS boost is disabled by {GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY}."
        ),
        Some(format!(
            "ee config set {GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY} true"
        )),
    );
}

/// Apply the requested context profile's HITS authority/hub weights to
/// candidate relevance.
///
/// The weights are declared on [`ContextPackProfile::hits_boost_weights`] and
/// encode the documented profile semantics: `grounding` leans on authorities,
/// `orientation` on hubs, `balanced` splits the difference. `compact`,
/// `thorough` and `submodular` declare no weight and are left untouched, so
/// selecting them cannot change a score here.
///
/// The blend mirrors the convex form `apply_personalized_pagerank_rerank`
/// uses, extended to two signals, so no combination of weights can push a
/// score out of the unit interval:
///
/// ```text
/// relevance' = (w_authority * authority)
///            + (w_hub * hub)
///            + (1 - w_authority - w_hub) * relevance
/// ```
///
/// `authority` and `hub` are the snapshot's max-normalized HITS scores — the
/// same two numbers `ee why` reports for the memory under `graph.hits`, so a
/// reranked item and its explanation cite one set of values.
#[cfg_attr(not(test), allow(dead_code))]
fn apply_context_profile_hits_boost(
    connection: &DbConnection,
    workspace_path: &Path,
    profile: ContextPackProfile,
    candidates: &mut [PackCandidate],
    feature_enabled: &Result<bool, String>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> ContextProfileHitsBoostMetrics {
    apply_context_profile_hits_boost_weights(
        connection,
        workspace_path,
        profile.as_str(),
        profile.hits_boost_weights(),
        candidates,
        feature_enabled,
        degraded,
    )
}

fn apply_context_profile_hits_boost_weights(
    connection: &DbConnection,
    workspace_path: &Path,
    profile_name: &str,
    weights: ContextProfileHitsBoostWeights,
    candidates: &mut [PackCandidate],
    feature_enabled: &Result<bool, String>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> ContextProfileHitsBoostMetrics {
    let total_weight = weights.authority + weights.hub;
    if candidates.is_empty() || !total_weight.is_finite() || total_weight <= 0.0 {
        return ContextProfileHitsBoostMetrics::default();
    }
    match feature_enabled {
        Ok(true) => {}
        Ok(false) => {
            push_hits_profiles_feature_disabled_degradation(degraded);
            return ContextProfileHitsBoostMetrics::default();
        }
        Err(message) => {
            push_degradation(
                degraded,
                "context_config_unavailable",
                ContextResponseSeverity::Medium,
                message.clone(),
                Some("Fix or remove .ee/config.toml.".to_string()),
            );
            return ContextProfileHitsBoostMetrics::default();
        }
    }

    // Deliberately NOT `latest_valid_memory_links_snapshot`: that helper always
    // pushes a degradation on a miss, and its text and code both name the PPR
    // rerank. Borrowing it here would report a HITS skip as a PPR skip, which
    // sends a reader to the wrong subsystem. Same lookup, own attribution.
    let Some(source_snapshot) = context_graph_read_snapshot(connection, degraded, "HITS boost")
    else {
        return ContextProfileHitsBoostMetrics::default();
    };
    let workspace_ids = graph_context_workspace_ids(connection, workspace_path, degraded);
    let mut snapshot = None;
    for workspace_id in &workspace_ids {
        match connection
            .get_latest_graph_snapshot(workspace_id, crate::db::GraphSnapshotType::MemoryLinks)
        {
            Ok(Some(found)) if found.status == crate::db::GraphSnapshotStatus::Valid => {
                match crate::graph::inspect_stored_memory_link_snapshot(
                    connection,
                    workspace_id,
                    Some(&found),
                ) {
                    Ok(inspection)
                        if inspection.source_selection_known
                            && inspection.validation.is_usable() =>
                    {
                        snapshot = Some(found);
                        break;
                    }
                    Ok(inspection) => {
                        let posture = if inspection.source_selection_known {
                            inspection.validation.result.as_str()
                        } else {
                            "source_selection_unknown"
                        };
                        push_degradation(
                            degraded,
                            "context_graph_snapshot_not_current",
                            ContextResponseSeverity::Low,
                            format!(
                                "Context profile HITS boost skipped because graph snapshot {} is {posture}; stored status alone does not establish current source links.",
                                found.id
                            ),
                            Some("ee graph centrality-refresh".to_owned()),
                        );
                    }
                    Err(_) => push_degradation(
                        degraded,
                        "context_graph_snapshot_unavailable",
                        ContextResponseSeverity::Low,
                        "Context profile HITS boost skipped because graph snapshot integrity and source links could not be verified.",
                        Some("ee graph centrality-refresh".to_owned()),
                    ),
                }
            }
            Ok(_) => {}
            Err(error) => push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!(
                    "Context profile HITS boost could not check graph snapshot posture for {workspace_id}: {error}"
                ),
                Some("ee graph centrality-refresh".to_string()),
            ),
        }
    }
    let Some(snapshot) = snapshot else {
        push_degradation(
            degraded,
            "context_graph_snapshot_missing",
            ContextResponseSeverity::Low,
            "Context profile HITS boost skipped because no valid memory_links graph snapshot exists.",
            Some("ee graph centrality-refresh".to_string()),
        );
        return ContextProfileHitsBoostMetrics::default();
    };
    let centrality = match crate::graph::graph_snapshot_centrality_report(&snapshot) {
        Ok(centrality) => centrality,
        Err(error) => {
            push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!(
                    "Context profile HITS boost skipped because HITS scores could not be read from graph snapshot {}: {error}",
                    snapshot.id
                ),
                Some("ee graph centrality-refresh".to_string()),
            );
            return ContextProfileHitsBoostMetrics::default();
        }
    };

    let authority_max =
        max_finite_hits_score(centrality.scores.iter().map(|score| score.authority));
    let hub_max = max_finite_hits_score(centrality.scores.iter().map(|score| score.hub));
    // A snapshot whose HITS pass did not run carries all-zero scores, which
    // normalize to 0.0 and would quietly scale every candidate's relevance by
    // `base_weight` without reordering anything. That is a silent magnitude
    // change dressed up as a rerank, so refuse instead and say which status
    // produced the zeros.
    if authority_max <= 0.0 && hub_max <= 0.0 {
        push_degradation(
            degraded,
            "context_graph_snapshot_unavailable",
            ContextResponseSeverity::Low,
            format!(
                "Context profile HITS boost skipped because graph snapshot {} carries no non-zero HITS scores (hits status {}).",
                snapshot.id,
                centrality.hits_status.as_str()
            ),
            Some("ee graph centrality-refresh".to_string()),
        );
        return ContextProfileHitsBoostMetrics::default();
    }
    let scores = centrality
        .scores
        .iter()
        .map(|score| {
            (
                score.memory_id.clone(),
                (
                    normalize_hits_score(score.authority, authority_max),
                    normalize_hits_score(score.hub, hub_max),
                ),
            )
        })
        .collect::<HashMap<_, _>>();

    if !finish_context_graph_read_snapshot(source_snapshot, degraded, "HITS boost") {
        return ContextProfileHitsBoostMetrics::default();
    }
    let base_weight = 1.0 - total_weight;
    let mut boosted_candidates = 0_usize;
    for candidate in candidates {
        let Some((authority, hub)) = scores.get(&candidate.memory_id.to_string()).copied() else {
            continue;
        };
        let base = candidate.relevance.into_inner();
        let blended = (weights.authority * authority) + (weights.hub * hub) + (base_weight * base);
        let Some(score) = unit_score(blended) else {
            continue;
        };
        candidate.relevance = score;
        candidate.why = format!(
            "{} Context profile `{}` HITS boost blended base={:.4}, authority={:.4} (weight {:.2}), hub={:.4} (weight {:.2}), snapshot={}.",
            candidate.why,
            profile_name,
            canonical_pack_explanation_score(base),
            canonical_pack_explanation_score(authority),
            weights.authority,
            canonical_pack_explanation_score(hub),
            weights.hub,
            snapshot.id
        );
        boosted_candidates = boosted_candidates.saturating_add(1);
    }

    ContextProfileHitsBoostMetrics { boosted_candidates }
}

fn max_finite_hits_score(scores: impl Iterator<Item = f64>) -> f64 {
    scores
        .filter(|value| value.is_finite())
        .fold(0.0_f64, f64::max)
}

fn normalize_hits_score(value: f64, max_value: f64) -> f32 {
    if value.is_finite() && max_value.is_finite() && max_value > 0.0 {
        (value / max_value).clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

fn apply_proximity_to_seed_scores(
    connection: &DbConnection,
    _workspace_path: &Path,
    search_report: &SearchReport,
    candidates: &mut [PackCandidate],
    feature_enabled: &Result<bool, String>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> ProximityToSeedMetrics {
    if candidates.is_empty() {
        return ProximityToSeedMetrics::default();
    }
    match feature_enabled {
        Ok(true) => {}
        Ok(false) => {
            push_proximity_feature_disabled_degradation(degraded);
            return ProximityToSeedMetrics::default();
        }
        Err(message) => {
            push_degradation(
                degraded,
                "context_config_unavailable",
                ContextResponseSeverity::Medium,
                message.clone(),
                Some("Fix or remove .ee/config.toml.".to_string()),
            );
            return ProximityToSeedMetrics::default();
        }
    }

    let seed_map = personalized_pagerank_seed_map(search_report, candidates);
    if seed_map.is_empty() {
        return ProximityToSeedMetrics::default();
    }

    let tree = match context_proximity_tree(connection) {
        Ok(tree) => tree,
        Err(ContextProximityTreeError::Graph(error)) => {
            push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!(
                    "Proximity-to-seed scores skipped because memory graph projection failed: {error}"
                ),
                Some("ee graph centrality-refresh".to_string()),
            );
            return ProximityToSeedMetrics::default();
        }
        Err(ContextProximityTreeError::GomoryHu(error)) => {
            push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!(
                    "Proximity-to-seed scores skipped because Gomory-Hu projection failed: {error}"
                ),
                Some("ee graph centrality-refresh".to_string()),
            );
            return ProximityToSeedMetrics::default();
        }
    };

    let seed_ids = seed_map.keys().copied().collect::<Vec<_>>();
    let mut annotated_candidates = 0_usize;
    for candidate in candidates {
        let mut best = None;
        let candidate_id = candidate.memory_id.to_string();
        for seed_id in &seed_ids {
            let seed_id = seed_id.to_string();
            let cut = if seed_id == candidate_id {
                Some(0.0)
            } else {
                crate::graph::gomory_hu::query_min_cut(tree.as_ref(), &candidate_id, &seed_id)
            };
            if let Some(cut) = cut.filter(|cut| cut.is_finite() && *cut >= 0.0) {
                best = Some(best.map_or(cut, |current: f64| current.max(cut)));
            }
        }
        if let Some(best) = best {
            candidate.proximity_to_seed = Some(best as f32);
            annotated_candidates = annotated_candidates.saturating_add(1);
        }
    }

    ProximityToSeedMetrics {
        annotated_candidates,
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct ChangedSymbolBoostMetrics {
    boosted_candidates: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SymbolSourceText {
    relative_path: String,
    contents: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct CandidateSymbolEvidence {
    memory_id: MemoryId,
    provenance_uri: String,
    target_path: String,
    start_line: u32,
    end_line: u32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ChangedSymbolMatch {
    canonical_name: String,
    reason: String,
}

fn apply_changed_symbol_context_boost(
    workspace_path: &Path,
    explicit_symbols: &[String],
    derive_from_git: bool,
    candidates: &mut [PackCandidate],
    degraded: &mut Vec<ContextResponseDegradation>,
) -> ChangedSymbolBoostMetrics {
    let mut selectors = explicit_symbols
        .iter()
        .filter_map(|symbol| normalize_symbol_selector(symbol))
        .collect::<BTreeSet<_>>();
    let mut changed_paths = BTreeSet::new();
    if derive_from_git {
        match changed_rust_paths_from_git(workspace_path) {
            Ok(paths) => changed_paths = paths,
            Err(message) => push_symbol_index_stale_degradation(degraded, message),
        }
    }
    if selectors.is_empty() && changed_paths.is_empty() {
        return ChangedSymbolBoostMetrics::default();
    }

    let evidence = candidate_symbol_evidence(candidates, workspace_path);
    if evidence.is_empty() {
        push_symbol_index_stale_degradation(
            degraded,
            "Symbol index is stale: no file-span provenance was available for changed-symbol context boosting.",
        );
        return ChangedSymbolBoostMetrics::default();
    }

    let source_paths = evidence
        .iter()
        .map(|item| item.target_path.as_str())
        .chain(changed_paths.iter().map(String::as_str))
        .collect::<BTreeSet<_>>();
    let sources = symbol_sources_for_paths(workspace_path, &source_paths, degraded);
    if sources.is_empty() {
        push_symbol_index_stale_degradation(
            degraded,
            "Symbol index is stale: no readable Rust sources were available for changed-symbol context boosting.",
        );
        return ChangedSymbolBoostMetrics::default();
    }
    let source_inputs = sources
        .iter()
        .map(|source| {
            crate::core::symbol_graph::RustSourceInput::new(
                source.relative_path.as_str(),
                source.contents.as_str(),
            )
        })
        .collect::<Vec<_>>();
    let snapshot =
        crate::core::symbol_graph::extract_rust_symbol_snapshot_from_sources(&source_inputs);
    if !snapshot.degraded.is_empty() {
        push_symbol_index_stale_degradation(
            degraded,
            "Symbol index is stale: source degradations were reported while extracting the changed-symbol snapshot.",
        );
    }

    for symbol in &snapshot.symbols {
        if changed_paths.contains(&symbol.path) {
            selectors.insert(normalize_symbol_key(&symbol.canonical_name));
            selectors.insert(normalize_symbol_key(&symbol.id));
            if let Some(short_name) = symbol.canonical_name.rsplit("::").next() {
                selectors.insert(normalize_symbol_key(short_name));
            }
        }
    }
    if selectors.is_empty() {
        return ChangedSymbolBoostMetrics::default();
    }

    let evidence_inputs = evidence
        .iter()
        .map(|item| {
            crate::core::symbol_graph::SymbolEvidenceInput::new(
                crate::models::SymbolEvidenceSourceKind::Memory,
                item.memory_id.to_string(),
                item.provenance_uri.as_str(),
                item.target_path.as_str(),
                item.start_line,
                item.end_line,
                1.0,
            )
        })
        .collect::<Vec<_>>();
    let link_set = crate::core::symbol_graph::link_symbol_evidence(&snapshot, &evidence_inputs);
    if !link_set.degraded.is_empty() {
        push_symbol_index_stale_degradation(
            degraded,
            "Symbol index is stale: some memory evidence links could not be resolved against the changed-symbol snapshot.",
        );
    }

    let symbols_by_id = snapshot
        .symbols
        .iter()
        .map(|symbol| (symbol.id.as_str(), symbol))
        .collect::<BTreeMap<_, _>>();
    let selected_symbols = selected_changed_symbols(&snapshot.symbols, &selectors);
    let mut matches = BTreeMap::<MemoryId, ChangedSymbolMatch>::new();
    for link in &link_set.links {
        let Some(symbol_id) = link.symbol_id.as_deref() else {
            continue;
        };
        let Some(symbol) = symbols_by_id.get(symbol_id) else {
            continue;
        };
        if let Some((anchor, match_kind)) =
            changed_symbol_boost_anchor(symbol, &selectors, &selected_symbols)
        {
            let reason = format!(
                "{}:{}:{}:{}",
                symbol.path,
                symbol.canonical_name,
                link.reason.as_str(),
                changed_symbol_boost_reason(match_kind, anchor)
            );
            if let Ok(memory_id) = MemoryId::from_str(&link.evidence_id) {
                matches.entry(memory_id).or_insert(ChangedSymbolMatch {
                    canonical_name: anchor.canonical_name.clone(),
                    reason,
                });
            }
        }
    }

    let mut boosted_candidates = 0_usize;
    for candidate in candidates {
        let Some(symbol_match) = matches.get(&candidate.memory_id) else {
            continue;
        };
        let base = candidate.relevance.into_inner();
        let boosted = (base + CONTEXT_CHANGED_SYMBOL_BOOST).min(1.0);
        if boosted <= base {
            continue;
        }
        if let Some(score) = unit_score(boosted) {
            candidate.relevance = score;
            candidate.why = format!(
                "{} symbolBoost changedSymbol={} boost={:.4} reason={}.",
                candidate.why,
                symbol_match.canonical_name,
                canonical_pack_explanation_delta(boosted - base),
                symbol_match.reason
            );
            boosted_candidates = boosted_candidates.saturating_add(1);
        }
    }

    ChangedSymbolBoostMetrics { boosted_candidates }
}

fn candidate_symbol_evidence(
    candidates: &[PackCandidate],
    workspace_path: &Path,
) -> Vec<CandidateSymbolEvidence> {
    let mut evidence = Vec::new();
    for candidate in candidates {
        for provenance in &candidate.provenance {
            let ProvenanceUri::File { path, span } = &provenance.uri else {
                continue;
            };
            let Some(span) = span else {
                continue;
            };
            let Some(target_path) = normalize_symbol_workspace_path(workspace_path, path) else {
                continue;
            };
            if !target_path.ends_with(".rs") {
                continue;
            }
            evidence.push(CandidateSymbolEvidence {
                memory_id: candidate.memory_id,
                provenance_uri: provenance.uri.to_string(),
                target_path,
                start_line: u32_saturating_from_u64(span.start),
                end_line: u32_saturating_from_u64(span.end.unwrap_or(span.start)),
            });
        }
    }
    evidence.sort_by(|left, right| {
        (
            left.memory_id,
            left.target_path.as_str(),
            left.start_line,
            left.end_line,
            left.provenance_uri.as_str(),
        )
            .cmp(&(
                right.memory_id,
                right.target_path.as_str(),
                right.start_line,
                right.end_line,
                right.provenance_uri.as_str(),
            ))
    });
    evidence.dedup();
    evidence
}

fn changed_rust_paths_from_git(workspace_path: &Path) -> Result<BTreeSet<String>, &'static str> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace_path)
        .args(["status", "--porcelain=v1", "--untracked-files=no"])
        .output()
        .map_err(|_| {
            "Symbol index is stale: git status could not be executed for changed-symbol context boosting."
        })?;
    if !output.status.success() {
        return Err(
            "Symbol index is stale: git status failed while deriving changed symbols from the workspace diff.",
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut paths = BTreeSet::new();
    for line in stdout.lines() {
        let Some(raw_path) = line.get(3..) else {
            continue;
        };
        let path = raw_path
            .split(" -> ")
            .last()
            .unwrap_or(raw_path)
            .trim()
            .trim_matches('"');
        if let Some(relative_path) = normalize_symbol_workspace_path(workspace_path, path)
            && relative_path.ends_with(".rs")
        {
            paths.insert(relative_path);
        }
    }
    Ok(paths)
}

fn symbol_sources_for_paths(
    workspace_path: &Path,
    paths: &BTreeSet<&str>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Vec<SymbolSourceText> {
    let mut sources = Vec::new();
    for path in paths {
        let Some(relative_path) = normalize_symbol_workspace_path(workspace_path, path) else {
            continue;
        };
        if !relative_path.ends_with(".rs") {
            continue;
        }
        let absolute_path = workspace_path.join(&relative_path);
        match read_symbol_source_no_follow_bounded(
            &absolute_path,
            crate::core::symbol_graph::DEFAULT_MAX_RUST_SOURCE_BYTES,
        ) {
            Ok(contents) => sources.push(SymbolSourceText {
                relative_path,
                contents,
            }),
            Err(_) => push_symbol_index_stale_degradation(
                degraded,
                "Symbol index is stale: a Rust source referenced by changed-symbol context boosting could not be read.",
            ),
        }
    }
    sources.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    sources.dedup_by(|left, right| left.relative_path == right.relative_path);
    sources
}

/// Read a Rust source file via the no-follow opener with a hard cap on the
/// allocation. The unbounded `read_context_file_to_string_no_follow` path
/// pre-sizes the `String` from the file's current length on every read, so a
/// peer-grown `.rs` file matching one of the `changed_symbols` paths would
/// inflate the allocation without bound on every `ee pack` invocation.
/// Wrapping the handle in `file.take(max_bytes + 1)` mirrors the
/// `symbol_graph::extract_paths` fix (27a3cb9b) so the parallel reader in
/// the pack hot path obeys the same `DEFAULT_MAX_RUST_SOURCE_BYTES` ceiling.
/// Over-cap reads land in the existing `symbol_index_stale` degraded code via
/// the caller's `Err` arm — same observable behavior as an unreadable
/// source.
fn read_symbol_source_no_follow_bounded(path: &Path, max_bytes: u64) -> io::Result<String> {
    let file = open_context_file_for_read_no_follow(path)?;
    let mut bytes = Vec::new();
    (&file)
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Rust source {} exceeds the {max_bytes}-byte changed-symbol context cap",
                path.display()
            ),
        ));
    }
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn normalize_symbol_workspace_path(workspace_path: &Path, raw_path: &str) -> Option<String> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    let relative = if path.is_absolute() {
        path.strip_prefix(workspace_path).ok()?.to_path_buf()
    } else {
        path
    };
    if relative.components().any(|component| {
        matches!(
            component,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return None;
    }
    let normalized = relative
        .components()
        .filter_map(|component| match component {
            std::path::Component::Normal(value) => Some(value.to_string_lossy()),
            std::path::Component::CurDir => None,
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    (!normalized.is_empty()).then_some(normalized)
}

fn symbol_matches_selectors(
    symbol: &crate::models::SymbolRecord,
    selectors: &BTreeSet<String>,
) -> bool {
    let canonical = normalize_symbol_key(&symbol.canonical_name);
    let id = normalize_symbol_key(&symbol.id);
    if selectors.contains(&canonical) || selectors.contains(&id) {
        return true;
    }
    symbol
        .canonical_name
        .rsplit("::")
        .next()
        .map(normalize_symbol_key)
        .is_some_and(|name| selectors.contains(&name))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ChangedSymbolBoostMatchKind {
    Direct,
    Adjacent,
}

fn selected_changed_symbols<'a>(
    symbols: &'a [crate::models::SymbolRecord],
    selectors: &BTreeSet<String>,
) -> Vec<&'a crate::models::SymbolRecord> {
    symbols
        .iter()
        .filter(|symbol| symbol_matches_selectors(symbol, selectors))
        .collect()
}

fn changed_symbol_boost_anchor<'a>(
    symbol: &'a crate::models::SymbolRecord,
    selectors: &BTreeSet<String>,
    selected_symbols: &[&'a crate::models::SymbolRecord],
) -> Option<(&'a crate::models::SymbolRecord, ChangedSymbolBoostMatchKind)> {
    if symbol_matches_selectors(symbol, selectors) {
        return Some((symbol, ChangedSymbolBoostMatchKind::Direct));
    }
    selected_symbols
        .iter()
        .copied()
        .find(|anchor| symbol_is_adjacent_to_changed_symbol(symbol, anchor))
        .map(|anchor| (anchor, ChangedSymbolBoostMatchKind::Adjacent))
}

fn symbol_is_adjacent_to_changed_symbol(
    symbol: &crate::models::SymbolRecord,
    anchor: &crate::models::SymbolRecord,
) -> bool {
    if symbol.id == anchor.id || symbol.path != anchor.path {
        return false;
    }
    symbol_line_gap(symbol, anchor) <= CONTEXT_CHANGED_SYMBOL_ADJACENCY_LINE_WINDOW
}

fn symbol_line_gap(left: &crate::models::SymbolRecord, right: &crate::models::SymbolRecord) -> u32 {
    if left.range.end_line < right.range.start_line {
        right.range.start_line.saturating_sub(left.range.end_line)
    } else if right.range.end_line < left.range.start_line {
        left.range.start_line.saturating_sub(right.range.end_line)
    } else {
        0
    }
}

fn changed_symbol_boost_reason(
    match_kind: ChangedSymbolBoostMatchKind,
    anchor: &crate::models::SymbolRecord,
) -> String {
    match match_kind {
        ChangedSymbolBoostMatchKind::Direct => "direct".to_string(),
        ChangedSymbolBoostMatchKind::Adjacent => {
            format!("adjacent_to={}", anchor.canonical_name)
        }
    }
}

fn normalize_symbol_selector(raw: &str) -> Option<String> {
    let normalized = normalize_symbol_key(raw);
    (!normalized.is_empty()).then_some(normalized)
}

fn normalize_symbol_key(raw: &str) -> String {
    raw.trim()
        .trim_end_matches("()")
        .to_ascii_lowercase()
        .replace('\\', "/")
}

fn u32_saturating_from_u64(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX).max(1)
}

fn push_symbol_index_stale_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    message: impl Into<String>,
) {
    let message = message.into();
    if degraded.iter().any(|entry| {
        entry.code == crate::models::symbol::SYMBOL_INDEX_STALE_CODE && entry.message == message
    }) {
        return;
    }
    // ADR 0042 planned `ee symbol snapshot --refresh`, but no such command was
    // built: the boost re-extracts symbols from sources on every pack.
    push_degradation(
        degraded,
        crate::models::symbol::SYMBOL_INDEX_STALE_CODE,
        ContextResponseSeverity::Low,
        message,
        Some(SYMBOL_INDEX_STALE_REPAIR.to_string()),
    );
}

const SYMBOL_INDEX_STALE_REPAIR: &str = "Symbols are re-read from workspace sources on every pack, so there is no index to rebuild; check that `git status` runs in the workspace, that the memories carry file-span provenance whose spans still match a symbol, and that their Rust sources are readable and parse.";

fn context_proximity_feature_enabled(workspace_path: &Path) -> Result<bool, String> {
    let config = context_workspace_config(workspace_path, "Proximity-to-seed scoring")?;
    Ok(config
        .and_then(|config| config.graph.feature.proximity_enabled)
        .unwrap_or(false))
}

fn push_proximity_feature_disabled_degradation(degraded: &mut Vec<ContextResponseDegradation>) {
    push_degradation(
        degraded,
        "graph_feature_disabled",
        ContextResponseSeverity::Medium,
        format!("Proximity-to-seed scoring is disabled by {GRAPH_FEATURE_PROXIMITY_ENABLED_KEY}."),
        Some(format!(
            "ee config set {GRAPH_FEATURE_PROXIMITY_ENABLED_KEY} true"
        )),
    );
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ContextProximityTreeError {
    Graph(String),
    GomoryHu(String),
}

fn context_proximity_tree(
    connection: &DbConnection,
) -> Result<Arc<crate::graph::gomory_hu::GomoryHuTree>, ContextProximityTreeError> {
    context_proximity_tree_with_cache(connection, context_proximity_tree_cache())
}

fn context_proximity_tree_with_cache(
    connection: &DbConnection,
    cache: &RwLock<Option<CachedContextProximityTree>>,
) -> Result<Arc<crate::graph::gomory_hu::GomoryHuTree>, ContextProximityTreeError> {
    // Read visibility and graph inputs together before consulting the process-wide
    // cache. Row counts/timestamps miss in-place edits and collide across stores.
    // Building from this same projection also prevents a key/data read race.
    let links = crate::graph::graph_projection_links(
        connection,
        &crate::graph::ProjectionOptions::default(),
    )
    .map_err(|error| ContextProximityTreeError::Graph(error.to_string()))?;
    let projection_hash = context_proximity_graph_hash(&links);
    {
        let guard = cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cached) = guard
            .as_ref()
            .filter(|cached| cached.projection_hash == projection_hash)
        {
            return Ok(Arc::clone(&cached.tree));
        }
    }

    let graph = context_proximity_graph(links).map_err(ContextProximityTreeError::Graph)?;
    let tree = Arc::new(
        crate::graph::gomory_hu::build_gomory_hu_tree(&graph)
            .map_err(|error| ContextProximityTreeError::GomoryHu(error.to_string()))?,
    );

    let mut guard = cache
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(CachedContextProximityTree {
        projection_hash,
        tree: Arc::clone(&tree),
    });

    Ok(tree)
}

fn context_proximity_tree_cache() -> &'static RwLock<Option<CachedContextProximityTree>> {
    CONTEXT_PROXIMITY_TREE_CACHE.get_or_init(|| RwLock::new(None))
}

fn context_proximity_graph_hash(links: &[crate::db::StoredMemoryLink]) -> blake3::Hash {
    let mut hasher = blake3::Hasher::new();
    hash_labeled_bytes(&mut hasher, "schema", b"ee.context.proximity_graph.v1");
    hash_labeled_count(&mut hasher, "links", links.len());
    // Preserve the deterministic source order used for graph construction,
    // including links with the same endpoints and different relations.
    for link in links {
        hash_labeled_bytes(&mut hasher, "src", link.src_memory_id.as_bytes());
        hash_labeled_bytes(&mut hasher, "dst", link.dst_memory_id.as_bytes());
        hash_labeled_bytes(&mut hasher, "relation", link.relation.as_bytes());
        hash_labeled_bytes(&mut hasher, "weight", &link.weight.to_bits().to_le_bytes());
        hash_labeled_bytes(
            &mut hasher,
            "confidence",
            &link.confidence.to_bits().to_le_bytes(),
        );
    }
    hasher.finalize()
}

fn context_proximity_graph(
    links: Vec<crate::db::StoredMemoryLink>,
) -> Result<fnx_classes::Graph, String> {
    use fnx_classes::AttrMap;
    use fnx_runtime::CgseValue;

    let mut graph = fnx_classes::Graph::strict();
    for link in links {
        graph.add_node(&link.src_memory_id);
        graph.add_node(&link.dst_memory_id);
        let mut attrs = AttrMap::new();
        attrs.insert(
            "weight".to_string(),
            CgseValue::Float(f64::from(link.weight)),
        );
        attrs.insert(
            "confidence".to_string(),
            CgseValue::Float(f64::from(link.confidence)),
        );
        attrs.insert(
            "relation".to_string(),
            CgseValue::String(link.relation.clone()),
        );
        graph
            .add_edge_with_attrs(link.src_memory_id, link.dst_memory_id, attrs)
            .map_err(|error| error.to_string())?;
    }
    Ok(graph)
}

fn configured_context_ppr_weight(workspace_path: &Path) -> Result<Option<f32>, String> {
    let Some(config) = context_workspace_config(workspace_path, "Personalized PageRank weight")?
    else {
        return Ok(None);
    };
    if !config.graph.feature.ppr_enabled.unwrap_or(false) {
        return Ok(None);
    }
    Ok(Some(
        config
            .graph
            .ppr
            .alpha
            .map(|alpha| alpha as f32)
            .unwrap_or(DEFAULT_CONTEXT_PPR_WEIGHT),
    ))
}

fn effective_context_ppr_weight(value: Option<f32>, configured: Option<f32>) -> f32 {
    match value {
        Some(value) if value.is_finite() => value.clamp(0.0, 1.0),
        Some(_) => DEFAULT_CONTEXT_PPR_WEIGHT,
        None => match configured {
            Some(configured) if configured.is_finite() => configured.clamp(0.0, 1.0),
            _ => 0.0,
        },
    }
}

fn latest_valid_memory_links_snapshot(
    connection: &DbConnection,
    workspace_ids: &BTreeSet<String>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<crate::db::StoredGraphSnapshot> {
    let mut stale_snapshot = None;
    for workspace_id in workspace_ids {
        match connection
            .get_latest_graph_snapshot(workspace_id, crate::db::GraphSnapshotType::MemoryLinks)
        {
            Ok(Some(snapshot)) if snapshot.status == crate::db::GraphSnapshotStatus::Valid => {
                return Some(snapshot);
            }
            Ok(Some(snapshot)) => {
                stale_snapshot.get_or_insert(snapshot);
            }
            Ok(None) => {}
            Err(error) => push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!("Graph snapshot posture could not be checked for {workspace_id}: {error}"),
                Some("ee graph centrality-refresh".to_string()),
            ),
        }
    }

    if let Some(snapshot) = stale_snapshot {
        push_degradation(
            degraded,
            GRAPH_PPR_SNAPSHOT_STALE_CODE,
            ContextResponseSeverity::Medium,
            format!(
                "PPR rerank skipped because graph snapshot {} is {}.",
                snapshot.id,
                snapshot.status.as_str()
            ),
            Some("ee graph snapshot refresh --workspace .".to_string()),
        );
    } else {
        push_degradation(
            degraded,
            "context_graph_snapshot_missing",
            ContextResponseSeverity::Low,
            "Personalized PageRank rerank skipped because no valid memory_links graph snapshot exists.",
            Some("ee graph centrality-refresh".to_string()),
        );
    }
    None
}

fn personalized_pagerank_seed_map(
    search_report: &SearchReport,
    candidates: &[PackCandidate],
) -> HashMap<MemoryId, f64> {
    let candidate_ids = candidates
        .iter()
        .map(|candidate| candidate.memory_id)
        .collect::<BTreeSet<_>>();
    let mut seed_map = HashMap::new();
    for hit in &search_report.results {
        let Ok(memory_id) = MemoryId::from_str(&hit.doc_id) else {
            continue;
        };
        if !candidate_ids.contains(&memory_id) {
            continue;
        }
        let Some(weight) = positive_f32_score(hit.ranking_score()) else {
            continue;
        };
        seed_map
            .entry(memory_id)
            .and_modify(|current| {
                if weight > *current {
                    *current = weight;
                }
            })
            .or_insert(weight);
    }
    seed_map
}

fn positive_f32_score(value: f32) -> Option<f64> {
    (value.is_finite() && value > 0.0).then_some(f64::from(value))
}

fn apply_graph_hints(
    connection: &DbConnection,
    search_options: &SearchOptions,
    filters: &crate::models::QueryFilters,
    include_tombstoned: bool,
    candidates: &mut Vec<PackCandidate>,
    degraded: &mut Vec<ContextResponseDegradation>,
    reference_time: Option<DateTime<Utc>>,
) -> Result<GraphHintApplicationMetrics, ContextPackError> {
    let graph = &filters.graph;
    if graph.is_empty() {
        return Ok(GraphHintApplicationMetrics::default());
    }

    let workspace_path = &search_options.workspace_path;
    let workspace_ids = graph_context_workspace_ids(connection, workspace_path, degraded);
    push_graph_snapshot_posture(connection, &workspace_ids, degraded);

    let mut metrics = GraphHintApplicationMetrics::default();
    let (graph_nodes, traversed_edges, missing_seeds) = graph_hint_nodes(
        connection,
        graph,
        &workspace_ids,
        include_tombstoned,
        degraded,
    );
    metrics.traversed_edges = traversed_edges;
    metrics.missing_seeds = missing_seeds;

    if graph_nodes.is_empty() {
        push_degradation(
            degraded,
            "context_graph_no_candidates",
            ContextResponseSeverity::Low,
            "Graph hints produced no candidate memories.",
            Some(
                "Check graph.seedMemories or create memory links with related memories."
                    .to_string(),
            ),
        );
        if !graph.include_orphans {
            let filtered = candidates.len();
            candidates.clear();
            metrics.filtered_candidates = filtered;
        }
        return Ok(metrics);
    }

    let graph_ids: BTreeSet<String> = graph_nodes.keys().cloned().collect();
    for candidate in candidates.iter_mut() {
        if let Some(evidence) = graph_nodes.get(&candidate.memory_id.to_string()) {
            if boost_candidate_for_graph(candidate, evidence) {
                metrics.boosted_candidates = metrics.boosted_candidates.saturating_add(1);
            }
        }
    }

    if !graph.include_orphans {
        let before = candidates.len();
        candidates.retain(|candidate| graph_ids.contains(&candidate.memory_id.to_string()));
        let filtered = before.saturating_sub(candidates.len());
        metrics.filtered_candidates = filtered;
        if filtered > 0 {
            let noun = if filtered == 1 {
                "candidate"
            } else {
                "candidates"
            };
            push_degradation(
                degraded,
                "context_graph_orphans_filtered",
                ContextResponseSeverity::Low,
                format!("{filtered} context {noun} excluded because graph.includeOrphans=false."),
                Some("Set graph.includeOrphans=true to keep lexical candidates outside the graph neighborhood.".to_string()),
            );
        }
    }

    let existing: BTreeSet<String> = candidates
        .iter()
        .map(|candidate| candidate.memory_id.to_string())
        .collect();
    let expansion_ids: Vec<String> = graph_nodes
        .keys()
        .filter(|memory_id| !existing.contains(*memory_id))
        .cloned()
        .collect();
    if expansion_ids.is_empty() {
        return Ok(metrics);
    }

    let expansion_refs: Vec<&str> = expansion_ids.iter().map(String::as_str).collect();
    let (memories, tags_map) = load_candidate_batch_maps(connection, &expansion_refs, degraded);
    let mut expanded_candidates = Vec::with_capacity(expansion_ids.len());
    for memory_id in expansion_ids {
        let Some(memory) = memories.get(&memory_id) else {
            metrics.missing_seeds = metrics.missing_seeds.saturating_add(1);
            if graph_nodes
                .get(&memory_id)
                .is_some_and(|evidence| evidence.depth == 0)
            {
                push_degradation(
                    degraded,
                    "context_graph_seed_missing",
                    ContextResponseSeverity::Low,
                    format!("Graph seed memory {memory_id} was not found in the memory store."),
                    Some(
                        "Use graph.seedMemories values returned by ee remember/search/why."
                            .to_string(),
                    ),
                );
            }
            continue;
        };
        if memory.tombstoned_at.is_some() && !include_tombstoned {
            continue;
        }
        if !context_graph_memory_admitted(
            connection,
            memory,
            degraded,
            "context_candidate_memory_batch_unavailable",
            ContextResponseSeverity::Medium,
            "Graph candidate admission",
        ) {
            continue;
        }
        if !workspace_ids.contains(&memory.workspace_id) {
            metrics.filtered_candidates = metrics.filtered_candidates.saturating_add(1);
            push_degradation(
                degraded,
                "context_graph_workspace_filtered",
                ContextResponseSeverity::Low,
                format!(
                    "Graph candidate {memory_id} belongs to workspace {}, outside the active workspace scope.",
                    memory.workspace_id
                ),
                Some("Use graph.seedMemories from the active workspace.".to_string()),
            );
            continue;
        }
        let tags = tags_map.get(&memory_id).cloned().unwrap_or_default();
        if !graph_memory_matches_filters(memory, &tags, filters, reference_time) {
            continue;
        }
        let Some(typed_memory_id) = MemoryId::from_str(&memory_id).ok() else {
            continue;
        };
        let Some(evidence) = graph_nodes.get(&memory_id) else {
            continue;
        };
        if let Some(candidate) = graph_candidate_from_memory(
            memory,
            typed_memory_id,
            &tags,
            evidence,
            workspace_path,
            Some(memory.workspace_id.as_str()),
            degraded,
        ) {
            expanded_candidates
                .push(candidate.with_lifecycle(pack_lifecycle_for_memory(memory, reference_time)));
        }
    }

    let before_quality = expanded_candidates.len();
    quality_score_direct_memory_candidates(
        connection,
        search_options,
        reference_time,
        &memories,
        &mut expanded_candidates,
        "Graph-hint",
        degraded,
    )?;
    metrics.expanded_candidates = expanded_candidates.len();
    metrics.filtered_candidates = metrics
        .filtered_candidates
        .saturating_add(before_quality.saturating_sub(expanded_candidates.len()));
    candidates.extend(expanded_candidates);

    if metrics.expanded_candidates > 0 {
        push_degradation(
            degraded,
            "context_graph_expanded_candidates",
            ContextResponseSeverity::Low,
            graph_expanded_candidates_message(metrics.expanded_candidates),
            None,
        );
    }

    Ok(metrics)
}

/// Graph topology and passive focus are retrieval priors, not exemptions from
/// memory authority or quality. Admit and score direct-source candidates with
/// the same policy as indexed search before adding them to the context pack.
fn quality_score_direct_memory_candidates(
    connection: &DbConnection,
    options: &SearchOptions,
    reference_time: Option<DateTime<Utc>>,
    memories: &BTreeMap<String, StoredMemory>,
    candidates: &mut Vec<PackCandidate>,
    source_label: &str,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Result<(), ContextPackError> {
    if candidates.is_empty() {
        return Ok(());
    }

    let config = crate::core::search::resolved_search_scoring_config(&options.workspace_path)
        .map_err(ContextPackError::Search)?;
    let reference_time = reference_time.or(options.as_of).unwrap_or_else(Utc::now);
    let candidate_ids = candidates
        .iter()
        .map(|candidate| candidate.memory_id.to_string())
        .collect::<BTreeSet<_>>();
    let local_ids = candidate_ids.iter().map(String::as_str).collect();
    let mut search_degraded = Vec::new();
    let admitted = crate::core::search::admit_local_memory_ids(
        connection,
        &local_ids,
        reference_time,
        &mut search_degraded,
    );
    push_search_degradations(degraded, &search_degraded);
    candidates.retain(|candidate| admitted.contains(&candidate.memory_id.to_string()));
    if candidates.is_empty() {
        return Ok(());
    }
    let mut hits: Vec<SearchHit> = candidates
        .iter()
        .filter_map(|candidate| {
            let memory_id = candidate.memory_id.to_string();
            let memory = memories.get(&memory_id)?;
            Some(SearchHit {
                doc_id: memory_id,
                score: candidate.relevance.into_inner(),
                // Internal scoring adapter; graph-only hits do not claim an
                // observed lexical/embedding/reranker source in pack metadata.
                source: ScoreSource::Lexical,
                fast_score: None,
                quality_score: None,
                lexical_score: None,
                rerank_score: None,
                metadata: Some(public_memory_fallback_metadata(memory, reference_time)),
                explanation: None,
            })
        })
        .collect();

    let mut search_degraded = Vec::new();
    crate::core::search::apply_quality_scoring(
        options,
        &mut hits,
        config,
        reference_time,
        Some(connection),
        Some(memories),
        None,
        &mut search_degraded,
    );
    push_search_degradations(degraded, &search_degraded);
    let scored_relevance: BTreeMap<String, UnitScore> = hits
        .into_iter()
        .filter_map(|hit| {
            pack_candidate_relevance_from_search_hit(&hit).map(|relevance| (hit.doc_id, relevance))
        })
        .collect();
    candidates.retain_mut(|candidate| {
        let Some(relevance) = scored_relevance.get(&candidate.memory_id.to_string()) else {
            return false;
        };
        let graph_relevance = candidate.relevance.into_inner();
        candidate.relevance = *relevance;
        candidate.why = format!(
            "{} {source_label} relevance {:.3} adjusted to {:.3} by the active memory-quality policy.",
            candidate.why,
            canonical_pack_explanation_score(graph_relevance),
            canonical_pack_explanation_score(relevance.into_inner()),
        );
        true
    });
    Ok(())
}

fn push_graph_snapshot_posture(
    connection: &DbConnection,
    workspace_ids: &BTreeSet<String>,
    degraded: &mut Vec<ContextResponseDegradation>,
) {
    let mut stale_snapshot = None;
    for workspace_id in workspace_ids {
        match connection
            .get_latest_graph_snapshot(workspace_id, crate::db::GraphSnapshotType::MemoryLinks)
        {
            Ok(Some(snapshot)) if snapshot.status == crate::db::GraphSnapshotStatus::Valid => {
                return;
            }
            Ok(Some(snapshot)) => {
                stale_snapshot.get_or_insert(snapshot);
            }
            Ok(None) => {}
            Err(error) => push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!("Graph snapshot posture could not be checked for {workspace_id}: {error}"),
                Some("ee graph centrality-refresh".to_string()),
            ),
        }
    }

    if let Some(snapshot) = stale_snapshot {
        push_degradation(
            degraded,
            "context_graph_snapshot_not_current",
            ContextResponseSeverity::Low,
            format!(
                "Graph snapshot {} is {}; query-file traversal used source-of-truth memory_links instead of snapshot centrality.",
                snapshot.id,
                snapshot.status.as_str()
            ),
            Some("ee graph centrality-refresh".to_string()),
        );
    } else {
        push_degradation(
            degraded,
            "context_graph_snapshot_missing",
            ContextResponseSeverity::Low,
            "No persisted graph snapshot exists; query-file traversal used source-of-truth memory_links without centrality boosts.",
            Some("ee graph centrality-refresh".to_string()),
        );
    }
}

fn graph_context_workspace_ids(
    connection: &DbConnection,
    workspace_path: &Path,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> BTreeSet<String> {
    let mut workspace_ids = BTreeSet::new();
    for path in context_workspace_path_keys(workspace_path) {
        workspace_ids.insert(stable_context_workspace_id(&path));
    }

    let requested = crate::core::workspace::stable_workspace_id(workspace_path);
    match crate::core::workspace::select_existing_workspace_row(
        connection,
        &requested,
        &[workspace_path],
    ) {
        Ok(Some(workspace)) => {
            workspace_ids.insert(workspace.id);
        }
        Ok(None) => {}
        Err(error) => push_degradation(
            degraded,
            "context_graph_workspace_lookup_unavailable",
            ContextResponseSeverity::Low,
            format!(
                "Graph snapshot posture could not resolve workspace path {}: {}",
                workspace_path.display(),
                error.message()
            ),
            Some("ee status --json".to_string()),
        ),
    }

    workspace_ids
}

fn context_graph_read_snapshot<'a>(
    connection: &'a DbConnection,
    degraded: &mut Vec<ContextResponseDegradation>,
    surface: &str,
) -> Option<crate::graph::GraphReadSnapshot<'a>> {
    match crate::graph::GraphReadSnapshot::begin_or_borrow(connection) {
        Ok(snapshot) => Some(snapshot),
        Err(_) => {
            push_degradation(
                degraded,
                "context_graph_snapshot_unavailable",
                ContextResponseSeverity::Low,
                format!(
                    "{surface} skipped because a consistent graph source view could not be opened."
                ),
                Some("ee doctor --json".to_owned()),
            );
            None
        }
    }
}

fn finish_context_graph_read_snapshot(
    snapshot: crate::graph::GraphReadSnapshot<'_>,
    degraded: &mut Vec<ContextResponseDegradation>,
    surface: &str,
) -> bool {
    if snapshot.finish().is_ok() {
        return true;
    }
    push_degradation(
        degraded,
        "context_graph_snapshot_unavailable",
        ContextResponseSeverity::Low,
        format!("{surface} skipped because its graph source view could not be released."),
        Some("ee doctor --json".to_owned()),
    );
    false
}

fn context_graph_memory_admitted(
    connection: &DbConnection,
    memory: &StoredMemory,
    degraded: &mut Vec<ContextResponseDegradation>,
    lookup_degradation_code: &str,
    lookup_degradation_severity: ContextResponseSeverity,
    lookup_surface: &str,
) -> bool {
    if !matches!(
        context_memory_seal_admission(
            connection,
            memory,
            degraded,
            lookup_degradation_code,
            lookup_degradation_severity,
            lookup_surface,
        ),
        ContextMemorySealAdmission::Admit
    ) {
        return false;
    }
    match connection.pending_memory_review_ids(&memory.workspace_id, &[memory.id.as_str()]) {
        Ok(held) => !held.contains(&memory.id),
        Err(_) => {
            push_degradation(
                degraded,
                lookup_degradation_code,
                lookup_degradation_severity,
                format!(
                    "{lookup_surface} could not verify pending memory review authority; the graph candidate was excluded."
                ),
                Some("ee outcome quarantine list --json".to_owned()),
            );
            false
        }
    }
}

fn graph_hint_nodes(
    connection: &DbConnection,
    graph: &crate::models::QueryGraphHints,
    workspace_ids: &BTreeSet<String>,
    include_tombstoned: bool,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> (BTreeMap<String, GraphHintEvidence>, usize, usize) {
    let Some(source_snapshot) =
        context_graph_read_snapshot(connection, degraded, "Graph traversal")
    else {
        return (BTreeMap::new(), 0, 0);
    };
    let mut nodes = BTreeMap::new();
    let mut frontier = BTreeSet::new();
    let mut missing_seeds = 0_usize;
    let mut valid_seeds = Vec::new();
    for seed in &graph.seed_memories {
        if MemoryId::from_str(seed).is_err() {
            missing_seeds = missing_seeds.saturating_add(1);
            push_degradation(
                degraded,
                "context_graph_seed_invalid",
                ContextResponseSeverity::Low,
                format!("Graph seed memory ID '{seed}' is not a valid memory ID."),
                Some("Use full mem_<26-character> memory IDs in graph.seedMemories.".to_string()),
            );
            continue;
        }
        valid_seeds.push(seed.as_str());
    }

    let (seed_memories, _) = load_candidate_batch_maps(connection, &valid_seeds, degraded);
    for seed in &graph.seed_memories {
        if !valid_seeds.contains(&seed.as_str()) {
            continue;
        }
        let Some(seed_memory) = seed_memories.get(seed) else {
            missing_seeds = missing_seeds.saturating_add(1);
            push_degradation(
                degraded,
                "context_graph_seed_missing",
                ContextResponseSeverity::Low,
                format!("Graph seed memory {seed} was not found in the memory store."),
                Some(
                    "Use graph.seedMemories values returned by ee remember/search/why.".to_string(),
                ),
            );
            continue;
        };
        if !workspace_ids.contains(&seed_memory.workspace_id) {
            push_degradation(
                degraded,
                "context_graph_seed_out_of_scope",
                ContextResponseSeverity::Low,
                format!(
                    "Graph seed memory {seed} belongs to workspace {}, outside the active workspace scope.",
                    seed_memory.workspace_id
                ),
                Some("Use graph.seedMemories from the active workspace.".to_string()),
            );
            continue;
        }
        if seed_memory.tombstoned_at.is_some() && !include_tombstoned {
            continue;
        }
        if !context_graph_memory_admitted(
            connection,
            seed_memory,
            degraded,
            "context_graph_neighborhood_unavailable",
            ContextResponseSeverity::Low,
            "Graph seed admission",
        ) {
            continue;
        }
        nodes.insert(
            seed.clone(),
            GraphHintEvidence {
                seed_memory_id: seed.clone(),
                depth: 0,
                relation: None,
                traversal: graph.traversal,
            },
        );
        frontier.insert(seed.clone());
    }

    let link_types: BTreeSet<String> = graph.link_types.iter().cloned().collect();
    let direction = graph_neighborhood_direction(graph.traversal);
    let mut traversed_edges = 0_usize;

    for depth in 0..graph.max_hops {
        if frontier.is_empty() {
            break;
        }
        let mut pending_neighbors = BTreeMap::new();
        let frontier_refs: Vec<&str> = frontier.iter().map(String::as_str).collect();
        let frontier_links = match connection.list_memory_links_for_memories(&frontier_refs, None) {
            Ok(links) => links,
            Err(error) => {
                push_degradation(
                    degraded,
                    "context_graph_neighborhood_unavailable",
                    ContextResponseSeverity::Low,
                    format!(
                        "Graph frontier neighborhood at depth {depth} could not be read: {error}"
                    ),
                    Some("ee graph neighborhood <memory-id> --json".to_string()),
                );
                break;
            }
        };
        let mut links_by_frontier = BTreeMap::<String, Vec<&crate::db::StoredMemoryLink>>::new();
        for link in &frontier_links {
            if frontier.contains(&link.src_memory_id) {
                links_by_frontier
                    .entry(link.src_memory_id.clone())
                    .or_default()
                    .push(link);
            }
            if link.dst_memory_id != link.src_memory_id && frontier.contains(&link.dst_memory_id) {
                links_by_frontier
                    .entry(link.dst_memory_id.clone())
                    .or_default()
                    .push(link);
            }
        }
        for memory_id in &frontier {
            let Some(links) = links_by_frontier.get(memory_id) else {
                continue;
            };
            for edge in crate::graph::graph_neighborhood_edges_from_links(
                memory_id,
                direction,
                links.iter().copied(),
            ) {
                if !link_types.is_empty() && !link_types.contains(&edge.relation) {
                    continue;
                }
                traversed_edges = traversed_edges.saturating_add(1);
                if nodes.contains_key(&edge.neighbor_memory_id) {
                    continue;
                }
                let seed_memory_id = nodes
                    .get(memory_id)
                    .map(|evidence| evidence.seed_memory_id.clone())
                    .unwrap_or_else(|| memory_id.clone());
                pending_neighbors
                    .entry(edge.neighbor_memory_id.clone())
                    .or_insert(GraphHintEvidence {
                        seed_memory_id,
                        depth: depth.saturating_add(1),
                        relation: Some(edge.relation.clone()),
                        traversal: graph.traversal,
                    });
            }
        }

        let pending_refs: Vec<&str> = pending_neighbors.keys().map(String::as_str).collect();
        let (neighbor_memories, _) = load_candidate_batch_maps(connection, &pending_refs, degraded);
        let mut next_frontier = BTreeSet::new();
        for (neighbor_id, evidence) in pending_neighbors {
            let Some(neighbor_memory) = neighbor_memories.get(&neighbor_id) else {
                continue;
            };
            if neighbor_memory.tombstoned_at.is_some() && !include_tombstoned {
                continue;
            }
            if !context_graph_memory_admitted(
                connection,
                neighbor_memory,
                degraded,
                "context_graph_neighborhood_unavailable",
                ContextResponseSeverity::Low,
                "Graph neighbor admission",
            ) {
                continue;
            }
            if !workspace_ids.contains(&neighbor_memory.workspace_id) {
                push_degradation(
                    degraded,
                    "context_graph_workspace_filtered",
                    ContextResponseSeverity::Low,
                    format!(
                        "Graph neighbor {neighbor_id} belongs to workspace {}, outside the active workspace scope.",
                        neighbor_memory.workspace_id
                    ),
                    Some("Use graph.seedMemories from the active workspace.".to_string()),
                );
                continue;
            }
            if nodes.insert(neighbor_id.clone(), evidence).is_none() {
                next_frontier.insert(neighbor_id);
            }
        }
        frontier = next_frontier;
    }

    if !finish_context_graph_read_snapshot(source_snapshot, degraded, "Graph traversal") {
        return (BTreeMap::new(), 0, missing_seeds);
    }
    (nodes, traversed_edges, missing_seeds)
}

fn graph_neighborhood_direction(
    traversal: crate::models::QueryGraphTraversal,
) -> crate::graph::GraphNeighborhoodDirection {
    match traversal {
        crate::models::QueryGraphTraversal::Outbound => {
            crate::graph::GraphNeighborhoodDirection::Outgoing
        }
        crate::models::QueryGraphTraversal::Inbound => {
            crate::graph::GraphNeighborhoodDirection::Incoming
        }
        crate::models::QueryGraphTraversal::Bidirectional => {
            crate::graph::GraphNeighborhoodDirection::Both
        }
    }
}

fn boost_candidate_for_graph(candidate: &mut PackCandidate, evidence: &GraphHintEvidence) -> bool {
    let current = candidate.relevance.into_inner();
    let boost = match evidence.depth {
        0 => 0.20,
        1 => 0.14,
        2 => 0.09,
        _ => 0.05,
    };
    // Graph proximity is a prior, not a replacement for memory quality.
    // An absolute floor used to promote even zero-relevance memories to 0.98,
    // erasing confidence, harmful-feedback, maturity, and recency penalties.
    let boosted = (current * (1.0 + boost)).min(1.0);
    let Some(score) = unit_score(boosted) else {
        return false;
    };
    if boosted <= current {
        return false;
    }
    candidate.relevance = score;
    candidate.why = format!(
        "{} Graph query-file hint boosted this memory: seed={}, depth={}, traversal={}, relation={}.",
        candidate.why,
        evidence.seed_memory_id,
        evidence.depth,
        evidence.traversal.as_str(),
        evidence.relation.as_deref().unwrap_or("seed")
    );
    true
}

fn graph_memory_matches_filters(
    memory: &StoredMemory,
    tags: &[String],
    filters: &crate::models::QueryFilters,
    reference_time: Option<DateTime<Utc>>,
) -> bool {
    if !filters.filters.is_empty() {
        let reference_time = reference_time.unwrap_or_else(Utc::now);
        let metadata = memory_fallback_metadata(memory, reference_time);
        if !filters.matches(Some(&metadata)) {
            return false;
        }
    }
    if !filters.tags.is_empty() && !filters.matches_tags(tags) {
        return false;
    }
    if !filters.temporal.is_empty()
        && matches!(
            temporal_memory_outcome(memory, &filters.temporal),
            TemporalCandidateOutcome::Exclude
        )
    {
        return false;
    }
    if !filters.trust.is_empty() {
        let posture = posture_for_trust_class(&memory.trust_class);
        if !filters.trust.matches(&memory.trust_class, posture) {
            return false;
        }
    }
    // `redaction_allow_categories` already returns true for an empty
    // allow-list, so guarding the call on `!is_empty()` only re-derives that
    // short-circuit behind a double negation.
    redaction_allow_categories(&memory.content, &filters.redaction)
}

fn redaction_allow_categories(content: &str, filters: &crate::models::RedactionFilters) -> bool {
    if filters.allow_categories.is_empty() {
        return true;
    }

    let allowed: BTreeSet<&str> = filters
        .allow_categories
        .iter()
        .map(String::as_str)
        .collect();
    let report = crate::policy::redact_secret_like_content(content);
    report
        .redacted_reasons
        .iter()
        .all(|reason| allowed.contains(reason))
}

fn filter_candidates_by_memory_scope(
    connection: &DbConnection,
    candidates: &mut Vec<PackCandidate>,
    scope_context: &MemoryScopeContext,
    degraded: &mut Vec<ContextResponseDegradation>,
    preloaded_memories: Option<&BTreeMap<String, StoredMemory>>,
    global_store_memory_ids: &BTreeSet<String>,
) -> MemoryScopeStats {
    if let Some(error) = scope_context.team_roster_read_error() {
        push_degradation(
            degraded,
            "scope_metadata_unavailable",
            ContextResponseSeverity::Medium,
            format!("Context could not verify team membership: {error}"),
            Some("ee doctor --json".to_owned()),
        );
    }
    let mut stats = scope_context.stats();
    if candidates.is_empty() {
        return stats;
    }

    if matches!(
        scope_context.scope,
        MemoryScope::Swarm | MemoryScope::Workspace
    ) {
        for _ in candidates.iter() {
            stats.record_candidate(true);
        }
        return stats;
    }

    if matches!(
        scope_context.scope,
        MemoryScope::SelfOnly | MemoryScope::Team
    ) && scope_context.current_agent.is_none()
    {
        push_degradation(
            degraded,
            "scope_agent_unavailable",
            ContextResponseSeverity::Medium,
            format!(
                "Memory scope `{}` needs the current agent identity, but EE_AGENT_NAME is unset.",
                scope_context.scope.as_str()
            ),
            Some("Set EE_AGENT_NAME for self/team scoped retrieval.".to_string()),
        );
    }

    let candidate_memory_ids: BTreeSet<String> = candidates
        .iter()
        .map(|candidate| candidate.memory_id.to_string())
        .collect();
    let candidate_memory_refs: Vec<&str> =
        candidate_memory_ids.iter().map(String::as_str).collect();
    let (mut scope_memories, read_error): (BTreeMap<String, StoredMemory>, Option<String>) =
        match connection.get_memories_batch(&candidate_memory_refs) {
            Ok(memories) => (memories, None),
            Err(error) => (BTreeMap::new(), Some(error.to_string())),
        };
    if let Some(preloaded) = preloaded_memories {
        for memory_id in &candidate_memory_ids {
            if let Some(memory) = preloaded.get(memory_id) {
                scope_memories
                    .entry(memory_id.clone())
                    .or_insert_with(|| memory.clone());
            }
        }
    }
    let (scope_tags, tag_read_error): (BTreeMap<String, Vec<String>>, Option<String>) =
        if matches!(scope_context.scope, MemoryScope::Global) {
            match connection.get_memory_tags_batch(&candidate_memory_refs) {
                Ok(tags) => (tags, None),
                Err(error) => (BTreeMap::new(), Some(error.to_string())),
            }
        } else {
            (BTreeMap::new(), None)
        };

    let mut scoped = Vec::with_capacity(candidates.len());
    let global_scope_tags = [GLOBAL_MEMORY_SCOPE_TAG.to_owned()];
    for candidate in std::mem::take(candidates) {
        let memory_id = candidate.memory_id.to_string();
        match scope_memories.get(&memory_id) {
            Some(memory) => {
                let tags = if matches!(scope_context.scope, MemoryScope::Global)
                    && global_store_memory_ids.contains(&memory_id)
                {
                    global_scope_tags.as_slice()
                } else {
                    scope_tags.get(&memory_id).map(Vec::as_slice).unwrap_or(&[])
                };
                let in_scope = if scope_context.scope == MemoryScope::Verified
                    && candidate.trust.subclass.as_deref() == Some("procedural_rule")
                {
                    // Verified is a declared trust-class lane, not permission
                    // to treat unsigned guidance as authoritative. The rule's
                    // own class decides this lane; its parent cannot lend or
                    // remove verification. Its effective posture stays advisory.
                    matches!(
                        candidate.trust.class,
                        TrustClass::HumanExplicit
                            | TrustClass::PeerHumanAttested
                            | TrustClass::AgentValidated
                    )
                } else {
                    scope_context.memory_in_scope_with_tags(memory, tags)
                };
                stats.record_candidate_id(in_scope, Some(&memory_id));
                if in_scope {
                    scoped.push(candidate);
                }
            }
            None => {
                stats.record_candidate_id(false, Some(&memory_id));
            }
        }
    }

    if let Some(error) = read_error {
        push_degradation(
            degraded,
            "scope_metadata_unavailable",
            ContextResponseSeverity::Medium,
            format!("Context could not verify memory scope against the memory database: {error}"),
            Some("ee doctor --json".to_string()),
        );
    }
    if let Some(error) = tag_read_error {
        push_degradation(
            degraded,
            "scope_metadata_unavailable",
            ContextResponseSeverity::Medium,
            format!("Context could not verify global memory scope tags: {error}"),
            Some("ee doctor --json".to_string()),
        );
    }

    if scope_context.strict_scope && stats.strict_violations > 0 {
        let excluded = stats.strict_violations;
        push_degradation(
            degraded,
            "scope_strict_excluded_evidence",
            ContextResponseSeverity::Medium,
            scope_strict_excluded_message(scope_context.scope, excluded),
            Some("Retry without --strict-scope or use --memory-scope swarm.".to_string()),
        );
        scoped.clear();
    } else if stats.candidates_excluded_by_scope > 0 {
        let excluded = stats.candidates_excluded_by_scope;
        push_degradation(
            degraded,
            "scope_excluded_evidence",
            ContextResponseSeverity::Low,
            scope_excluded_message(scope_context.scope, excluded),
            Some(
                "Use --memory-scope swarm to inspect all candidate evidence, or pass --strict-scope to fail closed."
                    .to_string(),
            ),
        );
    }

    *candidates = scoped;
    stats
}

/// True when a search hit was read from the separate user-global store
/// (ADR 0083) rather than the workspace database.
fn search_hit_is_global_store_lane(hit: &crate::core::search::SearchHit) -> bool {
    hit.metadata
        .as_ref()
        .and_then(|metadata| metadata.get("storeLane"))
        .and_then(serde_json::Value::as_str)
        == Some(crate::core::global_store::GLOBAL_PROVENANCE_LANE)
}

fn global_store_search_memory_ids(
    search_report: &crate::core::search::SearchReport,
) -> BTreeSet<String> {
    search_report
        .results
        .iter()
        .filter(|hit| search_hit_is_global_store_lane(hit))
        .filter_map(|hit| MemoryId::from_str(&hit.doc_id).ok())
        .map(|memory_id| memory_id.to_string())
        .collect()
}

/// Candidate content is the complete hydrated source body, before output
/// redaction or LOD. Matching it never substitutes a colliding local body for
/// a global or cross-shard candidate and never authorizes a missing source.
fn filter_candidates_by_query_exclusions(
    exclusions: Option<&QueryExclusions>,
    candidates: &mut Vec<PackCandidate>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Vec<PackOmission> {
    let Some(exclusions) = exclusions else {
        return Vec::new();
    };
    let mut omitted = Vec::new();
    candidates.retain(|candidate| {
        if !exclusions.matches(&candidate.content) {
            return true;
        }
        omitted.push(PackOmission {
            memory_id: candidate.memory_id,
            estimated_tokens: candidate.estimated_tokens,
            relevance: candidate.relevance,
            utility: candidate.utility,
            attempt_family_multiplicity: candidate.attempt_family_multiplicity.clone(),
            reason: PackOmissionReason::ExcludedByFilter,
            rejected_at: PackRejectionStage::CandidateFilter,
            feasible: false,
            could_fit_with_budget: None,
        });
        false
    });
    omitted.sort_by_key(|omission| omission.memory_id);
    if !omitted.is_empty() {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Low,
            format!(
                "{} candidate memories excluded by query term or phrase exclusions after source hydration.",
                omitted.len(),
            ),
            None,
        );
    }
    omitted
}

fn filter_candidates_by_instruction_authority(
    candidates: &mut Vec<PackCandidate>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Vec<PackOmission> {
    let mut omitted = Vec::new();
    let mut signal_codes = BTreeSet::new();
    candidates.retain(|candidate| {
        let report = crate::policy::detect_instruction_like_content(&candidate.content);
        let codes = report.authority_signal_codes();
        if codes.is_empty() {
            return true;
        }
        signal_codes.extend(codes);
        omitted.push(PackOmission {
            memory_id: candidate.memory_id,
            estimated_tokens: candidate.estimated_tokens,
            relevance: candidate.relevance,
            utility: candidate.utility,
            attempt_family_multiplicity: candidate.attempt_family_multiplicity.clone(),
            reason: PackOmissionReason::ExcludedByPolicy,
            rejected_at: PackRejectionStage::CandidateFilter,
            feasible: false,
            could_fit_with_budget: None,
        });
        false
    });
    omitted.sort_by_key(|omission| omission.memory_id);
    if !omitted.is_empty() {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Medium,
            format!(
                "{} candidate memories excluded by instruction-authority policy ({}). Stored memories remain unchanged.",
                omitted.len(),
                signal_codes.into_iter().collect::<Vec<_>>().join(", "),
            ),
            Some(
                "Inspect the excluded memory IDs with ee why before revising stored guidance."
                    .to_string(),
            ),
        );
    }
    omitted
}

fn filter_candidates_by_required_fresh_sentinels(
    connection: &DbConnection,
    candidates: &mut Vec<PackCandidate>,
    reference_time: DateTime<Utc>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Result<Vec<PackOmission>, ContextPackError> {
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let mut retained = Vec::with_capacity(candidates.len());
    let mut omitted = Vec::new();
    let mut failure_examples = Vec::new();
    for candidate in std::mem::take(candidates) {
        let memory_id = candidate.memory_id.to_string();
        match sentinel_candidate_freshness(connection, &memory_id, reference_time)? {
            SentinelCandidateFreshness::NoSentinels | SentinelCandidateFreshness::Fresh => {
                retained.push(candidate);
            }
            SentinelCandidateFreshness::Blocked(reason) => {
                if failure_examples.len() < 3 {
                    failure_examples.push(format!("{memory_id}:{reason}"));
                }
                omitted.push(PackOmission {
                    memory_id: candidate.memory_id,
                    estimated_tokens: candidate.estimated_tokens,
                    relevance: candidate.relevance,
                    utility: candidate.utility,
                    attempt_family_multiplicity: candidate.attempt_family_multiplicity.clone(),
                    reason: PackOmissionReason::ExcludedByPolicy,
                    rejected_at: PackRejectionStage::Selection,
                    feasible: false,
                    could_fit_with_budget: None,
                });
            }
        }
    }
    let omitted_count = omitted.len();
    *candidates = retained;
    if omitted_count > 0 {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Medium,
            format!(
                "{omitted_count} sentinel-backed candidate memor{} excluded by --require-fresh-sentinels{}.",
                if omitted_count == 1 {
                    "y was"
                } else {
                    "ies were"
                },
                if failure_examples.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", failure_examples.join(", "))
                }
            ),
            Some(
                "Run `ee sentinel check --workspace . --json` before requiring fresh sentinels."
                    .to_string(),
            ),
        );
    }
    Ok(omitted)
}

enum SentinelCandidateFreshness {
    NoSentinels,
    Fresh,
    Blocked(&'static str),
}

fn sentinel_candidate_freshness(
    connection: &DbConnection,
    memory_id: &str,
    reference_time: DateTime<Utc>,
) -> Result<SentinelCandidateFreshness, ContextPackError> {
    let specs: Vec<_> = connection
        .list_memory_sentinel_specs(memory_id)
        .map_err(|error| {
            ContextPackError::Storage(format!("Failed to load sentinel specs: {error}"))
        })?
        .into_iter()
        // Revive-polarity sentinels watch for a retired memory's blocker to
        // clear: their predicate is EXPECTED to fail while the memory stays
        // down, so they must never gate serving. Only gate-polarity specs
        // participate in freshness (bd-wake-on-condition-inverse-sentinel-65uci).
        .filter(|spec| spec.polarity == crate::models::MemorySentinelPolarity::Gate)
        .collect();
    if specs.is_empty() {
        return Ok(SentinelCandidateFreshness::NoSentinels);
    }
    for spec in specs {
        let latest = connection
            .latest_memory_sentinel_result(&spec.spec_hash)
            .map_err(|error| {
                ContextPackError::Storage(format!("Failed to load sentinel result: {error}"))
            })?;
        let Some(latest) = latest else {
            return Ok(SentinelCandidateFreshness::Blocked("missing_result"));
        };
        match latest.status {
            MemorySentinelResultStatus::Pass => {}
            MemorySentinelResultStatus::Fail => {
                return Ok(SentinelCandidateFreshness::Blocked("fail"));
            }
            MemorySentinelResultStatus::Unknown => {
                return Ok(SentinelCandidateFreshness::Blocked("unknown"));
            }
            MemorySentinelResultStatus::Degraded => {
                return Ok(SentinelCandidateFreshness::Blocked("degraded"));
            }
        }
        if sentinel_result_stale(
            &latest.checked_at,
            latest
                .stale_threshold_seconds
                .or(spec.stale_threshold_seconds),
            reference_time,
        ) {
            return Ok(SentinelCandidateFreshness::Blocked("stale"));
        }
    }
    Ok(SentinelCandidateFreshness::Fresh)
}

fn sentinel_result_stale(
    checked_at: &str,
    stale_threshold_seconds: Option<u64>,
    reference_time: DateTime<Utc>,
) -> bool {
    let Some(threshold) = stale_threshold_seconds else {
        return false;
    };
    let Ok(checked_at) =
        DateTime::parse_from_rfc3339(checked_at).map(|timestamp| timestamp.with_timezone(&Utc))
    else {
        return true;
    };
    reference_time
        .signed_duration_since(checked_at)
        .num_seconds()
        > threshold as i64
}

fn filter_candidates_by_redaction_allow_categories(
    candidates: &mut Vec<PackCandidate>,
    filters: &crate::models::RedactionFilters,
) -> usize {
    if filters.allow_categories.is_empty() {
        return 0;
    }

    let before = candidates.len();
    candidates.retain(|candidate| redaction_allow_categories(&candidate.content, filters));
    before.saturating_sub(candidates.len())
}

fn graph_candidate_from_memory(
    memory: &StoredMemory,
    memory_id: MemoryId,
    tags: &[String],
    evidence: &GraphHintEvidence,
    workspace_path: &Path,
    bound_workspace_id: Option<&str>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<PackCandidate> {
    let mut provenance = Vec::new();
    let mut source_signals = None;
    if let Some(memory_provenance) = provenance_for_memory(
        memory,
        memory_id,
        workspace_path,
        bound_workspace_id,
        degraded,
    ) {
        source_signals = Some(memory_provenance.attach_to(&mut provenance));
    }
    if let Ok(seed_id) = MemoryId::from_str(&evidence.seed_memory_id)
        && let Ok(graph_provenance) = PackProvenance::new(
            ProvenanceUri::EeMemory(seed_id),
            format!(
                "Graph query-file hint reached {} from seed {} at depth {} via {} traversal.",
                memory.id,
                evidence.seed_memory_id,
                evidence.depth,
                evidence.traversal.as_str()
            ),
        )
    {
        provenance.push(graph_provenance);
    }
    let relevance = graph_expansion_relevance(evidence.depth)?;
    let utility = unit_score(memory.utility)?;
    let candidate = PackCandidate::new(PackCandidateInput {
        memory_id,
        section: section_for_memory(memory),
        content: memory.content.clone(),
        estimated_tokens: estimate_tokens_default(&memory.content),
        relevance,
        utility,
        provenance,
        why: format!(
            "Selected by ee.query.v1 graph hint: seed={}, depth={}, traversal={}, relation={}.",
            evidence.seed_memory_id,
            evidence.depth,
            evidence.traversal.as_str(),
            evidence.relation.as_deref().unwrap_or("seed")
        ),
    })
    .ok()?;
    let candidate = apply_source_signals(candidate, source_signals)
        .with_diversity_key(diversity_key_for_memory(memory, tags))
        .with_trust_signal(trust_signal_for_memory(memory, memory_id, degraded));
    let candidate = match memory.tombstoned_at.as_ref() {
        Some(tombstoned_at) => candidate.with_tombstoned_at(tombstoned_at.clone()),
        None => candidate,
    };
    Some(candidate)
}

fn graph_expansion_relevance(depth: u32) -> Option<UnitScore> {
    let relevance = match depth {
        0 => 0.96,
        1 => 0.90,
        2 => 0.84,
        _ => 0.78,
    };
    unit_score(relevance)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TemporalCandidateOutcome {
    Include,
    Exclude,
    IncludeRelaxedInvalid,
}

fn temporal_memory_outcome(
    memory: &StoredMemory,
    filters: &crate::models::QueryTemporalFilters,
) -> TemporalCandidateOutcome {
    if filters.is_empty() {
        return TemporalCandidateOutcome::Include;
    }

    if !temporal_record_matches(&memory.created_at, &memory.updated_at, filters) {
        return TemporalCandidateOutcome::Exclude;
    }

    temporal_memory_validity_outcome(memory, filters)
}

fn temporal_memory_validity_outcome(
    memory: &StoredMemory,
    filters: &crate::models::QueryTemporalFilters,
) -> TemporalCandidateOutcome {
    let Some(validity) = &filters.validity else {
        return TemporalCandidateOutcome::Include;
    };
    match validity.posture {
        crate::models::QueryTemporalValidityPosture::Ignore => TemporalCandidateOutcome::Include,
        crate::models::QueryTemporalValidityPosture::Strict => {
            if memory_temporally_invalid_at(
                memory,
                validity
                    .reference_time
                    .or(filters.as_of)
                    .unwrap_or_else(Utc::now),
            ) {
                TemporalCandidateOutcome::Exclude
            } else {
                TemporalCandidateOutcome::Include
            }
        }
        crate::models::QueryTemporalValidityPosture::Relaxed => {
            if memory_temporally_invalid_at(
                memory,
                validity
                    .reference_time
                    .or(filters.as_of)
                    .unwrap_or_else(Utc::now),
            ) {
                TemporalCandidateOutcome::IncludeRelaxedInvalid
            } else {
                TemporalCandidateOutcome::Include
            }
        }
    }
}

fn temporal_record_matches(
    created_at: &str,
    updated_at: &str,
    filters: &crate::models::QueryTemporalFilters,
) -> bool {
    if filters.is_empty() {
        return true;
    }
    let Some(created_at) = parse_stored_memory_timestamp(created_at) else {
        return false;
    };
    if filters.after.is_some_and(|after| created_at < after)
        || filters.before.is_some_and(|before| created_at > before)
    {
        return false;
    }
    filters.as_of.is_none_or(|as_of| {
        row_timestamp_within_bound(created_at, as_of)
            && parse_stored_memory_timestamp(updated_at)
                .is_some_and(|updated| row_timestamp_within_bound(updated, as_of))
    })
}

/// Compare a ROW BOOKKEEPING timestamp (`created_at`, `updated_at`) against an
/// `as_of` bound, at the granularity the bound is actually expressed in.
///
/// bd-docid. `--as-of` is routinely handed a value that was read out of an
/// AUTHOR VALIDITY column: the CLI surfaces take `valid_from` and
/// `superseded_at` as revision boundaries, and `normalize_validity_timestamp`
/// writes those at `SecondsFormat::Secs` (see `core::memory`, bd-o22r0). Row
/// bookkeeping columns are written by `normalize_row_timestamp` and carry
/// sub-second precision *by contract* — the two canons are deliberately
/// different and rewriting either one is what those beads forbid.
///
/// Comparing the canons directly with `<=` therefore excludes every row whose
/// row timestamp lands in the same second as the bound. `ee memory revise`
/// produces exactly that: the new revision's `valid_from` is the truncated
/// `revised_at` while its `created_at` is the untruncated instant, and the
/// superseded predecessor's `updated_at` is bumped the same way — so a pack
/// read at `--as-of <the revision boundary>` dropped BOTH revisions and came
/// back empty.
///
/// The write side already obeys "use the canon of what you are comparing to".
/// This is the read-side half of the same rule: when the bound carries no
/// sub-second component, compare seconds to seconds. A bound that does carry
/// sub-second precision is compared exactly, unchanged.
fn row_timestamp_within_bound(row: DateTime<Utc>, bound: DateTime<Utc>) -> bool {
    if bound.timestamp_subsec_nanos() == 0 {
        row.timestamp() <= bound.timestamp()
    } else {
        row <= bound
    }
}

fn memory_temporally_invalid_at(memory: &StoredMemory, reference_time: DateTime<Utc>) -> bool {
    if let Some(valid_from) = memory.valid_from.as_deref() {
        let Some(valid_from) = parse_stored_memory_timestamp(valid_from) else {
            return true;
        };
        if valid_from > reference_time {
            return true;
        }
    }
    if let Some(valid_to) = memory.valid_to.as_deref() {
        let Some(valid_to) = parse_stored_memory_timestamp(valid_to) else {
            return true;
        };
        if valid_to < reference_time {
            return true;
        }
    }
    false
}

fn parse_stored_memory_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .ok()
}

fn pack_lifecycle_for_memory(
    memory: &StoredMemory,
    reference_time: Option<DateTime<Utc>>,
) -> PackItemLifecycle {
    let reference_time = reference_time.unwrap_or_else(Utc::now);
    PackItemLifecycle {
        validity_status: validity_status_for_memory(memory, reference_time).to_owned(),
        validity_window_kind: validity_window_kind(
            memory.valid_from.as_deref(),
            memory.valid_to.as_deref(),
        )
        .to_owned(),
        valid_from: memory.valid_from.clone(),
        valid_to: memory.valid_to.clone(),
    }
}

fn validity_status_for_memory(
    memory: &StoredMemory,
    reference_time: DateTime<Utc>,
) -> &'static str {
    let valid_from = match memory.valid_from.as_deref() {
        Some(raw) => match parse_stored_memory_timestamp(raw) {
            Some(timestamp) => Some(timestamp),
            None => return "malformed",
        },
        None => None,
    };
    let valid_to = match memory.valid_to.as_deref() {
        Some(raw) => match parse_stored_memory_timestamp(raw) {
            Some(timestamp) => Some(timestamp),
            None => return "malformed",
        },
        None => None,
    };

    if valid_from.is_none() && valid_to.is_none() {
        "unknown"
    } else if valid_from.is_some_and(|timestamp| timestamp > reference_time) {
        "future"
    } else if valid_to.is_some_and(|timestamp| timestamp < reference_time) {
        "expired"
    } else {
        "current"
    }
}

fn validity_window_kind(valid_from: Option<&str>, valid_to: Option<&str>) -> &'static str {
    match (valid_from, valid_to) {
        (None, None) => "unbounded",
        (Some(from), Some(to)) if from == to => "instant",
        (Some(_), Some(_)) => "bounded",
        (Some(_), None) => "starts_at",
        (None, Some(_)) => "ends_at",
    }
}

fn load_candidate_batch_maps(
    connection: &DbConnection,
    memory_ids: &[&str],
    degraded: &mut Vec<ContextResponseDegradation>,
) -> (
    BTreeMap<String, StoredMemory>,
    BTreeMap<String, Vec<String>>,
) {
    let (memories, tags_map, _) = load_candidate_batch_maps_with_preloaded(
        connection,
        memory_ids,
        None,
        std::iter::empty(),
        degraded,
    );
    (memories.into_owned(), tags_map)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ContextMemorySealAdmission {
    Admit,
    Sealed,
    LookupUnavailable,
}

/// Admit content only after checking durable seal authority in this snapshot.
///
/// Body spelling cannot prove that a seal is open: damaged or stale rows may
/// retain real text behind a closed seal, while revealed content may itself be
/// the placeholder string. Closed inherited seals and unreadable lineage or
/// sidecar state withhold the candidate.
fn context_memory_seal_admission(
    connection: &DbConnection,
    memory: &StoredMemory,
    degraded: &mut Vec<ContextResponseDegradation>,
    lookup_degradation_code: &str,
    lookup_degradation_severity: ContextResponseSeverity,
    lookup_surface: &str,
) -> ContextMemorySealAdmission {
    match connection.get_effective_memory_seal(&memory.id) {
        Ok(Some(seal)) if seal.is_sealed() => ContextMemorySealAdmission::Sealed,
        Ok(_) if crate::mesh::team::TeamBodyVisibility::default().allows(connection, memory) => {
            ContextMemorySealAdmission::Admit
        }
        Ok(_) => ContextMemorySealAdmission::LookupUnavailable,
        Err(error) => {
            push_degradation(
                degraded,
                lookup_degradation_code,
                lookup_degradation_severity,
                format!(
                    "{lookup_surface} could not verify seal sidecar state for memory {}; the candidate was excluded fail closed: {error}",
                    memory.id
                ),
                Some("ee status --json".to_string()),
            );
            ContextMemorySealAdmission::LookupUnavailable
        }
    }
}

enum CandidateMemoryBatch<'a> {
    Owned(BTreeMap<String, StoredMemory>),
    Borrowed(&'a BTreeMap<String, StoredMemory>),
    Mixed {
        preloaded: &'a BTreeMap<String, StoredMemory>,
        reused_ids: BTreeSet<String>,
        fetched: BTreeMap<String, StoredMemory>,
    },
    Unavailable,
}

impl CandidateMemoryBatch<'_> {
    fn get(&self, memory_id: &str) -> Option<&StoredMemory> {
        match self {
            Self::Owned(memories) => memories.get(memory_id),
            Self::Borrowed(memories) => memories.get(memory_id),
            Self::Mixed {
                preloaded,
                reused_ids,
                fetched,
            } => fetched.get(memory_id).or_else(|| {
                preloaded
                    .get(memory_id)
                    .filter(|_| reused_ids.contains(memory_id))
            }),
            Self::Unavailable => None,
        }
    }

    fn into_owned(self) -> BTreeMap<String, StoredMemory> {
        match self {
            Self::Owned(memories) => memories,
            Self::Borrowed(memories) => memories.clone(),
            Self::Mixed {
                preloaded,
                reused_ids,
                fetched,
            } => {
                let mut memories = reused_ids
                    .into_iter()
                    .filter_map(|id| preloaded.get(&id).cloned().map(|memory| (id, memory)))
                    .collect::<BTreeMap<_, _>>();
                memories.extend(fetched);
                memories
            }
            Self::Unavailable => BTreeMap::new(),
        }
    }
}

fn load_candidate_batch_maps_with_preloaded<'a, 'hit>(
    connection: &DbConnection,
    memory_ids: &[&str],
    preloaded_memories: Option<&'a BTreeMap<String, StoredMemory>>,
    preloaded_local_hit_ids: impl Iterator<Item = &'hit str>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> (
    CandidateMemoryBatch<'a>,
    BTreeMap<String, Vec<String>>,
    bool,
) {
    if memory_ids.is_empty() {
        return (
            CandidateMemoryBatch::Owned(BTreeMap::new()),
            BTreeMap::new(),
            true,
        );
    }

    let unique_memory_ids = memory_ids.iter().copied().collect::<BTreeSet<&str>>();
    let preloaded_covers_all = preloaded_memories
        .map(|preloaded| {
            unique_memory_ids
                .iter()
                .all(|memory_id| preloaded.contains_key(*memory_id))
        })
        .unwrap_or(false);

    let memories = if let Some(preloaded) = preloaded_memories.filter(|_| preloaded_covers_all) {
        CandidateMemoryBatch::Borrowed(preloaded)
    } else {
        // A partial search preload can retain global rows whose hits were
        // filtered before local source admission. Reuse only returned local
        // memory hits, whose body and local precedence have been checked in
        // this snapshot. Every other required ID keeps the original local
        // read, even when a global preload shares a native parent's ID.
        let reused_ids = preloaded_local_hit_ids
            .filter(|id| preloaded_memories.is_some_and(|preloaded| preloaded.contains_key(*id)))
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let local_ids = unique_memory_ids
            .into_iter()
            .filter(|id| !reused_ids.contains(*id))
            .collect::<Vec<_>>();
        match connection.get_memories_batch(&local_ids) {
            Ok(fetched) => match preloaded_memories {
                Some(preloaded) => CandidateMemoryBatch::Mixed {
                    preloaded,
                    reused_ids,
                    fetched,
                },
                None => CandidateMemoryBatch::Owned(fetched),
            },
            Err(error) => {
                push_degradation(
                    degraded,
                    "context_candidate_memory_batch_unavailable",
                    ContextResponseSeverity::Medium,
                    format!("Context candidate memories could not be batch-loaded: {error}"),
                    Some("ee status --json".to_string()),
                );
                CandidateMemoryBatch::Unavailable
            }
        }
    };

    let tags_map = match connection.get_memory_tags_batch(memory_ids) {
        Ok(tags_map) => tags_map,
        Err(error) => {
            push_degradation(
                degraded,
                "context_candidate_tags_batch_unavailable",
                ContextResponseSeverity::Medium,
                format!("Context candidate memory tags could not be batch-loaded: {error}"),
                Some("ee status --json".to_string()),
            );
            BTreeMap::new()
        }
    };

    (memories, tags_map, preloaded_covers_all)
}

struct PreloadedCandidateSource<'a> {
    memories: &'a CandidateMemoryBatch<'a>,
    tags_map: &'a BTreeMap<String, Vec<String>>,
    workspace_path: &'a Path,
    bound_workspace_id: Option<&'a str>,
    query: &'a str,
    validity_reference_time: Option<DateTime<Utc>>,
    include_tombstoned: bool,
    freshness_file_cache: &'a mut crate::core::memory::EvidenceFreshnessFileCache,
}

struct FocusCandidateSource<'a> {
    connection: &'a DbConnection,
    focus_state: &'a crate::models::FocusState,
    workspace_path: &'a Path,
    workspace_ids: &'a BTreeSet<String>,
    filters: &'a crate::models::QueryFilters,
    focus_hash: &'a str,
    storage_path: &'a str,
    include_tombstoned: bool,
    include_expired: bool,
    include_future: bool,
    validity_reference_time: DateTime<Utc>,
}

fn candidate_from_hit_preloaded(
    source: PreloadedCandidateSource<'_>,
    hit: &crate::core::search::SearchHit,
    memory_key: &str,
    memory_id: MemoryId,
    artifact_id: Option<String>,
    degraded: &mut Vec<ContextResponseDegradation>,
    subspans: &mut CandidateResolutionSubspans,
) -> Option<PackCandidate> {
    // Rules must finish through native admission/selection. A future caller
    // cannot resurrect source-memory aliasing through this memory helper.
    if artifact_id
        .as_deref()
        .is_some_and(|id| id.starts_with("rule_"))
    {
        return None;
    }
    let memory = match source.memories.get(memory_key) {
        Some(memory) if memory.tombstoned_at.is_none() => memory,
        Some(memory) if source.include_tombstoned => memory,
        _ => return None,
    };
    let tags = source.tags_map.get(&memory.id).cloned().unwrap_or_default();
    let provenance_start = Instant::now();
    let provenance = provenance_for_memory_cached(
        memory,
        memory_id,
        source.workspace_path,
        source.bound_workspace_id,
        search_hit_is_global_store_lane(hit),
        degraded,
        source.freshness_file_cache,
    );
    subspans.freshness_provenance += provenance_start.elapsed();
    let MemoryProvenance {
        entry: provenance,
        evidence_freshness,
        origin,
    } = provenance?;
    let construction_start = Instant::now();
    let Some(relevance) = pack_candidate_relevance_from_search_hit(hit) else {
        subspans.candidate_construction += construction_start.elapsed();
        return None;
    };
    let Some(utility) = unit_score(memory.utility) else {
        subspans.candidate_construction += construction_start.elapsed();
        return None;
    };
    let content = memory.content.clone();
    let why = candidate_selection_why(
        source.query,
        hit.source.as_str(),
        relevance.into_inner(),
        utility.into_inner(),
        artifact_id.as_deref(),
    );
    let candidate = match PackCandidate::new(PackCandidateInput {
        memory_id,
        section: section_for_memory(memory),
        estimated_tokens: estimate_tokens_default(&content),
        content,
        relevance,
        utility,
        provenance: vec![provenance],
        why,
    }) {
        Ok(candidate) => candidate,
        Err(_) => {
            subspans.candidate_construction += construction_start.elapsed();
            return None;
        }
    };

    let trust = trust_signal_for_memory(memory, memory_id, degraded);
    let candidate = candidate
        .with_source_signals(evidence_freshness, origin)
        .with_diversity_key(diversity_key_for_memory(memory, &tags))
        .with_trust_signal(trust)
        .with_lifecycle(pack_lifecycle_for_memory(
            memory,
            source.validity_reference_time,
        ));
    let candidate = match memory.tombstoned_at.as_ref() {
        Some(tombstoned_at) => candidate.with_tombstoned_at(tombstoned_at.clone()),
        None => candidate,
    };
    subspans.candidate_construction += construction_start.elapsed();
    Some(candidate)
}

fn focus_candidates_from_state(
    connection: &DbConnection,
    workspace_path: &Path,
    focus_state: &crate::models::FocusState,
    include_tombstoned: bool,
    include_expired: bool,
    include_future: bool,
    validity_reference_time: DateTime<Utc>,
    workspace_ids: &BTreeSet<String>,
    filters: &crate::models::QueryFilters,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Vec<PackCandidate> {
    let mut candidates = Vec::new();
    let focus_hash = focus_state_hash(focus_state);
    let storage_path = focus_state_path(workspace_path).display().to_string();
    let source = FocusCandidateSource {
        connection,
        focus_state,
        workspace_path,
        workspace_ids,
        filters,
        focus_hash: &focus_hash,
        storage_path: &storage_path,
        include_tombstoned,
        include_expired,
        include_future,
        validity_reference_time,
    };
    for item in &focus_state.items {
        match focus_candidate_from_item(&source, item, degraded) {
            Some(candidate) => candidates.push(candidate),
            None => push_degradation(
                degraded,
                "context_focus_candidate_skipped",
                ContextResponseSeverity::Low,
                format!(
                    "Focused memory {} could not be converted into a pack candidate.",
                    item.memory_id
                ),
                Some(format!("ee focus remove {} --json", item.memory_id)),
            ),
        }
    }
    candidates
}

fn focus_candidate_from_item(
    source: &FocusCandidateSource<'_>,
    item: &crate::models::FocusItem,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<PackCandidate> {
    let memory = match source.connection.get_memory(&item.memory_id.to_string()) {
        Ok(Some(memory)) if memory.tombstoned_at.is_none() => memory,
        Ok(Some(memory)) if source.include_tombstoned => memory,
        Ok(Some(_)) => {
            push_degradation(
                degraded,
                "context_focus_tombstoned_memory",
                ContextResponseSeverity::Low,
                format!(
                    "Focused memory {} is tombstoned and was excluded from context.",
                    item.memory_id
                ),
                Some(format!("ee focus remove {} --json", item.memory_id)),
            );
            return None;
        }
        Ok(None) => {
            push_degradation(
                degraded,
                "context_focus_missing_memory",
                ContextResponseSeverity::Low,
                format!(
                    "Focused memory {} is missing and was excluded from context.",
                    item.memory_id
                ),
                Some(format!("ee focus remove {} --json", item.memory_id)),
            );
            return None;
        }
        Err(error) => {
            push_degradation(
                degraded,
                "context_focus_memory_lookup_unavailable",
                ContextResponseSeverity::Low,
                format!(
                    "Focused memory {} could not be loaded: {error}",
                    item.memory_id
                ),
                Some("ee status --json".to_string()),
            );
            return None;
        }
    };
    if !source.workspace_ids.contains(&memory.workspace_id) {
        push_degradation(
            degraded,
            "context_focus_workspace_filtered",
            ContextResponseSeverity::Low,
            format!(
                "Focused memory {} belongs to a different workspace and was excluded from context.",
                item.memory_id
            ),
            Some(format!("ee focus remove {} --json", item.memory_id)),
        );
        return None;
    }
    if !matches!(
        fallback_memory_validity_visibility(
            &memory,
            source.validity_reference_time,
            source.include_expired,
            source.include_future,
            false,
        ),
        FallbackMemoryVisibility::Visible
    ) {
        push_degradation(
            degraded,
            "context_focus_temporal_filtered",
            ContextResponseSeverity::Low,
            format!(
                "Focused memory {} is outside the requested validity window and was excluded from context.",
                item.memory_id
            ),
            Some(format!("ee focus remove {} --json", item.memory_id)),
        );
        return None;
    }
    match context_memory_seal_admission(
        source.connection,
        &memory,
        degraded,
        "context_focus_memory_lookup_unavailable",
        ContextResponseSeverity::Low,
        "Focus candidate admission",
    ) {
        ContextMemorySealAdmission::Admit => {}
        ContextMemorySealAdmission::Sealed => {
            push_degradation(
                degraded,
                "context_focus_sealed_memory",
                ContextResponseSeverity::Info,
                format!(
                    "Focused memory {} is sealed and was excluded from context until reveal.",
                    item.memory_id
                ),
                Some(format!(
                    "ee memory reveal {} --content-file <path> --json",
                    item.memory_id
                )),
            );
            return None;
        }
        ContextMemorySealAdmission::LookupUnavailable => return None,
    }
    if !crate::policy::redact_secret_like_content(&memory.content)
        .redacted_reasons
        .is_empty()
    {
        push_degradation(
            degraded,
            "context_focus_secret_filtered",
            ContextResponseSeverity::Low,
            format!(
                "Focused memory {} contains secret-like content and was excluded from context.",
                item.memory_id
            ),
            Some(format!("ee focus remove {} --json", item.memory_id)),
        );
        return None;
    }
    let tags = source
        .connection
        .get_memory_tags(&memory.id)
        .unwrap_or_else(|_| Vec::new());
    // The active typed query's tags, trust, temporal and metadata filters
    // constrain passive focus just as they constrain graph expansion.
    if !graph_memory_matches_filters(
        &memory,
        &tags,
        source.filters,
        Some(source.validity_reference_time),
    ) {
        return None;
    }
    let mut provenance = Vec::new();
    let mut source_signals = None;
    if let Some(memory_provenance) = provenance_for_memory(
        &memory,
        item.memory_id,
        source.workspace_path,
        source
            .workspace_ids
            .contains(&memory.workspace_id)
            .then_some(memory.workspace_id.as_str()),
        degraded,
    ) {
        source_signals = Some(memory_provenance.attach_to(&mut provenance));
    }
    if let Ok(focus_provenance) = PackProvenance::new(
        ProvenanceUri::File {
            path: source.storage_path.to_owned(),
            span: None,
        },
        format!(
            "Passive focus state {} included memory {}; reason={}; provenance={}",
            source.focus_hash,
            item.memory_id,
            item.reason,
            item.provenance.join(",")
        ),
    ) {
        provenance.push(focus_provenance);
    }
    let relevance = focus_relevance(item, source.focus_state)?;
    let utility = unit_score(memory.utility.max(0.75))?;
    let why = focus_candidate_why(item, source.focus_state, source.focus_hash);
    let candidate = PackCandidate::new(PackCandidateInput {
        memory_id: item.memory_id,
        section: section_for_memory(&memory),
        content: memory.content.clone(),
        estimated_tokens: estimate_tokens_default(&memory.content),
        relevance,
        utility,
        provenance,
        why,
    })
    .ok()?;

    let candidate = apply_source_signals(candidate, source_signals)
        .with_diversity_key(diversity_key_for_memory(&memory, &tags))
        .with_trust_signal(trust_signal_for_memory(&memory, item.memory_id, degraded))
        .with_lifecycle(pack_lifecycle_for_memory(
            &memory,
            Some(source.validity_reference_time),
        ));
    let candidate = match memory.tombstoned_at.as_ref() {
        Some(tombstoned_at) => candidate.with_tombstoned_at(tombstoned_at.clone()),
        None => candidate,
    };
    Some(candidate)
}

fn focus_relevance(
    item: &crate::models::FocusItem,
    focus_state: &crate::models::FocusState,
) -> Option<UnitScore> {
    let value = if focus_state.focal_memory_id == Some(item.memory_id) {
        1.0
    } else if item.pinned {
        0.97
    } else {
        0.94
    };
    unit_score(value)
}

fn focus_candidate_why(
    item: &crate::models::FocusItem,
    focus_state: &crate::models::FocusState,
    focus_hash: &str,
) -> String {
    format!(
        "Selected as passive active-memory input: focus_state_hash={focus_hash}; focal={}; pinned={}; capacity={}; reason={}; provenance={}; source=ee_focus_state; no hidden mutation or agent-plan inference occurred.",
        focus_state.focal_memory_id == Some(item.memory_id),
        item.pinned,
        focus_state.capacity,
        item.reason,
        item.provenance.join(",")
    )
}

/// Score prose is part of both item identity and the canonical prompt. Use
/// the numeric hash's Q20.12 value here too, or four-decimal formatting can
/// reintroduce sub-quantum jitter through `why` and the rendered-text digest.
/// Ranking and public numeric scores retain their original precision.
fn canonical_pack_explanation_score(value: impl Into<f64>) -> f64 {
    f64::from(crate::pack::quantize_q20_12(value.into())) / 4096.0
}

fn canonical_pack_explanation_delta(value: impl Into<f64>) -> f64 {
    let value = value.into();
    let magnitude = canonical_pack_explanation_score(value.abs());
    if value < 0.0 && magnitude != 0.0 {
        -magnitude
    } else {
        magnitude
    }
}

/// Generate a per-item `why` string for a context pack candidate.
///
/// Bead bd-17c65.1.3 (A3) — replaced the previous 350-character math-
/// identity boilerplate ("Deterministic retrieval explanation for query
/// `...`: source=memory search_source=...; score_components=[relevance=
/// unit_score(search_hit.relevance_score())...]; formula=unit_score(field)=clamp(...);
/// inputs are stored memory/link fields and the explicit search hit,
/// not agent reasoning.") with a one-line actionable reason.
///
/// The old form was byte-identical across all items in a pack except
/// for the score number — 350 chars × 13 items = 4.5KB of pure
/// repetition. The new form retains the same information per item
/// (query, source, score, utility, artifact provenance) in a compact
/// shape an LLM agent can read at a glance:
///
///   matched 'query' via <source> (relevance <score>, utility <util>)
///   matched 'query' via <source> (relevance <score>, utility <util>); via artifact <id>
///
/// The math identity (`unit_score(field) = clamp(field, 0.0, 1.0)`)
/// applies to every item identically and lives in the pack-level
/// `pack.meta.algorithm.scoringFormula`, not repeated per item.
fn candidate_selection_why(
    query: &str,
    search_source: &str,
    search_score: f32,
    utility: f32,
    artifact_id: Option<&str>,
) -> String {
    // Trim the query for readability; over-long queries get the
    // characteristic "..." truncation so the why line stays short.
    let display_query = if query.chars().count() > 80 {
        let mut truncated: String = query.chars().take(77).collect();
        truncated.push_str("...");
        truncated
    } else {
        query.to_owned()
    };

    let search_score = canonical_pack_explanation_score(search_score);
    let utility = canonical_pack_explanation_score(utility);
    let base = format!(
        "matched '{display_query}' via {search_source} (relevance {search_score:.4}, utility {utility:.4})",
    );
    // The linked-document slot carries a registered artifact id, an applied
    // procedural rule id (bd-3h6bz), or an imported evidence span id
    // (bd-16imy); label the attribution honestly.
    if let Some(linked_id) = artifact_id {
        if linked_id.starts_with("rule_") {
            format!("{base}; via applied procedural rule {linked_id}")
        } else if linked_id.starts_with("ev_") {
            format!("{base}; via imported evidence {linked_id}")
        } else {
            format!("{base}; via registered artifact {linked_id}")
        }
    } else {
        base
    }
}

fn artifact_linked_memory_id(
    connection: &DbConnection,
    hit: &crate::core::search::SearchHit,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<(MemoryId, Option<String>)> {
    let claims_artifact = hit
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("source"))
        .and_then(serde_json::Value::as_str)
        == Some("artifact")
        || hit.doc_id.starts_with("art_");
    if !claims_artifact {
        return None;
    }
    if !is_registry_artifact_id(&hit.doc_id) {
        push_degradation(
            degraded,
            "context_artifact_lookup_unavailable",
            ContextResponseSeverity::Low,
            "A malformed artifact identifier from the derived index was excluded.".to_owned(),
            Some("ee index rebuild --json".to_owned()),
        );
        return None;
    }
    let artifact_id = hit.doc_id.clone();
    match connection.get_artifact(&artifact_id) {
        Ok(Some(_)) => {}
        Ok(None) => return None,
        Err(error) => {
            push_degradation(
                degraded,
                "context_artifact_lookup_unavailable",
                ContextResponseSeverity::Low,
                format!("Artifact {artifact_id} could not be loaded: {error}"),
                Some(format!("ee artifact inspect {artifact_id} --json")),
            );
            return None;
        }
    }

    let links = match connection.list_artifact_links(&artifact_id) {
        Ok(links) => links,
        Err(error) => {
            push_degradation(
                degraded,
                "context_artifact_links_unavailable",
                ContextResponseSeverity::Low,
                format!("Artifact links for {artifact_id} could not be loaded: {error}"),
                Some(format!("ee artifact inspect {artifact_id} --json")),
            );
            return None;
        }
    };

    for link in links {
        if link.target_type != "memory" {
            continue;
        }
        match MemoryId::from_str(&link.target_id) {
            Ok(memory_id) => return Some((memory_id, Some(artifact_id.clone()))),
            Err(_) => push_degradation(
                degraded,
                "context_artifact_memory_link_invalid",
                ContextResponseSeverity::Low,
                format!("Artifact {artifact_id} links to a malformed memory identifier."),
                Some(format!("ee artifact inspect {artifact_id} --json")),
            ),
        }
    }

    push_degradation(
        degraded,
        "context_artifact_unlinked",
        ContextResponseSeverity::Low,
        format!(
            "Artifact {} matched search but has no valid memory link for context packing.",
            artifact_id
        ),
        Some("ee artifact register <path> --link-memory <memory-id> --json".to_string()),
    );
    None
}

/// Route a procedural-rule hit through its required source admission before
/// selecting it under its own ID. A representative parent routes sourced rules
/// through the shared memory batch; every parent must pass eligibility checks.
/// Lineage never substitutes a memory identity for a rule body.
enum RuleHitResolution {
    /// Route through the batch that checks all required source memories.
    Linked(MemoryId, RuleIndexProjection),
    /// No parent dependency; the rule enters its native lane immediately.
    Direct(RuleIndexProjection),
}

fn rule_linked_memory_id(
    projections: &BTreeMap<String, RuleIndexProjection>,
    targets: &[String],
    hit: &crate::core::search::SearchHit,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<RuleHitResolution> {
    let claims_rule = hit
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("source"))
        .and_then(serde_json::Value::as_str)
        == Some("rule")
        || hit.doc_id.starts_with("rule_");
    if !claims_rule {
        return None;
    }
    let rule_id = match RuleId::from_str(&hit.doc_id) {
        Ok(id) => id.to_string(),
        Err(_) => {
            push_degradation(
                degraded,
                "context_rule_hit_unhydrated",
                ContextResponseSeverity::Low,
                "A malformed rule identifier from the derived index was excluded.".to_owned(),
                Some("ee index rebuild --json".to_owned()),
            );
            return None;
        }
    };

    let Some(projection) = projections.get(&rule_id).cloned() else {
        push_degradation(
            degraded,
            "context_rule_hit_unhydrated",
            ContextResponseSeverity::Low,
            format!("Rule {rule_id} could not be admitted from the current native source snapshot."),
            Some("Inspect ee outcome quarantine list and ee doctor --json; rebuild the index after resolving source admission failures.".to_owned()),
        );
        return None;
    };
    if !projection.is_pack_admissible() {
        push_degradation(
            degraded,
            "context_rule_hit_unhydrated",
            ContextResponseSeverity::Low,
            format!("Rule {rule_id} is no longer pack-admissible."),
            Some("ee index rebuild --json".to_owned()),
        );
        return None;
    }
    if TrustClass::from_str(&projection.rule().trust_class).is_err() {
        push_degradation(
            degraded,
            "context_rule_hit_unhydrated",
            ContextResponseSeverity::Low,
            format!("Rule {rule_id} has an invalid native trust class and was excluded."),
            Some(format!("ee rule show {rule_id} --json")),
        );
        return None;
    }
    if !task_paths::matches_rule(&projection, targets) {
        push_degradation(
            degraded,
            "context_rule_hit_unhydrated",
            ContextResponseSeverity::Low,
            format!("Rule {rule_id} requires a matching literal task path and was excluded from this pack."),
            Some("Use ee pack \"<task>\" --task-path src/lib.rs --json with an applicable workspace-relative target.".to_owned()),
        );
        return None;
    }
    // Semantic hits carry ids and scores only. Treating missing
    // entity_revision as stale dropped every neural/hybrid rule hit from
    // packs while `ee search` still returned the rule (bd-3h6bz,
    // north_star_3b_pack_surfaces_promoted_rule on an RCH worker).
    if let Some(indexed_revision) = hit
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("entity_revision"))
        .and_then(serde_json::Value::as_str)
        && indexed_revision != projection.entity_revision()
    {
        push_degradation(
            degraded,
            "context_rule_hit_unhydrated",
            ContextResponseSeverity::Low,
            format!("Rule {rule_id} matched a stale derived index revision."),
            Some("ee index rebuild --json".to_owned()),
        );
        return None;
    }

    let mut first_source = None;
    for source_memory_id in projection.source_memory_ids() {
        let Ok(memory_id) = MemoryId::from_str(source_memory_id) else {
            push_degradation(
                degraded,
                "context_rule_hit_unhydrated",
                ContextResponseSeverity::Low,
                format!("Rule {rule_id} references a malformed source memory identifier."),
                Some(format!("ee rule show {rule_id} --json")),
            );
            return None;
        };
        first_source.get_or_insert(memory_id);
    }
    match first_source {
        Some(memory_id) => Some(RuleHitResolution::Linked(memory_id, projection)),
        // A sourceless rule is live, admitted guidance in its own right. It
        // packs as advisory guidance under its RuleId instead of being
        // dropped or borrowing a synthetic memory identity.
        None => Some(RuleHitResolution::Direct(projection)),
    }
}

/// Check all required parents against the same hydrated source view. The rule
/// owns its content, trust, tags and record timestamps; parent lifecycle,
/// validity and sealing remain independent requirements. A shared parent needs
/// at most one seal-sidecar lookup for the whole candidate batch.
fn rule_sources_admission(
    connection: &DbConnection,
    projection: &RuleIndexProjection,
    memories: &CandidateMemoryBatch<'_>,
    temporal_filters: &crate::models::QueryTemporalFilters,
    include_tombstoned: bool,
    seal_admissions: &mut BTreeMap<String, ContextMemorySealAdmission>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<TemporalCandidateOutcome> {
    let mut temporal = TemporalCandidateOutcome::Include;
    for source_id in projection.source_memory_ids() {
        let Some(memory) = memories.get(source_id).filter(|memory| {
            memory.workspace_id == projection.rule().workspace_id
                && (include_tombstoned || memory.tombstoned_at.is_none())
        }) else {
            push_degradation(
                degraded,
                "context_rule_hit_unhydrated",
                ContextResponseSeverity::Low,
                format!(
                    "Rule {} has an unavailable or ineligible required source memory {}.",
                    projection.rule().id,
                    source_id
                ),
                Some("ee index rebuild --json".to_owned()),
            );
            return None;
        };
        let seal = *seal_admissions.entry(source_id.clone()).or_insert_with(|| {
            context_memory_seal_admission(
                connection,
                memory,
                degraded,
                "context_candidate_memory_batch_unavailable",
                ContextResponseSeverity::Medium,
                "Procedural-rule source admission",
            )
        });
        match seal {
            ContextMemorySealAdmission::Admit => {}
            ContextMemorySealAdmission::Sealed => {
                push_degradation(
                    degraded,
                    "context_candidate_sealed",
                    ContextResponseSeverity::Info,
                    format!(
                        "Rule {} requires sealed source memory {} and was excluded from the pack.",
                        projection.rule().id,
                        source_id
                    ),
                    Some(format!(
                        "ee memory reveal {source_id} --content-file <path> --json"
                    )),
                );
                return None;
            }
            ContextMemorySealAdmission::LookupUnavailable => return None,
        }
        match temporal_memory_validity_outcome(memory, temporal_filters) {
            TemporalCandidateOutcome::Exclude => temporal = TemporalCandidateOutcome::Exclude,
            TemporalCandidateOutcome::IncludeRelaxedInvalid
                if temporal != TemporalCandidateOutcome::Exclude =>
            {
                temporal = TemporalCandidateOutcome::IncludeRelaxedInvalid;
            }
            TemporalCandidateOutcome::Include | TemporalCandidateOutcome::IncludeRelaxedInvalid => {
            }
        }
    }
    Some(temporal)
}

fn filter_native_rule_sources_by_scope(
    connection: &DbConnection,
    hits: &mut Vec<(SearchHit, RuleIndexProjection)>,
    context: &MemoryScopeContext,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> MemoryScopeStats {
    let mut stats = context.stats();
    // Match search's native rule scope: the rule owns global/verified
    // authority, while every parent must establish self/team attribution.
    // Read shared parents once in bind-safe pages from the held source view.
    let mut parents = BTreeMap::new();
    if matches!(context.scope, MemoryScope::SelfOnly | MemoryScope::Team) {
        let source_ids = hits
            .iter()
            .flat_map(|(_, projection)| projection.source_memory_ids().iter().map(String::as_str))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        for page in source_ids.chunks(256) {
            match connection.get_memories_batch(page) {
                Ok(memories) => parents.extend(memories),
                Err(_) => push_degradation(
                    degraded,
                    "scope_metadata_unavailable",
                    ContextResponseSeverity::Medium,
                    "Context could not verify native-rule source attribution; affected rules were excluded.",
                    Some("ee doctor --json".to_owned()),
                ),
            }
        }
    }
    hits.retain(|(_, projection)| {
        let visible = match context.scope {
            MemoryScope::Workspace | MemoryScope::Swarm => true,
            MemoryScope::Verified => matches!(
                TrustClass::from_str(&projection.rule().trust_class),
                Ok(TrustClass::HumanExplicit
                    | TrustClass::PeerHumanAttested
                    | TrustClass::AgentValidated)
            ),
            MemoryScope::Global => {
                matches!(
                    crate::models::RuleScope::from_str(&projection.rule().scope),
                    Ok(crate::models::RuleScope::Global)
                ) || crate::models::memory_tags_include_global_scope(projection.tags())
            }
            MemoryScope::SelfOnly | MemoryScope::Team => {
                let sources = projection.source_memory_ids();
                !sources.is_empty()
                    && sources.iter().all(|id| {
                        parents.get(id).is_some_and(|memory| {
                            memory.workspace_id == projection.rule().workspace_id
                                && context.memory_in_scope(memory)
                        })
                    })
            }
        };
        stats.record_candidate_id(visible, Some(&projection.rule().id));
        visible
    });
    if stats.candidates_excluded_by_scope > 0 {
        push_degradation(
            degraded,
            "scope_excluded_evidence",
            ContextResponseSeverity::Low,
            format!(
                "Memory scope `{}` excluded {} procedural rules or their required sources.",
                context.scope.as_str(),
                stats.candidates_excluded_by_scope
            ),
            Some("Use --memory-scope swarm to inspect all eligible guidance.".to_owned()),
        );
    }
    if context.strict_scope && stats.strict_violations > 0 {
        hits.clear();
    }
    stats
}

fn filter_native_rule_sources_by_fresh_sentinels(
    connection: &DbConnection,
    hits: &mut Vec<(SearchHit, RuleIndexProjection)>,
    reference_time: DateTime<Utc>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Result<(), ContextPackError> {
    let mut retained = Vec::new();
    let mut excluded = 0_usize;
    for hit in std::mem::take(hits) {
        let mut blocked = false;
        for source in hit.1.source_memory_ids() {
            blocked |= matches!(
                sentinel_candidate_freshness(connection, source, reference_time)?,
                SentinelCandidateFreshness::Blocked(_)
            );
        }
        if blocked {
            excluded = excluded.saturating_add(1);
        } else {
            retained.push(hit);
        }
    }
    *hits = retained;
    if excluded > 0 {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Medium,
            format!(
                "{excluded} procedural rules excluded because their required source sentinel was not fresh and passing."
            ),
            Some(
                "Run ee sentinel check --workspace . --json before rebuilding the pack.".to_owned(),
            ),
        );
    }
    Ok(())
}

/// Build native pack items for every admitted procedural rule.
/// Admission already ran in `rule_linked_memory_id`; this applies
/// the request's query filters and shapes each rule as advisory guidance
/// under its own `RuleId`, in search order.
fn direct_rule_pack_candidates(
    hits: Vec<(SearchHit, RuleIndexProjection)>,
    request: &ContextRequest,
    filters: &crate::models::QueryFilters,
    output_redaction_enabled: bool,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Vec<crate::pack::PackRuleItem> {
    let exclusions = QueryExclusions::from_query(&request.query);
    direct_rule_pack_candidates_with_exclusions(
        hits,
        request,
        filters,
        exclusions.as_ref(),
        output_redaction_enabled,
        degraded,
    )
}

fn direct_rule_pack_candidates_with_exclusions(
    hits: Vec<(SearchHit, RuleIndexProjection)>,
    request: &ContextRequest,
    filters: &crate::models::QueryFilters,
    exclusions: Option<&QueryExclusions>,
    output_redaction_enabled: bool,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Vec<crate::pack::PackRuleItem> {
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
    let mut filtered_count = 0_usize;
    let mut authority_codes = BTreeSet::new();
    for (hit, projection) in hits {
        let rule = projection.rule();
        if !seen.insert(rule.id.clone()) {
            continue;
        }
        // Anti-pattern curation persists a native rule, with this explicit
        // tag identifying its warning semantics. Protection alone is a
        // lifecycle setting and must not turn ordinary guidance into a risk.
        let section = if projection
            .tags()
            .iter()
            .any(|tag| matches!(tag.as_str(), "anti-pattern" | "anti_pattern"))
        {
            PackSection::Failures
        } else {
            PackSection::ProceduralRules
        };
        if !request.sections.is_empty() && !request.sections.contains(&section) {
            continue;
        }
        let Ok(trust_class) = TrustClass::from_str(&rule.trust_class) else {
            continue;
        };
        if !filters.trust.matches(
            trust_class.as_str(),
            crate::pack::PackTrustPosture::Advisory.as_str(),
        ) || !filters.matches_tags(projection.tags())
            || !temporal_record_matches(&rule.created_at, &rule.updated_at, &filters.temporal)
            || !redaction_allow_categories(&rule.content, &filters.redaction)
            || exclusions.is_some_and(|exclusions| exclusions.matches(&rule.content))
        {
            filtered_count = filtered_count.saturating_add(1);
            continue;
        }
        let authority = crate::policy::detect_instruction_like_content(&rule.content);
        let codes = authority.authority_signal_codes();
        if !codes.is_empty() {
            authority_codes.extend(codes);
            filtered_count = filtered_count.saturating_add(1);
            continue;
        }
        let (Some(relevance), Some(utility)) = (
            pack_candidate_relevance_from_search_hit(&hit),
            unit_score(rule.utility),
        ) else {
            continue;
        };
        let Ok(provenance_uri) = ProvenanceUri::from_str(&format!("ee://rule/{}", rule.id)) else {
            continue;
        };
        let Ok(provenance) = PackProvenance::new(
            provenance_uri,
            format!(
                "Procedural rule {} ({} maturity, {} scope)",
                rule.id, rule.maturity, rule.scope
            ),
        ) else {
            continue;
        };
        let mut provenance = vec![provenance];
        for source in projection.source_memory_ids() {
            if let Ok(uri) = ProvenanceUri::from_str(&format!("ee://memory/{source}"))
                && let Ok(entry) = PackProvenance::new(
                    uri,
                    format!("Source memory {source} for procedural rule {}", rule.id),
                )
            {
                provenance.push(entry);
            }
        }
        let (content, _redactions) = if output_redaction_enabled {
            crate::pack::redact_pack_item_content(rule.content.clone())
        } else {
            (rule.content.clone(), Vec::new())
        };
        let mut why = candidate_selection_why(
            &request.query,
            hit.source.as_str(),
            relevance.into_inner(),
            utility.into_inner(),
            Some(&rule.id),
        );
        why.push_str("; packed under its own rule identity");
        let applicability = task_paths::scope_explanation(&projection);
        let applicability_tokens = applicability.as_deref().map_or(0, estimate_tokens_default);
        if let Some(applicability) = applicability {
            why.push(' ');
            why.push_str(&applicability);
        }
        let estimated_tokens = estimate_tokens_default(&content)
            .max(1)
            .saturating_add(applicability_tokens);
        items.push(crate::pack::PackRuleItem {
            rank: 0,
            rule_id: rule.id.clone(),
            entity_revision: projection.entity_revision().to_owned(),
            section,
            content,
            estimated_tokens,
            relevance,
            utility,
            provenance,
            why,
            trust: PackTrustSignal::new(trust_class, Some("procedural_rule".to_owned())),
        });
    }
    if !authority_codes.is_empty() {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Medium,
            format!(
                "Procedural rules excluded by instruction-authority policy ({}).",
                authority_codes.into_iter().collect::<Vec<_>>().join(", ")
            ),
            Some("Inspect the excluded rules before revising stored guidance.".to_owned()),
        );
    }
    if filtered_count > 0 {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Low,
            format!("{filtered_count} procedural rule candidates excluded by query filters."),
            None,
        );
    }
    items
}

enum NativePackCandidate {
    Rule(crate::pack::PackRuleItem),
    Evidence(DirectEvidencePackCandidate),
}

impl NativePackCandidate {
    fn priority(&self) -> ContextPackPriority {
        match self {
            Self::Rule(item) => ContextPackPriority {
                relevance: item.relevance,
                utility: item.utility,
                entity: ContextPackEntityKey::Rule(item.rule_id.clone()),
            },
            Self::Evidence(candidate) => ContextPackPriority {
                relevance: candidate.item.relevance,
                utility: candidate.item.utility,
                entity: ContextPackEntityKey::Evidence(candidate.item.evidence_id.clone()),
            },
        }
    }

    fn estimated_tokens(&self) -> u32 {
        match self {
            Self::Rule(item) => item.estimated_tokens,
            Self::Evidence(candidate) => candidate.item.estimated_tokens,
        }
    }
}

struct NativePackEvictionGroup {
    priority: ContextPackPriority,
    estimated_tokens: u64,
    item_count: usize,
    eligible: bool,
}

/// Find a complete feasible replacement before mutating selection. An
/// oversized native item must never clear useful memory and then fail to fit.
/// A memory's selected LODs move together; an anti-pattern reservation or an
/// equal/higher-ranked member protects the entire memory identity, except
/// when reserving the one warning slice before ordinary action items.
fn native_pack_memory_displacements(
    priority: &ContextPackPriority,
    estimated_tokens: u32,
    request: &ContextRequest,
    draft: &PackDraft,
    represented_memory_ids: &BTreeSet<MemoryId>,
    reserve_warning: bool,
) -> Option<Vec<MemoryId>> {
    let budget = u64::from(draft.budget.max_tokens());
    let mut next_tokens = u64::from(draft.used_tokens) + u64::from(estimated_tokens);
    let mut next_count = draft.selected_item_count().saturating_add(1);
    let result_limit = request
        .max_results
        .map_or(usize::MAX, |limit| limit as usize);
    if next_tokens <= budget && next_count <= result_limit {
        return Some(Vec::new());
    }
    if u64::from(estimated_tokens) > budget || result_limit == 0 {
        return None;
    }

    let mut groups = BTreeMap::<MemoryId, NativePackEvictionGroup>::new();
    for item in &draft.items {
        let item_priority = ContextPackPriority {
            relevance: item.relevance,
            utility: item.utility,
            entity: ContextPackEntityKey::Memory(item.memory_id),
        };
        let eligible = !represented_memory_ids.contains(&item.memory_id)
            && item.selected_in != crate::pack::PackSelectionPhase::AntiPatternFirst
            && (reserve_warning || compare_context_pack_priority(priority, &item_priority).is_lt());
        let group = groups
            .entry(item.memory_id)
            .or_insert_with(|| NativePackEvictionGroup {
                priority: item_priority.clone(),
                estimated_tokens: 0,
                item_count: 0,
                eligible: true,
            });
        group.estimated_tokens = group
            .estimated_tokens
            .saturating_add(u64::from(item.estimated_tokens));
        group.item_count = group.item_count.saturating_add(1);
        group.eligible &= eligible;
        if compare_context_pack_priority(&item_priority, &group.priority).is_lt() {
            group.priority = item_priority;
        }
    }
    let mut groups = groups
        .into_iter()
        .filter(|(_, group)| group.eligible)
        .collect::<Vec<_>>();
    groups.sort_by(|(_, left), (_, right)| {
        compare_context_pack_priority(&right.priority, &left.priority)
    });
    let mut displaced = Vec::new();
    for (memory_id, group) in groups {
        next_tokens = next_tokens.saturating_sub(group.estimated_tokens);
        next_count = next_count.saturating_sub(group.item_count);
        displaced.push(memory_id);
        if next_tokens <= budget && next_count <= result_limit {
            return Some(displaced);
        }
    }
    None
}

/// Admit native sources in their shared ranking order. The memory selector
/// still supplies its MMR/facility-location choice; a better-ranked native
/// item can reclaim budget from strictly weaker selected memories. The one
/// anti-pattern reservation may also replace higher-ranked ordinary memories;
/// it uses the existing failure quota and never displaces a reserved warning.
/// No source receives a manufactured memory identity.
#[cfg(test)]
fn append_ranked_native_pack_items(
    rules: Vec<crate::pack::PackRuleItem>,
    evidence: Vec<DirectEvidencePackCandidate>,
    request: &ContextRequest,
    relevance_floor: Option<f32>,
    draft: &mut PackDraft,
    degraded: &mut Vec<ContextResponseDegradation>,
) {
    append_ranked_native_pack_items_with_probe(
        rules,
        evidence,
        request,
        relevance_floor,
        draft,
        degraded,
        None,
    );
}

fn append_ranked_native_pack_items_with_probe(
    rules: Vec<crate::pack::PackRuleItem>,
    evidence: Vec<DirectEvidencePackCandidate>,
    request: &ContextRequest,
    relevance_floor: Option<f32>,
    draft: &mut PackDraft,
    degraded: &mut Vec<ContextResponseDegradation>,
    why_not: Option<&why_not::WhyNotSelectionProbe>,
) {
    let mut candidates = rules
        .into_iter()
        .map(NativePackCandidate::Rule)
        .chain(evidence.into_iter().map(NativePackCandidate::Evidence))
        .map(|candidate| (candidate.priority(), candidate))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return;
    }
    candidates.sort_by(|(left, _), (right, _)| compare_context_pack_priority(left, right));
    // The memory selector already reserves one failure/risk item. When it
    // found none, a native anti-pattern must be able to fill that same slice
    // before action rules or evidence consume the remaining budget. Admission
    // and caller filtering have already run; reservation additionally uses
    // the same relevance floor and failure quota as the memory selector.
    let warning_reserved = draft
        .items
        .iter()
        .any(|item| item.selected_in == crate::pack::PackSelectionPhase::AntiPatternFirst)
        || draft
            .rule_items
            .iter()
            .any(|item| item.section == PackSection::Failures);
    let floor = crate::pack::PackAssemblyOptions {
        relevance_floor,
        ..crate::pack::PackAssemblyOptions::default()
    }
    .effective_relevance_floor();
    let quotas = crate::pack::SectionQuotas::for_resolved_policy(
        request.effective_selection_policy(),
        draft.budget.max_tokens(),
    );
    let failure_tokens = draft
        .items
        .iter()
        .filter(|item| item.section == PackSection::Failures)
        .map(|item| item.estimated_tokens)
        .fold(0_u32, u32::saturating_add);
    let reserved_index = (!warning_reserved)
        .then(|| {
            candidates.iter().position(|(priority, candidate)| {
                matches!(candidate, NativePackCandidate::Rule(item)
                    if item.section == PackSection::Failures
                        && item.relevance.into_inner() >= floor
                        && quotas.has_room(PackSection::Failures, failure_tokens, item.estimated_tokens))
                    && native_pack_memory_displacements(
                        priority,
                        candidate.estimated_tokens(),
                        request,
                        draft,
                        &BTreeSet::new(),
                        true,
                    )
                    .is_some()
            })
        })
        .flatten();
    let reserved_entity = reserved_index.map(|index| {
        let reserved = candidates.remove(index);
        let entity = reserved.0.entity.clone();
        candidates.insert(0, reserved);
        entity
    });
    let candidate_count = candidates.len();
    let mut rule_result_limit = 0_usize;
    let mut evidence_result_limit = 0_usize;
    let mut rule_token_limit = 0_usize;
    let mut evidence_token_limit = 0_usize;
    let mut linked_duplicates = 0_usize;
    let mut represented_memory_ids = BTreeSet::new();
    for (priority, candidate) in candidates {
        let reserve_warning = reserved_entity.as_ref() == Some(&priority.entity);
        if let NativePackCandidate::Evidence(evidence) = &candidate
            && let Some(memory_id) = evidence
                .linked_memory_id
                .as_deref()
                .and_then(|id| MemoryId::from_str(id).ok())
            && draft.items.iter().any(|item| item.memory_id == memory_id)
        {
            // Candidates arrive best first. Once this memory represents a
            // skipped source, a later weaker source cannot erase both of them.
            represented_memory_ids.insert(memory_id);
            linked_duplicates = linked_duplicates.saturating_add(1);
            if let Some(probe) = why_not.filter(|probe| probe.matches(&priority.entity)) {
                probe.represented_by(
                    crate::pack::PackEntityRef::Memory(memory_id),
                    OmissionCause::Duplicate,
                );
            }
            continue;
        }
        let estimated_tokens = candidate.estimated_tokens();
        let Some(displacements) = native_pack_memory_displacements(
            &priority,
            estimated_tokens,
            request,
            draft,
            &represented_memory_ids,
            reserve_warning,
        ) else {
            let result_limited = request
                .max_results
                .is_some_and(|limit| draft.selected_item_count() >= limit as usize);
            if let Some(probe) = why_not.filter(|probe| probe.matches(&priority.entity)) {
                probe.reject(if result_limited {
                    OmissionCause::ResultLimit
                } else {
                    OmissionCause::TokenBudget
                });
            }
            match (&candidate, result_limited) {
                (NativePackCandidate::Rule(_), true) => rule_result_limit += 1,
                (NativePackCandidate::Evidence(_), true) => evidence_result_limit += 1,
                (NativePackCandidate::Rule(_), false) => rule_token_limit += 1,
                (NativePackCandidate::Evidence(_), false) => evidence_token_limit += 1,
            }
            continue;
        };
        let token_limited = u64::from(draft.used_tokens) + u64::from(estimated_tokens)
            > u64::from(draft.budget.max_tokens());
        let displaced_count = draft.omit_memories_for_native_budget(&displacements);
        if !token_limited {
            // Normal orchestration applies the joint result cap before
            // assembly. Direct callers can still replace a weaker item at
            // that cap; do not mislabel that result-slot exclusion as tokens.
            for omission in draft
                .omitted
                .iter_mut()
                .filter(|omission| displacements.contains(&omission.memory_id))
            {
                omission.reason = PackOmissionReason::ExcludedByFilter;
            }
        }
        let rank = if reserve_warning {
            // Keep the typed warning first in persisted selection as well as
            // in the prompt. The memory-only audit retains its own entities
            // and their updated ranks; no synthetic MemoryId is introduced.
            for item in &mut draft.items {
                item.rank = item.rank.saturating_add(1);
            }
            for item in &mut draft.rule_items {
                item.rank = item.rank.saturating_add(1);
            }
            for item in &mut draft.evidence_items {
                item.rank = item.rank.saturating_add(1);
            }
            for item in &mut draft.selection_audit.selected_items {
                item.rank = item.rank.saturating_add(1);
            }
            for step in &mut draft.selection_audit.steps {
                step.rank = step.rank.saturating_add(1);
            }
            1
        } else {
            u32::try_from(draft.selected_item_count().saturating_add(1)).unwrap_or(u32::MAX)
        };
        let selection_note = if reserve_warning && displaced_count > 0 {
            format!(
                "; anti-pattern reservation displaced {displaced_count} non-reserved memory items"
            )
        } else if displaced_count > 0 {
            format!("; shared budget ranking displaced {displaced_count} lower-ranked memory items")
        } else {
            "; selected within the shared native-source budget".to_owned()
        };
        match candidate {
            NativePackCandidate::Rule(mut item) => {
                item.rank = rank;
                if reserve_warning {
                    item.why = format!(
                        "What NOT to do: selected from the reserved anti-pattern/failure/risk slice before action. {}",
                        item.why
                    );
                }
                item.why.push_str(&selection_note);
                draft.rule_items.push(item);
            }
            NativePackCandidate::Evidence(mut candidate) => {
                candidate.item.rank = rank;
                candidate.item.why.push_str(&selection_note);
                draft.evidence_items.push(candidate.item);
            }
        }
        // Feasibility was checked in u64 before the eviction was committed.
        draft.used_tokens += estimated_tokens;
    }
    let omitted_native_count = rule_result_limit
        .saturating_add(evidence_result_limit)
        .saturating_add(rule_token_limit)
        .saturating_add(evidence_token_limit)
        .saturating_add(linked_duplicates);
    draft.selection_audit.candidate_count = draft
        .selection_audit
        .candidate_count
        .saturating_add(candidate_count);
    draft.selection_audit.selected_count = draft.selected_item_count();
    draft.selection_audit.omitted_count = draft.omitted.len().saturating_add(omitted_native_count);
    draft.selection_audit.budget_used = draft.used_tokens;
    draft.hash = None;
    push_direct_rule_result_limit_degradation(degraded, rule_result_limit);
    push_direct_evidence_result_limit_degradation(degraded, evidence_result_limit);
    if rule_token_limit > 0 || evidence_token_limit > 0 {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Low,
            format!(
                "{rule_token_limit} procedural rule and {evidence_token_limit} imported evidence candidates omitted by the shared token budget (token_budget_exceeded); stronger evidence, its selected representatives and the anti-pattern reservation were retained."
            ),
            Some("Increase budget.maxTokens in the query file or narrow the query.".to_owned()),
        );
    }
}

fn push_direct_rule_result_limit_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    result_limit_count: usize,
) {
    if result_limit_count > 0 {
        push_degradation(
            degraded,
            "context_query_max_results_applied",
            ContextResponseSeverity::Low,
            format!(
                "{result_limit_count} procedural rule candidates excluded by query-file budget.maxResults."
            ),
            Some("Increase budget.maxResults in the query file.".to_owned()),
        );
    }
}

#[derive(Clone)]
struct DirectEvidencePackCandidate {
    item: PackEvidenceItem,
    linked_memory_id: Option<String>,
    /// Plain historical reader text does not embed its source role or kind.
    source_role: Option<String>,
    span_kind: String,
    /// A derived incident card (ADR 0091) rather than a transcript line.
    incident_card: bool,
    /// Retrieval source of the hit that selected it.
    source: String,
}

fn context_pack_query_subject_terms(query: &str) -> BTreeSet<String> {
    let mut terms = lexical_terms(query);
    // These words frame a task or name its workspace; sharing only "before"
    // must not protect an espresso instruction from a release-task cutoff.
    // This exclusion applies only to the heuristic exemption, not retrieval.
    for term in lexical_terms("before after know project repo repository workspace") {
        terms.remove(&term);
    }
    terms
}

fn shares_context_pack_query_subject(terms: &BTreeSet<String>, content: &str) -> bool {
    !terms.is_empty() && !terms.is_disjoint(&lexical_terms(content))
}

/// Only local, uncalibrated observations may shape a query-relative heuristic.
/// Preserve the native source domain and whether retrieval actually observed a
/// positive lexical match; body overlap alone must not invent lexical evidence.
fn uncalibrated_local_pack_sources(search_hits: &[SearchHit]) -> BTreeMap<&str, (&str, bool)> {
    search_hits
        .iter()
        .filter(|hit| {
            !search_hit_is_global_store_lane(hit)
                && hit
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("calibrated"))
                    .and_then(serde_json::Value::as_bool)
                    != Some(true)
        })
        .map(|hit| {
            (
                hit.doc_id.as_str(),
                (
                    hit.source.as_str(),
                    hit.lexical_score
                        .is_some_and(|score| score.is_finite() && score > 0.0),
                ),
            )
        })
        .collect()
}

/// Identify single-arm semantic hits in a mixed 2-arm/1-arm `hybrid` RRF pool
/// that carry strong cosine evidence (`best_semantic >= 0.35`, i.e., above the
/// `weak_query_recall` threshold, and `semantic_score >= 0.25.max(0.60 * best)`).
///
/// In RRF fusion, a 2-arm (`lexical + semantic`) hit sums two reciprocal ranks
/// (`~2 / (k + 1)`) while a 1-arm (`semantic` only) hit has at most one
/// (`~1 / (k + 1)`). When a query has strong semantic evidence (`>= 0.35`), that
/// structural 2:1 step function would otherwise discard high-cosine semantic
/// guardrails (such as `rm -rf` or `WIP commit` on a cleanup query) while
/// still rejecting weak semantic distractors (such as `fastScore = 0.1555`
/// espresso advice or queries below the `0.35` weak-semantic threshold).
fn strong_semantic_only_hybrid_docs(search_hits: &[SearchHit]) -> BTreeSet<&str> {
    let is_local_uncalibrated_hybrid = |hit: &&SearchHit| {
        hit.source == crate::core::search::ScoreSource::Hybrid
            && !search_hit_is_global_store_lane(hit)
            && hit
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("calibrated"))
                .and_then(serde_json::Value::as_bool)
                != Some(true)
    };
    let semantic_score = |hit: &SearchHit| {
        let fast = hit.fast_score.filter(|s| s.is_finite() && *s > 0.0);
        let qual = hit.quality_score.filter(|s| s.is_finite() && *s > 0.0);
        match (fast, qual) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    };
    let has_lexical = |hit: &SearchHit| {
        hit.lexical_score
            .is_some_and(|score| score.is_finite() && score > 0.0)
    };
    let mut best_semantic = 0.0_f32;
    let mut has_two_arm = false;
    for hit in search_hits.iter().filter(is_local_uncalibrated_hybrid) {
        if let Some(sem) = semantic_score(hit) {
            best_semantic = best_semantic.max(sem);
            if has_lexical(hit) {
                has_two_arm = true;
            }
        }
    }
    if !has_two_arm || best_semantic < 0.35 {
        return BTreeSet::new();
    }
    let min_semantic = 0.25_f32.max(best_semantic * 0.60);
    search_hits
        .iter()
        .filter(is_local_uncalibrated_hybrid)
        .filter(|hit| !has_lexical(hit))
        .filter(|hit| semantic_score(hit).is_some_and(|sem| sem >= min_semantic))
        .map(|hit| hit.doc_id.as_str())
        .collect()
}

/// Find a clear separation in one query's uncalibrated ranking domain.
///
/// This is admission policy, not a relevance estimator: scores and their
/// interpretation remain unchanged. A small or smooth pool provides no
/// evidence of a background tail. Require at least three entities, a gap
/// spanning more than half the observed range, and a drop of at least a
/// quarter of the best score. The upper edge keeps every tied leading hit.
fn query_relative_elbow_floor(scores: &[f32]) -> Option<f32> {
    if scores.len() < 3
        || scores
            .iter()
            .any(|score| !score.is_finite() || !(0.0..=1.0).contains(score))
    {
        return None;
    }
    let mut ordered = scores.to_vec();
    ordered.sort_by(|left, right| right.total_cmp(left));
    let best = ordered[0];
    let spread = best - ordered[ordered.len() - 1];
    if best <= 0.0 || spread <= 0.0 {
        return None;
    }
    let mut largest_gap = 0.0_f32;
    let mut floor = best;
    for pair in ordered.windows(2) {
        let gap = pair[0] - pair[1];
        if gap > largest_gap {
            largest_gap = gap;
            floor = pair[0];
        }
    }
    // Nearly equal adjacent gaps must not manufacture an elbow through f32
    // subtraction noise. The margin scales with this pool, like the policy.
    let tolerance = 4.0 * f32::EPSILON * best;
    (largest_gap >= 0.25 * best && largest_gap > 0.5 * spread + tolerance).then_some(floor)
}

/// Apply the fresh-store fallback after all native and memory fan-in, before
/// pagination. Each local retrieval source is fitted independently; lexical
/// pool ratios, cosine, and reranker values are not a shared confidence scale.
/// A quality-score gap is not evidence against a lexical subject match. Such
/// matches still shape the fitted population, but the heuristic cannot discard
/// them; explicit caller floors and the remaining admission policies still can.
#[allow(clippy::too_many_arguments)]
fn filter_context_pack_candidates_by_query_relative_elbow(
    query: &str,
    search_hits: &[SearchHit],
    required_memory_ids: &BTreeSet<MemoryId>,
    candidates: &mut Vec<PackCandidate>,
    rule_candidates: &mut Vec<crate::pack::PackRuleItem>,
    evidence_candidates: &mut Vec<DirectEvidencePackCandidate>,
    relevance_floor: Option<f32>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Vec<PackOmission> {
    if relevance_floor.is_some() {
        return Vec::new();
    }
    let query_terms = context_pack_query_subject_terms(query);
    let sources = uncalibrated_local_pack_sources(search_hits);
    let strong_semantic_docs = strong_semantic_only_hybrid_docs(search_hits);
    let mut population = BTreeMap::<ContextPackEntityKey, (&str, f32, bool)>::new();
    for candidate in candidates.iter() {
        // Focus, explicit graph seeds, warnings, and independently normalized
        // stores neither set this local cutoff nor lose their reservation to it.
        if candidate.section == PackSection::Failures
            || candidate.origin.is_some()
            || required_memory_ids.contains(&candidate.memory_id)
        {
            continue;
        }
        let doc_id = candidate.memory_id.to_string();
        if let Some((source, lexical_match)) = sources.get(doc_id.as_str()) {
            let score = candidate.relevance.into_inner();
            let subject_match = (*lexical_match
                && shares_context_pack_query_subject(&query_terms, &candidate.content))
                || strong_semantic_docs.contains(doc_id.as_str());
            population
                .entry(ContextPackEntityKey::Memory(candidate.memory_id))
                .and_modify(|entry| {
                    entry.1 = entry.1.max(score);
                    entry.2 |= subject_match;
                })
                .or_insert((*source, score, subject_match));
        }
    }
    for item in rule_candidates.iter() {
        if item.section != PackSection::Failures
            && let Some((source, lexical_match)) = sources.get(item.rule_id.as_str())
        {
            population.insert(
                ContextPackEntityKey::Rule(item.rule_id.clone()),
                (
                    *source,
                    item.relevance.into_inner(),
                    (*lexical_match
                        && shares_context_pack_query_subject(&query_terms, &item.content))
                        || strong_semantic_docs.contains(item.rule_id.as_str()),
                ),
            );
        }
    }
    for candidate in evidence_candidates.iter() {
        // A derived card can replace several source spans. Its synthesis is
        // not another independent observation of their retrieval distribution.
        if !candidate.incident_card
            && let Some((source, lexical_match)) = sources.get(candidate.item.evidence_id.as_str())
        {
            population.insert(
                ContextPackEntityKey::Evidence(candidate.item.evidence_id.clone()),
                (
                    *source,
                    candidate.item.relevance.into_inner(),
                    (*lexical_match
                        && shares_context_pack_query_subject(
                            &query_terms,
                            &candidate.item.content,
                        ))
                        || strong_semantic_docs.contains(candidate.item.evidence_id.as_str()),
                ),
            );
        }
    }
    let mut score_pools = BTreeMap::<&str, Vec<f32>>::new();
    for (source, score, _) in population.values() {
        score_pools.entry(source).or_default().push(*score);
    }
    let floors = score_pools
        .iter()
        .filter_map(|(source, scores)| {
            query_relative_elbow_floor(scores).map(|floor| (*source, floor))
        })
        .collect::<BTreeMap<_, _>>();
    let rejected = population
        .iter()
        .filter(|(_, (_, _, subject_match))| !*subject_match)
        .filter_map(|(entity, (source, score, _))| {
            floors
                .get(source)
                .filter(|floor| score < *floor)
                .map(|floor| (entity.clone(), *floor))
        })
        .collect::<BTreeMap<_, _>>();
    if rejected.is_empty() {
        return Vec::new();
    }

    let mut omitted = Vec::new();
    candidates.retain(|candidate| {
        let Some(floor) = rejected.get(&ContextPackEntityKey::Memory(candidate.memory_id)) else {
            return true;
        };
        let options = crate::pack::PackAssemblyOptions {
            relevance_floor: Some(*floor),
            ..crate::pack::PackAssemblyOptions::default()
        };
        if let Some(omission) = options.relevance_floor_omission(candidate) {
            omitted.push(omission);
            false
        } else {
            true
        }
    });
    omitted.sort_by_key(|omission| omission.memory_id);
    let rule_count = rule_candidates.len();
    rule_candidates
        .retain(|item| !rejected.contains_key(&ContextPackEntityKey::Rule(item.rule_id.clone())));
    let rule_count = rule_count.saturating_sub(rule_candidates.len());
    let evidence_count = evidence_candidates.len();
    evidence_candidates.retain(|candidate| {
        !rejected.contains_key(&ContextPackEntityKey::Evidence(
            candidate.item.evidence_id.clone(),
        ))
    });
    let evidence_count = evidence_count.saturating_sub(evidence_candidates.len());
    push_degradation(
        degraded,
        "context_filtered_results",
        ContextResponseSeverity::Low,
        ContextResponseDegradation::adaptive_filter_message(
            &format!(
                "{} memory, {rule_count} procedural rule, and {evidence_count} imported evidence candidates excluded by heuristic_uncalibrated query-relative elbow admission (below_relevance_floor).",
                omitted.len(),
            ),
            floors
                .iter()
                .map(|(source, floor)| (*source, canonical_pack_explanation_score(*floor))),
        ),
        Some("Pass --relevance-floor 0 to disable default relevance admission.".to_owned()),
    );
    omitted
}

/// Enforce the caller's floor after every candidate source and score adjustment.
fn filter_context_pack_candidates_by_relevance_floor(
    candidates: &mut Vec<PackCandidate>,
    rule_candidates: &mut Vec<crate::pack::PackRuleItem>,
    evidence_candidates: &mut Vec<DirectEvidencePackCandidate>,
    relevance_floor: Option<f32>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Result<Vec<PackOmission>, ContextPackError> {
    let options = crate::pack::PackAssemblyOptions {
        relevance_floor,
        ..crate::pack::PackAssemblyOptions::default()
    };
    options
        .validate_relevance_floor()
        .map_err(|error| ContextPackError::Pack(error.to_string()))?;
    let Some(floor) = relevance_floor else {
        return Ok(Vec::new());
    };

    let mut omitted = Vec::new();
    candidates.retain(|candidate| {
        if let Some(omission) = options.relevance_floor_omission(candidate) {
            omitted.push(omission);
            false
        } else {
            true
        }
    });
    omitted.sort_by_key(|omission| omission.memory_id);
    let rule_count = rule_candidates.len();
    rule_candidates.retain(|item| item.relevance.into_inner() >= floor);
    let rule_count = rule_count.saturating_sub(rule_candidates.len());
    let evidence_count = evidence_candidates.len();
    evidence_candidates.retain(|candidate| candidate.item.relevance.into_inner() >= floor);
    let evidence_count = evidence_count.saturating_sub(evidence_candidates.len());
    if !omitted.is_empty() || rule_count > 0 || evidence_count > 0 {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Low,
            format!(
                "{} memory, {rule_count} procedural rule, and {evidence_count} imported evidence candidates excluded by caller relevance floor {floor:.4} (below_relevance_floor).",
                omitted.len(),
            ),
            None,
        );
    }
    Ok(omitted)
}

/// Admit and deduplicate native evidence before pagination, without spending
/// the page's token budget or assigning a selected rank. Pages can therefore
/// reach every eligible hit, including hits that did not fit an earlier page.
#[cfg(test)]
fn collect_direct_evidence_pack_candidates(
    connection: &DbConnection,
    workspace_path: &Path,
    search_report: &crate::core::search::SearchReport,
    request: &ContextRequest,
    filters: &crate::models::QueryFilters,
    relevance_floor: Option<f32>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Result<Vec<DirectEvidencePackCandidate>, ContextPackError> {
    let exclusions = QueryExclusions::from_query(&request.query);
    let evidence_batch =
        preload_evidence_pack_hits(connection, workspace_path, search_report, degraded);
    collect_direct_evidence_pack_candidates_with_probe(
        connection,
        workspace_path,
        search_report,
        evidence_batch,
        request,
        filters,
        exclusions.as_ref(),
        relevance_floor,
        degraded,
        None,
    )
}

fn collect_direct_evidence_pack_candidates_with_probe(
    connection: &DbConnection,
    workspace_path: &Path,
    search_report: &crate::core::search::SearchReport,
    evidence_batch: EvidencePackHitBatch,
    request: &ContextRequest,
    filters: &crate::models::QueryFilters,
    exclusions: Option<&QueryExclusions>,
    relevance_floor: Option<f32>,
    degraded: &mut Vec<ContextResponseDegradation>,
    why_not: Option<&why_not::WhyNotSelectionProbe>,
) -> Result<Vec<DirectEvidencePackCandidate>, ContextPackError> {
    crate::pack::PackAssemblyOptions {
        relevance_floor,
        ..crate::pack::PackAssemblyOptions::default()
    }
    .validate_relevance_floor()
    .map_err(|error| ContextPackError::Pack(error.to_string()))?;
    if !request.sections.is_empty() && !request.sections.contains(&PackSection::Evidence) {
        return Ok(Vec::new());
    }

    let EvidencePackHitBatch {
        workspace_ids,
        mut rows,
    } = evidence_batch;
    let mut candidates = Vec::new();
    let mut seen = BTreeSet::new();
    let mut rejected_live_admission = 0_usize;
    let mut filtered_count = 0_usize;

    for hit in &search_report.results {
        if !hit.doc_id.starts_with("ev_")
            || matches!(
                mesh_query_visibility(hit.metadata.as_ref()),
                MeshQueryVisibility::Blocked
            )
        {
            continue;
        }
        let Ok(evidence_id) = EvidenceId::from_str(&hit.doc_id) else {
            rejected_live_admission = rejected_live_admission.saturating_add(1);
            continue;
        };
        let canonical_id = evidence_id.to_string();
        if !seen.insert(canonical_id.clone()) {
            continue;
        }
        // Consume the batch already used for routing. A successful lookup
        // that omitted an ID proves absence in this source view; re-reading
        // it would add N+1 queries and detach the two admission decisions.
        let row = match rows.as_mut() {
            Some(rows) => {
                let Some(row) = rows.remove(&canonical_id) else {
                    rejected_live_admission = rejected_live_admission.saturating_add(1);
                    continue;
                };
                row
            }
            None => {
                let Ok(Some(row)) =
                    connection.get_evidence_span_for_revalidation(&canonical_id, None)
                else {
                    rejected_live_admission = rejected_live_admission.saturating_add(1);
                    continue;
                };
                row
            }
        };
        if !workspace_ids.iter().any(|id| id == &row.span.workspace_id)
            || !row.is_direct_pack_admitted(&row.span.workspace_id)
        {
            rejected_live_admission = rejected_live_admission.saturating_add(1);
            continue;
        }
        let span = row.span;
        // Native evidence has its own identity and trust class. It must not
        // inherit tags or authority from a linked memory, or bypass filters
        // simply because it is appended after memory candidate selection.
        if !direct_evidence_matches_filters(&span, filters) {
            filtered_count = filtered_count.saturating_add(1);
            continue;
        }
        let Some(candidate) = direct_evidence_pack_candidate(
            span,
            hit.ranking_relevance_score(),
            hit.source.as_str(),
            &request.query,
            None,
        ) else {
            rejected_live_admission = rejected_live_admission.saturating_add(1);
            continue;
        };
        if exclusions.is_some_and(|exclusions| exclusions.matches(&candidate.item.content)) {
            filtered_count = filtered_count.saturating_add(1);
            continue;
        }
        candidates.push(candidate);
    }
    if let Some(probe) = why_not {
        probe.observe_evidence(&candidates, OmissionCause::Filter);
    }
    if relevance_floor.is_none() {
        apply_direct_evidence_query_relative_floor(
            &request.query,
            &search_report.results,
            &mut candidates,
            degraded,
        );
    }
    // Card preference can discard source turns. Apply the
    // caller's final-score floor first so a weak directly matched card cannot
    // hide an eligible source turn that would bring the card at a higher score.
    let _ = filter_context_pack_candidates_by_relevance_floor(
        &mut Vec::new(),
        &mut Vec::new(),
        &mut candidates,
        relevance_floor,
        degraded,
    )?;
    if let Some(probe) = why_not {
        probe.observe_evidence(&candidates, OmissionCause::ScoreFloor);
    }
    let scoring = if candidates.iter().any(|candidate| !candidate.incident_card) {
        match crate::core::search::resolved_search_scoring_config(workspace_path) {
            Ok(config)
                if request
                    .quality_scoring_policy
                    .as_deref()
                    .is_none_or(|policy| policy == config.policy_hash()) =>
            {
                Some(config)
            }
            _ => {
                push_degradation(
                    degraded,
                    "search_quality_policy_changed",
                    ContextResponseSeverity::Low,
                    "The retrieval quality policy changed or became unavailable before incident-card expansion; original candidates were retained without replacement by newly scored cards.",
                    None,
                );
                None
            }
        }
    } else {
        None
    };
    let feedback_reference_time = request
        .reference_time
        .or_else(|| {
            search_report.results.iter().find_map(|hit| {
                hit.ranking_components_json()?
                    .get("referenceTime")?
                    .as_str()
                    .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                    .map(|value| value.with_timezone(&Utc))
            })
        })
        .unwrap_or_else(Utc::now);
    let (mut candidates, verified_card_sources) = prefer_incident_cards_with_exclusions(
        connection,
        &workspace_ids,
        filters,
        &request.query,
        exclusions,
        scoring,
        feedback_reference_time,
        candidates,
        degraded,
    );
    if let Some(probe) = why_not {
        probe.observe_incident_preference(&candidates, &verified_card_sources);
    }
    collapse_duplicate_evidence(&mut candidates, degraded, why_not);
    if let Some(probe) = why_not {
        probe.observe_evidence(&candidates, OmissionCause::Duplicate);
    }
    if rejected_live_admission > 0 {
        push_degradation(
            degraded,
            "context_evidence_hit_unhydrated",
            ContextResponseSeverity::Low,
            format!(
                "Excluded {rejected_live_admission} imported-evidence search hit(s) because live pack admission could not be proved."
            ),
            Some("ee index rebuild --json".to_owned()),
        );
    }
    if filtered_count > 0 {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Low,
            format!("{filtered_count} imported evidence candidates excluded by query filters."),
            None,
        );
    }
    Ok(candidates)
}

/// Share of the best direct-evidence relevance in the same retrieval domain a
/// transcript span must reach unless it has lexical evidence for the query's
/// subject. Used only when the caller set no explicit relevance floor.
const DIRECT_EVIDENCE_RELATIVE_FLOOR: f32 = 0.25;

/// Keep imported evidence that is competitive with the best evidence hit for
/// this query (bd-reality-core-convergence-1azkt.11, finding R9).
///
/// Lexical retrieval over a transcript corpus matches almost every span on
/// some query word ("in", "error", "CI"), and the evidence lane used to admit
/// every admitted hit until the token budget ran out. On the real-shape oracle
/// a 3,000-token pack for "clippy needless borrow error in CI" carried 17
/// spans, 11 of them from unrelated sessions at 8-15% of the top hit's
/// relevance. Spans below [`DIRECT_EVIDENCE_RELATIVE_FLOOR`] times the best
/// uncalibrated evidence relevance in their own retrieval domain are therefore
/// left out and counted in a degradation. Calibrated and nonlocal hits neither
/// shape these cutoffs nor lose admission to them. Like the later elbow policy,
/// this early cutoff cannot discard a proven lexical subject match merely for
/// its quality-adjusted score. An explicit `--relevance-floor` (including 0)
/// replaces this default entirely.
fn apply_direct_evidence_query_relative_floor(
    query: &str,
    search_hits: &[SearchHit],
    candidates: &mut Vec<DirectEvidencePackCandidate>,
    degraded: &mut Vec<ContextResponseDegradation>,
) {
    let query_terms = context_pack_query_subject_terms(query);
    let sources = uncalibrated_local_pack_sources(search_hits);
    let mut best_by_source = BTreeMap::<&str, f32>::new();
    for candidate in candidates.iter() {
        if let Some((source, _)) = sources.get(candidate.item.evidence_id.as_str()) {
            let relevance = candidate.item.relevance.into_inner();
            if relevance.is_finite() && relevance > 0.0 {
                best_by_source
                    .entry(source)
                    .and_modify(|best| *best = best.max(relevance))
                    .or_insert(relevance);
            }
        }
    }
    if best_by_source.is_empty() {
        return;
    }
    let before = candidates.len();
    candidates.retain(|candidate| {
        let Some((source, lexical_match)) = sources.get(candidate.item.evidence_id.as_str()) else {
            return true;
        };
        if *lexical_match
            && shares_context_pack_query_subject(&query_terms, &candidate.item.content)
        {
            return true;
        }
        best_by_source.get(source).is_none_or(|best| {
            candidate.item.relevance.into_inner() >= best * DIRECT_EVIDENCE_RELATIVE_FLOOR
        })
    });
    let excluded = before - candidates.len();
    if excluded > 0 {
        push_degradation(
            degraded,
            "context_evidence_below_relative_floor",
            ContextResponseSeverity::Low,
            ContextResponseDegradation::adaptive_filter_message(
                &format!(
                    "{excluded} imported evidence candidate(s) without lexical subject evidence scored below {:.0}% of the best evidence match in their own retrieval source and were left out of the pack.",
                    DIRECT_EVIDENCE_RELATIVE_FLOOR * 100.0
                ),
                best_by_source.iter().map(|(source, best)| {
                    (
                        *source,
                        canonical_pack_explanation_score(best * DIRECT_EVIDENCE_RELATIVE_FLOOR),
                    )
                }),
            ),
            Some("Pass --relevance-floor 0 to include every admitted evidence match.".to_owned()),
        );
    }
}

/// Map each repeated reader text to its first ranked occurrence.
///
/// Equality includes source kind and role, role labels, numbers, case,
/// punctuation, whitespace and order. Token overlap cannot prove equivalence: one changed operand, version
/// or negation can be the correction this pack needs to retain. Borrow the
/// already-bounded candidate text so deduplication does not clone transcripts.
fn duplicate_evidence_positions<'a>(
    contents: impl IntoIterator<Item = (&'a str, Option<&'a str>, &'a str)>,
) -> BTreeMap<usize, usize> {
    let mut seen = BTreeMap::new();
    contents
        .into_iter()
        .enumerate()
        .filter_map(|(index, content)| {
            let first = *seen.entry(content).or_insert(index);
            (index != first).then_some((index, first))
        })
        .collect()
}

/// Keep the first ranked representative of identical complete projected text.
/// Its source identity and provenance remain unchanged; distinct observations
/// continue through the ordinary ranking and token-budget selection.
fn collapse_duplicate_evidence(
    candidates: &mut Vec<DirectEvidencePackCandidate>,
    degraded: &mut Vec<ContextResponseDegradation>,
    why_not: Option<&why_not::WhyNotSelectionProbe>,
) {
    let duplicates = duplicate_evidence_positions(candidates.iter().map(|candidate| {
        (
            candidate.span_kind.as_str(),
            candidate.source_role.as_deref(),
            candidate.item.content.as_str(),
        )
    }));
    // Observe the actual representative before positions change. It can
    // still lose a later budget decision, which the final report checks.
    if let Some(probe) = why_not {
        let key = |i: usize| ContextPackEntityKey::Evidence(candidates[i].item.evidence_id.clone());
        for (&duplicate, &first) in &duplicates {
            if probe.matches(&key(duplicate)) {
                probe.represented_by_key(&key(first), OmissionCause::Duplicate);
                break;
            }
        }
    }
    let mut position = 0;
    candidates.retain(|_| {
        let keep = !duplicates.contains_key(&position);
        position += 1;
        keep
    });
    let collapsed = duplicates.len();
    if collapsed > 0 {
        push_degradation(
            degraded,
            "context_evidence_near_duplicates_collapsed",
            ContextResponseSeverity::Low,
            format!(
                "{collapsed} imported evidence candidate(s) repeated the complete projected text of an earlier ranked span and were collapsed into it."
            ),
            None,
        );
    }
}

#[cfg(test)]
mod exact_evidence_duplicate_tests {
    use super::duplicate_evidence_positions;

    #[test]
    fn preserves_meaningful_differences_in_complete_reader_text() {
        for (left, right) in [
            ("assistant: Use protocol 17.", "assistant: Use protocol 18."),
            (
                "assistant: The release must include checksum verification before publishing the artifact.",
                "assistant: The release must not include checksum verification before publishing the artifact.",
            ),
            (
                "assistant: Run cp source.txt destination.txt.",
                "assistant: Run cp destination.txt source.txt.",
            ),
            ("assistant: Export PATH.", "assistant: Export path."),
            ("assistant: Use -r.", "assistant: Use -R."),
            ("user: The test passed.", "assistant: The test passed."),
            ("assistant: Print 'a  b'.", "assistant: Print 'a b'."),
            ("assistant: -1", "assistant: 1"),
        ] {
            assert!(
                duplicate_evidence_positions([left, right].map(|text| (
                    "message",
                    Some("assistant"),
                    text
                )))
                .is_empty(),
                "distinct evidence was collapsed: {left:?}, {right:?}",
            );
        }
        let text = "The compatibility test passed.";
        assert!(
            duplicate_evidence_positions([
                ("message", Some("user"), text),
                ("message", Some("assistant"), text),
                ("message", None, text),
                ("summary", None, text),
            ])
            .is_empty(),
            "plain reader bodies retain their declared source roles and kinds"
        );
    }

    #[test]
    fn compares_qualifications_beyond_a_long_shared_prefix() {
        let shared = "Observed the complete migration and replay verification. ".repeat(400);
        let left = format!("assistant: {shared}Only apply this to protocol 17.");
        let right = format!("assistant: {shared}Never apply this to protocol 17.");
        assert!(
            duplicate_evidence_positions([left.as_str(), right.as_str()].map(|text| (
                "message",
                Some("assistant"),
                text
            )))
            .is_empty()
        );
    }

    #[test]
    fn exact_duplicates_keep_the_first_ranked_representative() {
        let content = "assistant: Résumé: keep the source evidence immutable.";
        let different = "assistant: Résumé: keep the derived reader cache rebuildable.";
        assert_eq!(
            duplicate_evidence_positions(
                [content, different, content, different, content].map(|text| (
                    "message",
                    Some("assistant"),
                    text
                ))
            ),
            std::collections::BTreeMap::from([(2, 0), (3, 1), (4, 0)]),
        );
        assert!(duplicate_evidence_positions(std::iter::empty()).is_empty());
        assert!(duplicate_evidence_positions([("message", Some("assistant"), content)]).is_empty());
    }
}

/// One admitted evidence row as a pack candidate. `matched_through` names the
/// transcript turn whose search hit selected a covering incident card.
fn direct_evidence_pack_candidate(
    span: crate::db::StoredEvidenceSpan,
    relevance_score: f32,
    source: &str,
    query: &str,
    matched_through: Option<&str>,
) -> Option<DirectEvidencePackCandidate> {
    let incident_card = span.is_derived_incident_card();
    // Pack the projected message body, not the transcript envelope: the
    // token budget pays for content a reader can use
    // (bd-reality-core-convergence-1azkt.45). Provenance still names the
    // exact stored lines.
    let content = span.reader_text().into_owned();
    if content.trim().is_empty() {
        return None;
    }
    let estimated_tokens = estimate_tokens_default(&content).max(1);
    let provenance_uri = ProvenanceUri::from_str(&span.canonical_provenance_uri()).ok()?;
    let provenance = PackProvenance::new(
        provenance_uri,
        if incident_card {
            format!(
                "Derived incident card {} over CASS transcript lines {}-{}",
                span.id, span.start_line, span.end_line
            )
        } else {
            format!(
                "Imported CASS transcript span {} lines {}-{}",
                span.id, span.start_line, span.end_line
            )
        },
    )
    .ok()?;
    // bd-reality-core-convergence-1azkt.11. Was
    // `.unwrap_or_else(|_| UnitScore::zero())`: a projection the unit type
    // REFUSED was admitted as a confident 0.0, and the `why` string below then
    // reported that manufactured number to the agent as "relevance {:.4}".
    // An unscorable hit is a rejected admission, not an invented score.
    let relevance = UnitScore::parse(relevance_score).ok()?;
    let utility = UnitScore::neutral();
    let entity_revision = span.pack_entity_revision();
    let selected = if incident_card {
        format!(
            "selected live-admitted derived incident card {} (symptom, fix and verification of one failure->fix arc)",
            span.id
        )
    } else {
        format!("selected live-admitted imported evidence {}", span.id)
    };
    let through = matched_through
        .map(|turn| format!(" through its source turn {turn}"))
        .unwrap_or_default();
    let display_relevance = canonical_pack_explanation_score(relevance_score);
    let why = format!(
        "matched '{query}' via {source}{through} (relevance {display_relevance:.4}, utility 0.5000); {selected}"
    );
    Some(DirectEvidencePackCandidate {
        linked_memory_id: span.memory_id,
        source_role: span.role,
        span_kind: span.span_kind,
        incident_card,
        source: source.to_owned(),
        item: PackEvidenceItem {
            rank: 0,
            evidence_id: span.id,
            entity_revision,
            session_id: span.session_id,
            start_line: span.start_line,
            end_line: span.end_line,
            section: PackSection::Evidence,
            content,
            estimated_tokens,
            relevance,
            utility,
            provenance: vec![provenance],
            why,
            trust: PackTrustSignal::new(
                TrustClass::CassEvidence,
                Some(
                    if incident_card {
                        "derived_incident_card"
                    } else {
                        "imported_transcript_excerpt"
                    }
                    .to_owned(),
                ),
            ),
        },
    })
}

/// Incident cards (ADR 0091) replace only their exact verified source turns:
/// a matched source inside a verified card's line range brings the card at
/// the turn's rank, or is dropped when its card is already a candidate.
/// Interleaved observations remain eligible. Error classes add occurrence
/// context without suppressing cards containing different repairs. Order is
/// the search order throughout, so the result is deterministic.
///
/// The second return value is the verified card-to-source membership this
/// stage proved, keyed by card ID. Read-only explanations must reuse it rather
/// than re-deriving membership, which is why it leaves with the candidates:
/// only this call holds the `CardChecks` the proof consumed.
#[cfg(test)]
fn prefer_incident_cards(
    connection: &DbConnection,
    workspace_ids: &[String],
    filters: &crate::models::QueryFilters,
    query: &str,
    candidates: Vec<DirectEvidencePackCandidate>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> (
    Vec<DirectEvidencePackCandidate>,
    BTreeMap<String, BTreeSet<String>>,
) {
    let exclusions = QueryExclusions::from_query(query);
    prefer_incident_cards_with_exclusions(
        connection,
        workspace_ids,
        filters,
        query,
        exclusions.as_ref(),
        Some(crate::search::scoring::SearchScoringConfig::default()),
        Utc::now(),
        candidates,
        degraded,
    )
}

fn prefer_incident_cards_with_exclusions(
    connection: &DbConnection,
    workspace_ids: &[String],
    filters: &crate::models::QueryFilters,
    query: &str,
    exclusions: Option<&QueryExclusions>,
    scoring: Option<crate::search::scoring::SearchScoringConfig>,
    feedback_reference_time: DateTime<Utc>,
    candidates: Vec<DirectEvidencePackCandidate>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> (
    Vec<DirectEvidencePackCandidate>,
    BTreeMap<String, BTreeSet<String>>,
) {
    let sessions = candidates
        .iter()
        .filter(|candidate| !candidate.incident_card)
        .map(|candidate| candidate.item.session_id.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();

    let mut cards = if sessions.is_empty() {
        Vec::new()
    } else {
        match connection.incident_card_spans_for_sessions(&sessions) {
            Ok(rows) => rows
                .into_iter()
                .filter(|row| {
                    workspace_ids.iter().any(|id| id == &row.span.workspace_id)
                        && row.is_direct_pack_admitted(&row.span.workspace_id)
                        && direct_evidence_matches_filters(&row.span, filters)
                })
                .map(|row| row.span)
                .collect::<Vec<_>>(),
            Err(_) => {
                push_degradation(
                    degraded,
                    "context_evidence_hit_unhydrated",
                    ContextResponseSeverity::Low,
                    "Incident-card preference could not read its live source rows; original transcript candidates were retained.".to_owned(),
                    Some("ee doctor --json".to_owned()),
                );
                Vec::new()
            }
        }
    };
    // A card can contain excluded text that its retrieved source turn does
    // not. Reject the replacement before it can suppress that eligible turn.
    if let Some(exclusions) = exclusions {
        let before = cards.len();
        cards.retain(|card| !exclusions.matches(&card.reader_text()));
        let excluded = before.saturating_sub(cards.len());
        if excluded > 0 {
            push_degradation(
                degraded,
                "context_filtered_results",
                ContextResponseSeverity::Low,
                format!(
                    "{excluded} derived incident cards excluded by query term or phrase exclusions; eligible source turns remain candidates."
                ),
                None,
            );
        }
    }

    let direct_ids = candidates
        .iter()
        .filter(|candidate| candidate.incident_card)
        .map(|candidate| candidate.item.evidence_id.as_str())
        .collect::<BTreeSet<_>>();
    let direct_refs = direct_ids.iter().copied().collect::<Vec<_>>();
    let mut refused = BTreeSet::new();
    let direct_spans = if direct_refs.is_empty() {
        Vec::new()
    } else {
        match connection.get_evidence_spans_with_sessions(&direct_refs) {
            Ok(rows) => {
                let found = rows
                    .iter()
                    .map(|row| row.span.id.as_str())
                    .collect::<BTreeSet<_>>();
                refused.extend(
                    direct_ids
                        .iter()
                        .filter(|id| !found.contains(*id))
                        .map(|id| (*id).to_owned()),
                );
                rows.into_iter().map(|row| row.span).collect::<Vec<_>>()
            }
            Err(_) => {
                refused.extend(direct_ids.iter().map(|id| (*id).to_owned()));
                push_degradation(
                    degraded,
                    "context_evidence_hit_unhydrated",
                    ContextResponseSeverity::Low,
                    "Direct incident-card hits could not be reloaded for current-source verification and were withheld.".to_owned(),
                    Some("ee doctor --json".to_owned()),
                );
                Vec::new()
            }
        }
    };

    let mut proof_spans = cards.clone();
    proof_spans.extend(direct_spans);
    proof_spans.sort_by(|left, right| left.id.cmp(&right.id));
    proof_spans.dedup_by(|left, right| left.id == right.id);
    let mut checks = BTreeMap::<String, crate::core::incident_card::proof::CardChecks>::new();
    let mut ids_by_workspace = BTreeMap::<String, BTreeSet<String>>::new();
    for span in &proof_spans {
        ids_by_workspace
            .entry(span.workspace_id.clone())
            .or_default()
            .insert(span.id.clone());
        let check = checks.entry(span.workspace_id.clone()).or_default();
        if check.observe(span).is_err() {
            refused.insert(span.id.clone());
        }
    }
    let mut verified_sources = BTreeMap::new();
    for (workspace, check) in checks {
        match check.verified_source_ids(connection, &workspace) {
            Ok(sources) => {
                refused.extend(
                    ids_by_workspace
                        .get(&workspace)
                        .into_iter()
                        .flat_map(|ids| ids.iter())
                        .filter(|id| !sources.contains_key(*id))
                        .cloned(),
                );
                verified_sources.extend(sources);
            }
            Err(_) => {
                refused.extend(
                    ids_by_workspace
                        .get(&workspace)
                        .into_iter()
                        .flat_map(|ids| ids.iter().cloned()),
                );
                push_degradation(
                    degraded,
                    "context_evidence_hit_unhydrated",
                    ContextResponseSeverity::Low,
                    "Incident-card current-source verification was unavailable; derived cards from that source were withheld while ordinary transcript evidence remained eligible.".to_owned(),
                    Some("ee doctor --json".to_owned()),
                );
            }
        }
    }
    if !refused.is_empty() {
        push_degradation(
            degraded,
            "context_evidence_hit_unhydrated",
            ContextResponseSeverity::Low,
            format!(
                "Withheld {} derived incident card candidate(s) because current failure/repair/retry proof did not validate.",
                refused.len()
            ),
            None,
        );
    }
    cards.retain(|card| !refused.contains(&card.id));

    // Search already scored direct card hits under their own native identity.
    // A card discovered through a source turn still needs its own feedback;
    // borrowing that turn's score must not erase the card's harmful outcomes.
    let direct_card_relevance = candidates
        .iter()
        .filter(|candidate| candidate.incident_card)
        .map(|candidate| {
            (
                candidate.item.evidence_id.as_str(),
                candidate.item.relevance.into_inner(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    let mut feedback_ids = BTreeMap::<&str, Vec<&str>>::new();
    for card in &cards {
        feedback_ids
            .entry(card.workspace_id.as_str())
            .or_default()
            .push(card.id.as_str());
    }
    let mut card_harmful_counts = BTreeMap::new();
    for (workspace, ids) in feedback_ids {
        match connection.evidence_harmful_feedback_counts_at(
            workspace,
            &ids,
            feedback_reference_time,
        ) {
            Ok(counts) => card_harmful_counts.extend(counts),
            Err(_) => push_degradation(
                degraded,
                "context_evidence_hit_unhydrated",
                ContextResponseSeverity::Low,
                "Incident-card feedback could not be observed; eligible source turns were retained instead of being suppressed by a replacement card.",
                Some("ee doctor --json".to_owned()),
            ),
        }
    }
    let card_relevance = cards
        .iter()
        .filter_map(|card| {
            let scoring = scoring?;
            let count = card_harmful_counts.get(&card.id)?;
            let mut signals = crate::search::scoring::SearchScoringSignals::new(
                1.0,
                crate::search::scoring::RetrievalMaturity::Semantic,
            );
            signals.harmful_count = *count;
            let penalty =
                crate::search::scoring::SearchScoreComponents::from_signals(signals, scoring)
                    .harmful_penalty;
            Some((
                card.id.clone(),
                (
                    penalty,
                    direct_card_relevance.get(card.id.as_str()).copied(),
                ),
            ))
        })
        .collect::<BTreeMap<_, _>>();
    drop(direct_card_relevance);

    cards.sort_by(|left, right| {
        (left.end_line - left.start_line)
            .cmp(&(right.end_line - right.start_line))
            .then_with(|| left.id.cmp(&right.id))
    });
    // Copy the proof result before the drain below consumes it. `proof_spans`
    // is `cards` plus the directly matched card hits, and every span missing
    // from the proof was added to `refused` above, so this map covers exactly
    // the incident cards that can still reach the returned candidates. The
    // drain moves each substituted card's membership out, leaving only the
    // cards this stage did not substitute -- the complement of what a reader
    // of the returned candidates needs.
    let verified_card_sources = verified_sources.clone();
    // Security screening stores a commitment to source metadata, not the raw
    // source IDs. Reuse membership from the same current-source proof instead
    // of parsing metadata or treating an enclosing range as membership.
    let cards = cards
        .into_iter()
        .filter_map(|card| {
            verified_sources
                .remove(&card.id)
                .map(|source_ids| (card, source_ids))
        })
        .collect::<Vec<_>>();
    let mut seen = BTreeSet::new();
    let mut preferred = Vec::with_capacity(candidates.len());
    for candidate in &candidates {
        if candidate.incident_card && !refused.contains(&candidate.item.evidence_id) {
            seen.insert(candidate.item.evidence_id.clone());
        }
    }
    let mut emitted = BTreeSet::new();
    for candidate in candidates {
        if candidate.incident_card {
            if refused.contains(&candidate.item.evidence_id) {
                continue;
            }
            if emitted.insert(candidate.item.evidence_id.clone()) {
                preferred.push(candidate);
            }
            continue;
        }
        let covering = cards.iter().find(|(card, source_ids)| {
            card.session_id == candidate.item.session_id
                && card.start_line <= candidate.item.start_line
                && candidate.item.end_line <= card.end_line
                && source_ids.contains(&candidate.item.evidence_id)
        });
        let Some((card, _)) = covering else {
            preferred.push(candidate);
            continue;
        };
        let Some((penalty, direct_relevance)) = card_relevance.get(&card.id) else {
            preferred.push(candidate);
            continue;
        };
        let replacement_relevance =
            direct_relevance.unwrap_or_else(|| candidate.item.relevance.into_inner() * *penalty);
        if *penalty < 1.0 && replacement_relevance < candidate.item.relevance.into_inner() {
            // A lower-ranked harmful card cannot hide an eligible source
            // before the shared floor, result limit, or budget can select it.
            preferred.push(candidate);
            continue;
        }
        if seen.contains(&card.id) {
            continue;
        }
        if !emitted.insert(card.id.clone()) {
            continue;
        }
        match direct_evidence_pack_candidate(
            card.clone(),
            replacement_relevance,
            &candidate.source,
            query,
            Some(&candidate.item.evidence_id),
        ) {
            Some(card_candidate) => preferred.push(card_candidate),
            None => {
                emitted.remove(&card.id);
                preferred.push(candidate);
            }
        }
    }
    (
        annotate_incident_card_error_counts(connection, preferred),
        verified_card_sources,
    )
}

fn annotate_incident_card_error_counts(
    connection: &DbConnection,
    candidates: Vec<DirectEvidencePackCandidate>,
) -> Vec<DirectEvidencePackCandidate> {
    let card_ids = candidates
        .iter()
        .filter(|candidate| candidate.incident_card)
        .map(|candidate| candidate.item.evidence_id.clone())
        .collect::<Vec<_>>();
    if card_ids.is_empty() {
        return candidates;
    }
    let workspace_id = match connection.get_evidence_span(&card_ids[0]) {
        Ok(Some(span)) => span.workspace_id,
        _ => return candidates,
    };
    let refs = card_ids.iter().map(String::as_str).collect::<Vec<_>>();
    let Ok((classes, counts)) = connection.incident_card_error_classes(&workspace_id, &refs) else {
        return candidates;
    };
    let mut annotated = Vec::with_capacity(candidates.len());
    for mut candidate in candidates {
        if !candidate.incident_card {
            annotated.push(candidate);
            continue;
        }
        let Some(card_classes) = classes.get(&candidate.item.evidence_id) else {
            annotated.push(candidate);
            continue;
        };
        if let Some((class, count)) = card_classes
            .iter()
            .filter_map(|class| counts.get(class).map(|count| (class, *count)))
            .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(left.0)))
            .filter(|(_, count)| *count > 1)
        {
            candidate.item.why.push_str(&format!(
                "; error class {} was seen in {count} incidents in this workspace",
                crate::core::incident_card::error_class_label(class)
            ));
        }
        annotated.push(candidate);
    }
    annotated
}

fn push_direct_evidence_result_limit_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    result_limit_count: usize,
) {
    if result_limit_count > 0 {
        push_degradation(
            degraded,
            "context_query_max_results_applied",
            ContextResponseSeverity::Low,
            format!(
                "{result_limit_count} imported evidence candidates excluded by query-file budget.maxResults."
            ),
            Some("Increase budget.maxResults in the query file.".to_owned()),
        );
    }
}

fn direct_evidence_matches_filters(
    span: &crate::db::StoredEvidenceSpan,
    filters: &crate::models::QueryFilters,
) -> bool {
    let trust_class = TrustClass::CassEvidence.as_str();
    if !filters
        .trust
        .matches(trust_class, posture_for_trust_class(trust_class))
        || !filters.matches_tags(&[])
        || !temporal_record_matches(&span.created_at, &span.updated_at, &filters.temporal)
    {
        return false;
    }
    // CASS spans are point-in-time evidence, with no memory validity window
    // or tag membership. Redaction categories are retained at ingestion even
    // though the original secret has already been removed from the excerpt.
    if !filters.redaction.allow_categories.is_empty() {
        let Ok(classes) = serde_json::from_str::<Vec<String>>(&span.redaction_classes_json) else {
            return false;
        };
        if classes
            .iter()
            .any(|class| !filters.redaction.allow_categories.contains(class))
        {
            return false;
        }
    }
    true
}

struct EvidencePackHitBatch {
    workspace_ids: Vec<String>,
    // None means the bulk read failed. An empty successful map still proves
    // absence and must never send missing or duplicate hits back to point reads.
    rows: Option<BTreeMap<String, crate::db::HydratedEvidenceSpan>>,
}

fn preload_evidence_pack_hits(
    connection: &DbConnection,
    workspace_path: &Path,
    search_report: &crate::core::search::SearchReport,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> EvidencePackHitBatch {
    preload_evidence_pack_hits_with_rows(
        connection,
        workspace_path,
        search_report,
        BTreeMap::new(),
        degraded,
    )
}

fn preload_evidence_pack_hits_with_rows(
    connection: &DbConnection,
    workspace_path: &Path,
    search_report: &crate::core::search::SearchReport,
    mut rows: crate::core::search::AdmittedEvidenceRows,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> EvidencePackHitBatch {
    let ids = search_report
        .results
        .iter()
        .filter(|hit| {
            !matches!(
                mesh_query_visibility(hit.metadata.as_ref()),
                MeshQueryVisibility::Blocked
            )
        })
        .filter_map(|hit| EvidenceId::from_str(&hit.doc_id).ok())
        .map(|id| id.to_string())
        .collect::<BTreeSet<_>>();
    if ids.is_empty() {
        return EvidencePackHitBatch {
            workspace_ids: Vec::new(),
            rows: Some(BTreeMap::new()),
        };
    }

    let workspace_ids = context_workspace_ids(connection, workspace_path, degraded);
    // Search can supply only positive rows from this same held view.
    // Fallback and daemon hits still need live hydration, and both candidate
    // lanes below still check workspace, session and pack admission.
    rows.retain(|id, row| ids.contains(id) && row.span.id == *id);
    let id_refs = ids
        .iter()
        .filter(|id| !rows.contains_key(*id))
        .map(String::as_str)
        .collect::<Vec<_>>();
    if id_refs.is_empty() {
        return EvidencePackHitBatch {
            workspace_ids,
            rows: Some(rows),
        };
    }
    let rows = match connection.get_evidence_spans_with_sessions(&id_refs) {
        Ok(loaded) => {
            rows.extend(loaded.into_iter().map(|row| (row.span.id.clone(), row)));
            Some(rows)
        }
        Err(_) => {
            push_degradation(
                degraded,
                "context_evidence_hit_unhydrated",
                ContextResponseSeverity::Low,
                "Imported-evidence batch hydration failed; individual source reads were used during candidate resolution and pack admission.",
                Some("ee doctor --json".to_owned()),
            );
            None
        }
    };
    EvidencePackHitBatch {
        workspace_ids,
        rows,
    }
}

enum EvidencePackHitResolution {
    Linked {
        memory_id: MemoryId,
        evidence_id: String,
        workspace_id: String,
    },
    Direct,
}

/// Resolve a live-admitted span's linked identity or defer it to native evidence.
///
/// Search-hit metadata never authorizes hydration. Span/session admission uses
/// the shared source batch; linked memory ownership is checked against the
/// candidate memory batch before constructing any MemoryId candidate. Only a
/// failed source batch falls back to point reads; successful absence stays absent.
fn resolve_evidence_pack_hit(
    connection: &DbConnection,
    evidence_batch: &EvidencePackHitBatch,
    hit: &crate::core::search::SearchHit,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<EvidencePackHitResolution> {
    if !hit.doc_id.starts_with("ev_") {
        return None;
    }
    let evidence_id = match EvidenceId::from_str(&hit.doc_id) {
        Ok(id) => id.to_string(),
        Err(_) => {
            push_degradation(
                degraded,
                "context_evidence_hit_unhydrated",
                ContextResponseSeverity::Low,
                "A malformed evidence identifier from the derived index was excluded.".to_owned(),
                Some("ee index rebuild --json".to_owned()),
            );
            return None;
        }
    };

    let hydrated = evidence_batch
        .rows
        .as_ref()
        .and_then(|rows| rows.get(&evidence_id));
    let span = if evidence_batch.rows.is_some() {
        Ok(hydrated.map(|row| std::borrow::Cow::Borrowed(&row.span)))
    } else {
        connection
            .get_evidence_span(&evidence_id)
            .map(|span| span.map(std::borrow::Cow::Owned))
    };
    let span = match span {
        Ok(Some(span)) => span,
        Ok(None) => {
            push_degradation(
                degraded,
                "context_evidence_hit_unhydrated",
                ContextResponseSeverity::Low,
                format!(
                    "Evidence {} matched a stale search index but no live source row exists.",
                    evidence_id
                ),
                Some("ee index rebuild --json".to_owned()),
            );
            return None;
        }
        Err(error) => {
            push_degradation(
                degraded,
                "context_evidence_hit_unhydrated",
                ContextResponseSeverity::Low,
                format!("Evidence {evidence_id} could not be revalidated: {error}"),
                Some("ee doctor --json".to_owned()),
            );
            return None;
        }
    };
    if !evidence_batch
        .workspace_ids
        .iter()
        .any(|id| id == &span.workspace_id)
    {
        push_degradation(
            degraded,
            "context_evidence_hit_unhydrated",
            ContextResponseSeverity::Low,
            format!(
                "Evidence {} was excluded because its live workspace is outside this pack request.",
                evidence_id
            ),
            None,
        );
        return None;
    }
    let session = if evidence_batch.rows.is_some() {
        Ok(hydrated
            .and_then(|row| row.session.as_ref())
            .map(std::borrow::Cow::Borrowed))
    } else {
        connection
            .get_session(&span.session_id)
            .map(|session| session.map(std::borrow::Cow::Owned))
    };
    let session = match session {
        Ok(Some(session)) => session,
        Ok(None) => {
            push_degradation(
                degraded,
                "context_evidence_hit_unhydrated",
                ContextResponseSeverity::Low,
                format!(
                    "Evidence {} was excluded because its live session provenance is missing.",
                    evidence_id
                ),
                Some("ee index rebuild --json".to_owned()),
            );
            return None;
        }
        Err(error) => {
            push_degradation(
                degraded,
                "context_evidence_hit_unhydrated",
                ContextResponseSeverity::Low,
                format!(
                    "Evidence {} session provenance could not be revalidated: {error}",
                    evidence_id
                ),
                Some("ee doctor --json".to_owned()),
            );
            return None;
        }
    };
    let pack_admitted = hydrated.map_or_else(
        || {
            !connection
                .is_stored_session_excluded(&span.workspace_id, &session)
                .unwrap_or(true)
                && span.is_direct_pack_admitted_for_session(&span.workspace_id, &session)
        },
        |row| row.is_direct_pack_admitted(&span.workspace_id),
    );
    if !pack_admitted {
        push_degradation(
            degraded,
            "context_evidence_hit_unhydrated",
            ContextResponseSeverity::Low,
            format!(
                "Evidence {} was excluded because its live security posture is not admitted.",
                evidence_id
            ),
            Some("ee index rebuild --json".to_owned()),
        );
        return None;
    }
    let Some(linked_memory_id) = span.memory_id.as_deref() else {
        // Fresh imported evidence is hydrated by the typed direct-evidence
        // boundary after memory-only selection. It is not a degradation and
        // must never receive a synthetic MemoryId (bd-16imy).
        return Some(EvidencePackHitResolution::Direct);
    };
    let memory_id = match MemoryId::from_str(linked_memory_id) {
        Ok(memory_id) if memory_id.to_string() == linked_memory_id => memory_id,
        Ok(_) | Err(_) => {
            push_degradation(
                degraded,
                "context_evidence_hit_unhydrated",
                ContextResponseSeverity::Low,
                format!("Evidence {evidence_id} links to a malformed memory identifier."),
                None,
            );
            return None;
        }
    };
    Some(EvidencePackHitResolution::Linked {
        memory_id,
        evidence_id,
        workspace_id: span.workspace_id.clone(),
    })
}

/// Span admission and the memory join share the caller's held source snapshot.
/// Every linked hit consumes the same deduplicated memory batch as ordinary
/// hits and rule parents; no point read may resurrect an absent batch member.
fn linked_evidence_memory_admitted(
    memories: &CandidateMemoryBatch<'_>,
    memory_id: &str,
    workspace_id: &str,
    evidence_id: &str,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> bool {
    let (message, repair_hint) = match memories.get(memory_id) {
        Some(memory) if memory.id == memory_id && memory.workspace_id == workspace_id => {
            return true;
        }
        Some(_) => (
            format!(
                "Evidence {evidence_id} was excluded because its live pack admission proof is incomplete."
            ),
            Some("ee index rebuild --json".to_owned()),
        ),
        None if matches!(memories, CandidateMemoryBatch::Unavailable) => (
            format!(
                "Evidence {evidence_id} linked memory could not be revalidated because candidate memory batch hydration failed."
            ),
            Some("ee doctor --json".to_owned()),
        ),
        None => (
            format!("Evidence {evidence_id} links to a memory that is no longer present."),
            None,
        ),
    };
    push_degradation(
        degraded,
        "context_evidence_hit_unhydrated",
        ContextResponseSeverity::Low,
        message,
        repair_hint,
    );
    false
}

pub(crate) fn is_registry_artifact_id(value: &str) -> bool {
    value.len() == 30
        && value.starts_with("art_")
        && value.strip_prefix("art_").is_some_and(|suffix| {
            suffix
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
}

fn trust_signal_for_memory(
    memory: &StoredMemory,
    memory_id: MemoryId,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> PackTrustSignal {
    let trust_class = match TrustClass::from_str(&memory.trust_class) {
        Ok(class) => class,
        Err(error) => {
            push_degradation(
                degraded,
                "context_invalid_trust_class",
                ContextResponseSeverity::Medium,
                format!(
                    "Memory {} has invalid trust class `{}`: {error}",
                    memory.id, memory.trust_class
                ),
                Some(format!("ee memory show {memory_id} --json")),
            );
            TrustClass::AgentAssertion
        }
    };
    PackTrustSignal::new(trust_class, memory.trust_subclass.clone())
}

/// A memory's pack provenance entry plus the typed per-item signals the note
/// summarizes (GH #60).
struct MemoryProvenance {
    entry: PackProvenance,
    evidence_freshness: crate::pack::PackItemEvidenceFreshness,
    origin: Option<crate::pack::PackItemOrigin>,
}

impl MemoryProvenance {
    fn attach_to(self, candidates: &mut Vec<PackProvenance>) -> PackSourceSignals {
        candidates.push(self.entry);
        PackSourceSignals {
            evidence_freshness: self.evidence_freshness,
            origin: self.origin,
        }
    }
}

/// The typed signals of a candidate's source memory, applied after the
/// candidate is constructed.
struct PackSourceSignals {
    evidence_freshness: crate::pack::PackItemEvidenceFreshness,
    origin: Option<crate::pack::PackItemOrigin>,
}

impl PackSourceSignals {
    fn apply(self, candidate: PackCandidate) -> PackCandidate {
        candidate.with_source_signals(self.evidence_freshness, self.origin)
    }
}

fn apply_source_signals(
    candidate: PackCandidate,
    signals: Option<PackSourceSignals>,
) -> PackCandidate {
    match signals {
        Some(signals) => signals.apply(candidate),
        None => candidate,
    }
}

fn provenance_for_memory(
    memory: &StoredMemory,
    memory_id: MemoryId,
    workspace_path: &Path,
    bound_workspace_id: Option<&str>,
    degraded: &mut Vec<ContextResponseDegradation>,
) -> Option<MemoryProvenance> {
    let mut freshness_file_cache = crate::core::memory::EvidenceFreshnessFileCache::default();
    provenance_for_memory_cached(
        memory,
        memory_id,
        workspace_path,
        bound_workspace_id,
        false,
        degraded,
        &mut freshness_file_cache,
    )
}

/// `global_store_lane` marks a memory read from the user-global store
/// (ADR 0083): its note carries `lane=global` so the pack labels the lane the
/// same way `ee search` does (`storeLane=global`), instead of presenting it
/// only as an anonymous cross-shard read.
fn provenance_for_memory_cached(
    memory: &StoredMemory,
    memory_id: MemoryId,
    workspace_path: &Path,
    bound_workspace_id: Option<&str>,
    global_store_lane: bool,
    degraded: &mut Vec<ContextResponseDegradation>,
    freshness_file_cache: &mut crate::core::memory::EvidenceFreshnessFileCache,
) -> Option<MemoryProvenance> {
    let uri = match memory.provenance_uri.as_deref() {
        Some(raw) => match ProvenanceUri::from_str(raw) {
            Ok(uri) => uri,
            Err(error) => {
                push_degradation(
                    degraded,
                    "context_invalid_provenance",
                    ContextResponseSeverity::Low,
                    format!("Memory {} has invalid provenance URI: {error}", memory.id),
                    Some(format!("ee memory show {} --json", memory.id)),
                );
                ProvenanceUri::EeMemory(memory_id)
            }
        },
        None => ProvenanceUri::EeMemory(memory_id),
    };
    let freshness = crate::core::memory::assess_memory_evidence_freshness_with_cache(
        memory,
        Some(workspace_path),
        freshness_file_cache,
    );
    if freshness.status.should_report() {
        push_evidence_freshness_degradation(memory, &freshness, degraded);
    }
    let active_workspace_id = stable_context_workspace_id(workspace_path);
    let local_workspace = bound_workspace_id == Some(memory.workspace_id.as_str())
        || memory.workspace_id == active_workspace_id
        || context_workspace_path_keys(workspace_path)
            .into_iter()
            .any(|path| {
                memory.workspace_id == stable_context_workspace_id(&path)
                    || memory.workspace_id == crate::core::workspace::stable_workspace_id(&path)
            });
    // Provenance is attached before selection, and why-not also renders it for
    // omitted candidates. Describe the source here; selection is a separate
    // observed fact in the pack/why-not response.
    let note = if global_store_lane {
        format!(
            "Memory {} from the user-global store; lane={}; origin_workspace_id={}; pack_workspace_id={}; evidenceFreshness={}",
            memory.id,
            crate::core::global_store::GLOBAL_PROVENANCE_LANE,
            memory.workspace_id,
            active_workspace_id,
            freshness.status.as_str()
        )
    } else if local_workspace {
        format!(
            "Memory {} source evidence; evidenceFreshness={}",
            memory.id,
            freshness.status.as_str()
        )
    } else {
        format!(
            "Memory {} from cross_shard_read; origin_workspace_id={}; pack_workspace_id={}; evidenceFreshness={}",
            memory.id,
            memory.workspace_id,
            active_workspace_id,
            freshness.status.as_str()
        )
    };
    let origin = if global_store_lane {
        Some(crate::pack::PackItemOrigin::GLOBAL_LANE)
    } else if local_workspace {
        None
    } else {
        Some(crate::pack::PackItemOrigin::CROSS_SHARD_LANE)
    }
    .map(|lane| crate::pack::PackItemOrigin {
        lane: lane.to_owned(),
        workspace_id: memory.workspace_id.clone(),
    });
    let evidence_freshness = crate::pack::PackItemEvidenceFreshness {
        status: freshness.status.as_str().to_owned(),
        // Same redaction as the freshness degradation's repair text.
        repair: freshness
            .repair
            .as_deref()
            .filter(|_| freshness.status.should_report())
            .map(redact_pack_provenance_text),
    };

    Some(MemoryProvenance {
        entry: PackProvenance::new(uri, note).ok()?,
        evidence_freshness,
        origin,
    })
}

fn push_evidence_freshness_degradation(
    memory: &StoredMemory,
    freshness: &crate::core::memory::EvidenceFreshness,
    degraded: &mut Vec<ContextResponseDegradation>,
) {
    let code = match freshness.status {
        crate::core::memory::EvidenceFreshnessStatus::MissingSource => {
            "context_evidence_freshness_missing_source"
        }
        crate::core::memory::EvidenceFreshnessStatus::ChangedSource => {
            "context_evidence_freshness_changed_source"
        }
        crate::core::memory::EvidenceFreshnessStatus::UnreachableSource => {
            "context_evidence_freshness_unreachable_source"
        }
        crate::core::memory::EvidenceFreshnessStatus::UnsupportedSource => {
            "context_evidence_freshness_unsupported_source"
        }
        crate::core::memory::EvidenceFreshnessStatus::Fresh
        | crate::core::memory::EvidenceFreshnessStatus::Unknown => return,
    };
    let detail = redact_pack_provenance_text(&freshness.detail);
    let repair = freshness.repair.as_deref().map(redact_pack_provenance_text);
    push_degradation(
        degraded,
        code,
        ContextResponseSeverity::Low,
        format!(
            "Memory {} evidence freshness is {}: {}",
            memory.id,
            freshness.status.as_str(),
            detail
        ),
        repair,
    );
}

/// Delegates to the single taxonomy → section mapping
/// (bd-fallback-relevance-floor-labeling-dlr6a).
///
/// This function previously carried its own byte-identical copy of the match
/// arms in `crate::core::search`. Keeping two copies of the rule that decides
/// which heading an agent reads a memory under meant either could drift
/// silently; there is now one.
fn section_for_memory(memory: &StoredMemory) -> PackSection {
    crate::core::search::pack_section_for_level_and_kind(
        memory.level.as_str(),
        memory.kind.as_str(),
    )
}

fn diversity_key_for_memory(memory: &StoredMemory, tags: &[String]) -> String {
    let tag = tags.first().map_or("untagged", String::as_str);
    format!("{}:{}:{}", memory.level, memory.kind, tag)
}

fn pack_candidate_relevance_from_search_hit(hit: &SearchHit) -> Option<UnitScore> {
    unit_score(hit.ranking_relevance_score())
}

fn unit_score(value: f32) -> Option<UnitScore> {
    let bounded = if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    };
    UnitScore::parse(bounded).ok()
}

fn push_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    code: &str,
    severity: ContextResponseSeverity,
    message: impl Into<String>,
    repair: Option<String>,
) {
    if let Ok(entry) = ContextResponseDegradation::new(code, severity, message, repair) {
        degraded.push(entry);
    }
}

/// Report the below-floor omissions made by default coverage fill.
///
/// Coverage fill records them at selection. The query-relative elbow and a
/// caller floor reject at the candidate filter and report their own cutoffs,
/// so they are not counted here.
fn push_coverage_fill_relevance_floor_degradation(
    omitted: &[PackOmission],
    relevance_floor: Option<f32>,
    degraded: &mut Vec<ContextResponseDegradation>,
) {
    if relevance_floor.is_some() {
        return;
    }
    let count = omitted
        .iter()
        .filter(|omission| {
            omission.reason == PackOmissionReason::BelowRelevanceFloor
                && omission.rejected_at == PackRejectionStage::Selection
        })
        .count();
    if count > 0 {
        push_degradation(
            degraded,
            "context_filtered_results",
            ContextResponseSeverity::Low,
            format!(
                "{count} memory candidates omitted by default coverage-fill relevance floor {:.4} (below_relevance_floor).",
                crate::pack::DEFAULT_COVERAGE_FILL_RELEVANCE_FLOOR,
            ),
            None,
        );
    }
}

fn apply_context_pack_contradiction_guard(connection: &DbConnection, draft: &mut PackDraft) {
    if draft.items.len() < 2 {
        return;
    }
    let memory_ids = draft
        .items
        .iter()
        .map(|item| item.memory_id.to_string())
        .collect::<Vec<_>>();
    let selected_ids = memory_ids.iter().map(String::as_str).collect::<Vec<_>>();
    let gathered = crate::core::contradiction_detect::gather_candidate_conflict_edges(
        connection,
        &selected_ids,
    );
    if let Some(read_error) = gathered.read_error.as_deref() {
        tracing::warn!(
            target: "ee::pack::contradiction_guard",
            error = read_error,
            "context pack contradiction guard is using the available explicit evidence"
        );
    }
    let detected = gathered
        .edges
        .iter()
        .map(|edge| (edge.memory_a.clone(), edge.memory_b.clone()))
        .collect::<Vec<_>>();
    let resolved = gathered.resolved_pairs.into_iter().collect::<Vec<_>>();
    let unresolved =
        crate::core::contradiction_guard::unresolved_contradiction_pairs(&detected, &resolved);
    let suppressed = draft.apply_contradiction_guard(&unresolved, false);
    if suppressed > 0 {
        tracing::debug!(
            target: "ee::pack::contradiction_guard",
            suppressed,
            "suppressed unresolved contradiction sides from context pack"
        );
    }
}

fn push_pack_budget_too_small_degradation(
    degraded: &mut Vec<ContextResponseDegradation>,
    candidate_pool: usize,
    item_count: usize,
    used_tokens: u32,
    max_tokens: u32,
    candidate_token_costs_min: Option<u32>,
) {
    if candidate_pool == 0
        || item_count > 0
        || degraded
            .iter()
            .any(|entry| entry.code == "no_relevant_results")
    {
        return;
    }

    tracing::warn!(
        target: "ee::pack::budget_exhausted",
        pool_size = candidate_pool,
        max_tokens,
        candidate_token_costs_min = candidate_token_costs_min.unwrap_or(0),
        "pack budget too small"
    );
    push_degradation(
        degraded,
        crate::pack::PACK_BUDGET_TOO_SMALL_CODE,
        ContextResponseSeverity::Warning,
        format!(
            "Pack budget could not fit any candidate. Items=0, pool={candidate_pool}, used_tokens={used_tokens}/{max_tokens}."
        ),
        None,
    );
}

fn push_consensus_conflict_degradations(
    degraded: &mut Vec<ContextResponseDegradation>,
    report: &ConsensusConflictReport,
    selected_count: usize,
) {
    if selected_count == 0 && report.consensus.is_empty() && report.conflicts.is_empty() {
        push_degradation(
            degraded,
            "consensus_no_clusters",
            ContextResponseSeverity::Low,
            "Context pack did not contain enough query-relevant neighboring memories to surface consensus clusters.",
            Some(
                "Broaden the query, increase --candidate-pool, or add tagged memories for this subject."
                    .to_string(),
            ),
        );
    }

    if report
        .conflicts
        .iter()
        .any(|conflict| conflict.kind == ConflictKind::Direct)
    {
        push_degradation(
            degraded,
            "conflict_direct",
            ContextResponseSeverity::Medium,
            "Context pack contains query-relevant memories with directly conflicting claims.",
            Some("Review the conflicting memory IDs before acting on either claim.".to_string()),
        );
    }

    if report
        .conflicts
        .iter()
        .any(|conflict| conflict.recommended_action == ConflictRecommendedAction::PromoteOne)
    {
        push_degradation(
            degraded,
            "conflict_trust_mismatch",
            ContextResponseSeverity::High,
            "Context pack contains a trust mismatch conflict where a higher-trust memory should be preferred over an unvalidated assertion.",
            Some(
                "Promote the higher-trust memory only after reviewing its provenance.".to_string(),
            ),
        );
    }
}

#[cfg(test)]
mod relevance_floor_tests {
    use super::*;

    struct CandidateSet {
        memories: Vec<PackCandidate>,
        rules: Vec<crate::pack::PackRuleItem>,
        evidence: Vec<DirectEvidencePackCandidate>,
    }

    #[test]
    fn graph_hint_boost_does_not_resurrect_zero_relevance() {
        for depth in [0, 1, 2, 3, u32::MAX] {
            let mut candidates = candidate_set(&[0.0]).memories;
            let candidate = &mut candidates[0];
            let original_why = candidate.why.clone();
            let evidence = GraphHintEvidence {
                seed_memory_id: candidate.memory_id.to_string(),
                depth,
                relation: None,
                traversal: crate::models::QueryGraphTraversal::Outbound,
            };
            assert!(!boost_candidate_for_graph(candidate, &evidence));
            assert_eq!(candidate.relevance.into_inner(), 0.0);
            assert_eq!(candidate.why, original_why);
        }
    }

    #[test]
    fn graph_hint_boost_preserves_quality_order_and_bounds() {
        for (depth, multiplier) in [(0, 1.20), (1, 1.14), (2, 1.09), (3, 1.05)] {
            let scores = [0.05_f32, 0.10, 0.50, 0.99, 1.0];
            let mut candidates = candidate_set(&scores).memories;
            for (candidate, original) in candidates.iter_mut().zip(scores) {
                let evidence = GraphHintEvidence {
                    seed_memory_id: candidate.memory_id.to_string(),
                    depth,
                    relation: Some("supports".to_owned()),
                    traversal: crate::models::QueryGraphTraversal::Outbound,
                };
                let changed = boost_candidate_for_graph(candidate, &evidence);
                let expected = (original * multiplier).min(1.0);
                assert!((candidate.relevance.into_inner() - expected).abs() < 1.0e-6);
                assert_eq!(changed, original < 1.0);
            }
            assert!(
                candidates.windows(2).all(|pair| {
                    pair[0].relevance.into_inner() <= pair[1].relevance.into_inner()
                })
            );
        }
    }

    #[test]
    fn coverage_fill_floor_degradation_counts_coverage_fill_and_not_the_elbow() {
        // Default coverage fill drops the duplicate below the 0.05 floor. The
        // elbow rejects before assembly and reports its own cutoff, so only
        // the coverage-fill omission is counted here.
        let mut memories = candidate_set(&[1.0, 0.04, 0.03]).memories;
        memories[1].content = memories[0].content.clone();
        let elbow_tail = memories.pop().expect("third fixture memory");
        let budget = TokenBudget::new(100).expect("fixture budget");
        let mut draft = crate::pack::assemble_draft_with_profile_and_options(
            ContextPackProfile::Balanced,
            "release",
            budget,
            memories,
            crate::pack::PackAssemblyOptions::default(),
        )
        .expect("assembled draft");
        // The elbow builds its omissions with its fitted cutoff as the floor.
        let elbow = crate::pack::PackAssemblyOptions {
            relevance_floor: Some(0.85),
            ..crate::pack::PackAssemblyOptions::default()
        };
        draft
            .omitted
            .extend(elbow.relevance_floor_omission(&elbow_tail));
        assert_eq!(
            draft
                .omitted
                .iter()
                .map(|omission| (omission.memory_id, omission.reason))
                .collect::<Vec<_>>(),
            vec![
                (
                    MemoryId::from_uuid(uuid::Uuid::from_u128(2)),
                    PackOmissionReason::BelowRelevanceFloor,
                ),
                (
                    elbow_tail.memory_id,
                    PackOmissionReason::BelowRelevanceFloor
                ),
            ],
        );

        let mut degraded = Vec::new();
        push_coverage_fill_relevance_floor_degradation(&draft.omitted, None, &mut degraded);
        assert_eq!(degraded.len(), 1);
        assert_eq!(degraded[0].code, "context_filtered_results");
        assert_eq!(
            degraded[0].message,
            "1 memory candidates omitted by default coverage-fill relevance floor 0.0500 (below_relevance_floor).",
        );

        // A caller floor replaces the default one, so there is nothing to report.
        let mut with_caller_floor = Vec::new();
        push_coverage_fill_relevance_floor_degradation(
            &draft.omitted,
            Some(0.0),
            &mut with_caller_floor,
        );
        assert!(with_caller_floor.is_empty());
    }

    fn candidate_set(scores: &[f32]) -> CandidateSet {
        let provenance = PackProvenance::new(
            ProvenanceUri::from_str("file://AGENTS.md#L1").expect("fixture URI"),
            "fixture evidence",
        )
        .expect("fixture provenance");
        let mut candidates = CandidateSet {
            memories: Vec::new(),
            rules: Vec::new(),
            evidence: Vec::new(),
        };
        for (index, score) in scores.iter().copied().enumerate() {
            let relevance = UnitScore::parse(score).expect("fixture relevance");
            candidates.memories.push(
                PackCandidate::new(PackCandidateInput {
                    memory_id: MemoryId::from_uuid(uuid::Uuid::from_u128(index as u128 + 1)),
                    section: PackSection::Evidence,
                    content: format!("memory candidate {index}"),
                    estimated_tokens: 10,
                    relevance,
                    utility: UnitScore::one(),
                    provenance: vec![provenance.clone()],
                    why: "fixture retrieval".to_owned(),
                })
                .expect("fixture memory"),
            );
            candidates.rules.push(crate::pack::PackRuleItem {
                rank: 0,
                rule_id: format!("rule_{index}"),
                entity_revision: "fixture".to_owned(),
                section: PackSection::ProceduralRules,
                content: format!("rule candidate {index}"),
                estimated_tokens: 10,
                relevance,
                utility: UnitScore::one(),
                provenance: vec![provenance.clone()],
                why: "fixture retrieval".to_owned(),
                trust: PackTrustSignal::new(TrustClass::AgentAssertion, None),
            });
            candidates.evidence.push(DirectEvidencePackCandidate {
                linked_memory_id: None,
                source_role: None,
                span_kind: "message".to_owned(),
                incident_card: index < 2,
                source: "lexical".to_owned(),
                item: PackEvidenceItem {
                    rank: 0,
                    evidence_id: format!("ev_{index}"),
                    entity_revision: "fixture".to_owned(),
                    session_id: "fixture-session".to_owned(),
                    start_line: 1,
                    end_line: 1,
                    section: PackSection::Evidence,
                    content: format!("evidence candidate {index}"),
                    estimated_tokens: 10,
                    relevance,
                    utility: UnitScore::one(),
                    provenance: vec![provenance.clone()],
                    why: "fixture retrieval".to_owned(),
                    trust: PackTrustSignal::new(TrustClass::CassEvidence, None),
                },
            });
        }
        candidates
    }

    fn elbow_candidate_set(scores: &[f32]) -> CandidateSet {
        let mut candidates = candidate_set(scores);
        for evidence in &mut candidates.evidence {
            evidence.incident_card = false;
        }
        candidates
    }

    fn retrieval_hits(candidates: &CandidateSet) -> Vec<SearchHit> {
        candidates
            .memories
            .iter()
            .map(|candidate| candidate.memory_id.to_string())
            .chain(candidates.rules.iter().map(|item| item.rule_id.clone()))
            .chain(
                candidates
                    .evidence
                    .iter()
                    .map(|candidate| candidate.item.evidence_id.clone()),
            )
            .map(|doc_id| SearchHit {
                doc_id,
                // The admission fit must use final candidate scores, not this
                // unrelated raw engine value or a second scoring formula.
                score: 0.0,
                source: crate::core::search::ScoreSource::Lexical,
                fast_score: None,
                quality_score: None,
                lexical_score: None,
                rerank_score: None,
                metadata: None,
                explanation: None,
            })
            .collect()
    }

    #[test]
    fn query_relative_elbow_separates_measured_release_tail_and_preserves_ties() {
        let mut scores = [
            0.3968, 0.3968, 0.1936, 0.1906, 0.1877, 0.1848, 0.1821, 0.1794, 0.1768, 0.1743,
        ];
        assert_eq!(query_relative_elbow_floor(&scores), Some(0.3968));
        scores.reverse();
        assert_eq!(query_relative_elbow_floor(&scores), Some(0.3968));
    }

    #[test]
    fn query_relative_elbow_does_not_invent_a_split_for_small_or_smooth_pools() {
        for scores in [
            vec![],
            vec![0.5],
            vec![0.9, 0.1],
            vec![0.0, 0.0, 0.0],
            vec![0.2, 0.2, 0.2],
            vec![0.2, 0.19, 0.18],
            vec![0.9, 0.7, 0.5, 0.3],
            vec![1.0, 0.6, 0.2],
            vec![1.0, 0.999, 0.9988],
            vec![1.0, f32::NAN, 0.01],
            vec![1.0, f32::INFINITY, 0.01],
            vec![1.0, -0.1, 0.01],
        ] {
            assert_eq!(query_relative_elbow_floor(&scores), None, "{scores:?}");
        }
    }

    fn release_admission_candidates() -> (CandidateSet, Vec<SearchHit>) {
        let mut candidates = elbow_candidate_set(&[0.4, 0.19, 0.11, 0.10]);
        let contents = [
            "Always run cargo test before creating a release tag.",
            "Never force-push to main branch during release.",
            "Descale the espresso machine before use.",
            "This project grows garden flowers.",
        ];
        for (index, content) in contents.into_iter().enumerate() {
            candidates.memories[index].content = content.to_owned();
            candidates.rules[index].content = content.to_owned();
            candidates.evidence[index].item.content = content.to_owned();
        }
        let mut hits = retrieval_hits(&candidates);
        for hit in &mut hits {
            hit.source = ScoreSource::Hybrid;
            hit.score = crate::core::search::RRF_HYBRID_TYPICAL_MAX * 0.5;
            hit.fast_score = Some(0.3426);
            // Even an engine match is insufficient when the body only shares
            // task scaffolding, as the espresso and gardening controls do.
            hit.lexical_score = Some(2.0);
        }
        // Preserve the required warning even when retrieval places it first
        // but later quality adjustments leave it below the fitted elbow.
        hits.swap(0, 1);
        (candidates, hits)
    }

    #[test]
    fn query_relative_admission_preserves_lexical_subject_matches_across_entity_kinds() {
        let (mut candidates, hits) = release_admission_candidates();
        let required_id = candidates.memories[1].memory_id;
        assert_eq!(hits[0].doc_id, required_id.to_string());
        let mut degraded = Vec::new();
        let omitted = filter_context_pack_candidates_by_query_relative_elbow(
            "what should I know before releasing this project?",
            &hits,
            &BTreeSet::new(),
            &mut candidates.memories,
            &mut candidates.rules,
            &mut candidates.evidence,
            None,
            &mut degraded,
        );
        assert_eq!(candidates.memories.len(), 2);
        assert_eq!(candidates.rules.len(), 2);
        assert_eq!(candidates.evidence.len(), 2);
        assert_eq!(candidates.memories[1].memory_id, required_id);
        assert_eq!(candidates.rules[1].rule_id, "rule_1");
        assert_eq!(candidates.evidence[1].item.evidence_id, "ev_1");
        for (index, expected) in [0.4_f32, 0.19].into_iter().enumerate() {
            assert_eq!(candidates.memories[index].relevance.into_inner(), expected);
            assert_eq!(candidates.rules[index].relevance.into_inner(), expected);
            assert_eq!(
                candidates.evidence[index].item.relevance.into_inner(),
                expected
            );
        }
        assert_eq!(
            omitted.len(),
            2,
            "anchored leaders must still shape the cutoff"
        );
        assert!(omitted.iter().all(|omission| {
            omission.memory_id != required_id
                && omission.reason == PackOmissionReason::BelowRelevanceFloor
        }));
        assert!(degraded.iter().any(|entry| {
            entry.code == "context_filtered_results"
                && entry
                    .message
                    .contains("2 memory, 2 procedural rule, and 2 imported evidence")
        }));
    }

    #[test]
    fn evidence_subject_matches_survive_both_automatic_admission_stages() {
        let (mut candidates, mut hits) = release_admission_candidates();
        for (candidate, score) in candidates.evidence.iter_mut().zip([0.4, 0.05, 0.04, 0.03]) {
            candidate.item.relevance = UnitScore::parse(score).expect("fixture relevance");
        }
        for hit in &mut hits {
            // Positive lexical evidence need not be large. A tiny native
            // lexical match plus an inflected subject still proves overlap.
            hit.lexical_score = Some(f32::MIN_POSITIVE);
        }
        let query = "what should I know before releasing this project?";
        let mut degraded = Vec::new();
        apply_direct_evidence_query_relative_floor(
            query,
            &hits,
            &mut candidates.evidence,
            &mut degraded,
        );
        assert_eq!(candidates.evidence.len(), 2);
        assert_eq!(candidates.evidence[1].item.evidence_id, "ev_1");
        assert_eq!(candidates.evidence[1].item.relevance.into_inner(), 0.05);
        assert!(degraded.iter().any(|entry| {
            entry.code == "context_evidence_below_relative_floor"
                && entry
                    .message
                    .starts_with("2 imported evidence candidate(s)")
        }));

        let omitted = filter_context_pack_candidates_by_query_relative_elbow(
            query,
            &hits,
            &BTreeSet::new(),
            &mut candidates.memories,
            &mut candidates.rules,
            &mut candidates.evidence,
            None,
            &mut degraded,
        );
        assert_eq!(omitted.len(), 2);
        assert_eq!(candidates.memories.len(), 2);
        assert_eq!(candidates.rules.len(), 2);
        assert_eq!(candidates.evidence.len(), 2);
        assert_eq!(candidates.evidence[1].item.evidence_id, "ev_1");
        assert_eq!(candidates.evidence[1].item.relevance.into_inner(), 0.05);
    }

    #[test]
    fn evidence_relative_floor_requires_lexical_evidence_for_a_real_subject() {
        for (query, lexical_score) in [
            ("releasing", None),
            ("releasing", Some(0.0)),
            ("releasing", Some(-1.0)),
            ("releasing", Some(f32::NAN)),
            ("releasing", Some(f32::INFINITY)),
            ("what should I know before this project?", Some(2.0)),
            ("lease", Some(2.0)),
            ("car", Some(2.0)),
        ] {
            let (mut candidates, mut hits) = release_admission_candidates();
            for (candidate, score) in candidates.evidence.iter_mut().zip([0.4, 0.05, 0.04, 0.03]) {
                candidate.item.relevance = UnitScore::parse(score).expect("fixture relevance");
            }
            for hit in &mut hits {
                hit.lexical_score = lexical_score;
            }
            let mut degraded = Vec::new();
            apply_direct_evidence_query_relative_floor(
                query,
                &hits,
                &mut candidates.evidence,
                &mut degraded,
            );
            assert_eq!(
                candidates.evidence.len(),
                1,
                "query: {query}; lexical evidence: {lexical_score:?}",
            );
            assert_eq!(candidates.evidence[0].item.evidence_id, "ev_0");
            assert_eq!(degraded.len(), 1);
            assert!(
                degraded[0]
                    .message
                    .starts_with("3 imported evidence candidate(s)")
            );
        }
    }

    #[test]
    fn evidence_relative_floor_never_compares_distinct_score_sources() {
        let mut candidates = elbow_candidate_set(&[1.0, 0.24, 0.2, 0.04, 0.1, 0.02]);
        candidates.memories.clear();
        candidates.rules.clear();
        let mut hits = retrieval_hits(&candidates);
        for (index, hit) in hits.iter_mut().enumerate() {
            hit.source = match index / 2 {
                0 => ScoreSource::Lexical,
                1 => ScoreSource::SemanticFast,
                _ => ScoreSource::Hybrid,
            };
            candidates.evidence[index].source = hit.source.as_str().to_owned();
        }
        let mut degraded = Vec::new();
        apply_direct_evidence_query_relative_floor(
            "release",
            &hits,
            &mut candidates.evidence,
            &mut degraded,
        );
        assert_eq!(
            candidates
                .evidence
                .iter()
                .map(|candidate| (
                    candidate.item.evidence_id.as_str(),
                    candidate.item.relevance.into_inner()
                ))
                .collect::<Vec<_>>(),
            vec![("ev_0", 1.0), ("ev_2", 0.2), ("ev_4", 0.1)],
        );
        assert_eq!(degraded.len(), 1);
        assert!(
            degraded[0]
                .message
                .starts_with("3 imported evidence candidate(s)")
        );
        for source in ["lexical=", "semantic_fast=", "hybrid="] {
            assert!(degraded[0].message.contains(source));
        }
        assert!(
            degraded[0]
                .message
                .contains("ranking heuristics, not calibrated confidence")
        );
    }

    #[test]
    fn evidence_relative_floor_excludes_protected_hits_from_its_population() {
        for protection in ["calibrated", "nonlocal", "not_retrieved"] {
            let mut candidates = elbow_candidate_set(&[0.99, 0.2, 0.19, 0.18, 0.01, 0.001]);
            candidates.memories.clear();
            candidates.rules.clear();
            let mut hits = retrieval_hits(&candidates);
            match protection {
                "calibrated" => {
                    for index in [0, 4] {
                        hits[index].metadata = Some(serde_json::json!({"calibrated": true}));
                    }
                }
                "nonlocal" => {
                    for index in [0, 4] {
                        hits[index].metadata = Some(serde_json::json!({
                            "storeLane": crate::core::global_store::GLOBAL_PROVENANCE_LANE
                        }));
                    }
                }
                "not_retrieved" => {
                    hits.remove(4);
                    hits.remove(0);
                }
                _ => unreachable!(),
            }
            let mut degraded = Vec::new();
            apply_direct_evidence_query_relative_floor(
                "release",
                &hits,
                &mut candidates.evidence,
                &mut degraded,
            );
            assert_eq!(
                candidates
                    .evidence
                    .iter()
                    .map(|candidate| candidate.item.evidence_id.as_str())
                    .collect::<Vec<_>>(),
                vec!["ev_0", "ev_1", "ev_2", "ev_3", "ev_4"],
                "{protection}",
            );
            assert_eq!(degraded.len(), 1, "{protection}");
            assert!(
                degraded[0]
                    .message
                    .starts_with("1 imported evidence candidate(s)")
            );
            assert!(degraded[0].message.contains("lexical=0.0500"));
        }
    }

    #[test]
    fn query_relative_subject_exemption_requires_finite_positive_lexical_evidence() {
        for lexical_score in [
            None,
            Some(0.0),
            Some(-1.0),
            Some(f32::NAN),
            Some(f32::INFINITY),
        ] {
            let (mut candidates, mut hits) = release_admission_candidates();
            for hit in &mut hits {
                hit.lexical_score = lexical_score;
            }
            let mut degraded = Vec::new();
            let omitted = filter_context_pack_candidates_by_query_relative_elbow(
                "what should I know before releasing this project?",
                &hits,
                &BTreeSet::new(),
                &mut candidates.memories,
                &mut candidates.rules,
                &mut candidates.evidence,
                None,
                &mut degraded,
            );
            assert_eq!(omitted.len(), 3, "lexical evidence: {lexical_score:?}");
            assert_eq!(candidates.memories.len(), 1);
            assert_eq!(candidates.rules.len(), 1);
            assert_eq!(candidates.evidence.len(), 1);
        }
    }

    #[test]
    fn query_relative_subject_exemption_rejects_scaffolding_and_substring_only_matches() {
        for query in ["what should I know before this project?", "lease", "car"] {
            let (mut candidates, hits) = release_admission_candidates();
            let omitted = filter_context_pack_candidates_by_query_relative_elbow(
                query,
                &hits,
                &BTreeSet::new(),
                &mut candidates.memories,
                &mut candidates.rules,
                &mut candidates.evidence,
                None,
                &mut Vec::new(),
            );
            assert_eq!(omitted.len(), 3, "query: {query}");
            assert_eq!(candidates.memories.len(), 1);
            assert_eq!(candidates.rules.len(), 1);
            assert_eq!(candidates.evidence.len(), 1);
        }
    }

    #[test]
    fn explicit_relevance_floor_remains_authoritative_for_lexical_subject_matches() {
        for floor in [0.0, 0.3] {
            let (mut candidates, hits) = release_admission_candidates();
            let mut degraded = Vec::new();
            let automatic = filter_context_pack_candidates_by_query_relative_elbow(
                "what should I know before releasing this project?",
                &hits,
                &BTreeSet::new(),
                &mut candidates.memories,
                &mut candidates.rules,
                &mut candidates.evidence,
                Some(floor),
                &mut degraded,
            );
            assert!(automatic.is_empty());
            assert!(degraded.is_empty());
            let explicit = filter_context_pack_candidates_by_relevance_floor(
                &mut candidates.memories,
                &mut candidates.rules,
                &mut candidates.evidence,
                Some(floor),
                &mut degraded,
            )
            .expect("valid caller floor");
            let retained = if floor == 0.0 { 4 } else { 1 };
            assert_eq!(candidates.memories.len(), retained);
            assert_eq!(candidates.rules.len(), retained);
            assert_eq!(candidates.evidence.len(), retained);
            assert_eq!(explicit.len(), 4 - retained);
        }
    }

    #[test]
    fn default_query_relative_admission_filters_all_native_kinds_before_pagination() {
        let scores = [
            0.3968, 0.3968, 0.1936, 0.1906, 0.1877, 0.1848, 0.1821, 0.1794, 0.1768, 0.1743,
        ];
        let mut candidates = elbow_candidate_set(&scores);
        let hits = retrieval_hits(&candidates);
        let retained_memories = candidates.memories[..2]
            .iter()
            .map(|candidate| candidate.memory_id)
            .collect::<Vec<_>>();
        let mut degraded = Vec::new();
        let omitted = filter_context_pack_candidates_by_query_relative_elbow(
            "release",
            &hits,
            &BTreeSet::new(),
            &mut candidates.memories,
            &mut candidates.rules,
            &mut candidates.evidence,
            None,
            &mut degraded,
        );
        assert_eq!(omitted.len(), 8);
        assert!(omitted.iter().all(|item| {
            item.reason == PackOmissionReason::BelowRelevanceFloor
                && item.rejected_at == PackRejectionStage::CandidateFilter
        }));
        assert_eq!(
            candidates
                .memories
                .iter()
                .map(|candidate| candidate.memory_id)
                .collect::<Vec<_>>(),
            retained_memories,
        );
        assert_eq!(candidates.rules.len(), 2);
        assert_eq!(candidates.evidence.len(), 2);
        assert_eq!(candidates.rules[0].rule_id, "rule_0");
        assert_eq!(candidates.evidence[1].item.evidence_id, "ev_1");
        assert!(degraded.iter().any(|entry| {
            entry.code == "context_filtered_results"
                && entry.message.contains("heuristic_uncalibrated")
                && entry.message.contains("lexical=0.3967")
                && entry
                    .message
                    .contains("8 memory, 8 procedural rule, and 8 imported evidence")
                && entry
                    .repair
                    .as_deref()
                    .is_some_and(|repair| repair.contains("--relevance-floor 0"))
        }));

        let page = apply_pagination_with_rules(
            &mut candidates.memories,
            &mut candidates.rules,
            &mut candidates.evidence,
            &Some(ContextPagination {
                offset: 2,
                limit: 4,
                query_hash: "adaptive-relevance".to_owned(),
            }),
            Some(6),
            None,
            &mut degraded,
        );
        assert_eq!(page.total, 6, "excluded tails cannot occupy result offsets");
        assert_eq!(page.page_size, 4);
        assert!(!page.has_more);
    }

    #[test]
    fn query_relative_admission_respects_every_explicit_floor_including_zero() {
        for floor in [0.0, 0.5, 1.0] {
            let mut candidates = elbow_candidate_set(&[0.9, 0.8, 0.1]);
            let hits = retrieval_hits(&candidates);
            let mut degraded = Vec::new();
            let omitted = filter_context_pack_candidates_by_query_relative_elbow(
                "release",
                &hits,
                &BTreeSet::new(),
                &mut candidates.memories,
                &mut candidates.rules,
                &mut candidates.evidence,
                Some(floor),
                &mut degraded,
            );
            assert!(omitted.is_empty());
            assert!(degraded.is_empty());
            assert_eq!(candidates.memories.len(), 3);
            assert_eq!(candidates.rules.len(), 3);
            assert_eq!(candidates.evidence.len(), 3);
        }
    }

    #[test]
    fn query_relative_admission_never_compares_distinct_score_sources() {
        let mut candidates = elbow_candidate_set(&[0.9, 0.85, 0.1, 0.2, 0.19, 0.18]);
        candidates.rules.clear();
        candidates.evidence.clear();
        let mut hits = retrieval_hits(&candidates);
        for hit in &mut hits[3..] {
            hit.source = crate::core::search::ScoreSource::SemanticFast;
        }
        let mut degraded = Vec::new();
        let omitted = filter_context_pack_candidates_by_query_relative_elbow(
            "release",
            &hits,
            &BTreeSet::new(),
            &mut candidates.memories,
            &mut candidates.rules,
            &mut candidates.evidence,
            None,
            &mut degraded,
        );
        assert_eq!(omitted.len(), 1);
        assert_eq!(candidates.memories.len(), 5);
        assert!(candidates.memories.iter().any(|candidate| {
            candidate.memory_id == MemoryId::from_uuid(uuid::Uuid::from_u128(6))
        }));
        assert!(degraded[0].message.contains("lexical=0.8501"));
        assert!(!degraded[0].message.contains("semantic_fast="));
    }

    #[test]
    fn mixed_hybrid_two_arm_and_semantic_only_regimes_are_fitted_separately() {
        // Positive arm: 2 two-arm (lexical + semantic) hits (~0.3967) and 2
        // single-arm semantic hits (~0.195, ~0.192). The 2:1 RRF arm-count step
        // must not manufacture a false elbow that discards the semantic-only hits.
        let mut candidates = elbow_candidate_set(&[0.3967, 0.3967, 0.1951, 0.1920]);
        candidates.rules.clear();
        candidates.evidence.clear();
        let mut hits = retrieval_hits(&candidates);
        for (index, hit) in hits.iter_mut().enumerate() {
            hit.source = crate::core::search::ScoreSource::Hybrid;
            hit.fast_score = Some(0.35);
            hit.lexical_score = (index < 2).then_some(2.0);
        }
        let mut degraded = Vec::new();
        let omitted = filter_context_pack_candidates_by_query_relative_elbow(
            "clean up generated files and reset the repo state",
            &hits,
            &BTreeSet::new(),
            &mut candidates.memories,
            &mut candidates.rules,
            &mut candidates.evidence,
            None,
            &mut degraded,
        );
        assert!(omitted.is_empty());
        assert!(degraded.is_empty());
        assert_eq!(candidates.memories.len(), 4);

        // Negative twin arm: low-cosine semantic distractors (fast_score 0.1555,
        // below 0.25.max(0.60 * best)) are NOT exempted and are omitted by the
        // `hybrid` elbow while the strong semantic hits (fast_score >= 0.28) survive.
        let mut candidates_with_tail =
            elbow_candidate_set(&[0.3967, 0.3967, 0.1951, 0.1920, 0.1877, 0.1848]);
        candidates_with_tail.rules.clear();
        candidates_with_tail.evidence.clear();
        let mut hits_with_tail = retrieval_hits(&candidates_with_tail);
        let fast_scores = [0.4521, 0.4320, 0.3369, 0.2805, 0.1555, 0.1200];
        for (index, hit) in hits_with_tail.iter_mut().enumerate() {
            hit.source = crate::core::search::ScoreSource::Hybrid;
            hit.fast_score = Some(fast_scores[index]);
            hit.lexical_score = (index < 2).then_some(2.0);
        }
        let mut degraded_tail = Vec::new();
        let omitted_tail = filter_context_pack_candidates_by_query_relative_elbow(
            "clean up generated files and reset the repo state",
            &hits_with_tail,
            &BTreeSet::new(),
            &mut candidates_with_tail.memories,
            &mut candidates_with_tail.rules,
            &mut candidates_with_tail.evidence,
            None,
            &mut degraded_tail,
        );
        assert_eq!(omitted_tail.len(), 2);
        assert_eq!(candidates_with_tail.memories.len(), 4);
        assert!(degraded_tail[0].message.contains("hybrid="));
    }

    #[test]
    fn protected_candidates_do_not_create_an_elbow_in_unrelated_action_scores() {
        for protection in [
            "required",
            "warning",
            "nonlocal",
            "calibrated",
            "not_retrieved",
        ] {
            let mut candidates = elbow_candidate_set(&[0.99, 0.2, 0.19, 0.18]);
            candidates.rules.clear();
            candidates.evidence.clear();
            let mut hits = retrieval_hits(&candidates);
            let mut required = BTreeSet::new();
            match protection {
                "required" => {
                    required.insert(candidates.memories[0].memory_id);
                }
                "warning" => candidates.memories[0].section = PackSection::Failures,
                "nonlocal" => {
                    candidates.memories[0].origin = Some(crate::pack::PackItemOrigin {
                        lane: crate::pack::PackItemOrigin::GLOBAL_LANE.to_owned(),
                        workspace_id: "global-fixture".to_owned(),
                    });
                }
                "calibrated" => hits[0].metadata = Some(serde_json::json!({"calibrated": true})),
                "not_retrieved" => {
                    hits.remove(0);
                }
                _ => unreachable!(),
            }
            let mut degraded = Vec::new();
            let omitted = filter_context_pack_candidates_by_query_relative_elbow(
                "release",
                &hits,
                &required,
                &mut candidates.memories,
                &mut candidates.rules,
                &mut candidates.evidence,
                None,
                &mut degraded,
            );
            assert!(omitted.is_empty(), "{protection}");
            assert!(degraded.is_empty(), "{protection}");
            assert_eq!(candidates.memories.len(), 4, "{protection}");
        }
    }

    #[test]
    fn query_relative_admission_preserves_required_native_and_memory_candidates() {
        let mut candidates = elbow_candidate_set(&[0.9, 0.8, 0.1, 0.05, 0.04]);
        let required = BTreeSet::from([candidates.memories[2].memory_id]);
        candidates.memories[3].origin = Some(crate::pack::PackItemOrigin {
            lane: crate::pack::PackItemOrigin::CROSS_SHARD_LANE.to_owned(),
            workspace_id: "peer-workspace".to_owned(),
        });
        candidates.rules[2].section = PackSection::Failures;
        candidates.evidence[2].incident_card = true;
        let mut hits = retrieval_hits(&candidates);
        for hit in &mut hits {
            if hit.doc_id == "rule_3" || hit.doc_id == "ev_3" {
                hit.metadata = Some(serde_json::json!({"calibrated": true}));
            }
        }
        let mut degraded = Vec::new();
        let omitted = filter_context_pack_candidates_by_query_relative_elbow(
            "release",
            &hits,
            &required,
            &mut candidates.memories,
            &mut candidates.rules,
            &mut candidates.evidence,
            None,
            &mut degraded,
        );
        assert_eq!(omitted.len(), 1);
        assert_eq!(
            omitted[0].memory_id,
            MemoryId::from_uuid(uuid::Uuid::from_u128(5))
        );
        assert_eq!(candidates.memories.len(), 4);
        assert_eq!(candidates.rules.len(), 4);
        assert_eq!(candidates.evidence.len(), 4);
        assert_eq!(candidates.rules[2].section, PackSection::Failures);
        assert!(candidates.evidence[2].incident_card);
        assert_eq!(candidates.evidence[3].item.evidence_id, "ev_3");
    }

    #[test]
    fn caller_floor_filters_native_fan_in_before_pagination_and_append() {
        let mut candidates = candidate_set(&[0.3, 0.5, 0.8]);
        let mut degraded = Vec::new();
        let omitted = filter_context_pack_candidates_by_relevance_floor(
            &mut candidates.memories,
            &mut candidates.rules,
            &mut candidates.evidence,
            Some(0.5),
            &mut degraded,
        )
        .expect("valid floor");
        assert_eq!(omitted.len(), 1);
        assert_eq!(omitted[0].reason, PackOmissionReason::BelowRelevanceFloor);
        assert_eq!(omitted[0].rejected_at, PackRejectionStage::CandidateFilter);
        assert_eq!(candidates.memories.len(), 2);
        assert_eq!(candidates.rules.len(), 2);
        assert_eq!(candidates.evidence.len(), 2);
        assert_eq!(candidates.memories[0].relevance.into_inner(), 0.5);
        assert_eq!(candidates.rules[0].relevance.into_inner(), 0.5);
        assert_eq!(candidates.evidence[0].item.relevance.into_inner(), 0.5);
        assert!(
            candidates.evidence[0].incident_card,
            "the floor must admit an incident card exactly at the boundary",
        );
        assert!(degraded.iter().any(|entry| {
            entry.code == "context_filtered_results"
                && entry.message.contains("caller relevance floor 0.5000")
                && entry
                    .message
                    .contains("1 memory, 1 procedural rule, and 1 imported evidence")
        }));

        let page = apply_pagination_with_rules(
            &mut candidates.memories,
            &mut candidates.rules,
            &mut candidates.evidence,
            &Some(ContextPagination {
                offset: 2,
                limit: 4,
                query_hash: "relevance-floor".to_owned(),
            }),
            Some(6),
            None,
            &mut degraded,
        );
        assert_eq!(page.total, 6);
        assert_eq!(page.page_size, 4);
        assert!(!page.has_more);
        assert_eq!(candidates.memories.len(), 1);
        assert_eq!(candidates.rules.len(), 1);
        assert_eq!(candidates.evidence.len(), 2);

        let mut request_input = ContextRequestInput::for_query("prepare release");
        request_input.max_tokens = Some(1_000);
        request_input.max_results = Some(4);
        let request = ContextRequest::new(request_input).expect("fixture request");
        let mut draft = crate::pack::assemble_draft_with_profile_and_options(
            request.profile,
            request.query.clone(),
            request.budget,
            candidates.memories,
            crate::pack::PackAssemblyOptions {
                relevance_floor: Some(0.5),
                ..crate::pack::PackAssemblyOptions::default()
            },
        )
        .expect("ranked mixed-source page");
        append_ranked_native_pack_items(
            candidates.rules,
            candidates.evidence,
            &request,
            Some(0.5),
            &mut draft,
            &mut degraded,
        );
        assert_eq!(draft.selected_item_count(), 4);
        assert_eq!(draft.items.len(), 1);
        assert_eq!(draft.rule_items.len(), 1);
        assert_eq!(draft.evidence_items.len(), 2);
        assert_eq!(draft.used_tokens, 40);
        assert!(
            draft
                .rule_items
                .iter()
                .all(|item| item.relevance.into_inner() >= 0.5)
        );
        assert!(
            draft
                .evidence_items
                .iter()
                .all(|item| item.relevance.into_inner() >= 0.5)
        );
    }

    #[test]
    fn caller_zero_floor_and_no_override_preserve_zero_score_fan_in() {
        for relevance_floor in [None, Some(0.0)] {
            let mut candidates = candidate_set(&[0.0]);
            let mut degraded = Vec::new();
            let omitted = filter_context_pack_candidates_by_relevance_floor(
                &mut candidates.memories,
                &mut candidates.rules,
                &mut candidates.evidence,
                relevance_floor,
                &mut degraded,
            )
            .expect("zero floor is valid");
            assert!(omitted.is_empty());
            assert!(degraded.is_empty());
            assert_eq!(candidates.memories.len(), 1);
            assert_eq!(candidates.rules.len(), 1);
            assert_eq!(candidates.evidence.len(), 1);
        }
    }

    #[test]
    fn invalid_caller_floor_does_not_partially_filter_fan_in() {
        for floor in [-0.1, f32::NAN] {
            let mut candidates = candidate_set(&[0.5]);
            let mut degraded = Vec::new();
            assert!(
                filter_context_pack_candidates_by_relevance_floor(
                    &mut candidates.memories,
                    &mut candidates.rules,
                    &mut candidates.evidence,
                    Some(floor),
                    &mut degraded,
                )
                .is_err()
            );
            assert!(degraded.is_empty());
            assert_eq!(candidates.memories.len(), 1);
            assert_eq!(candidates.rules.len(), 1);
            assert_eq!(candidates.evidence.len(), 1);
        }
    }
}

fn hot_path_allowed_candidate_indices<'a, I>(
    tag_filters: &crate::models::query::TagFilters,
    candidate_tags: I,
) -> Option<(
    BTreeSet<u64>,
    crate::search::hot_path::SearchHotPathDiagnostics,
)>
where
    I: IntoIterator<Item = (u64, &'a [String])>,
{
    if tag_filters.require.is_empty() {
        return None;
    }
    let query = crate::search::tag_bitmaps::TagBitmapQuery::new(
        tag_filters.require.iter().map(String::as_str),
        tag_filters.exclude.iter().map(String::as_str),
    );
    if query.includes().is_empty() {
        return None;
    }
    let mut index = crate::search::tag_bitmaps::TagBitmapIndex::default();
    let mut has_candidates = false;
    let track_candidate_tags = !query.excludes().is_empty();
    let mut candidate_tag_set = std::collections::BTreeSet::new();
    for (idx, tags) in candidate_tags {
        has_candidates = true;
        index.insert(idx, tags.iter().map(String::as_str));
        if track_candidate_tags {
            for tag in tags {
                let normalized = crate::models::canonicalize_tag_filter(tag);
                if !normalized.is_empty() {
                    candidate_tag_set.insert(normalized);
                }
            }
        }
    }
    if !has_candidates {
        return None;
    }
    let prefilter = if track_candidate_tags {
        let mut bloom = crate::search::bloom_prefilter::CountingBloomPrefilter::with_capacity(
            candidate_tag_set.len().max(1),
        );
        for tag in &candidate_tag_set {
            bloom.insert(tag);
        }
        Some(bloom)
    } else {
        None
    };
    let result = crate::search::hot_path::filter_candidates_with_negation_prefilter(
        &index,
        &query,
        prefilter.as_ref(),
    );
    Some((
        result.candidate_ids.into_iter().collect(),
        result.diagnostics,
    ))
}

#[cfg(test)]
mod hot_path_filter_tests {
    use super::hot_path_allowed_candidate_indices;
    use crate::models::query::TagFilters;
    use std::collections::BTreeSet;

    #[test]
    fn hot_path_bitmap_and_bloom_filter_matches_tag_filter_semantics() {
        let filters = TagFilters {
            require: vec!["Rust".to_string()],
            require_any: Vec::new(),
            exclude: vec!["Archived".to_string()],
        };
        let rows: Vec<(u64, Vec<String>)> = vec![
            (0, vec!["rust".to_string(), "cli".to_string()]),
            (1, vec!["rust".to_string(), "archived".to_string()]),
            (2, vec!["docs".to_string()]),
            (3, vec!["rust".to_string(), "search".to_string()]),
        ];
        let (allowed, diagnostics) = hot_path_allowed_candidate_indices(
            &filters,
            rows.iter().map(|(idx, tags)| (*idx, tags.as_slice())),
        )
        .expect("non-empty require filters must activate hot_path bitmap index");

        assert_eq!(allowed, BTreeSet::from([0_u64, 3_u64]));
        assert_eq!(diagnostics.tags, "bitmap");
        assert_eq!(diagnostics.negation_prefilter, "counting_bloom");
        assert_eq!(diagnostics.candidate_count, 2);

        let absent_exclude_filters = TagFilters {
            require: vec!["Rust".to_string()],
            require_any: Vec::new(),
            exclude: vec!["NonExistentTag".to_string()],
        };
        let (allowed_absent, _) = hot_path_allowed_candidate_indices(
            &absent_exclude_filters,
            rows.iter().map(|(idx, tags)| (*idx, tags.as_slice())),
        )
        .expect("non-empty require filters must activate hot_path bitmap index");
        assert_eq!(allowed_absent, BTreeSet::from([0_u64, 1_u64, 3_u64]));
    }

    #[test]
    fn hot_path_filter_defers_when_require_is_empty() {
        let filters = TagFilters {
            require: Vec::new(),
            require_any: vec!["rust".to_string()],
            exclude: vec!["archived".to_string()],
        };
        let rows: Vec<(u64, Vec<String>)> = vec![(0, vec!["rust".to_string()])];
        assert!(
            hot_path_allowed_candidate_indices(
                &filters,
                rows.iter().map(|(idx, tags)| (*idx, tags.as_slice())),
            )
            .is_none(),
            "TagBitmapQuery requires non-empty includes; empty require should defer to scalar TagFilters"
        );
    }
}

#[cfg(test)]
#[path = "context_rule_admission_tests.rs"]
mod rule_admission_tests;

#[cfg(test)]
#[path = "context_candidate_pool_tests.rs"]
mod candidate_pool_tests;

#[cfg(test)]
#[path = "context_incident_card_tests.rs"]
mod incident_card_tests;

#[cfg(test)]
#[path = "context_mixed_selection_tests.rs"]
mod mixed_selection_tests;

include!("context_test_module.rs");
