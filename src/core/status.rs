//! Status command handler (EE-024).
//!
//! Gathers subsystem status data and returns a structured report that
//! the output layer renders as JSON or human-readable text.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};

use crate::config::workspace::resolve_workspace_with_expanded_explicit_path;
use crate::config::{
    EnvVar, GRAPH_FEATURE_SKYLINE_ENABLED_KEY, WorkspaceDiagnostic, WorkspaceDiagnosticSeverity,
    WorkspaceResolution, WorkspaceResolutionMode, WorkspaceResolutionRequest,
    WorkspaceResolutionSource, diagnose_workspace_resolution, parse_env_bool_flag, read_env_var,
    read_env_var_or_default, read_env_var_os, workspace_config,
};
use crate::db::{
    CreateWorkspaceInput, DatabaseConfig, DbConnection, EvidenceAdmissionCounts,
    EvidenceQuarantineReasonReport, FeedbackSourceHarmfulCount, GraphSnapshotStatus,
    GraphSnapshotType, MeshStorageStatus, PROVENANCE_CHAIN_HASH_VERSION,
    PROVENANCE_STATUS_UNVERIFIED, StoredAuditEntry, StoredCurationCandidate,
    StoredCurationTtlPolicy, StoredMemory, StoredMemoryLink, WalStatus, audit_actions,
    default_curation_ttl_policy_id_for_review_state,
    read_pool::{
        CheckpointBlocker, PoolConfig, PoolStats, READ_POOL_ACQUIRE_TIMEOUT_CODE,
        READ_POOL_UNDERSIZED_CODE, READ_POOL_UNDERSIZED_P99_THRESHOLD,
        READ_POOL_UNDERSIZED_SAMPLE_FLOOR, SnapshotPinReleaseState,
        process_read_pool_stats_for_database, registered_process_read_pool,
    },
    shard::{
        ShardFanoutPosture, ShardFanoutResolverInput, ShardFanoutStatusReport,
        resolve_shard_fanout_status, shard_fanout_enabled_from_env_value,
    },
};
use crate::models::degradation::GRAPH_SKYLINE_DEGENERATE_COMMUNITIES_CODE;
use crate::models::posture::{
    OperationPostureReport, SubsystemPostureReport, SubsystemPostureStatus, WorkspacePostureReport,
};
use crate::models::{CapabilityStatus, MemoryId, SingleFlightPostureReport, TrustClass};
use crate::obs::flight_recorder::{FlightRecorderPosture, classify_flight_recorder_posture};
use crate::policy::{MEMORY_DECAY_SOURCE, MemoryDecayThresholds, evaluate_memory_decay};
use crate::search::lexical_ram_tier::{
    LEXICAL_HUGEPAGES_UNAVAILABLE_CODE, LEXICAL_RAM_TIER_HEAP_WARMLOAD_CODE,
    LEXICAL_RAM_TIER_HUGEPAGES_ENV, LEXICAL_RAM_TIER_PIN_RAM_ENV,
    LEXICAL_RAM_UNAVAILABLE_ON_MACOS_CODE, LexicalRamTierConfig, LexicalRamTierResult,
    pin_lexical_index_files, trace_lexical_ram_tier,
};

use super::agent_detect::AgentInventoryReport;
use super::budget_delta_recommender::{
    HostCalibrationPostureReport, gather_host_calibration_posture,
};
use super::curate::stable_workspace_id;
use super::derived_asset_freshness::{
    DerivedAssetFreshnessInput, DerivedAssetFreshnessReport, FreshnessDependency,
    plan_derived_asset_freshness,
};
use super::index::{
    DEFAULT_INDEX_SUBDIR, IndexHealth, IndexStatusError, IndexStatusOptions, IndexStatusReport,
    SemanticReadiness, SemanticReadinessDegradation, get_index_status,
    get_index_status_in_current_snapshot, prepare_index_status_embedder_for_workspace,
};
use super::outcome::{DEFAULT_HARMFUL_BURST_WINDOW_SECONDS, DEFAULT_HARMFUL_PER_SOURCE_PER_HOUR};
use super::source_run::SourceRunKind;
use super::swarm_brief::{
    RchWorkerPressureReport, SourceRunSwarmBriefRunner, SwarmBriefCommandRunner,
    parse_rch_worker_pressure_report,
};
use super::tailscale_probe::{
    SystemTailscaleCliProbeRunner, SystemTailscaleSocketProbeRunner,
    TAILSCALE_BINARY_INAUTHENTIC_CODE, TAILSCALE_DAEMON_UNREACHABLE_CODE,
    TAILSCALE_NOT_AUTHENTICATED_CODE, TAILSCALE_NOT_INSTALLED_CODE, TAILSCALE_PROBE_TIMEOUT_CODE,
    TAILSCALE_PROBE_UNAVAILABLE_CODE, TAILSCALE_SHIELDS_UP_CODE, TailscaleCliProbeConfig,
    TailscaleLocalReport, TailscalePlatform, TailscaleSocketProbeConfig,
    probe_tailscale_local_with_runners, tailscale_probe_timeout_ms_from_env_value,
};
use super::verify::{VerificationPostureReport, gather_verification_posture_with_connection};
use super::verify_ledger::{RchVerifyLedgerStatusReport, summarize_rch_verify_ledger_status};
use super::{build_info, runtime_status};

const GRAPH_SNAPSHOT_ASSET_NAME: &str = "graph_snapshot_artifact";
const GRAPH_SNAPSHOT_ASSET_KIND: &str = "persisted_snapshot";
const SEARCH_INDEX_ASSET_NAME: &str = "search_index";
const SEARCH_INDEX_ASSET_KIND: &str = "persisted_index";
const SEARCH_INDEX_PATH: &str = ".ee/index";
const PACK_L2_CACHE_ASSET_NAME: &str = "pack_l2_cache";
const PACK_L2_CACHE_ASSET_KIND: &str = "ephemeral_cache";
const PACK_L2_CACHE_PATH: &str = "cache.pack_l2";
const GRAPH_SNAPSHOT_PATH: &str = ".ee/graph";
const GRAPH_SNAPSHOT_REFRESH_COMMAND: &str = "ee graph centrality-refresh --workspace .";
const SEARCH_INDEX_REBUILD_COMMAND: &str = "ee index rebuild --workspace .";
const SEARCH_INDEX_STATUS_COMMAND: &str = "ee index status --workspace . --json";
const PACK_L2_CACHE_REPAIR_COMMAND: &str = "ee pack \"<task>\" --workspace . --json";
#[cfg(feature = "graph")]
const GRAPH_LIVE_COMPUTE_AVAILABLE: &str = "live_compute_available";
#[cfg(not(feature = "graph"))]
const GRAPH_LIVE_COMPUTE_UNAVAILABLE: &str = "live_compute_unavailable";
const SKYLINE_MIN_COMMUNITY_COUNT: usize = 3;
const FNX_RUNTIME_VERSION: &str = "0.1.0";
#[cfg(feature = "graph")]
const GRAPH_COMPUTE_ALGORITHMS: &[&str] = &[
    "pagerank",
    "betweenness",
    "hits",
    "louvain",
    "communities",
    "k_core",
    "articulation",
    "path",
    "explain_link",
    "centrality_refresh",
    "feature_enrichment",
    "neighborhood",
];
const PACK_BUDGET_BUCKET_SCHEMA_V1: &str = "ee.status.pack_budget_buckets.v1";
const PACK_BUDGET_BUCKET_WINDOW_HOURS: u32 = 24;
pub const FLIGHT_RECORDER_STATUS_SCHEMA_V1: &str = "ee.flight_recorder.status.v1";
const FLIGHT_RECORDER_DEFAULT_RETENTION_DAYS: u32 = 7;
const FLIGHT_RECORDER_DEFAULT_MAX_BYTES: u64 = 268_435_456;
const FLIGHT_RECORDER_DEFAULT_REDACTION_LEVEL: &str = "strict";
const DEFAULT_WAL_CHECKPOINT_BYTES_THRESHOLD: u64 = 64 * 1024 * 1024;
const RCH_WORKER_PRESSURE_TIMEOUT_MS: u64 = 500;
const RCH_WORKER_PRESSURE_COMMAND: &str = "rch status --workers --jobs --json";
pub const WAL_GROWTH_EXCEEDS_THRESHOLD_CODE: &str = "wal_growth_exceeds_threshold";
pub const WAL_GROWTH_NO_WRITER_CODE: &str = "wal_growth_no_writer";
/// A healthy index that can only serve lexical evidence
/// (bd-status-search-lexical-honesty-ejdpo).
pub const SEARCH_LEXICAL_ONLY_CODE: &str = super::index::SEARCH_LEXICAL_ONLY_CODE;
/// Posture reason emitted alongside [`SEARCH_LEXICAL_ONLY_CODE`].
pub const SEARCH_LEXICAL_ONLY_REASON: &str = "lexical_only";
/// The bundled embedding model is present but its `.verified` receipt is
/// missing or stale, so every process re-hashes it before loading (bd-h1xbv).
pub const EMBED_MODEL_RECEIPT_STALE_CODE: &str = "embed_model_receipt_stale";
pub const EMBED_MODEL_RECEIPT_STALE_MESSAGE: &str = "The bundled embedding model's `.verified` receipt is missing or stale (a chmod or chown changes file metadata), so every process re-hashes the 512 MB model before loading it. Results are unaffected; only startup cost grows.";
pub const EMBED_MODEL_RECEIPT_STALE_REPAIR: &str =
    "Run `ee model fetch embedding-default` to re-verify the model and re-mint its receipt.";
/// Repair command for [`SEARCH_LEXICAL_ONLY_CODE`] when a semantic embedder is
/// active but nothing is embedded yet: a rebuild embeds the corpus.
pub const SEARCH_LEXICAL_ONLY_REPAIR: &str = "ee index rebuild --workspace .";
/// Repair for `embed_model_unavailable` under the deterministic-hash
/// fallback. A rebuild alone re-embeds with the same hash embedder and changes
/// nothing (bd-rzfov); the model has to be fetched first. Matches doctor's
/// `embedding_posture` repair.
pub const SEARCH_LEXICAL_ONLY_HASH_FALLBACK_REPAIR: &str =
    super::index::SEMANTIC_MODEL_UNAVAILABLE_REPAIR;

/// Memory subsystem health status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryHealthStatus {
    /// Memory subsystem is healthy with active memories.
    Healthy,
    /// Memory subsystem is operational but has warnings.
    Degraded,
    /// No memories stored yet.
    Empty,
    /// Memory subsystem is unavailable.
    Unavailable,
}

impl MemoryHealthStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Degraded => "degraded",
            Self::Empty => "empty",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Memory subsystem health report (EE-309).
#[derive(Clone, Debug)]
pub struct MemoryHealthReport {
    /// Overall health status.
    pub status: MemoryHealthStatus,
    /// Total memory count (including tombstoned).
    pub total_count: u32,
    /// Active (non-tombstoned) memory count.
    pub active_count: u32,
    /// Tombstoned memory count.
    pub tombstoned_count: u32,
    /// Memories not accessed in the last 30 days.
    pub stale_count: u32,
    /// Average confidence score (0.0-1.0), None if no memories.
    pub average_confidence: Option<f32>,
    /// Share of active memories with an attested source: a provenance URI, or
    /// a `human_explicit` trust class (the person who ran `ee remember`).
    pub provenance_coverage: Option<f32>,
    /// Conservative aggregate health score (0.0-1.0), None if unavailable.
    pub health_score: Option<f32>,
    /// Component scores used to compute the conservative health score.
    pub score_components: Option<MemoryHealthScoreComponents>,
}

/// Deterministic component scores for memory health.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemoryHealthScoreComponents {
    /// Ratio of non-tombstoned memories to total memories.
    pub active_ratio: f32,
    /// Freshness score after accounting for stale active memories.
    pub freshness_score: f32,
    /// Machine-readable source for the freshness score.
    pub freshness_sourced_from: &'static str,
    /// Average confidence normalized to 0.0-1.0.
    pub confidence_score: f32,
    /// Provenance coverage normalized to 0.0-1.0.
    pub provenance_score: f32,
    /// Tombstoned-memory penalty normalized to 0.0-1.0.
    pub tombstone_penalty: f32,
}

impl MemoryHealthReport {
    /// Gather memory health without a workspace-bound store.
    #[must_use]
    pub fn gather() -> Self {
        Self {
            status: MemoryHealthStatus::Unavailable,
            total_count: 0,
            active_count: 0,
            tombstoned_count: 0,
            stale_count: 0,
            average_confidence: None,
            provenance_coverage: None,
            health_score: None,
            score_components: None,
        }
    }

    /// Recompute conservative score fields from the current metrics.
    #[must_use]
    pub fn with_conservative_score(mut self) -> Self {
        self.score_components = self.conservative_score_components();
        self.health_score = self
            .score_components
            .map(MemoryHealthScoreComponents::health_score);
        self
    }

    fn conservative_score_components(&self) -> Option<MemoryHealthScoreComponents> {
        if self.total_count == 0 {
            return None;
        }

        let active_ratio = bounded_ratio(self.active_count, self.total_count);
        let stale_ratio = if self.active_count == 0 {
            1.0
        } else {
            bounded_ratio(self.stale_count.min(self.active_count), self.active_count)
        };
        let freshness_score = 1.0 - stale_ratio;
        let confidence_score = bounded_score(self.average_confidence);
        let provenance_score = bounded_score(self.provenance_coverage);
        let tombstone_penalty = bounded_ratio(self.tombstoned_count, self.total_count);

        Some(MemoryHealthScoreComponents {
            active_ratio,
            freshness_score,
            freshness_sourced_from: "stale_ratio_legacy",
            confidence_score,
            provenance_score,
            tombstone_penalty,
        })
    }

    /// Create a healthy report for testing.
    #[cfg(test)]
    pub fn healthy_fixture() -> Self {
        Self {
            status: MemoryHealthStatus::Healthy,
            total_count: 100,
            active_count: 95,
            tombstoned_count: 5,
            stale_count: 10,
            average_confidence: Some(0.85),
            provenance_coverage: Some(0.92),
            health_score: None,
            score_components: None,
        }
        .with_conservative_score()
    }
}

impl MemoryHealthScoreComponents {
    /// Conservative aggregate score. Weak components dominate instead of
    /// averaging away missing evidence.
    #[must_use]
    pub fn health_score(self) -> f32 {
        let base_score = self
            .active_ratio
            .min(self.freshness_score)
            .min(self.confidence_score)
            .min(self.provenance_score);
        (base_score * (1.0 - self.tombstone_penalty)).clamp(0.0, 1.0)
    }
}

fn bounded_ratio(count: u32, total: u32) -> f32 {
    if total == 0 {
        return 0.0;
    }

    (count.min(total) as f32 / total as f32).clamp(0.0, 1.0)
}

fn bounded_score(score: Option<f32>) -> f32 {
    score
        .filter(|score| score.is_finite())
        .unwrap_or(0.0)
        .clamp(0.0, 1.0)
}

/// Curation review queue health status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CurationHealthStatus {
    /// The review queue has no open TTL attention items.
    Healthy,
    /// The review queue has due TTL decisions that can be handled deterministically.
    Due,
    /// Harmful/rejected candidates need human attention.
    Escalated,
    /// Queue metrics were gathered but some rows could not be evaluated.
    Degraded,
    /// The queue exists and has no candidates.
    Empty,
    /// No workspace was provided for inspection.
    NotInspected,
    /// Curation storage could not be inspected.
    Unavailable,
}

impl CurationHealthStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::Due => "due",
            Self::Escalated => "escalated",
            Self::Degraded => "degraded",
            Self::Empty => "empty",
            Self::NotInspected => "not_inspected",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Read-only health snapshot for curation TTL policies and review queue state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CurationHealthReport {
    pub status: CurationHealthStatus,
    pub total_count: u32,
    pub pending_count: u32,
    pub accepted_count: u32,
    pub snoozed_count: u32,
    pub rejected_count: u32,
    pub due_count: u32,
    pub prompt_count: u32,
    pub escalation_count: u32,
    pub blocked_count: u32,
    pub policy_count: u32,
    pub auto_promote_enabled_count: u32,
    pub oldest_pending_age_days: Option<i64>,
    pub mean_review_latency_days: Option<i64>,
    pub next_scheduled_at: Option<String>,
}

impl CurationHealthReport {
    #[must_use]
    pub const fn not_inspected() -> Self {
        Self {
            status: CurationHealthStatus::NotInspected,
            total_count: 0,
            pending_count: 0,
            accepted_count: 0,
            snoozed_count: 0,
            rejected_count: 0,
            due_count: 0,
            prompt_count: 0,
            escalation_count: 0,
            blocked_count: 0,
            policy_count: 0,
            auto_promote_enabled_count: 0,
            oldest_pending_age_days: None,
            mean_review_latency_days: None,
            next_scheduled_at: None,
        }
    }

    #[must_use]
    pub const fn unavailable() -> Self {
        Self {
            status: CurationHealthStatus::Unavailable,
            total_count: 0,
            pending_count: 0,
            accepted_count: 0,
            snoozed_count: 0,
            rejected_count: 0,
            due_count: 0,
            prompt_count: 0,
            escalation_count: 0,
            blocked_count: 0,
            policy_count: 0,
            auto_promote_enabled_count: 0,
            oldest_pending_age_days: None,
            mean_review_latency_days: None,
            next_scheduled_at: None,
        }
    }
}

/// Derived asset freshness classification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DerivedAssetStatus {
    /// The derived asset was inspected and is current with its source.
    Current,
    /// The source has advanced beyond the derived asset's high watermark.
    Stale,
    /// The asset surface exists, but no artifact has been built yet.
    Empty,
    /// The derived asset is expected but no usable files were found.
    Missing,
    /// The derived asset exists but is not usable.
    Corrupt,
    /// The asset was not inspected because no workspace was supplied.
    NotInspected,
    /// The asset cannot be inspected in the current build or state.
    Unavailable,
    /// The asset is planned but no persistent surface exists yet.
    Unimplemented,
}

impl DerivedAssetStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Stale => "stale",
            Self::Empty => "empty",
            Self::Missing => "missing",
            Self::Corrupt => "corrupt",
            Self::NotInspected => "not_inspected",
            Self::Unavailable => "unavailable",
            Self::Unimplemented => "unimplemented",
        }
    }
}

/// Read-only freshness report for a rebuildable derived asset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DerivedAssetReport {
    pub name: &'static str,
    pub kind: &'static str,
    pub status: DerivedAssetStatus,
    pub freshness: DerivedAssetFreshnessReport,
    pub source_high_watermark: Option<u64>,
    pub asset_high_watermark: Option<u64>,
    pub high_watermark_lag: Option<u64>,
    pub path: &'static str,
    pub last_built_at: Option<String>,
    pub memory_graph: Option<GraphSnapshotMemoryGraphReport>,
    pub repair: Option<&'static str>,
}

struct DerivedAssetReportParts {
    name: &'static str,
    kind: &'static str,
    status: DerivedAssetStatus,
    source_high_watermark: Option<u64>,
    asset_high_watermark: Option<u64>,
    path: &'static str,
    last_built_at: Option<String>,
    memory_graph: Option<GraphSnapshotMemoryGraphReport>,
    repair: Option<&'static str>,
    source_dependencies: Vec<FreshnessDependency>,
    config_dependencies: Vec<FreshnessDependency>,
    feature_dependencies: Vec<FreshnessDependency>,
    input_manifest_hash: Option<String>,
}

impl DerivedAssetReport {
    #[must_use]
    pub fn not_inspected(name: &'static str, path: &'static str) -> Self {
        Self::not_inspected_with_kind(
            name,
            SEARCH_INDEX_ASSET_KIND,
            path,
            Some("Run `ee status --workspace . --json` to inspect this asset."),
        )
    }

    #[must_use]
    fn not_inspected_with_kind(
        name: &'static str,
        kind: &'static str,
        path: &'static str,
        repair: Option<&'static str>,
    ) -> Self {
        Self::from_parts(DerivedAssetReportParts {
            name,
            kind,
            status: DerivedAssetStatus::NotInspected,
            source_high_watermark: None,
            asset_high_watermark: None,
            path,
            last_built_at: None,
            memory_graph: None,
            repair,
            source_dependencies: vec![FreshnessDependency::new("source", "workspace", "none")],
            config_dependencies: vec![FreshnessDependency::new("config", "path", path)],
            feature_dependencies: Vec::new(),
            input_manifest_hash: None,
        })
    }

    #[must_use]
    pub fn unimplemented(name: &'static str, path: &'static str) -> Self {
        Self::from_parts(DerivedAssetReportParts {
            name,
            kind: GRAPH_SNAPSHOT_ASSET_KIND,
            status: DerivedAssetStatus::Unimplemented,
            source_high_watermark: None,
            asset_high_watermark: None,
            path,
            last_built_at: None,
            memory_graph: None,
            repair: Some("Implement the persistent derived asset before reporting a watermark."),
            source_dependencies: vec![FreshnessDependency::new("source", "planned_asset", name)],
            config_dependencies: vec![FreshnessDependency::new("config", "path", path)],
            feature_dependencies: graph_snapshot_feature_dependencies(),
            input_manifest_hash: None,
        })
    }

    #[must_use]
    pub fn unavailable(name: &'static str, path: &'static str) -> Self {
        Self::unavailable_with_kind(
            name,
            SEARCH_INDEX_ASSET_KIND,
            path,
            Some("Run `ee doctor --json` to inspect storage and filesystem access."),
        )
    }

    fn from_index_status_error(error: &IndexStatusError) -> Self {
        if matches!(error, IndexStatusError::GenerationInspectionUnavailable(_)) {
            // An unmeasured generation has no known watermark or rebuild
            // requirement. A later passive probe can establish its health.
            Self::unavailable_with_kind(
                SEARCH_INDEX_ASSET_NAME,
                SEARCH_INDEX_ASSET_KIND,
                SEARCH_INDEX_PATH,
                Some(SEARCH_INDEX_STATUS_COMMAND),
            )
        } else {
            Self::unavailable(SEARCH_INDEX_ASSET_NAME, SEARCH_INDEX_PATH)
        }
    }

    #[must_use]
    fn unavailable_with_kind(
        name: &'static str,
        kind: &'static str,
        path: &'static str,
        repair: Option<&'static str>,
    ) -> Self {
        Self::from_parts(DerivedAssetReportParts {
            name,
            kind,
            status: DerivedAssetStatus::Unavailable,
            source_high_watermark: None,
            asset_high_watermark: None,
            path,
            last_built_at: None,
            memory_graph: None,
            repair,
            source_dependencies: vec![FreshnessDependency::new(
                "source",
                "workspace",
                "unavailable",
            )],
            config_dependencies: vec![FreshnessDependency::new("config", "path", path)],
            feature_dependencies: Vec::new(),
            input_manifest_hash: None,
        })
    }

    #[must_use]
    pub fn from_index_status(report: &super::index::IndexStatusReport) -> Self {
        let status = match report.health {
            IndexHealth::Ready => DerivedAssetStatus::Current,
            IndexHealth::Stale => DerivedAssetStatus::Stale,
            IndexHealth::Missing => DerivedAssetStatus::Missing,
            IndexHealth::Corrupt => DerivedAssetStatus::Corrupt,
        };

        Self::from_parts(DerivedAssetReportParts {
            name: SEARCH_INDEX_ASSET_NAME,
            kind: SEARCH_INDEX_ASSET_KIND,
            status,
            source_high_watermark: report.db_generation,
            asset_high_watermark: report.index_generation,
            path: SEARCH_INDEX_PATH,
            last_built_at: report.last_rebuild_at.clone(),
            memory_graph: None,
            repair: report.repair_hint.or_else(|| match report.health {
                IndexHealth::Ready => None,
                IndexHealth::Stale | IndexHealth::Missing | IndexHealth::Corrupt => {
                    Some(SEARCH_INDEX_REBUILD_COMMAND)
                }
            }),
            source_dependencies: vec![
                FreshnessDependency::new(
                    "source",
                    "database_path",
                    report.database_path.display().to_string(),
                ),
                FreshnessDependency::new(
                    "source",
                    "db_generation",
                    optional_u64_dependency(report.db_generation),
                ),
                FreshnessDependency::new(
                    "source",
                    "db_memory_count",
                    report.db_memory_count.to_string(),
                ),
                FreshnessDependency::new(
                    "source",
                    "db_session_count",
                    report.db_session_count.to_string(),
                ),
            ],
            config_dependencies: vec![
                FreshnessDependency::new(
                    "config",
                    "storage.index_dir",
                    report.index_dir.display().to_string(),
                ),
                FreshnessDependency::new("config", "path", SEARCH_INDEX_PATH),
            ],
            feature_dependencies: search_index_feature_dependencies(),
            input_manifest_hash: None,
        })
    }

    #[must_use]
    pub fn from_graph_snapshot_artifact(report: &GraphSnapshotArtifactReport) -> Self {
        let source_high_watermark = match report.status {
            DerivedAssetStatus::NotInspected
            | DerivedAssetStatus::Unavailable
            | DerivedAssetStatus::Unimplemented => None,
            DerivedAssetStatus::Current
            | DerivedAssetStatus::Stale
            | DerivedAssetStatus::Empty
            | DerivedAssetStatus::Missing
            | DerivedAssetStatus::Corrupt => Some(report.memory_graph.generation),
        };

        Self::from_parts(DerivedAssetReportParts {
            name: GRAPH_SNAPSHOT_ASSET_NAME,
            kind: GRAPH_SNAPSHOT_ASSET_KIND,
            status: report.status,
            source_high_watermark,
            asset_high_watermark: report.snapshot_generation,
            path: GRAPH_SNAPSHOT_PATH,
            last_built_at: report.last_built_at.clone(),
            memory_graph: Some(report.memory_graph.clone()),
            repair: Some(GRAPH_SNAPSHOT_REFRESH_COMMAND),
            source_dependencies: vec![
                FreshnessDependency::new(
                    "source",
                    "memory_graph_generation",
                    report.memory_graph.generation.to_string(),
                ),
                FreshnessDependency::new(
                    "source",
                    "memory_graph_node_count",
                    report.memory_graph.node_count.to_string(),
                ),
                FreshnessDependency::new(
                    "source",
                    "memory_graph_edge_count",
                    report.memory_graph.edge_count.to_string(),
                ),
            ],
            config_dependencies: vec![
                FreshnessDependency::new("config", "graph.snapshot.path", GRAPH_SNAPSHOT_PATH),
                FreshnessDependency::new("config", "graph.type", "memory_links"),
            ],
            feature_dependencies: graph_snapshot_feature_dependencies(),
            input_manifest_hash: None,
        })
    }

    #[must_use]
    fn from_pack_l2_cache_status(workspace_path: &Path) -> Self {
        let config = workspace_config(workspace_path);
        let pack_l2 = config.as_ref().map(|config| &config.cache.pack_l2);
        let disabled_by_env = read_env_bool(EnvVar::L2PackCacheDisable).unwrap_or(false);
        let enabled_by_config = pack_l2.and_then(|config| config.enabled).unwrap_or(true);
        let root = read_env_var(EnvVar::L2PackCacheDir)
            .or_else(|| {
                pack_l2
                    .and_then(|config| config.directory.as_ref())
                    .map(|path| path.display().to_string())
            })
            .unwrap_or_else(|| "default".to_owned());
        let max_bytes = read_env_var(EnvVar::L2PackCacheBytes)
            .or_else(|| {
                pack_l2
                    .and_then(|config| config.max_bytes)
                    .map(|value| value.to_string())
            })
            .unwrap_or_else(|| crate::cache::pack_l2::DEFAULT_MAX_BYTES.to_string());
        let max_age_days = pack_l2
            .and_then(|config| config.max_age_days)
            .map_or_else(|| "30".to_owned(), |value| value.to_string());

        if disabled_by_env || !enabled_by_config {
            return Self::from_parts(DerivedAssetReportParts {
                name: PACK_L2_CACHE_ASSET_NAME,
                kind: PACK_L2_CACHE_ASSET_KIND,
                status: DerivedAssetStatus::Unavailable,
                source_high_watermark: None,
                asset_high_watermark: None,
                path: PACK_L2_CACHE_PATH,
                last_built_at: None,
                memory_graph: None,
                repair: Some("Enable [cache.pack_l2] or unset EE_L2_PACK_CACHE_DISABLE."),
                source_dependencies: pack_l2_source_dependencies(workspace_path),
                config_dependencies: pack_l2_config_dependencies(
                    disabled_by_env,
                    enabled_by_config,
                    root,
                    max_bytes,
                    max_age_days,
                ),
                feature_dependencies: pack_l2_feature_dependencies(),
                input_manifest_hash: None,
            });
        }

        Self::from_parts(DerivedAssetReportParts {
            name: PACK_L2_CACHE_ASSET_NAME,
            kind: PACK_L2_CACHE_ASSET_KIND,
            status: DerivedAssetStatus::Current,
            source_high_watermark: None,
            asset_high_watermark: None,
            path: PACK_L2_CACHE_PATH,
            last_built_at: None,
            memory_graph: None,
            repair: Some(PACK_L2_CACHE_REPAIR_COMMAND),
            source_dependencies: pack_l2_source_dependencies(workspace_path),
            config_dependencies: pack_l2_config_dependencies(
                disabled_by_env,
                enabled_by_config,
                root,
                max_bytes,
                max_age_days,
            ),
            feature_dependencies: pack_l2_feature_dependencies(),
            input_manifest_hash: None,
        })
    }

    fn from_parts(parts: DerivedAssetReportParts) -> Self {
        let high_watermark_lag =
            high_watermark_lag(parts.source_high_watermark, parts.asset_high_watermark);
        let (freshness_source_high_watermark, freshness_asset_high_watermark) =
            freshness_watermarks(
                parts.status,
                parts.source_high_watermark,
                parts.asset_high_watermark,
            );
        let freshness = plan_derived_asset_freshness(DerivedAssetFreshnessInput {
            asset_id: parts.name,
            asset_kind: parts.kind,
            inspected: parts.status != DerivedAssetStatus::NotInspected,
            available: !matches!(
                parts.status,
                DerivedAssetStatus::Unavailable | DerivedAssetStatus::Unimplemented
            ),
            artifact_present: !matches!(
                parts.status,
                DerivedAssetStatus::Empty | DerivedAssetStatus::Missing
            ),
            artifact_compatible: parts.status != DerivedAssetStatus::Corrupt,
            source_high_watermark: freshness_source_high_watermark,
            asset_high_watermark: freshness_asset_high_watermark,
            source_dependencies: parts.source_dependencies,
            config_dependencies: parts.config_dependencies,
            feature_dependencies: parts.feature_dependencies,
            input_manifest_hash: parts.input_manifest_hash,
            previous_dependency_hash: None,
            repair_action: parts.repair.unwrap_or("Inspect derived asset status."),
        });

        Self {
            name: parts.name,
            kind: parts.kind,
            status: parts.status,
            freshness,
            source_high_watermark: parts.source_high_watermark,
            asset_high_watermark: parts.asset_high_watermark,
            high_watermark_lag,
            path: parts.path,
            last_built_at: parts.last_built_at,
            memory_graph: parts.memory_graph,
            repair: parts.repair,
        }
    }
}

fn freshness_watermarks(
    status: DerivedAssetStatus,
    source: Option<u64>,
    asset: Option<u64>,
) -> (Option<u64>, Option<u64>) {
    if status == DerivedAssetStatus::Current && source == Some(0) && asset.is_none() {
        return (Some(0), Some(0));
    }
    if status == DerivedAssetStatus::Stale
        && source
            .zip(asset)
            .is_none_or(|(source, asset)| source <= asset)
    {
        return (Some(1), Some(0));
    }
    (source, asset)
}

fn optional_u64_dependency(value: Option<u64>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

fn search_index_feature_dependencies() -> Vec<FreshnessDependency> {
    vec![
        FreshnessDependency::new("feature", "fts5", cfg!(feature = "fts5").to_string()),
        FreshnessDependency::new(
            "feature",
            "embed-fast",
            cfg!(feature = "embed-fast").to_string(),
        ),
        FreshnessDependency::new(
            "feature_reserved",
            "embed-quality",
            "blocked_forbidden_deps",
        ),
        FreshnessDependency::new(
            "feature",
            "lexical-bm25",
            cfg!(feature = "lexical-bm25").to_string(),
        ),
    ]
}

fn graph_snapshot_feature_dependencies() -> Vec<FreshnessDependency> {
    vec![FreshnessDependency::new(
        "feature",
        "graph",
        cfg!(feature = "graph").to_string(),
    )]
}

fn pack_l2_feature_dependencies() -> Vec<FreshnessDependency> {
    vec![FreshnessDependency::new(
        "feature",
        "pack_l2_cache",
        "compiled",
    )]
}

fn pack_l2_source_dependencies(workspace_path: &Path) -> Vec<FreshnessDependency> {
    vec![FreshnessDependency::new(
        "source",
        "workspace_id",
        crate::core::workspace::bound_workspace_id_from_path(workspace_path),
    )]
}

fn pack_l2_config_dependencies(
    disabled_by_env: bool,
    enabled_by_config: bool,
    root: String,
    max_bytes: String,
    max_age_days: String,
) -> Vec<FreshnessDependency> {
    vec![
        FreshnessDependency::new(
            "config",
            EnvVar::L2PackCacheDisable.name(),
            disabled_by_env.to_string(),
        ),
        FreshnessDependency::new(
            "config",
            "cache.pack_l2.enabled",
            enabled_by_config.to_string(),
        ),
        FreshnessDependency::new("config", "cache.pack_l2.directory", root),
        FreshnessDependency::new("config", "cache.pack_l2.max_bytes", max_bytes),
        FreshnessDependency::new("config", "cache.pack_l2.max_age_days", max_age_days),
    ]
}

fn read_env_bool(var: EnvVar) -> Option<bool> {
    read_env_var(var).and_then(|raw| parse_env_bool_flag(&raw))
}

fn high_watermark_lag(source: Option<u64>, asset: Option<u64>) -> Option<u64> {
    match (source, asset) {
        (Some(source), Some(asset)) => Some(source.saturating_sub(asset)),
        (Some(source), None) => Some(source),
        _ => None,
    }
}

/// External-probe depth for status collection.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum StatusProbeMode {
    /// Return the cheap local summary without spawning tools or touching
    /// optional external mounts/services.
    Summary,
    /// Collect the full bounded external posture.
    #[default]
    Full,
}

impl StatusProbeMode {
    const fn includes_external(self) -> bool {
        matches!(self, Self::Full)
    }
}

/// Inputs for workspace-aware status inspection.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StatusOptions {
    pub workspace_path: Option<PathBuf>,
    pub probe_mode: StatusProbeMode,
}

/// Schema emitted by `ee status --skyline`.
pub const STATUS_SKYLINE_SCHEMA_V1: &str = "ee.status.skyline.v1";

/// Summary block for the status skyline surface.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusSkylineSummaryReport {
    pub community_count: usize,
    pub highest_risk_community_id: Option<String>,
    pub load_bearing_memory_count: usize,
    pub stale_community_count: usize,
}

/// One status-skyline community row.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusSkylineCommunityReport {
    pub community_id: String,
    pub memory_count: usize,
    pub mean_trust: f32,
    pub mean_age_days: f32,
    pub onion_layer: u32,
    pub structural_health: String,
}

/// A schema-valid status skyline report.
#[derive(Clone, Debug, PartialEq)]
pub struct StatusSkylineReport {
    pub schema: &'static str,
    pub snapshot_version: u64,
    pub summary: StatusSkylineSummaryReport,
    pub skyline: Vec<StatusSkylineCommunityReport>,
    pub degraded: Vec<DegradationReport>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct GatheredStatusSkyline {
    community_count: usize,
    rows: Vec<StatusSkylineCommunityReport>,
}

impl StatusSkylineReport {
    /// Gather the currently available status skyline posture for a workspace.
    #[must_use]
    pub fn gather_for_workspace(workspace_path: Option<&Path>) -> Self {
        let skyline_feature_enabled = status_skyline_feature_enabled(workspace_path);
        let gathered_skyline = if skyline_feature_enabled == SkylineFeatureFlag::Read(true) {
            gather_status_skyline_snapshot(workspace_path)
        } else {
            None
        };
        let skyline_community_count = gathered_skyline
            .as_ref()
            .map(|skyline| skyline.community_count);
        let skyline_rows = gathered_skyline
            .map(|skyline| skyline.rows)
            .unwrap_or_default();
        let mut degraded = Vec::new();
        push_status_skyline_feature_disabled_degradation(
            &mut degraded,
            skyline_feature_enabled,
            graph_capability_unavailable_for_build(),
        );
        push_skyline_degenerate_communities_degradation(&mut degraded, skyline_community_count);

        Self {
            schema: STATUS_SKYLINE_SCHEMA_V1,
            snapshot_version: 0,
            summary: StatusSkylineSummaryReport {
                community_count: skyline_community_count.unwrap_or(0),
                highest_risk_community_id: None,
                load_bearing_memory_count: 0,
                stale_community_count: 0,
            },
            skyline: skyline_rows,
            degraded,
        }
    }
}

/// Live graph algorithm readiness, independent of any persisted snapshot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphComputeStatus {
    Available,
    Degraded,
    Unavailable,
}

impl GraphComputeStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Degraded => "degraded",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Status for live FrankenNetworkX-backed graph computation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphComputeReport {
    pub status: GraphComputeStatus,
    pub available_algorithms: &'static [&'static str],
    pub live_compute_supported: bool,
    pub fnx_runtime_version: &'static str,
    pub result_cache: GraphAlgorithmResultCacheReport,
    pub last_used_at: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphAlgorithmResultCacheReport {
    pub status: &'static str,
    pub cached_result_count: u32,
    pub observed_compute_count: u32,
    pub cache_hit_rate_basis_points: Option<u32>,
}

impl GraphAlgorithmResultCacheReport {
    #[must_use]
    pub const fn not_inspected() -> Self {
        Self {
            status: "not_inspected",
            cached_result_count: 0,
            observed_compute_count: 0,
            cache_hit_rate_basis_points: None,
        }
    }

    #[must_use]
    pub const fn unavailable() -> Self {
        Self {
            status: "unavailable",
            cached_result_count: 0,
            observed_compute_count: 0,
            cache_hit_rate_basis_points: None,
        }
    }
}

/// Current memory-link graph facts exposed with the snapshot artifact.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphSnapshotMemoryGraphReport {
    pub node_count: u32,
    pub edge_count: u32,
    pub generation: u64,
    pub matches_db_generation: bool,
    pub availability: &'static str,
}

/// Persisted graph snapshot freshness, separate from live compute readiness.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphSnapshotArtifactReport {
    pub status: DerivedAssetStatus,
    pub last_built_at: Option<String>,
    pub snapshot_path: Option<&'static str>,
    pub snapshot_generation: Option<u64>,
    pub memory_graph: GraphSnapshotMemoryGraphReport,
    pub next_refresh_via: &'static str,
}

/// Workspace selection and ambiguity diagnostics for status output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceStatusReport {
    pub source: WorkspaceResolutionSource,
    pub root: PathBuf,
    pub config_dir: PathBuf,
    pub marker_present: bool,
    pub canonical_root: PathBuf,
    pub fingerprint: String,
    pub scope_kind: String,
    pub repository_root: Option<PathBuf>,
    pub repository_fingerprint: Option<String>,
    pub subproject_path: Option<PathBuf>,
    pub diagnostics: Vec<WorkspaceDiagnosticReport>,
}

impl WorkspaceStatusReport {
    fn from_resolution(
        resolution: WorkspaceResolution,
        diagnostics: Vec<WorkspaceDiagnostic>,
    ) -> Self {
        Self {
            source: resolution.source,
            root: resolution.location.root,
            config_dir: resolution.location.config_dir,
            marker_present: resolution.marker_present,
            canonical_root: resolution.canonical_root,
            fingerprint: resolution.fingerprint,
            scope_kind: resolution.scope.kind.as_str().to_string(),
            repository_root: resolution.scope.repository_root,
            repository_fingerprint: resolution.scope.repository_fingerprint,
            subproject_path: resolution.scope.subproject_path,
            diagnostics: diagnostics
                .into_iter()
                .map(WorkspaceDiagnosticReport::from)
                .collect(),
        }
    }
}

/// A stable, renderable workspace diagnostic.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceDiagnosticReport {
    pub code: &'static str,
    pub severity: WorkspaceDiagnosticSeverity,
    pub message: String,
    pub repair: String,
    pub selected_source: Option<WorkspaceResolutionSource>,
    pub selected_root: Option<PathBuf>,
    pub conflicting_source: Option<WorkspaceResolutionSource>,
    pub conflicting_root: Option<PathBuf>,
    pub marker_roots: Vec<PathBuf>,
}

impl From<WorkspaceDiagnostic> for WorkspaceDiagnosticReport {
    fn from(diagnostic: WorkspaceDiagnostic) -> Self {
        Self {
            code: diagnostic.code,
            severity: diagnostic.severity,
            message: diagnostic.message,
            repair: diagnostic.repair,
            selected_source: diagnostic.selected_source,
            selected_root: diagnostic.selected_root,
            conflicting_source: diagnostic.conflicting_source,
            conflicting_root: diagnostic.conflicting_root,
            marker_roots: diagnostic.marker_roots,
        }
    }
}

/// Describes the readiness of each ee subsystem.
#[derive(Clone, Debug)]
pub struct CapabilityReport {
    pub runtime: CapabilityStatus,
    pub storage: CapabilityStatus,
    pub search: CapabilityStatus,
    pub mesh: CapabilityStatus,
    pub output_toon: CapabilityStatus,
    pub agent_detection: CapabilityStatus,
}

impl CapabilityReport {
    #[must_use]
    pub fn gather() -> Self {
        let workspace_path = default_workspace_path();
        Self::gather_with_workspace(workspace_path.as_deref())
    }

    #[must_use]
    pub fn gather_for_workspace(workspace_path: &Path) -> Self {
        Self::gather_with_workspace(Some(workspace_path))
    }

    #[must_use]
    pub fn gather_with_workspace(workspace_path: Option<&Path>) -> Self {
        Self::gather_with_workspace_and_connection(workspace_path, None)
    }

    #[must_use]
    fn gather_with_workspace_and_connection(
        workspace_path: Option<&Path>,
        connection: Option<&DbConnection>,
    ) -> Self {
        Self::gather_with_workspace_connection_and_index(workspace_path, connection, None)
    }

    #[must_use]
    fn gather_with_workspace_connection_and_index(
        workspace_path: Option<&Path>,
        connection: Option<&DbConnection>,
        index_status: Option<&Result<IndexStatusReport, IndexStatusError>>,
    ) -> Self {
        Self {
            runtime: probe_runtime_capability(),
            storage: probe_storage_capability_with_connection(workspace_path, connection),
            search: probe_search_capability_with_connection(
                workspace_path,
                connection,
                index_status,
            ),
            mesh: probe_mesh_capability(),
            output_toon: probe_toon_output_capability(),
            agent_detection: CapabilityStatus::Ready,
        }
    }
}

#[must_use]
pub fn default_workspace_path() -> Option<PathBuf> {
    std::env::current_dir().ok()
}

#[must_use]
pub fn probe_storage_capability(workspace_path: Option<&Path>) -> CapabilityStatus {
    probe_storage_capability_with_connection(workspace_path, None)
}

fn probe_storage_capability_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> CapabilityStatus {
    if diag_forced_capability_gap("storage") {
        return CapabilityStatus::Unimplemented;
    }

    let Some(workspace_path) = workspace_path else {
        return CapabilityStatus::Pending;
    };

    let database_path = workspace_database_path(workspace_path);
    if !database_path.exists() {
        return CapabilityStatus::Pending;
    }

    if let Some(connection) = connection {
        return match connection
            .ping()
            .and_then(|()| connection.needs_migration())
        {
            Ok(false) => CapabilityStatus::Ready,
            Ok(true) | Err(_) => CapabilityStatus::Degraded,
        };
    }

    match DbConnection::open_file_read_only(&database_path).and_then(|connection| {
        connection.ping()?;
        connection.needs_migration()
    }) {
        Ok(false) => CapabilityStatus::Ready,
        Ok(true) | Err(_) => CapabilityStatus::Degraded,
    }
}

/// Whether workspace retrieval can actually contribute semantic evidence.
///
/// [`CapabilityStatus::Ready`] for search only proves the *index* is healthy:
/// [`probe_search_capability_with_connection`] derives it from
/// [`IndexHealth::Ready`] alone. A workspace whose embedder fell back to the
/// deterministic hash backend — or whose indexed documents carry no vectors at
/// all — still has a perfectly healthy index while every single result is
/// served by the lexical fallback. Reporting that state as `search: ok` is the
/// silent under-recall this enum exists to close
/// (bd-status-search-lexical-honesty-ejdpo).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SearchSemanticPosture {
    /// A semantic embedder is active and semantic evidence can be retrieved.
    Available,
    /// The index is healthy and a semantic embedder is active, but nothing is
    /// embedded, so retrieval is lexical-only until a rebuild embeds the corpus.
    LexicalOnly,
    /// The active embedder is the deterministic-hash fallback (no semantic
    /// model). ADR 0081 D1: an honest hash fallback is usable and must not
    /// degrade the top-line; it stays visible in `degraded[]` with the repair
    /// that actually changes it (fetch the model, then rebuild).
    HashFallback,
    /// Embedding posture was not probed, is pending, or could not yet be
    /// confirmed, so semantic availability is unknown. Unknown is never
    /// reported as lexical-only:
    /// an unprobed workspace has no evidence of under-recall, and inventing
    /// a degradation from missing evidence is its own dishonesty.
    NotProbed,
}

/// Derive [`SearchSemanticPosture`] from the index-status probe.
///
/// Deliberately conservative, so `search: degraded` always means something an
/// agent can act on:
///
/// - A measured unavailable backend is the deterministic-hash fallback. No amount of
///   corpus growth or rebuilding produces semantic evidence, so this is
///   [`HashFallback`], kept distinct because its repair and its top-line weight
///   differ (ADR 0081 D1, bd-rzfov).
/// - A semantic embedder with a non-empty corpus and *zero* embedded vectors
///   also retrieves lexical-only, because there is nothing for the vector arm
///   to match against.
/// - An empty corpus under a semantic embedder is [`Available`]: there is no
///   recall to lose yet. Partial coverage is also [`Available`] — the vector
///   arm does contribute, and index lag is already reported by
///   `search_index_stale` / `search_index_large_gap` rather than being
///   double-counted here.
/// - Pending downloads, unprobed remote dimensions, and unconfirmed local
///   models remain unknown; they are not evidence of model unavailability.
///
/// [`Available`]: SearchSemanticPosture::Available
/// [`HashFallback`]: SearchSemanticPosture::HashFallback
fn search_semantic_posture_from_index_status(
    index_status: Option<&Result<IndexStatusReport, IndexStatusError>>,
) -> SearchSemanticPosture {
    match index_status {
        Some(Ok(report)) => {
            report
                .embedding
                .as_ref()
                .map_or(
                    SearchSemanticPosture::NotProbed,
                    |embedding| match embedding.semantic_readiness() {
                        SemanticReadiness::Available => SearchSemanticPosture::Available,
                        SemanticReadiness::LexicalOnly => SearchSemanticPosture::LexicalOnly,
                        SemanticReadiness::ModelUnavailable => SearchSemanticPosture::HashFallback,
                        SemanticReadiness::Pending | SemanticReadiness::Unconfirmed => {
                            SearchSemanticPosture::NotProbed
                        }
                    },
                )
        }
        Some(Err(_)) | None => SearchSemanticPosture::NotProbed,
    }
}

#[must_use]
pub fn probe_search_capability(workspace_path: Option<&Path>) -> CapabilityStatus {
    probe_search_capability_with_connection(workspace_path, None, None)
}

fn probe_search_capability_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
    index_status: Option<&Result<IndexStatusReport, IndexStatusError>>,
) -> CapabilityStatus {
    if diag_forced_capability_gap("search") {
        return CapabilityStatus::Unimplemented;
    }

    let Some(workspace_path) = workspace_path else {
        return CapabilityStatus::Pending;
    };

    match probe_storage_capability_with_connection(Some(workspace_path), connection) {
        CapabilityStatus::Ready => {}
        CapabilityStatus::Pending => return CapabilityStatus::Pending,
        CapabilityStatus::Degraded | CapabilityStatus::Unimplemented => {
            return CapabilityStatus::Degraded;
        }
    }

    let options = IndexStatusOptions {
        workspace_path: workspace_path.to_path_buf(),
        database_path: None,
        index_dir: None,
    };

    match index_status {
        Some(Ok(report)) if report.health == IndexHealth::Ready => CapabilityStatus::Ready,
        Some(Ok(_)) | Some(Err(_)) => CapabilityStatus::Degraded,
        None => match get_index_status(&options) {
            Ok(report) if report.health == IndexHealth::Ready => CapabilityStatus::Ready,
            Ok(_) | Err(_) => CapabilityStatus::Degraded,
        },
    }
}

#[must_use]
pub fn probe_toon_output_capability() -> CapabilityStatus {
    if crate::output::toon_output_available() {
        CapabilityStatus::Ready
    } else {
        CapabilityStatus::Degraded
    }
}

fn workspace_database_path(workspace_path: &Path) -> PathBuf {
    crate::core::config_surface::resolve_workspace_database_path(workspace_path, None)
        .unwrap_or_else(|_| workspace_path.join(".ee").join("ee.db"))
}

/// Whether `cass` is usable from this workspace.
///
/// bd-reality-core-convergence-1azkt.44: takes the workspace so the operator's
/// `[cass] binary` opt-in is honoured here too. Reporting "cass unavailable"
/// while `ee import cass` succeeds on the same override is the drift this
/// argument exists to prevent. `None` keeps the trusted-location-only answer
/// for callers with no addressed workspace.
#[must_use]
pub fn probe_cass_capability(workspace_path: Option<&Path>) -> CapabilityStatus {
    let config_override =
        workspace_path.and_then(crate::core::config_surface::cass_import_binary_override);
    cass_discovery_to_capability(crate::cass::discover_import_binary(
        config_override.as_deref(),
    ))
}

fn cass_discovery_to_capability(
    discovery: Result<crate::cass::DiscoveredBinary, crate::cass::CassError>,
) -> CapabilityStatus {
    match discovery {
        Ok(_) => CapabilityStatus::Ready,
        Err(crate::cass::CassError::BinaryNotFound { .. }) => CapabilityStatus::Pending,
        Err(_) => CapabilityStatus::Degraded,
    }
}

#[must_use]
pub fn probe_runtime_capability() -> CapabilityStatus {
    if diag_forced_capability_gap("runtime") {
        return CapabilityStatus::Unimplemented;
    }

    match super::build_cli_runtime() {
        Ok(_) => CapabilityStatus::Ready,
        Err(_) => CapabilityStatus::Degraded,
    }
}

#[must_use]
pub fn probe_graph_capability() -> CapabilityStatus {
    if diag_forced_capability_gap("graph") {
        return CapabilityStatus::Unimplemented;
    }

    if cfg!(feature = "graph") {
        CapabilityStatus::Ready
    } else {
        CapabilityStatus::Pending
    }
}

#[must_use]
pub fn probe_mesh_capability() -> CapabilityStatus {
    if diag_forced_capability_gap("mesh") {
        return CapabilityStatus::Unimplemented;
    }

    // Accept every documented truthy form (`true`/`1`/`yes`/`on`), not just
    // the literal "true" — `EE_MESH_ENABLED=1` must not silently read as off.
    mesh_capability_from_flag(read_env_bool(EnvVar::MeshEnabled))
}

/// Pure decision half of [`probe_mesh_capability`], split out because env
/// mutation is untestable under `forbid(unsafe_code)`.
///
/// Enabled mesh is `Ready`: Unix EE-to-EE uses `TcpMeshForegroundSyncTransport`.
/// Disabled/absent stays `Pending` so default local-first binaries do not
/// advertise a required mesh capability. `Unimplemented` is reserved for the
/// diagnostic force-gap path, not for a working transport.
const fn mesh_capability_from_flag(enabled: Option<bool>) -> CapabilityStatus {
    if matches!(enabled, Some(true)) {
        CapabilityStatus::Ready
    } else {
        CapabilityStatus::Pending
    }
}

#[must_use]
pub fn diag_forced_capability_gap(capability: &str) -> bool {
    let Some(raw) = read_env_var(EnvVar::DiagForceCapabilityGap) else {
        return false;
    };

    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .any(|part| part.eq_ignore_ascii_case(capability) || part.eq_ignore_ascii_case("all"))
}

/// Runtime engine details.
#[derive(Clone, Debug)]
pub struct RuntimeReport {
    pub engine: &'static str,
    pub profile: &'static str,
    pub worker_threads: usize,
    pub async_boundary: &'static str,
}

impl RuntimeReport {
    #[must_use]
    pub fn gather() -> Self {
        let status = runtime_status();
        Self {
            engine: status.engine,
            profile: status.profile.as_str(),
            worker_threads: status.worker_threads(),
            async_boundary: status.async_boundary,
        }
    }
}

/// Process-local read-pool counters exposed by `ee status --json`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ReadPoolStatusReport {
    pub active: usize,
    pub idle: usize,
    pub active_pins: usize,
    pub expired_pins: usize,
    pub max_seen: usize,
    pub drops: u64,
    pub release_failures: u64,
    pub ad_hoc_bypass_count: u64,
    pub acquire_wait: ReadPoolAcquireWaitReport,
    /// Forward-looking checkpoint blocker attribution: the oldest active
    /// SnapshotPin known to this process's read pool. If a `wal_checkpoint`
    /// were attempted now and returned BUSY, this entry is the most likely
    /// blocker.
    ///
    /// `None` when no pins are active. Process-local: a reader pinning the WAL
    /// from a different process is not visible here.
    pub checkpoint_blocked_by: Option<CheckpointBlockerReport>,
}

/// Sliding-window read-pool acquire wait summary exposed by `ee status --json`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReadPoolAcquireWaitReport {
    pub samples: usize,
    pub p50_ns: u128,
    pub p99_ns: u128,
}

/// Status-layer rendering of a [`CheckpointBlocker`]: the per-pin fields the
/// pool already knows, optionally enriched with the workspace identifier the
/// caller supplies (the pool itself is workspace-agnostic).
///
/// Emitted under `data.read_pool.checkpoint_blocked_by` in `ee status --json`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckpointBlockerReport {
    pub pin_id: u64,
    pub slot_id: Option<u64>,
    pub workflow_id: Option<String>,
    pub request_id: Option<String>,
    pub workspace_id: Option<String>,
    pub age_ms: u128,
    pub max_pin_duration_ms: u128,
    pub poisoned: bool,
    pub release_state: SnapshotPinReleaseState,
}

impl From<CheckpointBlocker> for CheckpointBlockerReport {
    fn from(blocker: CheckpointBlocker) -> Self {
        Self {
            pin_id: blocker.pin_id,
            slot_id: blocker.slot_id,
            workflow_id: blocker.workflow_id,
            request_id: blocker.request_id,
            workspace_id: None,
            age_ms: blocker.pin_age_ms,
            max_pin_duration_ms: blocker.max_pin_duration_ms,
            poisoned: blocker.poisoned,
            release_state: blocker.release_state,
        }
    }
}

impl CheckpointBlockerReport {
    /// Attach the workspace identifier the pool itself does not own.
    #[must_use]
    pub fn with_workspace_id(mut self, workspace_id: Option<String>) -> Self {
        self.workspace_id = workspace_id;
        self
    }
}

impl ReadPoolStatusReport {
    #[must_use]
    pub fn gather() -> Self {
        Self {
            active: 0,
            idle: 0,
            active_pins: 0,
            expired_pins: 0,
            max_seen: 0,
            drops: 0,
            release_failures: 0,
            ad_hoc_bypass_count: 0,
            acquire_wait: ReadPoolAcquireWaitReport {
                samples: 0,
                p50_ns: 0,
                p99_ns: 0,
            },
            checkpoint_blocked_by: None,
        }
    }

    #[must_use]
    pub fn gather_for_workspace(workspace_path: Option<&Path>) -> Self {
        let Some(workspace_path) = workspace_path else {
            return Self::gather();
        };
        let database = DatabaseConfig::file(workspace_database_path(workspace_path));
        let Some(stats) = process_read_pool_stats_for_database(&database) else {
            return Self::gather();
        };
        Self::from(stats).with_workspace_id(Some(workspace_path.display().to_string()))
    }

    #[must_use]
    pub fn with_workspace_id(mut self, workspace_id: Option<String>) -> Self {
        if let Some(blocker) = self.checkpoint_blocked_by.take() {
            self.checkpoint_blocked_by = Some(blocker.with_workspace_id(workspace_id));
        }
        self
    }
}

impl From<PoolStats> for ReadPoolStatusReport {
    fn from(stats: PoolStats) -> Self {
        Self {
            active: stats.active,
            idle: stats.idle,
            active_pins: stats.active_pins,
            expired_pins: stats.expired_pins,
            max_seen: stats.max_seen,
            drops: stats.drops,
            release_failures: stats.release_failures,
            ad_hoc_bypass_count: stats.ad_hoc_bypass_count,
            acquire_wait: ReadPoolAcquireWaitReport {
                samples: stats.acquire_wait.samples,
                p50_ns: stats.acquire_wait.p50_ns,
                p99_ns: stats.acquire_wait.p99_ns,
            },
            checkpoint_blocked_by: stats
                .checkpoint_blocked_by
                .map(CheckpointBlockerReport::from),
        }
    }
}

/// Current workspace WAL sidecar observability exposed by `ee status --json`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WalStatusReport {
    pub bytes: u64,
    pub frames: u64,
    pub page_size: u32,
    pub checkpoint_threshold_bytes: u64,
    /// Size of the main database file the WAL belongs to, or 0 when it could
    /// not be measured. Used by [`WalStatusReport::warrants_checkpoint`] to
    /// catch the small-store case the flat byte threshold structurally cannot
    /// (GH #35).
    pub database_bytes: u64,
}

impl WalStatusReport {
    #[must_use]
    pub fn gather(workspace_path: Option<&Path>) -> Self {
        Self::gather_with_connection(workspace_path, None)
    }

    #[must_use]
    fn gather_with_connection(
        workspace_path: Option<&Path>,
        connection: Option<&DbConnection>,
    ) -> Self {
        let threshold = wal_checkpoint_bytes_threshold();
        let Some(workspace_path) = workspace_path else {
            return Self {
                checkpoint_threshold_bytes: threshold,
                ..Self::default()
            };
        };
        let database_path = workspace_database_path(workspace_path);
        if !database_path.exists() {
            return Self {
                checkpoint_threshold_bytes: threshold,
                ..Self::default()
            };
        }
        if let Some(connection) = connection {
            return match connection.wal_status() {
                Ok(status) => {
                    Self::from_wal_status_with_database(status, threshold, &database_path)
                }
                Err(_) => Self {
                    checkpoint_threshold_bytes: threshold,
                    ..Self::default()
                },
            };
        }
        let Ok(connection) = DbConnection::open_file_read_only(&database_path) else {
            return Self {
                checkpoint_threshold_bytes: threshold,
                ..Self::default()
            };
        };
        match connection.wal_status() {
            Ok(status) => Self::from_wal_status_with_database(status, threshold, &database_path),
            Err(_) => Self {
                checkpoint_threshold_bytes: threshold,
                ..Self::default()
            },
        }
    }

    #[must_use]
    /// Build a report without the main database size.
    ///
    /// `database_bytes` is left at 0, which disables the size-ratio rule in
    /// [`Self::exceeds_database_size`]. Prefer
    /// [`Self::from_wal_status_with_database`] wherever the database path is
    /// known, or a small store whose WAL has outgrown it will report that no
    /// checkpoint is warranted.
    pub fn from_wal_status(status: WalStatus, checkpoint_threshold_bytes: u64) -> Self {
        Self {
            bytes: status.bytes,
            frames: status.frames,
            page_size: status.page_size,
            checkpoint_threshold_bytes,
            database_bytes: 0,
        }
    }

    /// [`Self::from_wal_status`] with the main database size attached, so the
    /// size-ratio rule in [`Self::exceeds_database_size`] can apply.
    #[must_use]
    pub fn from_wal_status_with_database(
        status: WalStatus,
        checkpoint_threshold_bytes: u64,
        database_path: &Path,
    ) -> Self {
        Self {
            database_bytes: std::fs::metadata(database_path).map_or(0, |meta| meta.len()),
            ..Self::from_wal_status(status, checkpoint_threshold_bytes)
        }
    }

    #[must_use]
    pub const fn exceeds_threshold(&self) -> bool {
        self.checkpoint_threshold_bytes > 0 && self.bytes > self.checkpoint_threshold_bytes
    }

    /// Whether the WAL has outgrown the database it describes (GH #35).
    ///
    /// A WAL bigger than the main file means every connection open replays
    /// more bytes than simply reading the database would have cost, which is
    /// the state a small store gets stuck in: `ee init` alone leaves ~5.6 MB
    /// of schema in the WAL against a ~2.5 MB database, and the flat 64 MB
    /// byte threshold means nothing ever folds it in.
    #[must_use]
    pub const fn exceeds_database_size(&self) -> bool {
        self.database_bytes > 0 && self.bytes > self.database_bytes
    }

    /// Whether a checkpoint is warranted under either rule.
    ///
    /// The byte threshold protects large stores from unbounded WAL growth; the
    /// size-ratio rule protects small ones, which never reach it. Neither
    /// subsumes the other, so both are checked.
    #[must_use]
    pub const fn warrants_checkpoint(&self) -> bool {
        self.exceeds_threshold() || self.exceeds_database_size()
    }
}

pub fn wal_checkpoint_bytes_threshold() -> u64 {
    read_env_var_or_default(EnvVar::WalCheckpointBytesThreshold)
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_WAL_CHECKPOINT_BYTES_THRESHOLD)
}

/// Feedback-loop health status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FeedbackHealthStatus {
    /// Feedback storage is readable and no quarantine review is pending.
    Healthy,
    /// Quarantined feedback is awaiting review.
    ReviewQueued,
    /// No workspace was provided for inspection.
    NotInspected,
    /// Feedback storage could not be inspected.
    Unavailable,
}

impl FeedbackHealthStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Healthy => "healthy",
            Self::ReviewQueued => "review_queued",
            Self::NotInspected => "not_inspected",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Harmful feedback count for one source in the active burst window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedbackSourceHealth {
    pub source_id: String,
    pub harmful_count: u32,
}

impl From<FeedbackSourceHarmfulCount> for FeedbackSourceHealth {
    fn from(value: FeedbackSourceHarmfulCount) -> Self {
        Self {
            source_id: redact_feedback_health_source_id(&value.source_id),
            harmful_count: value.harmful_count,
        }
    }
}

fn redact_feedback_health_source_id(value: &str) -> String {
    let secret_redacted = crate::policy::redact_secret_like_content(value).content;
    redact_feedback_health_source_path_segments(&secret_redacted)
}

/// bd-redactor-prefix-divergence-lsy52: this walker scanned only for '/' and
/// carried its own 11-prefix list, so it missed `/proc/`, `/root/`, `/sys/`,
/// `/run/`, `/mnt/`, `/dev/`, `/media/`, `/app/`, `/workspaces/` and the two CI
/// roots, plus every Windows drive path and UNC share. The shared predicate
/// covers all of them. The boundary stays local because it is genuinely
/// per-surface.
fn redact_feedback_health_source_path_segments(value: &str) -> String {
    crate::util::redact_path_like_segments(value, feedback_health_source_path_boundary)
}

fn feedback_health_source_path_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '?' | '#' | '"' | '\'' | ')' | ']' | '}' | ',' | ';')
}

/// Read-only feedback health snapshot for `ee status --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedbackHealthReport {
    pub status: FeedbackHealthStatus,
    pub harmful_per_source_per_hour: u32,
    pub harmful_burst_window_seconds: u32,
    pub per_source_harmful_counts: Vec<FeedbackSourceHealth>,
    pub quarantine_queue_depth: u32,
    pub protected_rule_count: u32,
    pub last_inversion_event: Option<String>,
    pub next_deterministic_action: String,
}

impl FeedbackHealthReport {
    #[must_use]
    pub fn not_inspected() -> Self {
        Self {
            status: FeedbackHealthStatus::NotInspected,
            harmful_per_source_per_hour: DEFAULT_HARMFUL_PER_SOURCE_PER_HOUR,
            harmful_burst_window_seconds: DEFAULT_HARMFUL_BURST_WINDOW_SECONDS,
            per_source_harmful_counts: Vec::new(),
            quarantine_queue_depth: 0,
            protected_rule_count: 0,
            last_inversion_event: None,
            next_deterministic_action: "provide --workspace to inspect feedback health".to_owned(),
        }
    }

    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            status: FeedbackHealthStatus::Unavailable,
            next_deterministic_action: "run ee init --workspace .".to_owned(),
            ..Self::not_inspected()
        }
    }
}

/// A single degradation notice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DegradationReport {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: &'static str,
    pub repair: &'static str,
}

impl From<SemanticReadinessDegradation> for DegradationReport {
    fn from(entry: SemanticReadinessDegradation) -> Self {
        Self {
            code: entry.code,
            severity: entry.severity,
            message: entry.message,
            repair: entry.repair,
        }
    }
}

/// Redaction-safe mesh persistence posture for status surfaces.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MeshStorageStatusReport {
    pub peer_count: u32,
    pub cursor_count: u32,
    pub imported_event_count: u32,
    pub policy_decision_event_count: u32,
    pub policy_failure_event_count: u32,
    pub mapped_memory_count: u32,
    pub cached_body_count: u32,
}

/// Redaction-safe flight-recorder posture for status and doctor surfaces.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FlightRecorderStatusReport {
    pub schema: &'static str,
    pub posture: FlightRecorderPosture,
    pub enabled: bool,
    pub writing: bool,
    pub directory: PathBuf,
    pub retention_days: u32,
    pub max_bytes: u64,
    pub redaction_level: &'static str,
    pub reason: Option<&'static str>,
    pub repair: Option<&'static str>,
}

impl FlightRecorderStatusReport {
    #[must_use]
    pub fn not_collected() -> Self {
        Self {
            schema: FLIGHT_RECORDER_STATUS_SCHEMA_V1,
            posture: FlightRecorderPosture::NotCollected,
            enabled: flight_recorder_enabled_from_env_value(
                read_env_var(EnvVar::FlightRecorder).as_deref(),
            ),
            writing: false,
            directory: PathBuf::from("[NOT_COLLECTED]"),
            retention_days: flight_recorder_retention_days_from_env_value(
                read_env_var_or_default(EnvVar::FlightRecorderRetentionDays).as_deref(),
            ),
            max_bytes: FLIGHT_RECORDER_DEFAULT_MAX_BYTES,
            redaction_level: FLIGHT_RECORDER_DEFAULT_REDACTION_LEVEL,
            reason: None,
            repair: Some(
                "Run `ee status --workspace . --json --fields standard` to inspect the flight-recorder directory.",
            ),
        }
    }

    #[must_use]
    pub fn disabled(directory: PathBuf) -> Self {
        flight_recorder_status_from_parts(
            false,
            directory,
            FLIGHT_RECORDER_DEFAULT_RETENTION_DAYS,
            FLIGHT_RECORDER_DEFAULT_MAX_BYTES,
            true,
            false,
        )
    }
}

impl MeshStorageStatusReport {
    fn add(&mut self, status: &MeshStorageStatus) {
        self.peer_count = self.peer_count.saturating_add(status.peer_count);
        self.cursor_count = self.cursor_count.saturating_add(status.cursor_count);
        self.imported_event_count = self
            .imported_event_count
            .saturating_add(status.imported_event_count);
        self.policy_decision_event_count = self
            .policy_decision_event_count
            .saturating_add(status.policy_decision_event_count);
        self.policy_failure_event_count = self
            .policy_failure_event_count
            .saturating_add(status.policy_failure_event_count);
        self.mapped_memory_count = self
            .mapped_memory_count
            .saturating_add(status.mapped_memory_count);
        self.cached_body_count = self
            .cached_body_count
            .saturating_add(status.cached_body_count);
    }

    #[must_use]
    pub const fn has_rows(&self) -> bool {
        self.peer_count > 0
            || self.cursor_count > 0
            || self.imported_event_count > 0
            || self.policy_decision_event_count > 0
            || self.policy_failure_event_count > 0
            || self.mapped_memory_count > 0
            || self.cached_body_count > 0
    }
}

/// Full status report returned by the status command.
#[derive(Clone, Debug)]
pub struct StatusReport {
    pub version: &'static str,
    pub workspace: Option<WorkspaceStatusReport>,
    pub posture: WorkspacePostureReport,
    pub capabilities: CapabilityReport,
    pub runtime: RuntimeReport,
    pub read_pool: ReadPoolStatusReport,
    pub write_group_commit: super::write_owner::WriteGroupCommitTelemetry,
    pub wal: WalStatusReport,
    pub shard_fanout: ShardFanoutStatusReport,
    pub pack_budget_buckets: PackBudgetBucketReport,
    pub qos_posture: super::qos::QosLaneSummary,
    pub rch_worker_pressure: RchWorkerPressureReport,
    pub verification_posture: VerificationPostureReport,
    pub verification_ledger: RchVerifyLedgerStatusReport,
    pub host_calibration: Option<HostCalibrationPostureReport>,
    pub memory_health: MemoryHealthReport,
    pub curation_health: CurationHealthReport,
    pub feedback_health: FeedbackHealthReport,
    pub singleflight_posture: SingleFlightPostureReport,
    pub flight_recorder: FlightRecorderStatusReport,
    pub graph_compute: GraphComputeReport,
    pub graph_snapshot_artifact: GraphSnapshotArtifactReport,
    pub derived_assets: Vec<DerivedAssetReport>,
    pub lexical_ram_tier: LexicalRamTierResult,
    pub evidence_admission: EvidenceAdmissionStatusReport,
    pub mesh_storage: Option<MeshStorageStatusReport>,
    pub tailscale_local: Option<TailscaleLocalReport>,
    pub agent_inventory: AgentInventoryReport,
    pub degradations: Vec<DegradationReport>,
}

/// Exact admission totals and bounded current-policy quarantine explanations.
/// Missing measurements stay `None`; they must never look like an empty store.
#[derive(Clone, Debug, Default)]
pub struct EvidenceAdmissionStatusReport {
    pub counts: Option<EvidenceAdmissionCounts>,
    pub quarantine: Option<EvidenceQuarantineReasonReport>,
}

impl EvidenceAdmissionStatusReport {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        let status = match (&self.counts, &self.quarantine) {
            (Some(counts), Some(quarantine))
                if quarantine.inspected == counts.quarantined && quarantine.unverified == 0 =>
            {
                "complete"
            }
            (Some(_), _) => "partial",
            (None, _) => "unavailable",
        };
        serde_json::json!({
            "status": status,
            "counts": self.counts,
            "quarantine": self.quarantine,
            "inspectionLimits": {
                "maxRows": crate::db::EVIDENCE_QUARANTINE_STATUS_MAX_ROWS,
                "maxBytes": crate::db::EVIDENCE_QUARANTINE_STATUS_MAX_BYTES,
            },
            "policyEpoch": crate::db::EVIDENCE_SECURITY_POLICY_EPOCH,
            "verdictRevision": crate::db::EVIDENCE_ADMISSION_VERDICT_REVISION,
        })
    }
}

/// Redaction posture required by `ee.scale_envelope.v1`.
pub const SCALE_ENVELOPE_REDACTION_STATUS: &str = "counts_hashes_paths_no_content";
/// Source marker for live, read-only scale-envelope probes.
pub const SCALE_ENVELOPE_SOURCE_LIVE_PROBE: &str = "live_probe";
/// Source marker for deterministic fixture-backed scale-envelope reports.
pub const SCALE_ENVELOPE_SOURCE_FIXTURE_PROFILE: &str = "fixture_profile";

/// Storage facts measured for the scale-envelope collector.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScaleEnvelopeStoreProbe {
    pub db_bytes: u64,
    pub page_count: u64,
    pub page_size_bytes: u32,
    pub free_list_pages: u64,
}

impl ScaleEnvelopeStoreProbe {
    #[must_use]
    pub const fn from_parts(
        db_bytes: u64,
        page_count: u64,
        page_size_bytes: u32,
        free_list_pages: u64,
    ) -> Self {
        Self {
            db_bytes,
            page_count,
            page_size_bytes,
            free_list_pages,
        }
    }

    #[must_use]
    pub fn gather(workspace_path: Option<&Path>, connection: Option<&DbConnection>) -> Self {
        let Some(workspace_path) = workspace_path else {
            return Self::default();
        };
        let database_path = workspace_database_path(workspace_path);
        let db_bytes = fs::symlink_metadata(&database_path)
            .map(|metadata| metadata.len())
            .unwrap_or(0);

        let owned_connection;
        let connection = if let Some(connection) = connection {
            Some(connection)
        } else if database_path.exists() {
            match DbConnection::open_file_read_only(&database_path) {
                Ok(connection) => {
                    owned_connection = connection;
                    Some(&owned_connection)
                }
                Err(_) => None,
            }
        } else {
            None
        };

        let page_size_bytes = connection
            .and_then(|connection| connection.page_size().ok())
            .unwrap_or(0);
        let page_count = connection
            .and_then(|connection| connection.page_count().ok())
            .unwrap_or(0);
        let free_list_pages = connection
            .and_then(scale_envelope_free_list_pages)
            .unwrap_or(0);

        Self {
            db_bytes,
            page_count,
            page_size_bytes,
            free_list_pages,
        }
    }
}

/// One subsystem row inside `ee.scale_envelope.v1.indexPosture`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScaleEnvelopeIndexSubsystem {
    pub state: &'static str,
    pub generation: Option<u64>,
    pub lag_records: u64,
    pub last_built_at: Option<String>,
}

impl ScaleEnvelopeIndexSubsystem {
    #[must_use]
    pub fn new(
        state: &'static str,
        generation: Option<u64>,
        lag_records: u64,
        last_built_at: Option<String>,
    ) -> Self {
        Self {
            state,
            generation,
            lag_records,
            last_built_at,
        }
    }
}

/// The three derived-index subsystems required by the scale-envelope schema.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ScaleEnvelopeIndexPosture {
    pub lexical: ScaleEnvelopeIndexSubsystem,
    pub semantic: ScaleEnvelopeIndexSubsystem,
    pub graph: ScaleEnvelopeIndexSubsystem,
}

impl ScaleEnvelopeIndexPosture {
    #[must_use]
    pub fn new(
        lexical: ScaleEnvelopeIndexSubsystem,
        semantic: ScaleEnvelopeIndexSubsystem,
        graph: ScaleEnvelopeIndexSubsystem,
    ) -> Self {
        Self {
            lexical,
            semantic,
            graph,
        }
    }

    fn states(&self) -> [&'static str; 3] {
        [self.lexical.state, self.semantic.state, self.graph.state]
    }

    fn any_state(&self, state: &str) -> bool {
        self.states().iter().any(|candidate| *candidate == state)
    }
}

/// Deterministic inputs used to assemble an `ee.scale_envelope.v1` report.
#[derive(Clone, Debug)]
pub struct ScaleEnvelopeCollectorInput {
    pub generated_at: String,
    pub workspace_fingerprint: String,
    pub source: &'static str,
    pub fixture_profile_id: Option<String>,
    pub memory_count: u32,
    pub link_count: u32,
    pub pack_count: u32,
    pub search_document_count: u32,
    pub storage_state: &'static str,
    pub store_probe: ScaleEnvelopeStoreProbe,
    pub read_pool: ReadPoolStatusReport,
    pub wal: WalStatusReport,
    pub index_posture: ScaleEnvelopeIndexPosture,
    pub page_cache_bytes: u64,
    pub page_faults_pre: u64,
    pub page_faults_post: u64,
}

/// Read-only scale-envelope posture report for large-corpus stewardship.
#[derive(Clone, Debug, PartialEq)]
pub struct ScaleEnvelopeReport {
    data: serde_json::Value,
}

impl ScaleEnvelopeReport {
    #[must_use]
    pub fn gather_for_workspace(workspace_path: &Path) -> Self {
        let options = StatusOptions {
            workspace_path: Some(workspace_path.to_path_buf()),
            probe_mode: StatusProbeMode::Full,
        };
        let database_path = workspace_database_path(workspace_path);
        if database_path.exists() {
            let read_pool = registered_process_read_pool(
                DatabaseConfig::file(database_path.clone()),
                PoolConfig::default_single(),
            );
            match read_pool.pin_snapshot() {
                Ok(snapshot) => match snapshot.checked_connection() {
                    Ok(connection) => {
                        let status_report =
                            StatusReport::gather_with_connection(&options, Some(connection));
                        let store_probe =
                            ScaleEnvelopeStoreProbe::gather(Some(workspace_path), Some(connection));
                        let report =
                            Self::from_status_report(&status_report, &store_probe, Utc::now());
                        if let Err(error) = snapshot.commit() {
                            tracing::warn!(
                                target: "ee::status",
                                database_path = %database_path.display(),
                                error = %error,
                                "scale-envelope read snapshot release failed"
                            );
                        }
                        return report;
                    }
                    Err(error) => {
                        tracing::warn!(
                            target: "ee::status",
                            database_path = %database_path.display(),
                            error = %error,
                            "scale-envelope read snapshot became unavailable"
                        );
                    }
                },
                Err(error) => {
                    tracing::warn!(
                        target: "ee::status",
                        database_path = %database_path.display(),
                        error = %error,
                        "scale-envelope read snapshot could not be acquired"
                    );
                }
            }
        }

        let status_report = StatusReport::gather_with_connection(&options, None);
        let store_probe = ScaleEnvelopeStoreProbe::gather(Some(workspace_path), None);
        Self::from_status_report(&status_report, &store_probe, Utc::now())
    }

    #[must_use]
    pub fn from_status_report(
        report: &StatusReport,
        store_probe: &ScaleEnvelopeStoreProbe,
        generated_at: DateTime<Utc>,
    ) -> Self {
        let input = scale_envelope_input_from_status(report, store_probe, generated_at);
        Self::from_collector_input(input)
    }

    #[must_use]
    pub fn from_collector_input(input: ScaleEnvelopeCollectorInput) -> Self {
        let read_pool_state = scale_envelope_read_pool_state(&input.read_pool);
        let write_spool_state = scale_envelope_write_spool_state(&input.wal);
        let wal_state = scale_envelope_wal_state(&input.wal);
        let cache_state = scale_envelope_cache_state(&input);
        let read_amplification = scale_envelope_read_amplification(&input.read_pool);
        let write_amplification = scale_envelope_write_amplification(&input.wal);
        let degraded_codes =
            scale_envelope_degraded_codes(&input, cache_state, wal_state, read_pool_state);
        let recovery_actions =
            scale_envelope_recovery_actions(&input.index_posture, cache_state, wal_state);

        Self {
            data: serde_json::json!({
                "schema": crate::models::SCALE_ENVELOPE_SCHEMA_V1,
                "generatedAt": input.generated_at.clone(),
                "workspaceFingerprint": scale_envelope_workspace_fingerprint(&input.workspace_fingerprint),
                "source": input.source,
                "redactionStatus": SCALE_ENVELOPE_REDACTION_STATUS,
                "corpusProfile": {
                    "profileName": scale_envelope_profile_name(input.memory_count),
                    "memoryCount": input.memory_count,
                    "linkCount": input.link_count,
                    "packCount": input.pack_count,
                    "searchDocumentCount": input.search_document_count,
                    "dbBytes": input.store_probe.db_bytes,
                    "estimatedContentBytes": input.store_probe.db_bytes,
                    "fixtureProfileId": input.fixture_profile_id.clone(),
                },
                "storePosture": {
                    "storageState": input.storage_state,
                    "dbBytes": input.store_probe.db_bytes,
                    "pageCount": input.store_probe.page_count,
                    "pageSizeBytes": input.store_probe.page_size_bytes,
                    "freeListPages": input.store_probe.free_list_pages,
                    "readPoolState": read_pool_state,
                    "writeSpoolState": write_spool_state,
                },
                "pageCacheWalPosture": {
                    "cacheState": cache_state,
                    "walState": wal_state,
                    "pageCacheBytes": input.page_cache_bytes,
                    "walBytes": input.wal.bytes,
                    "checkpointAgeMs": serde_json::Value::Null,
                    "readAmplification": read_amplification,
                    "writeAmplification": write_amplification,
                },
                "indexPosture": {
                    "lexical": scale_envelope_index_json(&input.index_posture.lexical),
                    "semantic": scale_envelope_index_json(&input.index_posture.semantic),
                    "graph": scale_envelope_index_json(&input.index_posture.graph),
                },
                "commandSlos": [{
                    "surface": "ee status",
                    "budgetMs": 1500,
                    "p50Ms": serde_json::Value::Null,
                    "p95Ms": serde_json::Value::Null,
                    "p99Ms": serde_json::Value::Null,
                    "sampleCount": 0,
                    "status": scale_envelope_slo_status(cache_state, wal_state),
                    "degradedCode": scale_envelope_slo_degraded_code(cache_state, wal_state),
                }],
                "degradedCodes": degraded_codes,
                "recoveryActions": recovery_actions,
                "provenance": [
                    {
                        "kind": "schema",
                        "ref": "docs/schemas/ee.scale_envelope.v1.json",
                        "hash": serde_json::Value::Null,
                    },
                    {
                        "kind": "probe",
                        "ref": "src/core/status.rs::ScaleEnvelopeReport",
                        "hash": serde_json::Value::Null,
                    },
                    {
                        "kind": "bead",
                        "ref": "bd-ssoco.3",
                        "hash": serde_json::Value::Null,
                    }
                ],
            }),
        }
    }

    #[must_use]
    pub fn data_json(&self) -> &serde_json::Value {
        &self.data
    }

    #[must_use]
    pub fn into_json(self) -> serde_json::Value {
        self.data
    }
}

/// Last-24h context-pack token-budget bucket counts for tuning adaptive packs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PackBudgetBucketReport {
    pub schema: &'static str,
    pub window_hours: u32,
    pub total_invocations: u32,
    pub adaptive_invocations: u32,
    pub non_adaptive_invocations: u32,
    pub below_one_k: u32,
    pub one_to_two_k: u32,
    pub two_to_four_k: u32,
    pub four_to_eight_k: u32,
    pub eight_k_plus: u32,
}

impl Default for PackBudgetBucketReport {
    fn default() -> Self {
        Self {
            schema: PACK_BUDGET_BUCKET_SCHEMA_V1,
            window_hours: PACK_BUDGET_BUCKET_WINDOW_HOURS,
            total_invocations: 0,
            adaptive_invocations: 0,
            non_adaptive_invocations: 0,
            below_one_k: 0,
            one_to_two_k: 0,
            two_to_four_k: 0,
            four_to_eight_k: 0,
            eight_k_plus: 0,
        }
    }
}

/// Per-source wall-time instrumentation for the status gather (bd-ybul6):
/// `RUST_LOG=ee::status::gather=debug ee status --json` prints where the
/// multi-second waits live without touching the snapshot-pinned report
/// contract. Every source is logged; filtering is the subscriber's job.
fn timed_gather<T>(source: &'static str, gather: impl FnOnce() -> T) -> T {
    let started = std::time::Instant::now();
    let value = gather();
    tracing::debug!(
        target: "ee::status::gather",
        source,
        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "status gather source finished"
    );
    value
}

impl StatusReport {
    /// Gather current subsystem status, defaulting to current directory as
    /// workspace when available.
    #[must_use]
    pub fn gather() -> Self {
        Self::gather_with_options(&StatusOptions {
            workspace_path: default_workspace_path(),
            probe_mode: StatusProbeMode::Full,
        })
    }

    /// Gather current subsystem status and inspect rebuildable assets when
    /// an explicit workspace is available.
    #[must_use]
    pub fn gather_for_workspace(workspace_path: &Path) -> Self {
        Self::gather_with_options(&StatusOptions {
            workspace_path: Some(workspace_path.to_path_buf()),
            probe_mode: StatusProbeMode::Full,
        })
    }

    /// Gather current subsystem status with explicit options.
    #[must_use]
    pub fn gather_with_options(options: &StatusOptions) -> Self {
        let Some(workspace_path) = options.workspace_path.as_deref() else {
            return Self::gather_with_connection(options, None);
        };
        let database_path = workspace_database_path(workspace_path);
        if !database_path.exists() {
            return Self::gather_with_connection(options, None);
        }
        if let Err(error) =
            prepare_index_status_embedder_for_workspace(workspace_path, &database_path)
        {
            tracing::debug!(
                target: "ee::status::gather",
                error = %error,
                "status embedder preparation did not complete before snapshot acquisition"
            );
        }
        let read_pool = registered_process_read_pool(
            DatabaseConfig::file(database_path.clone()),
            PoolConfig::default_single(),
        );
        let read_snapshot = match read_pool.pin_snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(
                    target: "ee::status",
                    database_path = %database_path.display(),
                    error = %error,
                    "status read snapshot could not be acquired"
                );
                return Self::gather_with_connection(options, None);
            }
        };
        let report = match read_snapshot.checked_connection() {
            Ok(connection) => Self::gather_with_connection(options, Some(connection)),
            Err(error) => {
                tracing::warn!(
                    target: "ee::status",
                    database_path = %database_path.display(),
                    error = %error,
                    "status read snapshot became unavailable"
                );
                Self::gather_with_connection(options, None)
            }
        };
        if let Err(error) = read_snapshot.commit() {
            tracing::warn!(
                target: "ee::status",
                database_path = %database_path.display(),
                error = %error,
                "status read snapshot release failed"
            );
        }
        report
    }

    fn gather_with_connection(
        options: &StatusOptions,
        status_connection_ref: Option<&DbConnection>,
    ) -> Self {
        let binding_error = options
            .workspace_path
            .as_deref()
            .zip(status_connection_ref)
            .and_then(|(workspace, connection)| {
                super::workspace::addressed_workspace_row(
                    connection,
                    workspace,
                    &workspace_database_path(workspace),
                )
                .err()
            });
        let identity_mismatch = binding_error.as_ref().filter(|error| {
            matches!(
                error,
                crate::models::DomainError::WorkspaceIdentityMismatch { .. }
            )
        });
        let index_status = timed_gather("index_status", || {
            gather_status_index_status(options.workspace_path.as_deref(), status_connection_ref)
        });
        let evidence_admission = timed_gather("evidence_admission", || {
            gather_evidence_admission_status(
                options.workspace_path.as_deref(),
                status_connection_ref,
                index_status.as_ref(),
            )
        });
        let mut capabilities = timed_gather("capabilities", || {
            CapabilityReport::gather_with_workspace_connection_and_index(
                options.workspace_path.as_deref(),
                status_connection_ref,
                index_status.as_ref(),
            )
        });
        if identity_mismatch.is_some() {
            capabilities.storage = CapabilityStatus::Degraded;
            capabilities.search = CapabilityStatus::Degraded;
        }
        // Reuses the index-status probe already gathered above, so the
        // semantic-availability half of the search posture costs nothing
        // extra (bd-status-search-lexical-honesty-ejdpo).
        let search_semantic = search_semantic_posture_from_index_status(index_status.as_ref());
        let runtime = timed_gather("runtime", RuntimeReport::gather);
        let read_pool = timed_gather("read_pool", || {
            ReadPoolStatusReport::gather_for_workspace(options.workspace_path.as_deref())
        });
        let write_group_commit = timed_gather("write_group_commit", || {
            super::write_owner::write_group_commit_telemetry(options.workspace_path.as_deref())
        });
        let wal = timed_gather("wal", || {
            WalStatusReport::gather_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let shard_fanout = timed_gather("shard_fanout", || {
            gather_shard_fanout_status(options.workspace_path.as_deref())
        });
        let pack_budget_buckets = timed_gather("pack_budget_buckets", || {
            gather_pack_budget_buckets_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let qos_posture = timed_gather("qos_posture", || {
            gather_qos_posture(options.workspace_path.as_deref())
        });
        let rch_worker_pressure = timed_gather("rch_worker_pressure", || {
            if options.probe_mode.includes_external() {
                gather_rch_worker_pressure(options.workspace_path.as_deref())
            } else {
                RchWorkerPressureReport::not_collected()
            }
        });
        let verification_posture = timed_gather("verification_posture", || {
            gather_verification_posture_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let verification_ledger = timed_gather("verification_ledger", || {
            gather_rch_verify_ledger_status_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let host_calibration = timed_gather("host_calibration", || {
            if options.probe_mode.includes_external() {
                gather_host_calibration_status(options.workspace_path.as_deref())
            } else {
                None
            }
        });
        let (memory_health, memory_health_degradations) = timed_gather("memory_health", || {
            gather_memory_health_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let mut workspace = timed_gather("workspace", || {
            gather_workspace_status(options.workspace_path.as_deref())
        });
        if let (Some(workspace), Some(error)) = (workspace.as_mut(), identity_mismatch) {
            workspace.diagnostics.push(WorkspaceDiagnosticReport {
                code: super::workspace::WORKSPACE_IDENTITY_MISMATCH_CODE,
                severity: WorkspaceDiagnosticSeverity::Warning,
                message: error.message(),
                repair: error
                    .repair()
                    .unwrap_or(super::workspace::WORKSPACE_IDENTITY_MISMATCH_INSPECT)
                    .to_owned(),
                selected_source: Some(workspace.source),
                selected_root: Some(workspace.root.clone()),
                conflicting_source: None,
                conflicting_root: None,
                marker_roots: Vec::new(),
            });
        }
        let graph_compute = timed_gather("graph_compute", || {
            gather_graph_compute_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let graph_snapshot_artifact = timed_gather("graph_snapshot_artifact", || {
            gather_graph_snapshot_artifact_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let skyline_feature_enabled =
            status_skyline_feature_enabled(options.workspace_path.as_deref());
        let skyline_community_count = if skyline_feature_enabled == SkylineFeatureFlag::Read(true) {
            gather_status_skyline_community_count(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        } else {
            None
        };
        let derived_assets = timed_gather("derived_assets", || {
            gather_derived_assets_with_index_status(
                options.workspace_path.as_deref(),
                &graph_snapshot_artifact,
                index_status.as_ref(),
            )
        });
        let lexical_ram_tier = timed_gather("lexical_ram_tier", || {
            if options.probe_mode.includes_external() {
                gather_lexical_ram_tier_status(options.workspace_path.as_deref())
            } else {
                LexicalRamTierResult::not_collected()
            }
        });
        let (curation_health, curation_degradations) = timed_gather("curation_health", || {
            gather_curation_health_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let (feedback_health, feedback_degradations) = timed_gather("feedback_health", || {
            gather_feedback_health_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let singleflight_posture = timed_gather(
            "singleflight_posture",
            super::singleflight::singleflight_posture_report,
        );
        let flight_recorder = timed_gather("flight_recorder", || {
            if options.probe_mode.includes_external() {
                gather_flight_recorder_status(options.workspace_path.as_deref())
            } else {
                FlightRecorderStatusReport::not_collected()
            }
        });
        let mesh_storage = timed_gather("mesh_storage", || {
            gather_mesh_storage_status_with_connection(
                options.workspace_path.as_deref(),
                status_connection_ref,
            )
        });
        let tailscale_local = timed_gather("tailscale_local", || {
            if options.probe_mode.includes_external() {
                gather_tailscale_local_report()
            } else {
                None
            }
        });
        let agent_inventory = AgentInventoryReport::not_inspected();

        let mut degradations = Vec::new();

        push_runtime_capability_degradation(&mut degradations, capabilities.runtime);
        if identity_mismatch.is_some() {
            degradations.push(DegradationReport {
                code: super::workspace::WORKSPACE_IDENTITY_MISMATCH_CODE,
                severity: "medium",
                message: super::workspace::WORKSPACE_IDENTITY_MISMATCH_MESSAGE,
                repair: super::workspace::WORKSPACE_IDENTITY_MISMATCH_INSPECT,
            });
        } else {
            push_storage_capability_degradation(
                &mut degradations,
                capabilities.storage,
                options.workspace_path.as_deref(),
            );
            push_search_capability_degradation(
                &mut degradations,
                capabilities.search,
                options.workspace_path.as_deref(),
                search_semantic,
            );
            // Only for a workspace with a usable index: the probe is cheap but
            // reads the machine-wide model cache, which goldens do not isolate.
            if matches!(capabilities.search, CapabilityStatus::Ready) {
                push_embed_model_receipt_stale_degradation(
                    &mut degradations,
                    !super::index::stale_receipt_potion_model_dirs().is_empty(),
                );
            }
        }
        push_graph_capability_degradation(&mut degradations, graph_compute.status);
        // Derived from the already-computed report rather than re-probing, so
        // the two degradations can never disagree about whether graph compute
        // is available within one response.
        push_status_skyline_feature_disabled_degradation(
            &mut degradations,
            skyline_feature_enabled,
            matches!(graph_compute.status, GraphComputeStatus::Unavailable),
        );
        push_skyline_degenerate_communities_degradation(&mut degradations, skyline_community_count);
        push_toon_output_capability_degradation(&mut degradations, capabilities.output_toon);
        push_wal_degradations(&mut degradations, &wal);
        push_read_pool_degradations(&mut degradations, &read_pool);
        push_shard_fanout_degradations(&mut degradations, &shard_fanout);
        push_flight_recorder_degradation(&mut degradations, &flight_recorder);
        push_lexical_ram_tier_degradations(&mut degradations, &lexical_ram_tier);

        degradations.extend(memory_health_degradations);
        degradations.extend(curation_degradations);
        degradations.extend(feedback_degradations);
        if let Some(tailscale) = tailscale_local.as_ref() {
            push_tailscale_local_degradations(&mut degradations, tailscale);
        }

        let posture = status_posture_report(
            options,
            &capabilities,
            &memory_health,
            &curation_health,
            &feedback_health,
            &singleflight_posture,
            &flight_recorder,
            &rch_worker_pressure,
            &graph_compute,
            &shard_fanout,
            &derived_assets,
            &degradations,
            search_semantic,
        );

        Self {
            version: build_info().version,
            workspace,
            posture,
            capabilities,
            runtime,
            read_pool,
            write_group_commit,
            wal,
            shard_fanout,
            pack_budget_buckets,
            qos_posture,
            rch_worker_pressure,
            verification_posture,
            verification_ledger,
            host_calibration,
            memory_health,
            curation_health,
            feedback_health,
            singleflight_posture,
            flight_recorder,
            graph_compute,
            graph_snapshot_artifact,
            derived_assets,
            lexical_ram_tier,
            evidence_admission,
            mesh_storage,
            tailscale_local,
            agent_inventory,
            degradations,
        }
    }
}

fn scale_envelope_input_from_status(
    report: &StatusReport,
    store_probe: &ScaleEnvelopeStoreProbe,
    generated_at: DateTime<Utc>,
) -> ScaleEnvelopeCollectorInput {
    let search_asset = report
        .derived_assets
        .iter()
        .find(|asset| asset.name == SEARCH_INDEX_ASSET_NAME);
    let graph_asset = report
        .derived_assets
        .iter()
        .find(|asset| asset.name == GRAPH_SNAPSHOT_ASSET_NAME);
    let search_document_count = search_asset
        .and_then(|asset| asset.asset_high_watermark.or(asset.source_high_watermark))
        .map(u32_saturating_from_u64)
        .unwrap_or(report.memory_health.total_count);
    let workspace_fingerprint = report
        .workspace
        .as_ref()
        .map(|workspace| workspace.fingerprint.clone())
        .unwrap_or_else(|| "workspace_unknown".to_owned());
    let graph_memory = &report.graph_snapshot_artifact.memory_graph;
    let page_cache_bytes = report
        .lexical_ram_tier
        .bytes_warmloaded
        .saturating_add(report.lexical_ram_tier.bytes_mmapped);

    ScaleEnvelopeCollectorInput {
        generated_at: generated_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        workspace_fingerprint,
        source: SCALE_ENVELOPE_SOURCE_LIVE_PROBE,
        fixture_profile_id: None,
        memory_count: report.memory_health.total_count,
        link_count: graph_memory.edge_count,
        pack_count: report.pack_budget_buckets.total_invocations,
        search_document_count,
        storage_state: scale_envelope_storage_state(report.capabilities.storage, &report.wal),
        store_probe: *store_probe,
        read_pool: report.read_pool.clone(),
        wal: report.wal.clone(),
        index_posture: ScaleEnvelopeIndexPosture::new(
            scale_envelope_subsystem_from_asset(search_asset, Some(report.capabilities.search)),
            scale_envelope_subsystem_from_asset(search_asset, Some(report.capabilities.search)),
            scale_envelope_subsystem_from_asset(graph_asset, None),
        ),
        page_cache_bytes,
        page_faults_pre: report.lexical_ram_tier.page_faults_pre,
        page_faults_post: report.lexical_ram_tier.page_faults_post,
    }
}

fn scale_envelope_free_list_pages(connection: &DbConnection) -> Option<u64> {
    let rows = connection.query("PRAGMA freelist_count", &[]).ok()?;
    let value = rows.first()?.get(0)?.as_i64()?;
    u64::try_from(value).ok()
}

fn scale_envelope_workspace_fingerprint(raw: &str) -> String {
    let hex = raw
        .chars()
        .filter(|candidate| candidate.is_ascii_hexdigit())
        .collect::<String>();
    if hex.len() >= 12 {
        return hex
            .chars()
            .take(12)
            .collect::<String>()
            .to_ascii_lowercase();
    }
    blake3::hash(raw.as_bytes())
        .to_hex()
        .chars()
        .take(12)
        .collect()
}

fn scale_envelope_profile_name(memory_count: u32) -> &'static str {
    match memory_count {
        0..=999 => "tiny",
        1_000..=19_999 => "small",
        20_000..=199_999 => "medium",
        200_000..=999_999 => "large",
        _ => "swarm_scale",
    }
}

fn scale_envelope_storage_state(
    capability: CapabilityStatus,
    wal: &WalStatusReport,
) -> &'static str {
    match capability {
        CapabilityStatus::Ready if wal.exceeds_threshold() => "degraded",
        CapabilityStatus::Ready => "healthy",
        CapabilityStatus::Pending => "warming",
        CapabilityStatus::Degraded => "degraded",
        CapabilityStatus::Unimplemented => "unknown",
    }
}

fn scale_envelope_read_pool_state(read_pool: &ReadPoolStatusReport) -> &'static str {
    if read_pool.active_pins > 0 && read_pool.active_pins >= read_pool.active.max(1) {
        return "saturated";
    }
    if read_pool.ad_hoc_bypass_count > 0
        || (read_pool.acquire_wait.samples >= READ_POOL_UNDERSIZED_SAMPLE_FLOOR
            && read_pool.acquire_wait.p99_ns >= READ_POOL_UNDERSIZED_P99_THRESHOLD.as_nanos())
    {
        return "undersized";
    }
    if read_pool.max_seen == 0 && read_pool.active == 0 && read_pool.idle == 0 {
        return "unknown";
    }
    "adequate"
}

fn scale_envelope_write_spool_state(wal: &WalStatusReport) -> &'static str {
    if wal.exceeds_threshold() {
        "backlogged"
    } else if wal.bytes > 0 {
        "draining"
    } else {
        "idle"
    }
}

fn scale_envelope_wal_state(wal: &WalStatusReport) -> &'static str {
    if wal.exceeds_threshold() {
        "checkpoint_recommended"
    } else if wal.bytes > 0 {
        "growing"
    } else if wal.page_size == 0 {
        "unknown"
    } else {
        "clean"
    }
}

fn scale_envelope_cache_state(input: &ScaleEnvelopeCollectorInput) -> &'static str {
    let read_pool_state = scale_envelope_read_pool_state(&input.read_pool);
    if read_pool_state == "saturated"
        || scale_envelope_page_fault_delta(input) > 10_000
        || input.wal.exceeds_threshold()
    {
        return "thrashing";
    }
    if input.page_cache_bytes > 0 {
        return "warm";
    }
    if input.index_posture.any_state("stale") || input.index_posture.any_state("rebuilding") {
        return "warming";
    }
    if input.index_posture.any_state("unknown") || input.index_posture.any_state("unavailable") {
        return "unknown";
    }
    "cold"
}

fn scale_envelope_page_fault_delta(input: &ScaleEnvelopeCollectorInput) -> u64 {
    input.page_faults_post.saturating_sub(input.page_faults_pre)
}

fn scale_envelope_read_amplification(read_pool: &ReadPoolStatusReport) -> f64 {
    let wait_component = if read_pool.acquire_wait.samples == 0 {
        0.0
    } else {
        read_pool.acquire_wait.p99_ns as f64 / 1_000_000.0
    };
    let pin_component = read_pool.active_pins as f64;
    1.0 + wait_component.min(99.0) + pin_component
}

fn scale_envelope_write_amplification(wal: &WalStatusReport) -> f64 {
    if wal.bytes == 0 || wal.frames == 0 || wal.page_size == 0 {
        return 1.0;
    }
    let logical_bytes = wal.frames.saturating_mul(u64::from(wal.page_size));
    if logical_bytes == 0 {
        1.0
    } else {
        (wal.bytes as f64 / logical_bytes as f64).max(1.0)
    }
}

fn scale_envelope_subsystem_from_asset(
    asset: Option<&DerivedAssetReport>,
    capability: Option<CapabilityStatus>,
) -> ScaleEnvelopeIndexSubsystem {
    let Some(asset) = asset else {
        let state = match capability {
            Some(CapabilityStatus::Pending) => "unavailable",
            Some(CapabilityStatus::Unimplemented) => "unknown",
            Some(CapabilityStatus::Degraded) => "unavailable",
            Some(CapabilityStatus::Ready) | None => "unknown",
        };
        return ScaleEnvelopeIndexSubsystem::new(state, None, 0, None);
    };

    ScaleEnvelopeIndexSubsystem::new(
        scale_envelope_index_state(asset.status),
        asset.asset_high_watermark.or(asset.source_high_watermark),
        asset.high_watermark_lag.unwrap_or(0),
        asset.last_built_at.clone(),
    )
}

fn scale_envelope_index_state(status: DerivedAssetStatus) -> &'static str {
    match status {
        DerivedAssetStatus::Current => "fresh",
        DerivedAssetStatus::Stale | DerivedAssetStatus::Corrupt => "stale",
        DerivedAssetStatus::Empty
        | DerivedAssetStatus::Missing
        | DerivedAssetStatus::Unavailable
        | DerivedAssetStatus::Unimplemented => "unavailable",
        DerivedAssetStatus::NotInspected => "unknown",
    }
}

fn scale_envelope_index_json(subsystem: &ScaleEnvelopeIndexSubsystem) -> serde_json::Value {
    serde_json::json!({
        "state": subsystem.state,
        "generation": subsystem.generation,
        "lagRecords": subsystem.lag_records,
        "lastBuiltAt": subsystem.last_built_at.as_deref(),
    })
}

fn scale_envelope_slo_status(cache_state: &str, wal_state: &str) -> &'static str {
    if cache_state == "thrashing" || wal_state == "checkpoint_recommended" {
        "thrashing"
    } else if cache_state == "warming" {
        "warming"
    } else if cache_state == "unknown" || wal_state == "unknown" {
        "unknown"
    } else {
        "ok"
    }
}

fn scale_envelope_slo_degraded_code(cache_state: &str, wal_state: &str) -> Option<&'static str> {
    if cache_state == "thrashing" || wal_state == "checkpoint_recommended" {
        Some(crate::models::SCALE_POSTURE_THRASHING_CODE)
    } else if cache_state == "warming" {
        Some(crate::models::SCALE_POSTURE_WARMING_CODE)
    } else if cache_state == "unknown" || wal_state == "unknown" {
        Some(crate::models::SCALE_PROBE_BUDGET_EXCEEDED_CODE)
    } else {
        None
    }
}

fn scale_envelope_degraded_codes(
    input: &ScaleEnvelopeCollectorInput,
    cache_state: &'static str,
    wal_state: &'static str,
    read_pool_state: &'static str,
) -> Vec<serde_json::Value> {
    let mut codes = Vec::new();
    if input.source == SCALE_ENVELOPE_SOURCE_FIXTURE_PROFILE && input.fixture_profile_id.is_none() {
        codes.push(scale_envelope_degraded_code_json(
            crate::models::SCALE_FIXTURE_UNAVAILABLE_CODE,
            "medium",
            "Requested fixture-backed scale-envelope profile is unavailable.",
            Some("Regenerate or recapture the deterministic scale fixture manifest."),
        ));
    }
    if cache_state == "warming" {
        codes.push(scale_envelope_degraded_code_json(
            crate::models::SCALE_POSTURE_WARMING_CODE,
            "low",
            "Scale-envelope collector observed cold or rebuilding derived assets.",
            Some("Warm cache or rebuild stale derived assets before trusting latency SLOs."),
        ));
    }
    if cache_state == "thrashing"
        || wal_state == "checkpoint_recommended"
        || read_pool_state == "saturated"
    {
        codes.push(scale_envelope_degraded_code_json(
            crate::models::SCALE_POSTURE_THRASHING_CODE,
            "high",
            "Scale-envelope collector observed cache, WAL, or read-pool pressure that can invalidate ordinary SLOs.",
            Some("Reduce concurrent pressure, checkpoint WAL if recommended, and retry the scale probe."),
        ));
    }
    if cache_state == "unknown"
        || wal_state == "unknown"
        || input.storage_state == "unknown"
        || input.index_posture.any_state("unknown")
        || input.index_posture.any_state("unavailable")
    {
        codes.push(scale_envelope_degraded_code_json(
            crate::models::SCALE_PROBE_BUDGET_EXCEEDED_CODE,
            "warning",
            "Scale-envelope collector returned partial posture because one or more probe sources were unavailable.",
            Some("Inspect storage/index status or narrow the scale probe scope before treating missing evidence as healthy."),
        ));
    }
    codes
}

fn scale_envelope_degraded_code_json(
    code: &'static str,
    severity: &'static str,
    message: &'static str,
    repair: Option<&'static str>,
) -> serde_json::Value {
    serde_json::json!({
        "code": code,
        "severity": severity,
        "message": message,
        "repair": repair,
    })
}

fn scale_envelope_recovery_actions(
    index_posture: &ScaleEnvelopeIndexPosture,
    cache_state: &str,
    wal_state: &str,
) -> Vec<serde_json::Value> {
    let mut actions = Vec::new();
    let mut priority = 0_u32;
    if wal_state == "checkpoint_recommended" {
        actions.push(scale_envelope_recovery_action_json(
            priority,
            "checkpoint_wal",
            Some("ee maintenance wal-checkpoint --workspace ."),
            "Drain a large WAL before trusting write-amplification and checkpoint posture.",
        ));
        priority = priority.saturating_add(1);
    }
    if index_posture.lexical.state == "stale"
        || index_posture.semantic.state == "stale"
        || index_posture.lexical.state == "unavailable"
        || index_posture.semantic.state == "unavailable"
    {
        actions.push(scale_envelope_recovery_action_json(
            priority,
            "rebuild_index",
            Some("ee index rebuild --workspace ."),
            "Refresh stale or unavailable search index evidence before scale SLO checks.",
        ));
        priority = priority.saturating_add(1);
    }
    if index_posture.graph.state == "stale" || index_posture.graph.state == "unavailable" {
        actions.push(scale_envelope_recovery_action_json(
            priority,
            "rebuild_index",
            Some("ee graph centrality-refresh --workspace ."),
            "Refresh graph snapshot evidence before graph-aware scale checks.",
        ));
        priority = priority.saturating_add(1);
    }
    if matches!(cache_state, "cold" | "warming") {
        actions.push(scale_envelope_recovery_action_json(
            priority,
            "warm_cache",
            None,
            "Run a representative read-only search or pack workload to warm derived assets before measuring SLOs.",
        ));
        priority = priority.saturating_add(1);
    }
    if matches!(cache_state, "unknown") || index_posture.any_state("unknown") {
        actions.push(scale_envelope_recovery_action_json(
            priority,
            "inspect_support_bundle",
            Some("ee support bundle --out <dir> --workspace . --json"),
            "Collect redaction-safe diagnostics when a scale-envelope source is unavailable.",
        ));
    }
    actions
}

fn scale_envelope_recovery_action_json(
    priority: u32,
    kind: &'static str,
    command: Option<&'static str>,
    rationale: &'static str,
) -> serde_json::Value {
    serde_json::json!({
        "priority": priority,
        "kind": kind,
        "command": command,
        "rationale": rationale,
    })
}

fn u32_saturating_from_u64(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Whether `EE_FLIGHT_RECORDER` asks for traces: one env read, so a command
/// pays nothing more for the recorder while it is off.
#[must_use]
pub(crate) fn flight_recorder_enabled() -> bool {
    flight_recorder_enabled_from_env_value(read_env_var(EnvVar::FlightRecorder).as_deref())
}

#[must_use]
pub(crate) fn gather_flight_recorder_status(
    workspace_path: Option<&Path>,
) -> FlightRecorderStatusReport {
    let enabled = flight_recorder_enabled();
    let retention_days = flight_recorder_retention_days_from_env_value(
        read_env_var_or_default(EnvVar::FlightRecorderRetentionDays).as_deref(),
    );
    let directory = flight_recorder_directory(workspace_path);
    let directory_inside_git_tree =
        flight_recorder_directory_inside_git_tree(&directory, workspace_path);
    let directory_writable = if enabled {
        flight_recorder_directory_writable(&directory)
    } else {
        true
    };

    flight_recorder_status_from_parts(
        enabled,
        directory,
        retention_days,
        FLIGHT_RECORDER_DEFAULT_MAX_BYTES,
        directory_writable,
        directory_inside_git_tree,
    )
}

#[must_use]
fn flight_recorder_status_from_parts(
    enabled: bool,
    directory: PathBuf,
    retention_days: u32,
    max_bytes: u64,
    directory_writable: bool,
    directory_inside_git_tree: bool,
) -> FlightRecorderStatusReport {
    let posture = classify_flight_recorder_posture(
        enabled,
        retention_days,
        enabled.then_some(directory_writable),
        directory_inside_git_tree,
    );
    FlightRecorderStatusReport {
        schema: FLIGHT_RECORDER_STATUS_SCHEMA_V1,
        posture,
        enabled,
        writing: posture.is_writing(),
        directory,
        retention_days,
        max_bytes,
        redaction_level: FLIGHT_RECORDER_DEFAULT_REDACTION_LEVEL,
        reason: posture.reason_code(),
        repair: posture.repair_command(),
    }
}

#[must_use]
fn flight_recorder_enabled_from_env_value(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[must_use]
fn flight_recorder_retention_days_from_env_value(value: Option<&str>) -> u32 {
    value
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .unwrap_or(FLIGHT_RECORDER_DEFAULT_RETENTION_DAYS)
}

#[must_use]
fn flight_recorder_directory(workspace_path: Option<&Path>) -> PathBuf {
    if let Some(override_dir) = read_env_var_os(EnvVar::FlightRecorderDir) {
        return PathBuf::from(override_dir);
    }
    workspace_path
        .unwrap_or_else(|| Path::new("."))
        .join("obs")
        .join("flight_recorder")
}

#[must_use]
fn flight_recorder_directory_writable(directory: &Path) -> bool {
    match fs::metadata(directory) {
        Ok(metadata) => metadata.is_dir() && !metadata.permissions().readonly(),
        Err(_) => nearest_existing_parent(directory)
            .and_then(|parent| fs::metadata(parent).ok())
            .is_some_and(|metadata| metadata.is_dir() && !metadata.permissions().readonly()),
    }
}

fn nearest_existing_parent(path: &Path) -> Option<&Path> {
    path.ancestors()
        .skip(1)
        .find(|ancestor| fs::metadata(ancestor).is_ok())
}

#[must_use]
fn flight_recorder_directory_inside_git_tree(
    directory: &Path,
    workspace_path: Option<&Path>,
) -> bool {
    let Some(workspace_path) = workspace_path else {
        return false;
    };
    let git_dir = workspace_path.join(".git");
    directory.starts_with(&git_dir)
}

fn push_flight_recorder_degradation(
    degradations: &mut Vec<DegradationReport>,
    report: &FlightRecorderStatusReport,
) {
    let Some(code) = report.reason else {
        return;
    };
    degradations.push(DegradationReport {
        code,
        severity: "medium",
        message: "Flight recorder is enabled but its posture prevents safe trace writes.",
        repair: report
            .repair
            .unwrap_or("Disable EE_FLIGHT_RECORDER or repair the configured trace directory."),
    });
}

fn gather_lexical_ram_tier_status(workspace_path: Option<&Path>) -> LexicalRamTierResult {
    let index_path = lexical_ram_tier_index_path(workspace_path);
    let config = lexical_ram_tier_config_for_status(workspace_path);
    let result = pin_lexical_index_files(&index_path, &config);
    let workspace_id = workspace_path
        .map(crate::core::workspace::bound_workspace_id_from_path)
        .unwrap_or_else(|| "workspace_unknown".to_owned());
    trace_lexical_ram_tier(&workspace_id, &result, 0.0);
    result
}

fn lexical_ram_tier_config_for_status(workspace_path: Option<&Path>) -> LexicalRamTierConfig {
    lexical_ram_tier_config_for_status_with(
        workspace_path,
        |workspace_path| {
            crate::core::config_surface::merged_workspace_config(workspace_path)
                .ok()
                .map(|merged| merged.values.search.lexical_ram_tier)
        },
        |name| match name {
            LEXICAL_RAM_TIER_PIN_RAM_ENV => read_env_var(EnvVar::LexicalIndexPinRam),
            LEXICAL_RAM_TIER_HUGEPAGES_ENV => read_env_var(EnvVar::LexicalIndexHugepages),
            _ => None,
        },
    )
}

fn lexical_ram_tier_config_for_status_with<F, R>(
    workspace_path: Option<&Path>,
    load_workspace_config: F,
    read_environment: R,
) -> LexicalRamTierConfig
where
    F: FnOnce(&Path) -> Option<crate::config::SearchLexicalRamTierConfig>,
    R: Fn(&'static str) -> Option<String>,
{
    if let Some(workspace_path) = workspace_path {
        if let Some(overrides) = load_workspace_config(workspace_path) {
            return LexicalRamTierConfig::from_config_overrides(&overrides);
        }
    }

    LexicalRamTierConfig::from_environment_with_reader(read_environment, |_name, _raw| {})
}

fn lexical_ram_tier_index_path(workspace_path: Option<&Path>) -> PathBuf {
    workspace_path
        .map(|path| {
            let database_path =
                crate::core::config_surface::resolve_workspace_database_path(path, None)
                    .unwrap_or_else(|_| path.join(".ee").join("ee.db"));
            crate::core::config_surface::resolve_workspace_index_dir(
                path,
                Some(&database_path),
                None,
            )
            .unwrap_or_else(|_| path.join(".ee").join(DEFAULT_INDEX_SUBDIR))
            .join("lexical")
        })
        .unwrap_or_else(|| {
            PathBuf::from(".ee")
                .join(DEFAULT_INDEX_SUBDIR)
                .join("lexical")
        })
}

fn push_lexical_ram_tier_degradations(
    degradations: &mut Vec<DegradationReport>,
    report: &LexicalRamTierResult,
) {
    if !report.enabled {
        return;
    }
    for code in &report.degraded_codes {
        if let Some(report) = lexical_ram_tier_degradation_report_for_code(code) {
            degradations.push(report);
        }
    }
}

fn lexical_ram_tier_degradation_report_for_code(code: &str) -> Option<DegradationReport> {
    match code {
        LEXICAL_HUGEPAGES_UNAVAILABLE_CODE => Some(DegradationReport {
            code: LEXICAL_HUGEPAGES_UNAVAILABLE_CODE,
            severity: "info",
            message: "Lexical RAM-tier hugepages were requested but this host cannot grant them.",
            repair: "Disable EE_LEXICAL_INDEX_HUGEPAGES or move the workspace to a Linux host with transparent hugepages available.",
        }),
        LEXICAL_RAM_TIER_HEAP_WARMLOAD_CODE => Some(DegradationReport {
            code: LEXICAL_RAM_TIER_HEAP_WARMLOAD_CODE,
            severity: "info",
            message: "Lexical RAM-tier pinning is enabled; ee retained lexical index bytes in process heap memory but did not claim OS-level mmap/mlock pinning.",
            repair: "Use the heap warmload path as an advisory optimization, or land the audited mmap/mlock adapter before requiring OS-level pinning.",
        }),
        LEXICAL_RAM_UNAVAILABLE_ON_MACOS_CODE => Some(DegradationReport {
            code: LEXICAL_RAM_UNAVAILABLE_ON_MACOS_CODE,
            severity: "info",
            message: "Lexical RAM-tier pinning is enabled on macOS, where the Linux RAM-tier optimization is unavailable; search results are unchanged.",
            repair: "Run ee on a Linux 256GB+ host for lexical posting-list RAM-tier pinning.",
        }),
        _ => None,
    }
}

fn gather_mesh_storage_status_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> Option<MeshStorageStatusReport> {
    let workspace_path = workspace_path?;
    let database_path = workspace_database_path(workspace_path);
    if !database_path.exists() {
        return None;
    }
    if let Some(connection) = connection {
        return gather_mesh_storage_status_from_connection(connection, workspace_path);
    }
    let connection = DbConnection::open_file_read_only(&database_path).ok()?;
    gather_mesh_storage_status_from_connection(&connection, workspace_path)
}

fn gather_mesh_storage_status_from_connection(
    connection: &DbConnection,
    workspace_path: &Path,
) -> Option<MeshStorageStatusReport> {
    let mut report = MeshStorageStatusReport::default();
    for workspace_id in resolve_status_workspace_ids(connection, workspace_path) {
        let status = connection.mesh_storage_status(&workspace_id).ok()?;
        report.add(&status);
    }
    Some(report)
}

fn gather_shard_fanout_status(workspace_path: Option<&Path>) -> ShardFanoutStatusReport {
    let enabled =
        shard_fanout_enabled_from_env_value(read_env_var(EnvVar::ShardFanoutEnabled).as_deref());
    let shards_dir_override = read_env_var_os(EnvVar::ShardsDir).map(PathBuf::from);
    let workspace_root = workspace_path.map(Path::to_path_buf);
    let workspace_id = workspace_path.map(crate::core::workspace::bound_workspace_id_from_path);

    resolve_shard_fanout_status(ShardFanoutResolverInput {
        enabled,
        workspace_id,
        workspace_root,
        shards_dir_override,
    })
}

fn gather_pack_budget_buckets_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> PackBudgetBucketReport {
    let Some(workspace_path) = workspace_path else {
        return PackBudgetBucketReport::default();
    };
    let database_path = workspace_database_path(workspace_path);
    if !database_path.exists() {
        return PackBudgetBucketReport::default();
    }
    if let Some(connection) = connection {
        let workspace_id = bound_status_workspace_id(connection, workspace_path);
        let Ok(entries) = connection.list_audit_entries(Some(&workspace_id), None) else {
            return PackBudgetBucketReport::default();
        };
        return pack_budget_buckets_from_audit_entries(&entries, Utc::now());
    }
    let Ok(connection) = DbConnection::open_file_read_only(&database_path) else {
        return PackBudgetBucketReport::default();
    };
    let workspace_id = bound_status_workspace_id(&connection, workspace_path);
    let Ok(entries) = connection.list_audit_entries(Some(&workspace_id), None) else {
        return PackBudgetBucketReport::default();
    };
    pack_budget_buckets_from_audit_entries(&entries, Utc::now())
}

fn pack_budget_buckets_from_audit_entries(
    entries: &[StoredAuditEntry],
    now: DateTime<Utc>,
) -> PackBudgetBucketReport {
    let window_start = now - ChronoDuration::hours(i64::from(PACK_BUDGET_BUCKET_WINDOW_HOURS));
    let mut report = PackBudgetBucketReport::default();
    for entry in entries {
        if entry.action != audit_actions::PACK_ASSEMBLED {
            continue;
        }
        let Ok(timestamp) = DateTime::parse_from_rfc3339(&entry.timestamp) else {
            continue;
        };
        if timestamp.with_timezone(&Utc) < window_start {
            continue;
        }
        let Some((budget, adaptive)) = entry
            .details
            .as_deref()
            .and_then(pack_budget_from_audit_details)
        else {
            continue;
        };
        report.total_invocations = report.total_invocations.saturating_add(1);
        if adaptive {
            report.adaptive_invocations = report.adaptive_invocations.saturating_add(1);
        } else {
            report.non_adaptive_invocations = report.non_adaptive_invocations.saturating_add(1);
        }
        match budget {
            0..=999 => report.below_one_k = report.below_one_k.saturating_add(1),
            1_000..=1_999 => report.one_to_two_k = report.one_to_two_k.saturating_add(1),
            2_000..=3_999 => report.two_to_four_k = report.two_to_four_k.saturating_add(1),
            4_000..=7_999 => report.four_to_eight_k = report.four_to_eight_k.saturating_add(1),
            _ => report.eight_k_plus = report.eight_k_plus.saturating_add(1),
        }
    }
    report
}

fn pack_budget_from_audit_details(details: &str) -> Option<(u32, bool)> {
    let value = serde_json::from_str::<serde_json::Value>(details).ok()?;
    let budget = value
        .get("budget")
        .or_else(|| value.get("maxTokens"))
        .and_then(serde_json::Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())?;
    let adaptive = value
        .get("adaptiveBudget")
        .and_then(|adaptive| adaptive.get("adaptive"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    Some((budget, adaptive))
}

fn gather_qos_posture(workspace_path: Option<&Path>) -> super::qos::QosLaneSummary {
    let workspace = workspace_path.unwrap_or_else(|| Path::new("."));
    let workspace_identity = workspace
        .to_str()
        .filter(|value| !value.is_empty())
        .unwrap_or(".");
    let now_epoch_ms = Utc::now().timestamp_millis().try_into().unwrap_or_default();
    super::qos::summarize_qos_lane_registry(workspace, workspace_identity, now_epoch_ms)
}

fn gather_host_calibration_status(
    workspace_path: Option<&Path>,
) -> Option<HostCalibrationPostureReport> {
    let workspace = workspace_path?;
    let runtime = super::profile::runtime_profile_for_workspace(workspace);
    Some(gather_host_calibration_posture(
        workspace,
        runtime.active_profile,
    ))
}

#[must_use]
pub fn gather_rch_verify_ledger_status(
    workspace_path: Option<&Path>,
) -> RchVerifyLedgerStatusReport {
    gather_rch_verify_ledger_status_with_connection(workspace_path, None)
}

#[must_use]
pub fn gather_rch_verify_ledger_status_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> RchVerifyLedgerStatusReport {
    let Some(workspace_path) = workspace_path else {
        return RchVerifyLedgerStatusReport::not_inspected();
    };
    let database_path = workspace_database_path(workspace_path);
    if !database_path.exists() {
        return RchVerifyLedgerStatusReport::not_initialized();
    }

    let owned_connection;
    let connection = if let Some(connection) = connection {
        connection
    } else {
        // bd-xa6ud / bd-wswg0: even a read-only open writes the store's
        // sidecars; leave an empty or damaged store untouched.
        if super::doctor::database_unreadable(workspace_path).is_some() {
            return RchVerifyLedgerStatusReport::unavailable(
                "unavailable",
                "ee doctor --workspace . --json",
                "The RCH verifier ledger database could not be opened.",
            );
        }
        match DbConnection::open_file_read_only(&database_path) {
            Ok(connection) => {
                owned_connection = connection;
                &owned_connection
            }
            Err(_) => {
                return RchVerifyLedgerStatusReport::unavailable(
                    "unavailable",
                    "ee doctor --workspace . --json",
                    "The RCH verifier ledger database could not be opened.",
                );
            }
        }
    };
    let workspace_id = bound_status_workspace_id(connection, workspace_path);
    summarize_rch_verify_ledger_status(connection, &workspace_id, &Utc::now().to_rfc3339())
        .unwrap_or_else(|_| {
            RchVerifyLedgerStatusReport::unavailable(
                "unavailable",
                "ee verify rch blockers --workspace . --json",
                "The RCH verifier ledger could not be queried.",
            )
        })
}

#[must_use]
pub fn gather_rch_worker_pressure(workspace_path: Option<&Path>) -> RchWorkerPressureReport {
    let runner = SourceRunSwarmBriefRunner::new(SourceRunKind::Rch);
    gather_rch_worker_pressure_with_runner(&runner, workspace_path)
}

#[must_use]
pub fn gather_rch_worker_pressure_with_runner<R: SwarmBriefCommandRunner>(
    runner: &R,
    workspace_path: Option<&Path>,
) -> RchWorkerPressureReport {
    let workspace = workspace_path.unwrap_or_else(|| Path::new("."));
    let args = ["status", "--workers", "--jobs", "--json"];
    runner
        .run("rch", &args, workspace, RCH_WORKER_PRESSURE_TIMEOUT_MS)
        .ok()
        .and_then(|output| parse_rch_worker_pressure_report(&output.stdout).ok())
        .unwrap_or_else(RchWorkerPressureReport::pressure_unknown)
}

fn gather_tailscale_local_report() -> Option<TailscaleLocalReport> {
    if !mesh_enabled_for_tailscale_probe() {
        return None;
    }

    let timeout_ms = tailscale_probe_timeout_ms_from_env_value(
        read_env_var(EnvVar::TailscaleProbeTimeoutMs).as_deref(),
    );
    let mut config = TailscaleCliProbeConfig::mesh_enabled();
    config.timeout_ms = timeout_ms;
    config.binary_override = read_env_var(EnvVar::TailscaleBinaryOverride).map(PathBuf::from);
    config.platform_hint = current_tailscale_platform();

    let mut socket_config = TailscaleSocketProbeConfig::mesh_enabled();
    socket_config.timeout_ms = timeout_ms;
    socket_config.platform_hint = current_tailscale_platform();
    apply_tailscale_socket_override(
        &mut socket_config,
        read_env_var(EnvVar::TailscaleProbeSocketOverride),
    );

    let mut socket_runner = SystemTailscaleSocketProbeRunner;
    let mut cli_runner = SystemTailscaleCliProbeRunner;
    Some(probe_tailscale_local_with_runners(
        &socket_config,
        &config,
        &mut socket_runner,
        &mut cli_runner,
    ))
}

fn apply_tailscale_socket_override(
    config: &mut TailscaleSocketProbeConfig,
    override_path: Option<String>,
) {
    let Some(override_path) = override_path
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    else {
        return;
    };

    config.socket_candidates = vec![PathBuf::from(override_path)];
}

fn mesh_enabled_for_tailscale_probe() -> bool {
    read_env_var(EnvVar::MeshEnabled)
        .as_deref()
        .is_some_and(matches_truthy_env)
}

fn matches_truthy_env(value: &str) -> bool {
    parse_env_bool_flag(value).unwrap_or(false)
}

fn current_tailscale_platform() -> TailscalePlatform {
    if cfg!(target_os = "linux") {
        TailscalePlatform::Linux
    } else if cfg!(target_os = "macos") {
        TailscalePlatform::MacosOpen
    } else if cfg!(target_os = "windows") {
        TailscalePlatform::Windows
    } else {
        TailscalePlatform::Other
    }
}

fn push_tailscale_local_degradations(
    degradations: &mut Vec<DegradationReport>,
    report: &TailscaleLocalReport,
) {
    for degradation in &report.degradations {
        degradations.push(tailscale_degradation_report(degradation.code));
    }
}

fn push_shard_fanout_degradations(
    degradations: &mut Vec<DegradationReport>,
    report: &ShardFanoutStatusReport,
) {
    for degradation in &report.degraded {
        degradations.push(DegradationReport {
            code: degradation.code,
            severity: degradation.severity,
            message: degradation.message,
            repair: degradation.repair,
        });
    }
}

fn tailscale_degradation_report(code: &'static str) -> DegradationReport {
    match code {
        TAILSCALE_NOT_INSTALLED_CODE => DegradationReport {
            code: TAILSCALE_NOT_INSTALLED_CODE,
            severity: "warning",
            message: "Tailscale binary and local daemon socket were not found.",
            repair: "Install Tailscale, then run tailscale up if you want optional mesh memory.",
        },
        TAILSCALE_DAEMON_UNREACHABLE_CODE => DegradationReport {
            code: TAILSCALE_DAEMON_UNREACHABLE_CODE,
            severity: "warning",
            message: "Tailscale daemon was not reachable.",
            repair: "Run tailscale status and inspect the local tailscaled service.",
        },
        TAILSCALE_NOT_AUTHENTICATED_CODE => DegradationReport {
            code: TAILSCALE_NOT_AUTHENTICATED_CODE,
            severity: "warning",
            message: "Tailscale daemon is running but this node is not authenticated.",
            repair: "Run tailscale up.",
        },
        TAILSCALE_BINARY_INAUTHENTIC_CODE => DegradationReport {
            code: TAILSCALE_BINARY_INAUTHENTIC_CODE,
            severity: "high",
            message: "Tailscale binary authenticity check failed.",
            repair: "Run which tailscale, verify provenance, and reinstall Tailscale if needed.",
        },
        TAILSCALE_SHIELDS_UP_CODE => DegradationReport {
            code: TAILSCALE_SHIELDS_UP_CODE,
            severity: "warning",
            message: "Tailscale shields-up mode is enabled; peers cannot initiate discovery.",
            repair: "Run tailscale set --shields-up=false if you want symmetric mesh discovery.",
        },
        TAILSCALE_PROBE_TIMEOUT_CODE => DegradationReport {
            code: TAILSCALE_PROBE_TIMEOUT_CODE,
            severity: "warning",
            message: "Tailscale probe exceeded its configured timeout budget.",
            repair: "Run tailscale status directly or raise EE_TAILSCALE_PROBE_TIMEOUT_MS.",
        },
        _ => DegradationReport {
            code: TAILSCALE_PROBE_UNAVAILABLE_CODE,
            severity: "info",
            message: "Tailscale probe skipped because mesh is disabled.",
            repair: "Set EE_MESH_ENABLED=1 to enable optional mesh-memory probes.",
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn status_posture_report(
    options: &StatusOptions,
    capabilities: &CapabilityReport,
    memory_health: &MemoryHealthReport,
    curation_health: &CurationHealthReport,
    feedback_health: &FeedbackHealthReport,
    singleflight_posture: &SingleFlightPostureReport,
    flight_recorder: &FlightRecorderStatusReport,
    rch_worker_pressure: &RchWorkerPressureReport,
    graph_compute: &GraphComputeReport,
    shard_fanout: &ShardFanoutStatusReport,
    derived_assets: &[DerivedAssetReport],
    degradations: &[DegradationReport],
    search_semantic: SearchSemanticPosture,
) -> WorkspacePostureReport {
    let workspace_path = options.workspace_path.as_deref();
    let write_replay_required =
        workspace_path.is_some_and(super::write_owner::workspace_write_replay_required);
    let identity_mismatch = degradations
        .iter()
        .any(|entry| entry.code == super::workspace::WORKSPACE_IDENTITY_MISMATCH_CODE);
    let storage_status = if identity_mismatch {
        SubsystemPostureStatus::DegradedRecoverable
    } else {
        storage_posture_status(capabilities.storage, workspace_path, write_replay_required)
    };
    let search_status = if identity_mismatch {
        SubsystemPostureStatus::DegradedRecoverable
    } else {
        search_posture_status(capabilities.search, storage_status, search_semantic)
    };
    let graph_status = graph_compute_posture_status(graph_compute.status);
    let rch_worker_pressure_status = rch_worker_pressure_posture_status(rch_worker_pressure);

    let subsystems = vec![
        posture_row(
            "runtime",
            capability_posture_status(capabilities.runtime, workspace_path),
            None,
            None,
        ),
        posture_row(
            "storage",
            storage_status,
            if identity_mismatch {
                Some(super::workspace::WORKSPACE_IDENTITY_MISMATCH_CODE)
            } else {
                storage_posture_reason(capabilities.storage, workspace_path, write_replay_required)
            },
            if identity_mismatch {
                Some(super::workspace::WORKSPACE_IDENTITY_MISMATCH_INSPECT)
            } else {
                storage_posture_fallback(capabilities.storage, workspace_path)
            },
        ),
        posture_row(
            "shard_fanout",
            shard_fanout_posture_status(shard_fanout.posture),
            shard_fanout_posture_reason(shard_fanout),
            shard_fanout_posture_fallback(shard_fanout),
        ),
        posture_row(
            "search",
            search_status,
            if identity_mismatch {
                Some(super::workspace::WORKSPACE_IDENTITY_MISMATCH_CODE)
            } else {
                search_posture_reason(capabilities.search, storage_status, search_semantic)
            },
            if identity_mismatch {
                Some(super::workspace::WORKSPACE_IDENTITY_MISMATCH_INSPECT)
            } else {
                search_posture_fallback(capabilities.search, storage_status, search_semantic)
            },
        ),
        posture_row(
            "memory",
            memory_posture_status(memory_health.status, workspace_path),
            memory_posture_reason(memory_health.status, workspace_path),
            memory_posture_fallback(memory_health.status, workspace_path),
        ),
        posture_row(
            "graph_compute",
            graph_status,
            graph_compute_posture_reason(graph_compute.status),
            graph_compute_posture_fallback(graph_compute.status),
        ),
        posture_row(
            "pack",
            pack_posture_status(storage_status, search_status),
            if identity_mismatch {
                Some(super::workspace::WORKSPACE_IDENTITY_MISMATCH_CODE)
            } else {
                pack_posture_reason(storage_status, search_status)
            },
            if identity_mismatch {
                Some(super::workspace::WORKSPACE_IDENTITY_MISMATCH_INSPECT)
            } else {
                pack_posture_fallback(
                    storage_status,
                    search_status,
                    search_posture_fallback(capabilities.search, storage_status, search_semantic),
                )
            },
        ),
        posture_row(
            "curate",
            curation_posture_status(curation_health.status, storage_status),
            curation_posture_reason(curation_health.status, storage_status),
            curation_posture_fallback(curation_health.status, storage_status),
        ),
        posture_row(
            "feedback",
            feedback_posture_status(feedback_health.status, storage_status),
            feedback_posture_reason(feedback_health.status, storage_status),
            feedback_posture_fallback(feedback_health.status, storage_status),
        ),
        posture_row(
            "singleflight",
            singleflight_posture_status(singleflight_posture),
            singleflight_posture_reason(singleflight_posture),
            singleflight_posture_fallback(singleflight_posture),
        ),
        if matches!(flight_recorder.posture, FlightRecorderPosture::NotCollected) {
            posture_row_not_collected("flight_recorder")
        } else {
            posture_row(
                "flight_recorder",
                flight_recorder_posture_status(flight_recorder),
                flight_recorder.reason,
                flight_recorder.repair,
            )
        },
        if rch_worker_pressure.status == "not_collected" {
            posture_row_not_collected("rch_worker_pressure")
        } else {
            posture_row(
                "rch_worker_pressure",
                rch_worker_pressure_status,
                rch_worker_pressure_posture_reason(rch_worker_pressure),
                rch_worker_pressure_posture_fallback(rch_worker_pressure),
            )
        },
        posture_row(
            "maintenance",
            maintenance_posture_status(derived_assets),
            maintenance_posture_reason(derived_assets),
            maintenance_posture_fallback(derived_assets),
        ),
        posture_row(
            "agent_detection",
            capability_posture_status(capabilities.agent_detection, workspace_path),
            None,
            None,
        ),
    ];
    let operation_status = SubsystemPostureStatus::aggregate(&[
        operation_posture_status(capabilities),
        rch_worker_pressure_status,
    ]);
    let mut subsystems_used = vec![
        "runtime",
        "storage",
        "shard_fanout",
        "search",
        "memory",
        "graph_compute",
        "curate",
        "feedback",
        "singleflight",
    ];
    let mut subsystems_skipped = vec!["pack"];
    if options.probe_mode.includes_external() {
        subsystems_used.extend(["flight_recorder", "rch_worker_pressure"]);
    } else {
        subsystems_skipped.extend(["flight_recorder", "rch_worker_pressure"]);
    }
    subsystems_used.extend(["maintenance", "agent_detection"]);
    let operation = OperationPostureReport {
        status: operation_status,
        subsystems_used,
        subsystems_skipped,
        degradations_applied: degradations
            .iter()
            .map(|degradation| degradation.code)
            .collect(),
    };

    // ADR 0081 / bd-1et0v.12: the top-line `overall` aggregates CORE subsystems
    // only (runtime/storage/search/memory/pack). Advisory subsystem rows above
    // (graph_compute, rch_worker_pressure, shard_fanout, flight_recorder,
    // singleflight, maintenance, agent_detection, curate, feedback) stay visible
    // but never flip the top-line — keeping `ee status` green on a working store
    // and consistent with `ee doctor`.
    WorkspacePostureReport::new_core_overall(subsystems, operation)
}

fn posture_row(
    id: &'static str,
    status: SubsystemPostureStatus,
    reason: Option<&'static str>,
    fallback: Option<&'static str>,
) -> SubsystemPostureReport {
    let mut row =
        SubsystemPostureReport::new(id, status).with_checks_passed(checks_passed_for(status));
    if let Some(reason) = reason {
        row = row.with_reason(reason);
    }
    if let Some(fallback) = fallback {
        row = row.with_fallback(fallback);
    }
    row
}

fn posture_row_not_collected(id: &'static str) -> SubsystemPostureReport {
    SubsystemPostureReport::new(id, SubsystemPostureStatus::Ok).with_reason("not_collected")
}

const fn checks_passed_for(status: SubsystemPostureStatus) -> u32 {
    match status {
        SubsystemPostureStatus::Ok => 1,
        SubsystemPostureStatus::DegradedRecoverable
        | SubsystemPostureStatus::DegradedRequired
        | SubsystemPostureStatus::Blocked
        | SubsystemPostureStatus::Unimplemented
        | SubsystemPostureStatus::Initializing => 0,
    }
}

const fn operation_posture_status(capabilities: &CapabilityReport) -> SubsystemPostureStatus {
    if matches!(capabilities.runtime, CapabilityStatus::Ready)
        && matches!(capabilities.agent_detection, CapabilityStatus::Ready)
    {
        SubsystemPostureStatus::Ok
    } else {
        SubsystemPostureStatus::DegradedRecoverable
    }
}

const fn capability_posture_status(
    status: CapabilityStatus,
    workspace_path: Option<&Path>,
) -> SubsystemPostureStatus {
    match status {
        CapabilityStatus::Ready => SubsystemPostureStatus::Ok,
        CapabilityStatus::Pending if workspace_path.is_none() => {
            SubsystemPostureStatus::Initializing
        }
        CapabilityStatus::Pending => SubsystemPostureStatus::Initializing,
        CapabilityStatus::Degraded => SubsystemPostureStatus::DegradedRequired,
        CapabilityStatus::Unimplemented => SubsystemPostureStatus::Unimplemented,
    }
}

const fn storage_posture_status(
    status: CapabilityStatus,
    workspace_path: Option<&Path>,
    write_replay_required: bool,
) -> SubsystemPostureStatus {
    if write_replay_required {
        return SubsystemPostureStatus::DegradedRecoverable;
    }
    match status {
        CapabilityStatus::Ready => SubsystemPostureStatus::Ok,
        CapabilityStatus::Pending if workspace_path.is_none() => {
            SubsystemPostureStatus::Initializing
        }
        CapabilityStatus::Pending => SubsystemPostureStatus::Blocked,
        CapabilityStatus::Degraded => SubsystemPostureStatus::DegradedRequired,
        CapabilityStatus::Unimplemented => SubsystemPostureStatus::Unimplemented,
    }
}

const fn storage_posture_reason(
    status: CapabilityStatus,
    workspace_path: Option<&Path>,
    write_replay_required: bool,
) -> Option<&'static str> {
    if write_replay_required {
        return Some("uncommitted_write_replay_required");
    }
    match status {
        CapabilityStatus::Ready => None,
        CapabilityStatus::Pending if workspace_path.is_none() => Some("workspace_not_selected"),
        CapabilityStatus::Pending => Some("storage_not_initialized"),
        CapabilityStatus::Degraded => Some("storage_degraded"),
        CapabilityStatus::Unimplemented => Some("storage_unimplemented"),
    }
}

const fn storage_posture_fallback(
    status: CapabilityStatus,
    workspace_path: Option<&Path>,
) -> Option<&'static str> {
    match status {
        CapabilityStatus::Ready => None,
        CapabilityStatus::Pending if workspace_path.is_none() => {
            Some("ee status --workspace . --json")
        }
        CapabilityStatus::Pending => Some("ee init --workspace ."),
        CapabilityStatus::Degraded => Some("ee doctor --json"),
        CapabilityStatus::Unimplemented => Some("use a binary built with storage support"),
    }
}

const fn shard_fanout_posture_status(posture: ShardFanoutPosture) -> SubsystemPostureStatus {
    match posture {
        ShardFanoutPosture::Disabled | ShardFanoutPosture::Enabled => SubsystemPostureStatus::Ok,
        ShardFanoutPosture::MigrationRequired => SubsystemPostureStatus::DegradedRequired,
        ShardFanoutPosture::Degraded => SubsystemPostureStatus::DegradedRequired,
        ShardFanoutPosture::NotInspected => SubsystemPostureStatus::Initializing,
    }
}

fn shard_fanout_posture_reason(report: &ShardFanoutStatusReport) -> Option<&'static str> {
    match report.posture {
        ShardFanoutPosture::Disabled => Some("shard_fanout_disabled"),
        ShardFanoutPosture::Enabled => None,
        ShardFanoutPosture::MigrationRequired => Some("shard_fanout_migration_required"),
        ShardFanoutPosture::Degraded => report.degraded.first().map(|entry| entry.code),
        ShardFanoutPosture::NotInspected => Some("workspace_not_selected"),
    }
}

fn shard_fanout_posture_fallback(report: &ShardFanoutStatusReport) -> Option<&'static str> {
    match report.posture {
        ShardFanoutPosture::Disabled | ShardFanoutPosture::Enabled => None,
        ShardFanoutPosture::MigrationRequired | ShardFanoutPosture::Degraded => {
            report.recovery.first().map(|action| action.command)
        }
        ShardFanoutPosture::NotInspected => Some("ee status --workspace . --json"),
    }
}

const fn search_posture_status(
    status: CapabilityStatus,
    storage_status: SubsystemPostureStatus,
    semantic: SearchSemanticPosture,
) -> SubsystemPostureStatus {
    match status {
        // A healthy index is not a ready search subsystem when the only arm
        // that can run is lexical. "Ready" has to mean ready
        // (bd-status-search-lexical-honesty-ejdpo).
        CapabilityStatus::Ready => match semantic {
            SearchSemanticPosture::LexicalOnly => SubsystemPostureStatus::DegradedRecoverable,
            // ADR 0081 D1: an honest hash fallback is usable and must not
            // degrade the core row (and through it `pack` and `overall`). It
            // is reported in `degraded[]` instead (bd-rzfov).
            SearchSemanticPosture::HashFallback
            | SearchSemanticPosture::Available
            | SearchSemanticPosture::NotProbed => SubsystemPostureStatus::Ok,
        },
        CapabilityStatus::Pending => SubsystemPostureStatus::Initializing,
        CapabilityStatus::Degraded
            if matches!(
                storage_status,
                SubsystemPostureStatus::Blocked | SubsystemPostureStatus::DegradedRequired
            ) =>
        {
            SubsystemPostureStatus::DegradedRequired
        }
        CapabilityStatus::Degraded => SubsystemPostureStatus::DegradedRecoverable,
        CapabilityStatus::Unimplemented => SubsystemPostureStatus::Unimplemented,
    }
}

const fn search_posture_reason(
    status: CapabilityStatus,
    storage_status: SubsystemPostureStatus,
    semantic: SearchSemanticPosture,
) -> Option<&'static str> {
    match status {
        CapabilityStatus::Ready => match semantic {
            SearchSemanticPosture::LexicalOnly => Some(SEARCH_LEXICAL_ONLY_REASON),
            SearchSemanticPosture::HashFallback
            | SearchSemanticPosture::Available
            | SearchSemanticPosture::NotProbed => None,
        },
        CapabilityStatus::Pending
            if matches!(
                storage_status,
                SubsystemPostureStatus::Blocked
                    | SubsystemPostureStatus::DegradedRequired
                    | SubsystemPostureStatus::Initializing
            ) =>
        {
            Some("waiting_for_storage")
        }
        CapabilityStatus::Pending => Some("search_initializing"),
        CapabilityStatus::Degraded => Some("search_index_degraded"),
        CapabilityStatus::Unimplemented => Some("search_unimplemented"),
    }
}

const fn search_posture_fallback(
    status: CapabilityStatus,
    storage_status: SubsystemPostureStatus,
    semantic: SearchSemanticPosture,
) -> Option<&'static str> {
    match status {
        CapabilityStatus::Ready => match semantic {
            SearchSemanticPosture::LexicalOnly => Some(SEARCH_LEXICAL_ONLY_REPAIR),
            SearchSemanticPosture::HashFallback
            | SearchSemanticPosture::Available
            | SearchSemanticPosture::NotProbed => None,
        },
        CapabilityStatus::Pending
            if matches!(
                storage_status,
                SubsystemPostureStatus::Blocked | SubsystemPostureStatus::DegradedRequired
            ) =>
        {
            Some("ee init --workspace .")
        }
        CapabilityStatus::Pending => Some("ee index status --workspace . --json"),
        CapabilityStatus::Degraded => Some("ee index status --workspace . --json"),
        CapabilityStatus::Unimplemented => Some("use a binary built with search support enabled"),
    }
}

const fn graph_compute_posture_status(status: GraphComputeStatus) -> SubsystemPostureStatus {
    match status {
        GraphComputeStatus::Available => SubsystemPostureStatus::Ok,
        GraphComputeStatus::Degraded => SubsystemPostureStatus::DegradedRecoverable,
        GraphComputeStatus::Unavailable => SubsystemPostureStatus::Unimplemented,
    }
}

const fn graph_compute_posture_reason(status: GraphComputeStatus) -> Option<&'static str> {
    match status {
        GraphComputeStatus::Available => None,
        GraphComputeStatus::Degraded => Some("graph_compute_degraded"),
        GraphComputeStatus::Unavailable => Some("graph_compute_unimplemented"),
    }
}

const fn graph_compute_posture_fallback(status: GraphComputeStatus) -> Option<&'static str> {
    match status {
        GraphComputeStatus::Available => None,
        GraphComputeStatus::Degraded => Some("ee doctor --json"),
        GraphComputeStatus::Unavailable => Some("use a binary built with graph support enabled"),
    }
}

const fn pack_posture_status(
    storage_status: SubsystemPostureStatus,
    search_status: SubsystemPostureStatus,
) -> SubsystemPostureStatus {
    match storage_status {
        SubsystemPostureStatus::Blocked => SubsystemPostureStatus::Blocked,
        SubsystemPostureStatus::DegradedRequired => SubsystemPostureStatus::DegradedRequired,
        SubsystemPostureStatus::Initializing => SubsystemPostureStatus::Initializing,
        SubsystemPostureStatus::Unimplemented => SubsystemPostureStatus::Unimplemented,
        SubsystemPostureStatus::Ok | SubsystemPostureStatus::DegradedRecoverable => {
            match search_status {
                SubsystemPostureStatus::Ok => SubsystemPostureStatus::Ok,
                SubsystemPostureStatus::Blocked => SubsystemPostureStatus::Blocked,
                SubsystemPostureStatus::DegradedRequired => {
                    SubsystemPostureStatus::DegradedRequired
                }
                SubsystemPostureStatus::DegradedRecoverable
                | SubsystemPostureStatus::Unimplemented => {
                    SubsystemPostureStatus::DegradedRecoverable
                }
                SubsystemPostureStatus::Initializing => SubsystemPostureStatus::Initializing,
            }
        }
    }
}

const fn pack_posture_reason(
    storage_status: SubsystemPostureStatus,
    search_status: SubsystemPostureStatus,
) -> Option<&'static str> {
    match pack_posture_status(storage_status, search_status) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Blocked => Some("pack_blocked_by_storage"),
        SubsystemPostureStatus::DegradedRequired => Some("pack_requires_storage_repair"),
        SubsystemPostureStatus::DegradedRecoverable => Some("pack_uses_degraded_search"),
        SubsystemPostureStatus::Unimplemented => Some("pack_dependency_unimplemented"),
        SubsystemPostureStatus::Initializing => Some("pack_waiting_for_workspace"),
    }
}

const fn pack_posture_fallback(
    storage_status: SubsystemPostureStatus,
    search_status: SubsystemPostureStatus,
    search_repair: Option<&'static str>,
) -> Option<&'static str> {
    match pack_posture_status(storage_status, search_status) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Blocked | SubsystemPostureStatus::Initializing => {
            Some("ee init --workspace .")
        }
        SubsystemPostureStatus::DegradedRequired => Some("ee doctor --json"),
        // Degraded search also includes an inspection that could not acquire
        // a generation lease. Establish health before recommending a rebuild.
        SubsystemPostureStatus::DegradedRecoverable => match search_repair {
            Some(repair) => Some(repair),
            None => Some(SEARCH_INDEX_STATUS_COMMAND),
        },
        SubsystemPostureStatus::Unimplemented => {
            Some("use a binary built with required pack dependencies")
        }
    }
}

const fn memory_posture_status(
    status: MemoryHealthStatus,
    workspace_path: Option<&Path>,
) -> SubsystemPostureStatus {
    match status {
        MemoryHealthStatus::Healthy | MemoryHealthStatus::Empty => SubsystemPostureStatus::Ok,
        MemoryHealthStatus::Degraded => SubsystemPostureStatus::DegradedRecoverable,
        MemoryHealthStatus::Unavailable if workspace_path.is_none() => {
            SubsystemPostureStatus::Initializing
        }
        MemoryHealthStatus::Unavailable => SubsystemPostureStatus::Blocked,
    }
}

const fn memory_posture_reason(
    status: MemoryHealthStatus,
    workspace_path: Option<&Path>,
) -> Option<&'static str> {
    match memory_posture_status(status, workspace_path) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Initializing => Some("memory_waiting_for_workspace"),
        SubsystemPostureStatus::DegradedRecoverable => Some("memory_health_degraded"),
        SubsystemPostureStatus::Blocked => Some("memory_unavailable"),
        SubsystemPostureStatus::DegradedRequired => Some("memory_repair_required"),
        SubsystemPostureStatus::Unimplemented => Some("memory_unimplemented"),
    }
}

const fn memory_posture_fallback(
    status: MemoryHealthStatus,
    workspace_path: Option<&Path>,
) -> Option<&'static str> {
    match memory_posture_status(status, workspace_path) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Initializing => Some("ee status --workspace . --json"),
        SubsystemPostureStatus::DegradedRecoverable => Some("ee memory list --workspace . --json"),
        SubsystemPostureStatus::Blocked => Some("ee init --workspace ."),
        SubsystemPostureStatus::DegradedRequired => Some("ee doctor --json"),
        SubsystemPostureStatus::Unimplemented => Some("use a binary built with memory support"),
    }
}

const fn curation_posture_status(
    status: CurationHealthStatus,
    storage_status: SubsystemPostureStatus,
) -> SubsystemPostureStatus {
    match status {
        CurationHealthStatus::Healthy
        | CurationHealthStatus::Empty
        | CurationHealthStatus::NotInspected => SubsystemPostureStatus::Ok,
        CurationHealthStatus::Due | CurationHealthStatus::Degraded => {
            SubsystemPostureStatus::DegradedRecoverable
        }
        CurationHealthStatus::Escalated => SubsystemPostureStatus::DegradedRequired,
        CurationHealthStatus::Unavailable
            if matches!(
                storage_status,
                SubsystemPostureStatus::Blocked | SubsystemPostureStatus::Initializing
            ) =>
        {
            SubsystemPostureStatus::Initializing
        }
        CurationHealthStatus::Unavailable => SubsystemPostureStatus::DegradedRecoverable,
    }
}

const fn curation_posture_reason(
    status: CurationHealthStatus,
    storage_status: SubsystemPostureStatus,
) -> Option<&'static str> {
    match curation_posture_status(status, storage_status) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Initializing => Some("curation_waiting_for_storage"),
        SubsystemPostureStatus::DegradedRecoverable => Some("curation_attention_available"),
        SubsystemPostureStatus::DegradedRequired => Some("curation_escalated"),
        SubsystemPostureStatus::Blocked => Some("curation_blocked"),
        SubsystemPostureStatus::Unimplemented => Some("curation_unimplemented"),
    }
}

const fn curation_posture_fallback(
    status: CurationHealthStatus,
    storage_status: SubsystemPostureStatus,
) -> Option<&'static str> {
    match curation_posture_status(status, storage_status) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Initializing => Some("ee init --workspace ."),
        SubsystemPostureStatus::DegradedRecoverable => {
            Some("ee curate candidates --workspace . --json")
        }
        SubsystemPostureStatus::DegradedRequired => {
            Some("ee curate candidates --workspace . --json")
        }
        SubsystemPostureStatus::Blocked => Some("ee doctor --json"),
        SubsystemPostureStatus::Unimplemented => Some("use a binary built with curation support"),
    }
}

const fn feedback_posture_status(
    status: FeedbackHealthStatus,
    storage_status: SubsystemPostureStatus,
) -> SubsystemPostureStatus {
    match status {
        FeedbackHealthStatus::Healthy | FeedbackHealthStatus::NotInspected => {
            SubsystemPostureStatus::Ok
        }
        FeedbackHealthStatus::ReviewQueued => SubsystemPostureStatus::DegradedRecoverable,
        FeedbackHealthStatus::Unavailable
            if matches!(
                storage_status,
                SubsystemPostureStatus::Blocked | SubsystemPostureStatus::Initializing
            ) =>
        {
            SubsystemPostureStatus::Initializing
        }
        FeedbackHealthStatus::Unavailable => SubsystemPostureStatus::DegradedRecoverable,
    }
}

const fn feedback_posture_reason(
    status: FeedbackHealthStatus,
    storage_status: SubsystemPostureStatus,
) -> Option<&'static str> {
    match feedback_posture_status(status, storage_status) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Initializing => Some("feedback_waiting_for_storage"),
        SubsystemPostureStatus::DegradedRecoverable => Some("feedback_review_available"),
        SubsystemPostureStatus::DegradedRequired => Some("feedback_repair_required"),
        SubsystemPostureStatus::Blocked => Some("feedback_blocked"),
        SubsystemPostureStatus::Unimplemented => Some("feedback_unimplemented"),
    }
}

const fn feedback_posture_fallback(
    status: FeedbackHealthStatus,
    storage_status: SubsystemPostureStatus,
) -> Option<&'static str> {
    match feedback_posture_status(status, storage_status) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Initializing => Some("ee init --workspace ."),
        SubsystemPostureStatus::DegradedRecoverable => {
            Some("ee outcome quarantine list --workspace . --json")
        }
        SubsystemPostureStatus::DegradedRequired | SubsystemPostureStatus::Blocked => {
            Some("ee doctor --json")
        }
        SubsystemPostureStatus::Unimplemented => Some("use a binary built with feedback support"),
    }
}

fn singleflight_posture_status(report: &SingleFlightPostureReport) -> SubsystemPostureStatus {
    match report.status.as_str() {
        "state_poisoned" | "observed_failures" => SubsystemPostureStatus::DegradedRecoverable,
        "active" | "idle" => SubsystemPostureStatus::Ok,
        _ => SubsystemPostureStatus::Initializing,
    }
}

fn singleflight_posture_reason(report: &SingleFlightPostureReport) -> Option<&'static str> {
    match singleflight_posture_status(report) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Initializing => Some("singleflight_surface_unconfigured"),
        SubsystemPostureStatus::DegradedRecoverable => Some("singleflight_observed_failures"),
        SubsystemPostureStatus::DegradedRequired => Some("singleflight_repair_required"),
        SubsystemPostureStatus::Blocked => Some("singleflight_blocked"),
        SubsystemPostureStatus::Unimplemented => Some("singleflight_unimplemented"),
    }
}

fn singleflight_posture_fallback(report: &SingleFlightPostureReport) -> Option<&'static str> {
    match singleflight_posture_status(report) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::Initializing => {
            Some("rerun a read-heavy command with matching keys")
        }
        SubsystemPostureStatus::DegradedRecoverable => {
            Some("inspect status singleFlight counts before rerunning duplicate work")
        }
        SubsystemPostureStatus::DegradedRequired | SubsystemPostureStatus::Blocked => {
            Some("ee doctor --json")
        }
        SubsystemPostureStatus::Unimplemented => {
            Some("enable a single-flight surface before expecting coalescing")
        }
    }
}

const fn flight_recorder_posture_status(
    report: &FlightRecorderStatusReport,
) -> SubsystemPostureStatus {
    match report.posture {
        FlightRecorderPosture::NotCollected
        | FlightRecorderPosture::Disabled
        | FlightRecorderPosture::Enabled => SubsystemPostureStatus::Ok,
        FlightRecorderPosture::RetentionOutOfRange
        | FlightRecorderPosture::DirectoryUnwritable
        | FlightRecorderPosture::DirectoryInsideGit => SubsystemPostureStatus::DegradedRequired,
    }
}

fn rch_worker_pressure_posture_status(report: &RchWorkerPressureReport) -> SubsystemPostureStatus {
    match report.status.as_str() {
        "pressure_clear" | "pressure_unknown" | "not_collected" => SubsystemPostureStatus::Ok,
        "healthy_but_pressure_blocked" | "pressure_policy_denied" => {
            SubsystemPostureStatus::DegradedRequired
        }
        "telemetry_stale" | "pressure_degraded" => SubsystemPostureStatus::DegradedRecoverable,
        _ => SubsystemPostureStatus::Initializing,
    }
}

fn rch_worker_pressure_posture_reason(report: &RchWorkerPressureReport) -> Option<&'static str> {
    match report.status.as_str() {
        "pressure_clear" | "pressure_unknown" | "not_collected" => None,
        "healthy_but_pressure_blocked" => Some("rch_workers_blocked_by_pressure"),
        "pressure_policy_denied" => Some("rch_worker_admission_policy_denied"),
        "telemetry_stale" => Some("rch_worker_pressure_telemetry_stale"),
        "pressure_degraded" => Some("rch_worker_pressure_degraded"),
        _ => Some("rch_worker_pressure_unrecognized"),
    }
}

fn rch_worker_pressure_posture_fallback(report: &RchWorkerPressureReport) -> Option<&'static str> {
    match report.status.as_str() {
        "pressure_clear" | "pressure_unknown" | "not_collected" => None,
        "healthy_but_pressure_blocked"
        | "pressure_policy_denied"
        | "telemetry_stale"
        | "pressure_degraded" => Some(RCH_WORKER_PRESSURE_COMMAND),
        _ => Some(RCH_WORKER_PRESSURE_COMMAND),
    }
}

fn maintenance_posture_status(assets: &[DerivedAssetReport]) -> SubsystemPostureStatus {
    let statuses = assets
        .iter()
        .map(|asset| match asset.status {
            DerivedAssetStatus::Current
            | DerivedAssetStatus::Empty
            | DerivedAssetStatus::NotInspected => SubsystemPostureStatus::Ok,
            DerivedAssetStatus::Stale
            | DerivedAssetStatus::Missing
            | DerivedAssetStatus::Corrupt => SubsystemPostureStatus::DegradedRecoverable,
            DerivedAssetStatus::Unavailable => SubsystemPostureStatus::DegradedRecoverable,
            DerivedAssetStatus::Unimplemented => SubsystemPostureStatus::Unimplemented,
        })
        .collect::<Vec<_>>();
    SubsystemPostureStatus::aggregate(&statuses)
}

fn maintenance_posture_reason(assets: &[DerivedAssetReport]) -> Option<&'static str> {
    match maintenance_posture_status(assets) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::DegradedRecoverable => Some("derived_asset_attention_available"),
        SubsystemPostureStatus::DegradedRequired => Some("derived_asset_repair_required"),
        SubsystemPostureStatus::Blocked => Some("derived_asset_blocked"),
        SubsystemPostureStatus::Unimplemented => Some("derived_asset_unimplemented"),
        SubsystemPostureStatus::Initializing => Some("derived_asset_initializing"),
    }
}

fn maintenance_posture_fallback(assets: &[DerivedAssetReport]) -> Option<&'static str> {
    match maintenance_posture_status(assets) {
        SubsystemPostureStatus::Ok => None,
        SubsystemPostureStatus::DegradedRecoverable => {
            if let Some(asset) = assets
                .iter()
                .find(|asset| asset.status == DerivedAssetStatus::Unavailable)
            {
                return asset.repair.or(Some("ee doctor --json"));
            }
            assets
                .iter()
                .find(|asset| {
                    matches!(
                        asset.status,
                        DerivedAssetStatus::Stale
                            | DerivedAssetStatus::Missing
                            | DerivedAssetStatus::Corrupt
                    )
                })
                .and_then(|asset| asset.repair)
                .or(Some("ee doctor --json"))
        }
        SubsystemPostureStatus::DegradedRequired
        | SubsystemPostureStatus::Blocked
        | SubsystemPostureStatus::Initializing => Some("ee doctor --json"),
        SubsystemPostureStatus::Unimplemented => {
            Some("implement the persistent derived asset before reporting a watermark")
        }
    }
}

fn push_storage_capability_degradation(
    degradations: &mut Vec<DegradationReport>,
    status: CapabilityStatus,
    workspace_path: Option<&Path>,
) {
    match status {
        CapabilityStatus::Ready => {}
        CapabilityStatus::Pending if workspace_path.is_none() => {
            degradations.push(DegradationReport {
                code: "storage_not_inspected",
                severity: "low",
                message: "Storage readiness was not inspected because no workspace was selected.",
                repair: "Run `ee status --workspace . --json`.",
            });
        }
        CapabilityStatus::Pending => {
            degradations.push(DegradationReport {
                code: "storage_not_initialized",
                severity: "medium",
                message: "Workspace storage is unavailable because .ee/ee.db is missing.",
                repair: "Run `ee init --workspace .`.",
            });
        }
        CapabilityStatus::Degraded => {
            degradations.push(DegradationReport {
                code: "storage_degraded",
                severity: "medium",
                message: "Workspace storage exists but could not be opened or needs migration.",
                repair: "Run `ee doctor --json`.",
            });
            degradations.push(DegradationReport {
                code: "storage_unavailable",
                severity: "high",
                message: "Workspace storage is unavailable because the selected database failed readiness checks.",
                repair: "Run `ee doctor --json`.",
            });
        }
        CapabilityStatus::Unimplemented => {
            degradations.push(DegradationReport {
                code: "storage_unimplemented",
                severity: "high",
                message: "Storage has no compiled implementation in this binary.",
                repair: "Use a binary built with the storage subsystem enabled.",
            });
        }
    }
}

fn push_runtime_capability_degradation(
    degradations: &mut Vec<DegradationReport>,
    status: CapabilityStatus,
) {
    match status {
        CapabilityStatus::Ready => {}
        CapabilityStatus::Pending
        | CapabilityStatus::Degraded
        | CapabilityStatus::Unimplemented => {
            degradations.push(DegradationReport {
                code: "runtime_unavailable",
                severity: "high",
                message: "runtime failed readiness checks for this command.",
                repair: "Run `ee doctor --json`.",
            });
        }
    }
}

fn push_embed_model_receipt_stale_degradation(
    degradations: &mut Vec<DegradationReport>,
    receipt_stale: bool,
) {
    if receipt_stale {
        degradations.push(DegradationReport {
            code: EMBED_MODEL_RECEIPT_STALE_CODE,
            severity: "low",
            message: EMBED_MODEL_RECEIPT_STALE_MESSAGE,
            repair: EMBED_MODEL_RECEIPT_STALE_REPAIR,
        });
    }
}

fn push_search_capability_degradation(
    degradations: &mut Vec<DegradationReport>,
    status: CapabilityStatus,
    workspace_path: Option<&Path>,
    semantic: SearchSemanticPosture,
) {
    match status {
        // A healthy index still under-recalls when the semantic arm cannot
        // run. This is the only place `ee status` can say so
        // (bd-status-search-lexical-honesty-ejdpo).
        CapabilityStatus::Ready => {
            let readiness = match semantic {
                SearchSemanticPosture::LexicalOnly => Some(SemanticReadiness::LexicalOnly),
                // Visible but not top-line (ADR 0081 D1/D4). Fetch or restore
                // the model first: a rebuild alone does not change this state.
                SearchSemanticPosture::HashFallback => Some(SemanticReadiness::ModelUnavailable),
                SearchSemanticPosture::Available | SearchSemanticPosture::NotProbed => None,
            };
            if let Some(entry) = readiness.and_then(SemanticReadiness::degradation) {
                degradations.push(entry.into());
            }
        }
        CapabilityStatus::Pending if workspace_path.is_none() => {
            degradations.push(DegradationReport {
                code: "search_not_inspected",
                severity: "low",
                message: "Search readiness was not inspected because no workspace was selected.",
                repair: "Run `ee status --workspace . --json`.",
            });
        }
        CapabilityStatus::Pending => {
            degradations.push(DegradationReport {
                code: "search_waiting_for_storage",
                severity: "medium",
                message: "Search readiness is pending until workspace storage is initialized.",
                repair: "Run `ee init --workspace .`.",
            });
        }
        CapabilityStatus::Degraded => {
            degradations.push(DegradationReport {
                code: "search_index_degraded",
                severity: "medium",
                message: "Search is compiled but readiness for the selected workspace is degraded or could not be measured.",
                repair: "Run `ee index status --workspace . --json`.",
            });
            degradations.push(DegradationReport {
                code: "search_unavailable",
                severity: "medium",
                message: "Workspace search readiness has not been confirmed; inspect the index before choosing a repair.",
                repair: "Run `ee index status --workspace . --json`.",
            });
        }
        CapabilityStatus::Unimplemented => {
            degradations.push(DegradationReport {
                code: "search_unimplemented",
                severity: "high",
                message: "Search has no compiled implementation in this binary.",
                repair: "Use a binary built with search support enabled.",
            });
        }
    }
}

fn push_graph_capability_degradation(
    degradations: &mut Vec<DegradationReport>,
    status: GraphComputeStatus,
) {
    if matches!(status, GraphComputeStatus::Unavailable) {
        degradations.push(DegradationReport {
            code: "graph_feature_disabled",
            severity: "medium",
            message: "Graph algorithm execution requires the graph feature.",
            repair: "Rebuild ee with --features graph.",
        });
    }
}

fn push_skyline_degenerate_communities_degradation(
    degradations: &mut Vec<DegradationReport>,
    community_count: Option<usize>,
) {
    let Some(community_count) = community_count else {
        return;
    };
    if community_count >= SKYLINE_MIN_COMMUNITY_COUNT {
        return;
    }
    degradations.push(DegradationReport {
        code: GRAPH_SKYLINE_DEGENERATE_COMMUNITIES_CODE,
        severity: "info",
        message: "Knowledge skyline communities are degenerate because fewer than three Louvain communities were found.",
        repair: "No operator action required; treat skyline separation as informational until the workspace has more connected evidence.",
    });
}

/// Is graph compute absent for build reasons rather than config reasons?
///
/// Mirrors exactly what `gather_graph_compute_with_connection` decides when it
/// returns [`GraphComputeStatus::Unavailable`]: the binary was built without
/// the `graph` feature, or a diagnostic run forced the capability gap. Kept as
/// a separate predicate so the skyline emitter can be unit-tested without
/// mutating the process-global `EE_DIAG_FORCE_CAPABILITY_GAP`, which would race
/// every other test in the binary.
fn graph_capability_unavailable_for_build() -> bool {
    !cfg!(feature = "graph") || diag_forced_capability_gap("graph")
}

fn push_status_skyline_feature_disabled_degradation(
    degradations: &mut Vec<DegradationReport>,
    enabled: SkylineFeatureFlag,
    graph_unavailable: bool,
) {
    // Two states reach the body: an explicitly disabled config, and a config
    // that could not be read. NoWorkspace and Unset stay silent exactly as
    // before -- there is nothing to explain when no value was ever set.
    if !matches!(
        enabled,
        SkylineFeatureFlag::Read(false) | SkylineFeatureFlag::Unreadable
    ) {
        return;
    }
    // When graph compute is absent for BUILD reasons, the config key is not the
    // reason the skyline is missing and flipping it cannot help. Emitting this
    // code there would tell an operator to set `graph.feature.skyline.enabled
    // true` on a binary that has no graph feature at all — the exact symmetric
    // twin of the defect bd-reality-core-convergence-1azkt.31 fixed in the
    // other direction, and what .34's planted negative requires: a graph-less
    // build reports the build-time `graph_feature_disabled`, not this one.
    //
    // `push_graph_capability_degradation` already carries that build-time code
    // on the main status surface, so suppressing here removes a misleading
    // second answer rather than removing the explanation.
    if graph_unavailable {
        return;
    }
    // An unreadable config is a DIFFERENT answer from a disabled one, and the
    // difference is the whole point: `graph_skyline_disabled` asserts the
    // operator turned the section off, which this code cannot assert because
    // it never learned the value. Folding the two together is what let
    // `ee status --skyline` report "no communities" for a graph that had one,
    // with success:true and nothing in degraded[]. bd-l7t9x.
    if enabled == SkylineFeatureFlag::Unreadable {
        degradations.push(DegradationReport {
            code: "graph_skyline_flag_unreadable",
            severity: "medium",
            message:
                "Knowledge skyline status could not read graph.feature.skyline.enabled, so the skyline is reported empty without confirming the section is off.",
            repair: "ee config show graph.feature.* --json",
        });
        return;
    }
    // Not `graph_feature_disabled`: that code means the binary was built
    // without the `graph` feature and is classified `build_time`. This is a
    // per-workspace config choice on a graph-enabled build, so it gets its own
    // response-time code at info severity. Reporting the build-time code here
    // told operators to rebuild ee when the real answer is one config key
    // (bd-reality-core-convergence-1azkt.31).
    degradations.push(DegradationReport {
        code: "graph_skyline_disabled",
        severity: "info",
        message: "Knowledge skyline status is disabled by graph.feature.skyline.enabled.",
        repair: "ee config set graph.feature.skyline.enabled true",
    });
}

fn push_toon_output_capability_degradation(
    degradations: &mut Vec<DegradationReport>,
    status: CapabilityStatus,
) {
    match status {
        CapabilityStatus::Ready | CapabilityStatus::Pending => {}
        CapabilityStatus::Degraded => {
            degradations.push(DegradationReport {
                code: "toon_unavailable",
                severity: "medium",
                message: "TOON output is unavailable because the TOON renderer capability is disabled.",
                repair: "Unset `EE_DISABLE_TOON` or use `--format json`.",
            });
        }
        CapabilityStatus::Unimplemented => {
            degradations.push(DegradationReport {
                code: "toon_unavailable",
                severity: "medium",
                message: "TOON output is unavailable because the TOON renderer is not linked in this binary.",
                repair: "Use `--format json` or a binary built with TOON output support.",
            });
        }
    }
}

fn gather_status_skyline_community_count(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> Option<usize> {
    gather_status_skyline(workspace_path, connection).map(|skyline| skyline.community_count)
}

fn gather_status_skyline_snapshot(workspace_path: Option<&Path>) -> Option<GatheredStatusSkyline> {
    let workspace_path = workspace_path?;
    let database_path = workspace_database_path(workspace_path);
    if !database_path.exists() {
        return None;
    }
    let read_pool = registered_process_read_pool(
        DatabaseConfig::file(database_path),
        PoolConfig::default_single(),
    );
    let snapshot = read_pool.pin_snapshot().ok()?;
    let skyline = {
        let connection = snapshot.checked_connection().ok()?;
        gather_status_skyline(Some(workspace_path), Some(connection))
    };
    if snapshot.commit().is_err() {
        return None;
    }
    skyline
}

fn gather_status_skyline(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> Option<GatheredStatusSkyline> {
    let workspace_path = workspace_path?;
    #[cfg(feature = "graph")]
    {
        let owned_connection;
        let connection = if let Some(connection) = connection {
            connection
        } else {
            let database_path = workspace_database_path(workspace_path);
            if !database_path.exists() {
                return None;
            }
            owned_connection = DbConnection::open_file_read_only(&database_path).ok()?;
            &owned_connection
        };
        let links = status_visible_memory_links(connection.list_all_memory_links(None).ok()?);
        let memories = status_skyline_memories_for_workspace(connection, workspace_path);
        Some(status_skyline_from_links(&links, &memories, Utc::now()))
    }
    #[cfg(not(feature = "graph"))]
    {
        let _ = (workspace_path, connection);
        None
    }
}

/// The distinguishable states of the skyline feature flag.
///
/// This was `Option<bool>`, which could not express the last one: a workspace
/// config that EXISTS but cannot be read. `.ok()` folded that into `None` —
/// the same value as "no workspace was addressed" — so an unreadable config
/// behaved exactly like an absent feature and `ee status --skyline` answered
/// with an empty skyline, `success: true`, and no signal of any kind. One
/// value cannot carry two states; this type is the repair. bd-l7t9x.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SkylineFeatureFlag {
    /// No workspace was addressed, so there is no workspace config to consult.
    NoWorkspace,
    /// The workspace config holds no value for the key.
    Unset,
    /// The flag was read and carries this value.
    Read(bool),
    /// A workspace config is present but could not be read or parsed, so the
    /// flag's value is UNKNOWN — which is not the same as knowing it is off.
    Unreadable,
}

fn status_skyline_feature_enabled(workspace_path: Option<&Path>) -> SkylineFeatureFlag {
    let Some(workspace_root) = workspace_path else {
        return SkylineFeatureFlag::NoWorkspace;
    };
    // Resolve before reading: the config surface refuses a config reached
    // through a symlinked path COMPONENT, and `.ok()` below discards that
    // refusal, so an unresolved path yields None -- an empty skyline with no
    // signal of any kind. On macOS /tmp and /var are symlinks and $TMPDIR
    // lives under /var/folders, so that is the common case, not the exotic
    // one. Same unresolved-path defect as ee insights (bd-l7t9x), except
    // this one fails silently instead of loudly.
    let workspace_root = workspace_root
        .canonicalize()
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let options = crate::core::config_surface::ConfigSurfaceOptions {
        workspace_root,
        config_path: None,
    };
    match crate::core::config_surface::get_config(&options, GRAPH_FEATURE_SKYLINE_ENABLED_KEY) {
        Ok(report) => SkylineFeatureFlag::Read(report.value == "true"),
        // A key the merged config does not carry is not a read FAILURE: the
        // flag simply has no value here, which is the ordinary case and must
        // stay silent. Only a config that cannot be read or parsed is unknown.
        Err(
            crate::core::config_surface::ConfigSurfaceError::UnsetKey { .. }
            | crate::core::config_surface::ConfigSurfaceError::UnknownKey { .. },
        ) => SkylineFeatureFlag::Unset,
        Err(_) => SkylineFeatureFlag::Unreadable,
    }
}

#[cfg(feature = "graph")]
fn status_skyline_from_links(
    links: &[StoredMemoryLink],
    memories: &[StoredMemory],
    as_of: DateTime<Utc>,
) -> GatheredStatusSkyline {
    if links.is_empty() {
        return GatheredStatusSkyline::default();
    }

    let graph = status_skyline_graph_from_links(links);
    let communities = crate::graph::health::detect_louvain_communities(&graph).communities;
    let community_count = communities.len();
    let onion_layers = crate::graph::decay::compute_onion_layers(&graph);
    let k_truss_ranks = crate::graph::health::compute_k_truss(&graph)
        .top_memories_at_k
        .into_iter()
        .map(|entry| (entry.memory_id, entry.max_k))
        .collect::<BTreeMap<_, _>>();
    let memories_by_id = memories
        .iter()
        .map(|memory| (memory.id.as_str(), memory))
        .collect::<BTreeMap<_, _>>();

    let mut rows = communities
        .into_iter()
        .enumerate()
        .map(|(community_index, mut members)| {
            members.sort();
            status_skyline_community_row(
                community_index,
                &members,
                &memories_by_id,
                &onion_layers.layers_by_memory,
                &k_truss_ranks,
                as_of,
            )
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| {
        right
            .memory_count
            .cmp(&left.memory_count)
            .then_with(|| left.community_id.cmp(&right.community_id))
    });

    GatheredStatusSkyline {
        community_count,
        rows,
    }
}

#[cfg(feature = "graph")]
fn status_skyline_community_row(
    community_index: usize,
    members: &[String],
    memories_by_id: &BTreeMap<&str, &StoredMemory>,
    onion_layers: &BTreeMap<String, usize>,
    k_truss_ranks: &BTreeMap<String, usize>,
    as_of: DateTime<Utc>,
) -> StatusSkylineCommunityReport {
    let mut trust_sum = 0.0_f32;
    let mut trust_count = 0_usize;
    let mut age_sum = 0.0_f32;
    let mut age_count = 0_usize;
    let mut layers = Vec::new();
    let mut k_truss_core_count = 0_usize;

    for member in members {
        if let Some(memory) = memories_by_id.get(member.as_str()) {
            if memory.confidence.is_finite() {
                trust_sum += memory.confidence.clamp(0.0, 1.0);
                trust_count += 1;
            }
            if let Some(created_at) = parse_memory_timestamp(&memory.created_at) {
                age_sum += status_skyline_age_days(created_at, as_of);
                age_count += 1;
            }
        }
        if let Some(layer) = onion_layers.get(member) {
            layers.push(*layer);
        }
        if k_truss_ranks.get(member).is_some_and(|rank| *rank >= 3) {
            k_truss_core_count += 1;
        }
    }

    let onion_layer = layers.iter().copied().max().unwrap_or(0);
    let (core_count, periphery_count) = status_skyline_core_periphery_counts(&layers);

    StatusSkylineCommunityReport {
        community_id: format!("community_{:04}", community_index + 1),
        memory_count: members.len(),
        mean_trust: mean_or_zero(trust_sum, trust_count),
        mean_age_days: mean_or_zero(age_sum, age_count),
        onion_layer: u32::try_from(onion_layer).unwrap_or(u32::MAX),
        structural_health: status_skyline_structural_health(
            members.len(),
            core_count,
            periphery_count,
            k_truss_core_count,
        )
        .to_owned(),
    }
}

#[cfg(feature = "graph")]
fn status_skyline_memories_for_workspace(
    connection: &DbConnection,
    workspace_path: &Path,
) -> Vec<StoredMemory> {
    let mut memories = Vec::new();
    for workspace_id in resolve_status_workspace_ids(connection, workspace_path) {
        if let Ok(mut workspace_memories) = connection.list_memories(&workspace_id, None, false) {
            memories.append(&mut workspace_memories);
        }
    }
    memories.sort_by(|left, right| left.id.cmp(&right.id));
    memories.dedup_by(|left, right| left.id == right.id);
    memories
}

#[cfg(feature = "graph")]
fn status_skyline_core_periphery_counts(layers: &[usize]) -> (usize, usize) {
    let Some(min_layer) = layers.iter().copied().min() else {
        return (0, 0);
    };
    let max_layer = layers.iter().copied().max().unwrap_or(min_layer);
    let midpoint = min_layer + (max_layer.saturating_sub(min_layer) / 2);
    let periphery_count = layers.iter().filter(|layer| **layer <= midpoint).count();
    let core_count = layers.len().saturating_sub(periphery_count);
    (core_count, periphery_count)
}

#[cfg(feature = "graph")]
fn status_skyline_structural_health(
    size: usize,
    core_count: usize,
    periphery_count: usize,
    k_truss_core_count: usize,
) -> &'static str {
    if size >= 3 && k_truss_core_count == 0 {
        "core_sparse"
    } else if periphery_count > core_count {
        "periphery_heavy"
    } else {
        "balanced"
    }
}

#[cfg(feature = "graph")]
fn status_skyline_age_days(created_at: DateTime<Utc>, as_of: DateTime<Utc>) -> f32 {
    let days = as_of.signed_duration_since(created_at).num_seconds().max(0) as f64 / 86_400.0;
    if days.is_finite() {
        days.min(f32::MAX as f64) as f32
    } else {
        0.0
    }
}

#[cfg(feature = "graph")]
fn mean_or_zero(sum: f32, count: usize) -> f32 {
    if count == 0 || !sum.is_finite() {
        0.0
    } else {
        (sum / count as f32).max(0.0)
    }
}

#[cfg(feature = "graph")]
fn status_skyline_graph_from_links(links: &[StoredMemoryLink]) -> fnx_classes::Graph {
    let mut graph = fnx_classes::Graph::strict();
    for link in links {
        graph.add_node(&link.src_memory_id);
        graph.add_node(&link.dst_memory_id);
        let _ = graph
            .extend_edges_unrecorded([(link.src_memory_id.as_str(), link.dst_memory_id.as_str())]);
    }
    graph
}

fn gather_workspace_status(workspace_path: Option<&Path>) -> Option<WorkspaceStatusReport> {
    let workspace_path = workspace_path?;
    let request = match WorkspaceResolutionRequest::from_process(
        Some(workspace_path.to_path_buf()),
        WorkspaceResolutionMode::AllowUninitialized,
    ) {
        Ok(request) => request,
        Err(_) => WorkspaceResolutionRequest::new(
            PathBuf::from("."),
            WorkspaceResolutionMode::AllowUninitialized,
        )
        .with_explicit_workspace(workspace_path.to_path_buf()),
    };
    let resolution = resolve_workspace_with_expanded_explicit_path(&request).ok()?;
    let diagnostics = diagnose_workspace_resolution(&request, &resolution);
    Some(WorkspaceStatusReport::from_resolution(
        resolution,
        diagnostics,
    ))
}

fn gather_status_index_status(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> Option<Result<IndexStatusReport, IndexStatusError>> {
    let workspace_path = workspace_path?;
    let options = IndexStatusOptions {
        workspace_path: workspace_path.to_path_buf(),
        database_path: None,
        index_dir: None,
    };
    Some(match connection {
        Some(connection) => get_index_status_in_current_snapshot(&options, connection),
        None => get_index_status(&options),
    })
}

fn gather_evidence_admission_status(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
    index_status: Option<&Result<IndexStatusReport, IndexStatusError>>,
) -> EvidenceAdmissionStatusReport {
    // Totals already belong to status's pinned source snapshot. Reuse them;
    // another full admission scan would undo the evidence read-path hotfix.
    let (Some(workspace_path), Some(connection), Some(Ok(index))) =
        (workspace_path, connection, index_status)
    else {
        return EvidenceAdmissionStatusReport::default();
    };
    let fallback_database_path = workspace_database_path(workspace_path);
    let database_path = match connection.location() {
        crate::db::DatabaseLocation::File(path) => path.as_path(),
        _ => fallback_database_path.as_path(),
    };
    let Ok(Some(workspace)) =
        super::workspace::addressed_workspace_row(connection, workspace_path, database_path)
    else {
        return EvidenceAdmissionStatusReport::default();
    };
    let counts = EvidenceAdmissionCounts {
        admitted: index.db_evidence_admitted_count,
        quarantined: index.db_evidence_quarantined_count,
        denied: index.db_evidence_denied_count,
    };
    let quarantine = if counts.quarantined == 0 {
        Some(EvidenceQuarantineReasonReport::default())
    } else {
        match connection.inspect_evidence_quarantine_reasons_in_current_snapshot(&workspace.id) {
            Ok(report) if report.inspected <= counts.quarantined => Some(report),
            Ok(_) => None,
            Err(error) => {
                tracing::debug!(
                    target: "ee::status::gather",
                    error = %error,
                    "status quarantine reason inspection was unavailable"
                );
                None
            }
        }
    };
    EvidenceAdmissionStatusReport {
        counts: Some(counts),
        quarantine,
    }
}

#[cfg(test)]
fn gather_derived_assets(
    workspace_path: Option<&Path>,
    graph_snapshot_artifact: &GraphSnapshotArtifactReport,
) -> Vec<DerivedAssetReport> {
    gather_derived_assets_with_index_status(workspace_path, graph_snapshot_artifact, None)
}

fn gather_derived_assets_with_index_status(
    workspace_path: Option<&Path>,
    graph_snapshot_artifact: &GraphSnapshotArtifactReport,
    index_status: Option<&Result<IndexStatusReport, IndexStatusError>>,
) -> Vec<DerivedAssetReport> {
    let search_index = match workspace_path {
        Some(path) => match index_status {
            Some(Ok(report)) => DerivedAssetReport::from_index_status(report),
            Some(Err(error)) => DerivedAssetReport::from_index_status_error(error),
            None => {
                let options = IndexStatusOptions {
                    workspace_path: path.to_path_buf(),
                    database_path: None,
                    index_dir: None,
                };
                match get_index_status(&options) {
                    Ok(report) => DerivedAssetReport::from_index_status(&report),
                    Err(error) => DerivedAssetReport::from_index_status_error(&error),
                }
            }
        },
        None => DerivedAssetReport::not_inspected(SEARCH_INDEX_ASSET_NAME, SEARCH_INDEX_PATH),
    };

    let graph_snapshot = DerivedAssetReport::from_graph_snapshot_artifact(graph_snapshot_artifact);
    let pack_l2_cache = match workspace_path {
        Some(path) => DerivedAssetReport::from_pack_l2_cache_status(path),
        None => DerivedAssetReport::not_inspected_with_kind(
            PACK_L2_CACHE_ASSET_NAME,
            PACK_L2_CACHE_ASSET_KIND,
            PACK_L2_CACHE_PATH,
            Some(PACK_L2_CACHE_REPAIR_COMMAND),
        ),
    };

    vec![search_index, graph_snapshot, pack_l2_cache]
}

#[cfg(test)]
fn gather_graph_compute(workspace_path: Option<&Path>) -> GraphComputeReport {
    gather_graph_compute_with_connection(workspace_path, None)
}

#[cfg_attr(not(feature = "graph"), allow(unused_variables))]
fn gather_graph_compute_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> GraphComputeReport {
    if diag_forced_capability_gap("graph") {
        return GraphComputeReport {
            status: GraphComputeStatus::Unavailable,
            available_algorithms: &[],
            live_compute_supported: false,
            fnx_runtime_version: FNX_RUNTIME_VERSION,
            result_cache: GraphAlgorithmResultCacheReport::not_inspected(),
            last_used_at: None,
        };
    }

    #[cfg(feature = "graph")]
    {
        GraphComputeReport {
            status: GraphComputeStatus::Available,
            available_algorithms: GRAPH_COMPUTE_ALGORITHMS,
            live_compute_supported: true,
            fnx_runtime_version: FNX_RUNTIME_VERSION,
            result_cache: gather_graph_algorithm_result_cache_with_connection(
                workspace_path,
                connection,
            ),
            last_used_at: None,
        }
    }
    #[cfg(not(feature = "graph"))]
    {
        GraphComputeReport {
            status: GraphComputeStatus::Unavailable,
            available_algorithms: &[],
            live_compute_supported: false,
            fnx_runtime_version: FNX_RUNTIME_VERSION,
            result_cache: GraphAlgorithmResultCacheReport::not_inspected(),
            last_used_at: None,
        }
    }
}

#[cfg(feature = "graph")]
fn gather_graph_algorithm_result_cache_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> GraphAlgorithmResultCacheReport {
    let Some(workspace_path) = workspace_path else {
        return GraphAlgorithmResultCacheReport::not_inspected();
    };
    let database_path = workspace_database_path(workspace_path);
    let owned_connection;
    let connection = if let Some(connection) = connection {
        connection
    } else {
        let Ok(opened) = DbConnection::open_file_read_only(&database_path) else {
            return GraphAlgorithmResultCacheReport::unavailable();
        };
        owned_connection = opened;
        &owned_connection
    };

    let mut cached_result_count = 0_u32;
    let mut observed_compute_count = 0_u32;
    for workspace_id in resolve_status_workspace_ids(connection, workspace_path) {
        let Ok(Some(snapshot)) =
            connection.get_latest_graph_snapshot(&workspace_id, GraphSnapshotType::MemoryLinks)
        else {
            continue;
        };
        let Ok(results) =
            connection.list_graph_algorithm_results(&workspace_id, &snapshot.id, None)
        else {
            return GraphAlgorithmResultCacheReport::unavailable();
        };
        let Ok(witnesses) =
            connection.list_graph_algorithm_witnesses(&workspace_id, &snapshot.id, None)
        else {
            return GraphAlgorithmResultCacheReport::unavailable();
        };
        cached_result_count =
            cached_result_count.saturating_add(u32::try_from(results.len()).unwrap_or(u32::MAX));
        observed_compute_count = observed_compute_count
            .saturating_add(u32::try_from(witnesses.len()).unwrap_or(u32::MAX));
    }

    let total_observed = cached_result_count.saturating_add(observed_compute_count);
    let cache_hit_rate_basis_points = cached_result_count
        .saturating_mul(10_000)
        .checked_div(total_observed);
    let status = if total_observed == 0 {
        "empty"
    } else if cached_result_count == 0 {
        "cold"
    } else {
        "observed"
    };

    GraphAlgorithmResultCacheReport {
        status,
        cached_result_count,
        observed_compute_count,
        cache_hit_rate_basis_points,
    }
}

#[cfg(test)]
fn gather_graph_snapshot_artifact(workspace_path: Option<&Path>) -> GraphSnapshotArtifactReport {
    gather_graph_snapshot_artifact_with_connection(workspace_path, None)
}

fn gather_graph_snapshot_artifact_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> GraphSnapshotArtifactReport {
    let Some(workspace_path) = workspace_path else {
        return graph_snapshot_artifact_report(
            DerivedAssetStatus::NotInspected,
            None,
            None,
            None,
            GraphSnapshotMemoryGraphReport {
                node_count: 0,
                edge_count: 0,
                generation: 0,
                matches_db_generation: false,
                availability: graph_live_compute_availability(),
            },
        );
    };

    let database_path = workspace_database_path(workspace_path);
    if !database_path.exists() {
        return graph_snapshot_artifact_report(
            DerivedAssetStatus::Unavailable,
            None,
            None,
            None,
            GraphSnapshotMemoryGraphReport {
                node_count: 0,
                edge_count: 0,
                generation: 0,
                matches_db_generation: false,
                availability: graph_live_compute_availability(),
            },
        );
    }

    if let Some(connection) = connection {
        return gather_graph_snapshot_artifact_from_connection(connection, workspace_path);
    }

    let connection = match DbConnection::open_file_read_only(&database_path) {
        Ok(connection) => connection,
        Err(_) => {
            return graph_snapshot_artifact_report(
                DerivedAssetStatus::Unavailable,
                None,
                None,
                None,
                GraphSnapshotMemoryGraphReport {
                    node_count: 0,
                    edge_count: 0,
                    generation: 0,
                    matches_db_generation: false,
                    availability: graph_live_compute_availability(),
                },
            );
        }
    };

    gather_graph_snapshot_artifact_from_connection(&connection, workspace_path)
}

fn gather_graph_snapshot_artifact_from_connection(
    connection: &DbConnection,
    workspace_path: &Path,
) -> GraphSnapshotArtifactReport {
    let (current_generation, node_count, edge_count) =
        memory_graph_generation(connection).unwrap_or((0, 0, 0));
    let mut snapshot = None;
    for workspace_id in resolve_status_workspace_ids(connection, workspace_path) {
        match connection.get_latest_graph_snapshot(&workspace_id, GraphSnapshotType::MemoryLinks) {
            Ok(Some(candidate)) => {
                if snapshot
                    .as_ref()
                    .is_none_or(|current: &crate::db::StoredGraphSnapshot| {
                        candidate.snapshot_version > current.snapshot_version
                    })
                {
                    snapshot = Some(candidate);
                }
            }
            Ok(None) => {}
            Err(_) => {
                return graph_snapshot_artifact_report(
                    DerivedAssetStatus::Unavailable,
                    None,
                    None,
                    None,
                    GraphSnapshotMemoryGraphReport {
                        node_count,
                        edge_count,
                        generation: current_generation,
                        matches_db_generation: false,
                        availability: graph_live_compute_availability(),
                    },
                );
            }
        }
    }

    let Some(snapshot) = snapshot else {
        return graph_snapshot_artifact_report(
            DerivedAssetStatus::Empty,
            None,
            None,
            None,
            GraphSnapshotMemoryGraphReport {
                node_count,
                edge_count,
                generation: current_generation,
                matches_db_generation: false,
                availability: graph_live_compute_availability(),
            },
        );
    };

    let snapshot_generation = u64::from(snapshot.source_generation);
    let matches_db_generation = snapshot_generation == current_generation;
    let status = match snapshot.status {
        GraphSnapshotStatus::Invalid | GraphSnapshotStatus::Archived => DerivedAssetStatus::Corrupt,
        GraphSnapshotStatus::Stale => DerivedAssetStatus::Stale,
        GraphSnapshotStatus::Valid if matches_db_generation => DerivedAssetStatus::Current,
        GraphSnapshotStatus::Valid => DerivedAssetStatus::Stale,
    };

    graph_snapshot_artifact_report(
        status,
        Some(snapshot.created_at),
        None,
        Some(snapshot_generation),
        GraphSnapshotMemoryGraphReport {
            node_count: node_count.max(snapshot.node_count),
            edge_count: edge_count.max(snapshot.edge_count),
            generation: current_generation,
            matches_db_generation,
            availability: graph_live_compute_availability(),
        },
    )
}

fn graph_snapshot_artifact_report(
    status: DerivedAssetStatus,
    last_built_at: Option<String>,
    snapshot_path: Option<&'static str>,
    snapshot_generation: Option<u64>,
    memory_graph: GraphSnapshotMemoryGraphReport,
) -> GraphSnapshotArtifactReport {
    GraphSnapshotArtifactReport {
        status,
        last_built_at,
        snapshot_path,
        snapshot_generation,
        memory_graph,
        next_refresh_via: GRAPH_SNAPSHOT_REFRESH_COMMAND,
    }
}

fn graph_live_compute_availability() -> &'static str {
    #[cfg(feature = "graph")]
    {
        GRAPH_LIVE_COMPUTE_AVAILABLE
    }
    #[cfg(not(feature = "graph"))]
    {
        GRAPH_LIVE_COMPUTE_UNAVAILABLE
    }
}

fn memory_graph_generation(
    connection: &DbConnection,
) -> Result<(u64, u32, u32), crate::db::DbError> {
    let links = status_visible_memory_links(connection.list_all_memory_links(None)?);
    let mut nodes = BTreeSet::new();
    for link in &links {
        nodes.insert(link.src_memory_id.clone());
        nodes.insert(link.dst_memory_id.clone());
    }
    let generation = u64::try_from(links.len()).unwrap_or(u64::MAX);
    let node_count = u32::try_from(nodes.len()).unwrap_or(u32::MAX);
    let edge_count = u32::try_from(links.len()).unwrap_or(u32::MAX);
    Ok((generation, node_count, edge_count))
}

fn status_visible_memory_links(links: Vec<StoredMemoryLink>) -> Vec<StoredMemoryLink> {
    links
        .into_iter()
        .filter(|link| {
            crate::graph::memory_link_mesh_metadata_visible(link.metadata_json.as_deref())
        })
        .collect()
}

fn resolve_status_workspace_ids(connection: &DbConnection, workspace_path: &Path) -> Vec<String> {
    let mut candidates = Vec::new();
    push_unique_workspace_id(&mut candidates, stable_workspace_id(workspace_path));
    if let Ok(canonical) = workspace_path.canonicalize() {
        push_unique_workspace_id(&mut candidates, stable_workspace_id(&canonical));
    }
    push_unique_workspace_id(
        &mut candidates,
        bound_status_workspace_id(connection, workspace_path),
    );
    candidates
}

fn bound_status_workspace_id(connection: &DbConnection, workspace_path: &Path) -> String {
    let canonical = workspace_path
        .canonicalize()
        .unwrap_or_else(|_| workspace_path.to_path_buf());
    crate::core::workspace::bound_workspace_id_or_hash(
        connection,
        &stable_workspace_id(&canonical),
        &[workspace_path, canonical.as_path()],
    )
    .unwrap_or_else(|_| stable_workspace_id(&canonical))
}

fn push_unique_workspace_id(candidates: &mut Vec<String>, workspace_id: String) {
    if !candidates
        .iter()
        .any(|candidate| candidate == &workspace_id)
    {
        candidates.push(workspace_id);
    }
}

fn push_wal_degradations(degradations: &mut Vec<DegradationReport>, wal: &WalStatusReport) {
    if !wal.exceeds_threshold() {
        return;
    }

    degradations.push(DegradationReport {
        code: WAL_GROWTH_EXCEEDS_THRESHOLD_CODE,
        severity: "warning",
        message: "Workspace WAL sidecar exceeds the configured checkpoint threshold.",
        repair: "Run `ee maintenance wal-checkpoint --workspace .`.",
    });
    degradations.push(DegradationReport {
        code: WAL_GROWTH_NO_WRITER_CODE,
        severity: "medium",
        message: "Workspace WAL growth is visible but this read-only status path found no checkpoint writer to drain it.",
        repair: "Run `ee maintenance wal-checkpoint --workspace .`.",
    });
}

fn push_read_pool_degradations(
    degradations: &mut Vec<DegradationReport>,
    read_pool: &ReadPoolStatusReport,
) {
    if read_pool.ad_hoc_bypass_count > 0
        && !degradations
            .iter()
            .any(|entry| entry.code == READ_POOL_ACQUIRE_TIMEOUT_CODE)
    {
        degradations.push(DegradationReport {
            code: READ_POOL_ACQUIRE_TIMEOUT_CODE,
            severity: "medium",
            message: "Read pool acquire timeout opened ad-hoc read connections in this process.",
            repair: "increase storage.read_pool.size",
        });
    }

    if read_pool.acquire_wait.samples >= READ_POOL_UNDERSIZED_SAMPLE_FLOOR
        && read_pool.acquire_wait.p99_ns >= READ_POOL_UNDERSIZED_P99_THRESHOLD.as_nanos()
        && !degradations
            .iter()
            .any(|entry| entry.code == READ_POOL_UNDERSIZED_CODE)
    {
        degradations.push(DegradationReport {
            code: READ_POOL_UNDERSIZED_CODE,
            severity: "low",
            message: "Read pool appears undersized because acquire wait p99 exceeded the tuning threshold.",
            repair: "increase storage.read_pool.size",
        });
    }
}

#[cfg(test)]
fn gather_memory_health(
    workspace_path: Option<&Path>,
) -> (MemoryHealthReport, Vec<DegradationReport>) {
    gather_memory_health_with_connection(workspace_path, None)
}

fn gather_memory_health_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> (MemoryHealthReport, Vec<DegradationReport>) {
    let Some(workspace_path) = workspace_path else {
        return (
            MemoryHealthReport::gather(),
            vec![DegradationReport {
                code: "memory_health_unavailable",
                severity: "low",
                message: "Memory health is unavailable without an explicit workspace.",
                repair: "Run `ee status --workspace . --json`.",
            }],
        );
    };

    let database_path = workspace_database_path(workspace_path);
    if !database_path.exists() {
        return (
            MemoryHealthReport::gather(),
            vec![DegradationReport {
                code: "memory_health_unavailable",
                severity: "low",
                message: "Memory health is unavailable because the workspace database is missing.",
                repair: "Run `ee init --workspace .` before inspecting memory health.",
            }],
        );
    }

    let owned_connection;
    let connection = if let Some(connection) = connection {
        connection
    } else {
        match DbConnection::open_file_read_only(&database_path) {
            Ok(connection) => {
                owned_connection = connection;
                &owned_connection
            }
            Err(_) => {
                return (
                    MemoryHealthReport::gather(),
                    vec![DegradationReport {
                        code: "memory_health_unavailable",
                        severity: "medium",
                        message: "Memory health is unavailable because the database could not be opened.",
                        repair: "Run `ee doctor --json`.",
                    }],
                );
            }
        }
    };
    let workspace_id = bound_status_workspace_id(connection, workspace_path);
    let memories = match connection.list_memories(&workspace_id, None, true) {
        Ok(memories) => memories,
        Err(_) => {
            return (
                MemoryHealthReport::gather(),
                vec![DegradationReport {
                    code: "memory_health_unavailable",
                    severity: "medium",
                    message: "Memory health is unavailable because memory rows could not be read.",
                    repair: "Run `ee migrate run --workspace .` and `ee doctor --json`.",
                }],
            );
        }
    };
    let mut degradations = Vec::new();
    let access_times = if memories.is_empty() {
        BTreeMap::new()
    } else {
        match connection.list_audit_entries(Some(&workspace_id), None) {
            Ok(entries) => memory_access_timestamp_map(&entries),
            Err(_) => {
                degradations.push(DegradationReport {
                    code: "memory_health_unavailable",
                    severity: "medium",
                    message: "Memory health access history is unavailable because audit rows could not be read.",
                    repair: "Run `ee migrate run --workspace .` and `ee doctor --json`.",
                });
                BTreeMap::new()
            }
        }
    };

    (
        memory_health_from_rows_with_accesses(&memories, Utc::now(), &access_times),
        degradations,
    )
}

/// A memory's source is attested when it carries a provenance URI, or when a
/// human stated it directly (`ee remember`, trust class `human_explicit`): the
/// person is the source. Without the second arm, a store made only of explicit
/// human rules scored provenance 0, and because the health score is the minimum
/// of its components, status reported it degraded while doctor and health
/// reported it ok (bd-jmlzs).
fn memory_has_attested_source(memory: &StoredMemory) -> bool {
    memory
        .provenance_uri
        .as_deref()
        .is_some_and(|uri| !uri.trim().is_empty())
        || matches!(
            memory.trust_class.parse::<TrustClass>(),
            Ok(TrustClass::HumanExplicit)
        )
}

#[cfg(test)]
fn memory_health_from_rows(memories: &[StoredMemory], now: DateTime<Utc>) -> MemoryHealthReport {
    memory_health_from_rows_with_accesses(memories, now, &BTreeMap::new())
}

fn memory_health_from_rows_with_accesses(
    memories: &[StoredMemory],
    now: DateTime<Utc>,
    access_times: &BTreeMap<String, DateTime<Utc>>,
) -> MemoryHealthReport {
    if memories.is_empty() {
        return MemoryHealthReport {
            status: MemoryHealthStatus::Empty,
            total_count: 0,
            active_count: 0,
            tombstoned_count: 0,
            stale_count: 0,
            average_confidence: None,
            provenance_coverage: None,
            health_score: None,
            score_components: None,
        };
    }

    let total_count = capped_u32(memories.len());
    let mut active_count = 0_u32;
    let mut tombstoned_count = 0_u32;
    let mut stale_count = 0_u32;
    let mut confidence_sum = 0.0_f32;
    let mut freshness_sum = 0.0_f32;
    let mut provenance_count = 0_u32;

    for memory in memories {
        if memory.tombstoned_at.is_some() {
            tombstoned_count = tombstoned_count.saturating_add(1);
            continue;
        }

        active_count = active_count.saturating_add(1);
        confidence_sum += memory.confidence;
        if memory_has_attested_source(memory) {
            provenance_count = provenance_count.saturating_add(1);
        }
        let freshness = memory_row_freshness_score(memory, now, access_times.get(&memory.id));
        freshness_sum += freshness;
        if freshness < 0.5 {
            stale_count = stale_count.saturating_add(1);
        }
    }

    let average_confidence = if active_count == 0 || confidence_sum.is_nan() {
        None
    } else {
        Some((confidence_sum / active_count as f32).clamp(0.0, 1.0))
    };
    let provenance_coverage = if active_count == 0 {
        None
    } else {
        Some(bounded_ratio(provenance_count, active_count))
    };
    let freshness_score = if active_count == 0 || freshness_sum.is_nan() {
        0.0
    } else {
        (freshness_sum / active_count as f32).clamp(0.0, 1.0)
    };
    let active_ratio = bounded_ratio(active_count, total_count);
    let confidence_score = bounded_score(average_confidence);
    let provenance_score = bounded_score(provenance_coverage);
    let tombstone_penalty = bounded_ratio(tombstoned_count, total_count);
    let score_components = Some(MemoryHealthScoreComponents {
        active_ratio,
        freshness_score,
        freshness_sourced_from: MEMORY_DECAY_SOURCE,
        confidence_score,
        provenance_score,
        tombstone_penalty,
    });
    let health_score = score_components.map(MemoryHealthScoreComponents::health_score);

    let mut report = MemoryHealthReport {
        status: MemoryHealthStatus::Healthy,
        total_count,
        active_count,
        tombstoned_count,
        stale_count,
        average_confidence,
        provenance_coverage,
        health_score,
        score_components,
    };

    report.status = match report.health_score {
        _ if active_count == 0 => MemoryHealthStatus::Degraded,
        Some(score) if score >= 0.5 => MemoryHealthStatus::Healthy,
        _ => MemoryHealthStatus::Degraded,
    };

    report
}

fn memory_row_freshness_score(
    memory: &StoredMemory,
    now: DateTime<Utc>,
    last_accessed_at: Option<&DateTime<Utc>>,
) -> f32 {
    let Some(reference) = parse_memory_timestamp(&memory.updated_at)
        .or_else(|| parse_memory_timestamp(&memory.created_at))
        .into_iter()
        .chain(last_accessed_at.copied())
        .max()
    else {
        return 0.0;
    };
    let reference = reference.min(now);
    evaluate_memory_decay(memory, reference, now, MemoryDecayThresholds::default()).freshness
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
        let Some(timestamp) = parse_memory_timestamp(&entry.timestamp) else {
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

fn parse_memory_timestamp(timestamp: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(timestamp)
        .ok()
        .map(|timestamp| timestamp.with_timezone(&Utc))
}

fn gather_curation_health_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> (CurationHealthReport, Vec<DegradationReport>) {
    let Some(workspace_path) = workspace_path else {
        return (CurationHealthReport::not_inspected(), Vec::new());
    };
    let database_path = workspace_database_path(workspace_path);
    if !database_path.exists() {
        return (
            CurationHealthReport::unavailable(),
            vec![DegradationReport {
                code: "curation_health_unavailable",
                severity: "low",
                message: "Curation health is unavailable because the workspace database is missing.",
                repair: "Run `ee init --workspace .` before inspecting curation health.",
            }],
        );
    }

    let owned_connection;
    let connection = if let Some(connection) = connection {
        connection
    } else {
        match DbConnection::open_file_read_only(&database_path) {
            Ok(connection) => {
                owned_connection = connection;
                &owned_connection
            }
            Err(_) => {
                return (
                    CurationHealthReport::unavailable(),
                    vec![DegradationReport {
                        code: "curation_health_unavailable",
                        severity: "medium",
                        message: "Curation health is unavailable because the database could not be opened.",
                        repair: "Run `ee doctor --json`.",
                    }],
                );
            }
        }
    };
    let workspace_id = bound_status_workspace_id(connection, workspace_path);
    let candidates = match connection.list_curation_candidates(&workspace_id, None, None, None) {
        Ok(candidates) => candidates,
        Err(_) => {
            return (
                CurationHealthReport::unavailable(),
                vec![DegradationReport {
                    code: "curation_health_unavailable",
                    severity: "medium",
                    message: "Curation health is unavailable because candidate rows could not be read.",
                    repair: "Run `ee migrate run --workspace .` and `ee doctor --json`.",
                }],
            );
        }
    };
    let policies = match connection.list_curation_ttl_policies() {
        Ok(policies) => policies,
        Err(_) => {
            return (
                CurationHealthReport::unavailable(),
                vec![DegradationReport {
                    code: "curation_ttl_policy_unavailable",
                    severity: "medium",
                    message: "Curation TTL policy rows could not be read.",
                    repair: "Run `ee migrate run --workspace .`.",
                }],
            );
        }
    };

    let health = curation_health_from_rows(&candidates, &policies, Utc::now());
    let degradations = curation_health_degradations(&health);
    (health, degradations)
}

fn gather_feedback_health_with_connection(
    workspace_path: Option<&Path>,
    connection: Option<&DbConnection>,
) -> (FeedbackHealthReport, Vec<DegradationReport>) {
    let Some(workspace_path) = workspace_path else {
        return (FeedbackHealthReport::not_inspected(), Vec::new());
    };
    let database_path = workspace_database_path(workspace_path);
    if !database_path.exists() {
        return (
            FeedbackHealthReport::unavailable(),
            vec![DegradationReport {
                code: "feedback_health_unavailable",
                severity: "low",
                message: "Feedback health is unavailable because the workspace database is missing.",
                repair: "Run `ee init --workspace .` before inspecting feedback health.",
            }],
        );
    }

    let owned_connection;
    let connection = if let Some(connection) = connection {
        connection
    } else {
        match DbConnection::open_file_read_only(&database_path) {
            Ok(connection) => {
                owned_connection = connection;
                &owned_connection
            }
            Err(_) => {
                return (
                    FeedbackHealthReport::unavailable(),
                    vec![DegradationReport {
                        code: "feedback_health_unavailable",
                        severity: "medium",
                        message: "Feedback health is unavailable because the database could not be opened.",
                        repair: "Run `ee doctor --json`.",
                    }],
                );
            }
        }
    };
    let workspace_id = bound_status_workspace_id(connection, workspace_path);
    let since = Utc::now()
        .checked_sub_signed(ChronoDuration::seconds(i64::from(
            DEFAULT_HARMFUL_BURST_WINDOW_SECONDS,
        )))
        .unwrap_or_else(Utc::now)
        .to_rfc3339();
    let per_source_harmful_counts = match connection
        .list_harmful_feedback_source_counts_since(&workspace_id, &since)
    {
        Ok(counts) => counts.into_iter().map(FeedbackSourceHealth::from).collect(),
        Err(_) => {
            return (
                FeedbackHealthReport::unavailable(),
                vec![DegradationReport {
                    code: "feedback_health_unavailable",
                    severity: "medium",
                    message: "Feedback health is unavailable because feedback rows could not be read.",
                    repair: "Run `ee migrate run --workspace .` and `ee doctor --json`.",
                }],
            );
        }
    };
    let quarantine_queue_depth =
        match connection.list_feedback_quarantine(&workspace_id, Some("pending")) {
            Ok(rows) => u32::try_from(rows.len()).unwrap_or(u32::MAX),
            Err(_) => {
                return (
                    FeedbackHealthReport::unavailable(),
                    vec![DegradationReport {
                        code: "feedback_quarantine_unavailable",
                        severity: "medium",
                        message: "Feedback quarantine rows could not be read.",
                        repair: "Run `ee migrate run --workspace .`.",
                    }],
                );
            }
        };
    let protected_rule_count = match connection.count_protected_procedural_rules(&workspace_id) {
        Ok(count) => count,
        Err(_) => {
            return (
                FeedbackHealthReport::unavailable(),
                vec![DegradationReport {
                    code: "feedback_protected_rules_unavailable",
                    severity: "medium",
                    message: "Protected procedural rule rows could not be read.",
                    repair: "Run `ee migrate run --workspace .`.",
                }],
            );
        }
    };
    let status = if quarantine_queue_depth > 0 {
        FeedbackHealthStatus::ReviewQueued
    } else {
        FeedbackHealthStatus::Healthy
    };
    let next_deterministic_action = if quarantine_queue_depth > 0 {
        "review quarantined feedback with ee outcome quarantine list --json".to_owned()
    } else {
        "monitor harmful feedback rates".to_owned()
    };

    (
        FeedbackHealthReport {
            status,
            harmful_per_source_per_hour: DEFAULT_HARMFUL_PER_SOURCE_PER_HOUR,
            harmful_burst_window_seconds: DEFAULT_HARMFUL_BURST_WINDOW_SECONDS,
            per_source_harmful_counts,
            quarantine_queue_depth,
            protected_rule_count,
            last_inversion_event: None,
            next_deterministic_action,
        },
        Vec::new(),
    )
}

fn curation_health_from_rows(
    candidates: &[StoredCurationCandidate],
    policies: &[StoredCurationTtlPolicy],
    now: DateTime<Utc>,
) -> CurationHealthReport {
    if candidates.is_empty() {
        return CurationHealthReport {
            status: CurationHealthStatus::Empty,
            policy_count: capped_u32(policies.len()),
            auto_promote_enabled_count: capped_u32(
                policies
                    .iter()
                    .filter(|policy| policy.auto_promote_enabled)
                    .count(),
            ),
            ..CurationHealthReport::not_inspected()
        };
    }

    let policy_map = policies
        .iter()
        .map(|policy| (policy.id.as_str(), policy))
        .collect::<BTreeMap<_, _>>();
    let mut pending_count = 0_u32;
    let mut accepted_count = 0_u32;
    let mut snoozed_count = 0_u32;
    let mut rejected_count = 0_u32;
    let mut due_count = 0_u32;
    let mut prompt_count = 0_u32;
    let mut escalation_count = 0_u32;
    let mut blocked_count = 0_u32;
    let mut oldest_pending_age_days = None;
    let mut reviewed_latencies = Vec::new();
    let mut next_scheduled_at: Option<String> = None;

    for candidate in candidates {
        let review_state = normalized_review_state(candidate);
        match review_state.as_str() {
            "accepted" => accepted_count = accepted_count.saturating_add(1),
            "snoozed" => snoozed_count = snoozed_count.saturating_add(1),
            "rejected" => rejected_count = rejected_count.saturating_add(1),
            _ => pending_count = pending_count.saturating_add(1),
        }

        if let (Ok(created), Some(reviewed)) = (
            DateTime::parse_from_rfc3339(&candidate.created_at),
            candidate.reviewed_at.as_deref(),
        ) && let Ok(reviewed) = DateTime::parse_from_rfc3339(reviewed)
        {
            reviewed_latencies.push(reviewed.signed_duration_since(created).num_days().max(0));
        }

        if pending_count > 0
            && let Ok(created) = DateTime::parse_from_rfc3339(&candidate.created_at)
        {
            let age = now
                .signed_duration_since(created.with_timezone(&Utc))
                .num_days()
                .max(0);
            oldest_pending_age_days =
                Some(oldest_pending_age_days.map_or(age, |oldest| std::cmp::max(oldest, age)));
        }

        let policy_id = candidate
            .ttl_policy_id
            .as_deref()
            .unwrap_or_else(|| default_curation_ttl_policy_id_for_review_state(&review_state));
        let Some(policy) = policy_map.get(policy_id) else {
            blocked_count = blocked_count.saturating_add(1);
            continue;
        };
        let Some(state_entered) = candidate_state_entered_at(candidate) else {
            blocked_count = blocked_count.saturating_add(1);
            continue;
        };
        let threshold = match i64::try_from(policy.threshold_seconds) {
            Ok(value) => chrono::Duration::seconds(value),
            Err(_) => {
                blocked_count = blocked_count.saturating_add(1);
                continue;
            }
        };
        let due_at = state_entered + threshold;
        if due_at > now {
            let due_at_str = due_at.to_rfc3339();
            next_scheduled_at = match next_scheduled_at {
                Some(current) if current < due_at_str => Some(current),
                _ => Some(due_at_str),
            };
            continue;
        }

        due_count = due_count.saturating_add(1);
        match policy.action.as_str() {
            "prompt_promote" => prompt_count = prompt_count.saturating_add(1),
            "escalate" => escalation_count = escalation_count.saturating_add(1),
            "snooze" | "retire_with_audit" => {}
            _ => blocked_count = blocked_count.saturating_add(1),
        }
    }

    let mean_review_latency_days = if reviewed_latencies.is_empty() {
        None
    } else {
        Some(reviewed_latencies.iter().sum::<i64>() / reviewed_latencies.len() as i64)
    };
    let status = if escalation_count > 0 {
        CurationHealthStatus::Escalated
    } else if blocked_count > 0 {
        CurationHealthStatus::Degraded
    } else if due_count > 0 {
        CurationHealthStatus::Due
    } else {
        CurationHealthStatus::Healthy
    };

    CurationHealthReport {
        status,
        total_count: capped_u32(candidates.len()),
        pending_count,
        accepted_count,
        snoozed_count,
        rejected_count,
        due_count,
        prompt_count,
        escalation_count,
        blocked_count,
        policy_count: capped_u32(policies.len()),
        auto_promote_enabled_count: capped_u32(
            policies
                .iter()
                .filter(|policy| policy.auto_promote_enabled)
                .count(),
        ),
        oldest_pending_age_days,
        mean_review_latency_days,
        next_scheduled_at,
    }
}

fn curation_health_degradations(health: &CurationHealthReport) -> Vec<DegradationReport> {
    let mut degradations = Vec::new();
    if health.escalation_count > 0 {
        degradations.push(DegradationReport {
            code: "curation_harmful_candidate_escalated",
            severity: "high",
            message: "One or more rejected curation candidates reached their escalation TTL.",
            repair: "Run `ee curate disposition --json` and review escalated candidates.",
        });
    }
    if health.blocked_count > 0 {
        degradations.push(DegradationReport {
            code: "curation_ttl_blocked",
            severity: "medium",
            message: "One or more curation candidates could not be evaluated against TTL policy.",
            repair: "Run `ee curate disposition --json` for candidate-level errors.",
        });
    }
    degradations
}

fn normalized_review_state(candidate: &StoredCurationCandidate) -> String {
    if candidate.review_state.trim().is_empty() {
        "new".to_owned()
    } else {
        candidate.review_state.clone()
    }
}

fn candidate_state_entered_at(candidate: &StoredCurationCandidate) -> Option<DateTime<Utc>> {
    candidate
        .state_entered_at
        .as_deref()
        .or(candidate.reviewed_at.as_deref())
        .or(candidate.applied_at.as_deref())
        .unwrap_or(candidate.created_at.as_str())
        .parse::<DateTime<Utc>>()
        .ok()
}

fn capped_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// Canonical Criterion group name for the status benchmark.
pub const STATUS_BENCH_GROUP_NAME: &str = "ee_status";
/// Hard p50 ceiling (ms) from plan section 28 for `ee status`.
pub const STATUS_BENCH_HARD_CEILING_MS: f64 = 100.0;
/// Quick benchmark iteration count used by regression tests.
pub const STATUS_BENCH_QUICK_ITERATIONS: u32 = 5;

/// Input scale for status benchmarking.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StatusBenchScale {
    pub name: &'static str,
    pub memory_count: usize,
}

/// Required scale set for `ee status` benchmark runs.
pub const STATUS_BENCH_SCALES: [StatusBenchScale; 3] = [
    StatusBenchScale {
        name: "empty",
        memory_count: 0,
    },
    StatusBenchScale {
        name: "memory_100",
        memory_count: 100,
    },
    StatusBenchScale {
        name: "memory_5000",
        memory_count: 5_000,
    },
];

/// Prepared workspace fixture for one status benchmark scale.
#[derive(Clone, Debug)]
pub struct StatusBenchFixture {
    scale: StatusBenchScale,
    workspace_path: PathBuf,
}

impl StatusBenchFixture {
    /// Build a deterministic local workspace fixture and seed memory rows.
    pub fn prepare(scale: StatusBenchScale) -> Result<Self, String> {
        let workspace_path = status_bench_workspace_path(scale);
        let ee_dir = workspace_path.join(".ee");
        fs::create_dir_all(&ee_dir).map_err(|error| {
            format!(
                "failed to create benchmark workspace directory {}: {error}",
                ee_dir.display()
            )
        })?;

        let database_path = ee_dir.join("ee.db");
        let connection = DbConnection::open_file(&database_path)
            .map_err(|error| format!("failed to open benchmark database: {error}"))?;
        connection
            .migrate()
            .map_err(|error| format!("failed to migrate benchmark database: {error}"))?;

        let canonical_workspace = workspace_path
            .canonicalize()
            .unwrap_or_else(|_| workspace_path.clone());
        let workspace_id = stable_workspace_id(&canonical_workspace);
        seed_status_bench_memories(
            &connection,
            &workspace_path,
            &workspace_id,
            scale.memory_count,
        )?;

        Ok(Self {
            scale,
            workspace_path,
        })
    }

    #[must_use]
    pub const fn scale(&self) -> StatusBenchScale {
        self.scale
    }

    #[must_use]
    pub fn workspace_path(&self) -> &Path {
        &self.workspace_path
    }

    /// Measure one `ee status` report generation against this fixture.
    pub fn measure_once(&self) -> Result<Duration, String> {
        let started_at = Instant::now();
        let report = StatusReport::gather_for_workspace(&self.workspace_path);
        let elapsed = started_at.elapsed();

        if report.curation_health.total_count != 0 {
            return Err(format!(
                "status benchmark expected 0 curation candidates for scale `{}`, got {}",
                self.scale.name, report.curation_health.total_count
            ));
        }

        black_box(report);
        Ok(elapsed)
    }

    /// Run repeated measurements and return deterministic summary stats.
    pub fn run_iterations(&self, iterations: u32) -> Result<StatusBenchSample, String> {
        if iterations == 0 {
            return Err("status benchmark iterations must be greater than zero".to_owned());
        }

        let mut samples_ms = Vec::with_capacity(iterations as usize);
        for _ in 0..iterations {
            let elapsed = self.measure_once()?;
            samples_ms.push(duration_ms(elapsed));
        }

        let p50_ms = percentile_ms(&samples_ms, 0.50);
        let max_ms = samples_ms
            .iter()
            .copied()
            .fold(0.0_f64, |a, b| if b.is_nan() { a } else { a.max(b) });

        Ok(StatusBenchSample {
            scale_name: self.scale.name,
            memory_count: self.scale.memory_count,
            iterations,
            p50_ms,
            max_ms,
            hard_ceiling_ms: STATUS_BENCH_HARD_CEILING_MS,
            samples_ms,
        })
    }
}

/// Benchmark sample summary for one scale.
#[derive(Clone, Debug)]
pub struct StatusBenchSample {
    pub scale_name: &'static str,
    pub memory_count: usize,
    pub iterations: u32,
    pub p50_ms: f64,
    pub max_ms: f64,
    pub hard_ceiling_ms: f64,
    pub samples_ms: Vec<f64>,
}

/// Complete benchmark report for `ee status`.
#[derive(Clone, Debug)]
pub struct StatusBenchReport {
    pub operation: &'static str,
    pub iterations_per_scale: u32,
    pub aggregate_p50_ms: f64,
    pub hard_ceiling_ms: f64,
    pub scales: Vec<StatusBenchSample>,
}

/// Run the full status benchmark for the required scale set.
pub fn run_status_bench_report(iterations_per_scale: u32) -> Result<StatusBenchReport, String> {
    let mut scales = Vec::with_capacity(STATUS_BENCH_SCALES.len());
    for scale in STATUS_BENCH_SCALES {
        let fixture = StatusBenchFixture::prepare(scale)?;
        let sample = fixture.run_iterations(iterations_per_scale)?;
        scales.push(sample);
    }

    let mut aggregate_samples = Vec::new();
    for scale in &scales {
        aggregate_samples.extend(scale.samples_ms.iter().copied());
    }

    let aggregate_p50_ms = percentile_ms(&aggregate_samples, 0.50);

    Ok(StatusBenchReport {
        operation: STATUS_BENCH_GROUP_NAME,
        iterations_per_scale,
        aggregate_p50_ms,
        hard_ceiling_ms: STATUS_BENCH_HARD_CEILING_MS,
        scales,
    })
}

/// Run the quick-mode status benchmark.
pub fn run_status_bench_quick() -> Result<StatusBenchReport, String> {
    run_status_bench_report(STATUS_BENCH_QUICK_ITERATIONS)
}

/// Returns true when any measured p50 exceeds the configured hard ceiling.
#[must_use]
pub fn status_bench_exceeds_hard_ceiling(report: &StatusBenchReport) -> bool {
    if report.aggregate_p50_ms > STATUS_BENCH_HARD_CEILING_MS {
        return true;
    }

    report
        .scales
        .iter()
        .any(|sample| sample.p50_ms > sample.hard_ceiling_ms)
}

fn status_bench_workspace_path(scale: StatusBenchScale) -> PathBuf {
    let mut path = std::env::temp_dir();
    let unique_id = uuid::Uuid::now_v7();
    path.push(format!(
        "ee_status_bench_{}_{}_{}",
        std::process::id(),
        scale.memory_count,
        unique_id
    ));
    path
}

fn seed_status_bench_memories(
    connection: &DbConnection,
    workspace_path: &Path,
    workspace_id: &str,
    memory_count: usize,
) -> Result<(), String> {
    connection
        .begin()
        .map_err(|error| format!("failed to begin benchmark seed transaction: {error}"))?;
    let seed_result = (|| -> Result<(), String> {
        connection
            .insert_workspace(
                workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().to_string(),
                    name: Some("status benchmark workspace".to_owned()),
                },
            )
            .map_err(|error| format!("failed to insert benchmark workspace: {error}"))?;

        insert_status_bench_memory_rows(connection, workspace_id, memory_count)?;

        Ok(())
    })();

    match seed_result {
        Ok(()) => connection
            .commit()
            .map_err(|error| format!("failed to commit benchmark seed transaction: {error}")),
        Err(error) => {
            let _ = connection.rollback();
            Err(error)
        }
    }
}

fn insert_status_bench_memory_rows(
    connection: &DbConnection,
    workspace_id: &str,
    memory_count: usize,
) -> Result<(), String> {
    const INSERT_CHUNK_SIZE: usize = 250;

    let now = Utc::now().to_rfc3339();
    for chunk_start in (0..memory_count).step_by(INSERT_CHUNK_SIZE) {
        let chunk_end = chunk_start
            .saturating_add(INSERT_CHUNK_SIZE)
            .min(memory_count);
        let mut sql = String::from(
            "INSERT INTO memories (id, workspace_id, level, kind, content, confidence, utility, importance, provenance_uri, trust_class, trust_subclass, provenance_chain_hash, provenance_chain_hash_version, provenance_verification_status, created_at, updated_at, valid_from, valid_to) VALUES ",
        );
        for index in chunk_start..chunk_end {
            if index > chunk_start {
                sql.push_str(", ");
            }
            let memory_id = status_bench_memory_id(memory_count, index);
            let content = format!(
                "Status benchmark memory {index}: deterministic fixture for scale {memory_count}."
            );
            let provenance_chain_hash = format!(
                "blake3:{}",
                blake3::hash(format!("status-bench:{memory_id}:{content}").as_bytes()).to_hex()
            );

            sql.push('(');
            push_sql_text(&mut sql, &memory_id);
            sql.push_str(", ");
            push_sql_text(&mut sql, workspace_id);
            sql.push_str(", 'semantic', 'fact', ");
            push_sql_text(&mut sql, &content);
            sql.push_str(
                ", 0.60, 0.50, 0.50, 'bench://ee_status', 'agent_assertion', 'benchmark_fixture', ",
            );
            push_sql_text(&mut sql, &provenance_chain_hash);
            sql.push_str(", ");
            push_sql_text(&mut sql, PROVENANCE_CHAIN_HASH_VERSION);
            sql.push_str(", ");
            push_sql_text(&mut sql, PROVENANCE_STATUS_UNVERIFIED);
            sql.push_str(", ");
            push_sql_text(&mut sql, &now);
            sql.push_str(", ");
            push_sql_text(&mut sql, &now);
            sql.push_str(", NULL, NULL)");
        }
        connection
            .execute_raw(&sql)
            .map_err(|error| format!("failed to insert benchmark memory rows: {error}"))?;
    }

    Ok(())
}

fn push_sql_text(sql: &mut String, value: &str) {
    sql.push('\'');
    for character in value.chars() {
        if character == '\'' {
            sql.push_str("''");
        } else {
            sql.push(character);
        }
    }
    sql.push('\'');
}

fn status_bench_memory_id(memory_count: usize, index: usize) -> String {
    let seed = ((memory_count as u128) << 64) | (index as u128 + 1);
    MemoryId::from_uuid(uuid::Uuid::from_u128(seed)).to_string()
}

fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

fn percentile_ms(samples: &[f64], percentile: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }

    let mut sorted = samples.to_vec();
    sorted.sort_by(|left, right| left.total_cmp(right));
    let last_index = sorted.len() - 1;
    let rank = (percentile.clamp(0.0, 1.0) * last_index as f64).floor() as usize;
    sorted[rank]
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::core::swarm_brief::{SwarmBriefCommandError, SwarmBriefCommandOutput};
    use crate::models::CapabilityStatus;

    type TestResult = Result<(), String>;

    #[test]
    fn shard_fanout_status_includes_the_blocker_and_safe_inspection_command() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let shards = root.path().join("shards");
        std::fs::create_dir_all(&shards).map_err(|error| error.to_string())?;
        std::fs::write(root.path().join("catalog.db"), b"catalog")
            .map_err(|error| error.to_string())?;
        std::fs::write(shards.join("wsp_test.db"), b"shard").map_err(|error| error.to_string())?;
        let report = resolve_shard_fanout_status(ShardFanoutResolverInput {
            enabled: true,
            workspace_id: Some("wsp_test".to_owned()),
            workspace_root: Some(root.path().join("workspace")),
            shards_dir_override: Some(shards),
        });
        assert_eq!(
            shard_fanout_posture_reason(&report),
            Some(crate::db::shard::SHARD_FANOUT_ROUTING_UNSUPPORTED_CODE)
        );
        assert_eq!(
            shard_fanout_posture_fallback(&report),
            Some(report.recovery[0].command)
        );
        Ok(())
    }

    fn ensure<T: std::fmt::Debug + PartialEq>(actual: T, expected: T, ctx: &str) -> TestResult {
        if actual == expected {
            Ok(())
        } else {
            Err(format!("{ctx}: expected {expected:?}, got {actual:?}"))
        }
    }

    // GH #35: the flat 64 MB byte threshold is unreachable for a small store,
    // so a workspace whose WAL had outgrown its own database was reported as
    // needing nothing. Every connection open replayed that WAL.

    #[test]
    fn evidence_admission_status_distinguishes_unavailable_from_measured_empty() {
        let unavailable = super::EvidenceAdmissionStatusReport::default().data_json();
        assert_eq!(unavailable["status"], "unavailable");
        assert!(unavailable["counts"].is_null());
        assert!(unavailable["quarantine"].is_null());

        let empty = super::EvidenceAdmissionStatusReport {
            counts: Some(crate::db::EvidenceAdmissionCounts::default()),
            quarantine: Some(crate::db::EvidenceQuarantineReasonReport::default()),
        }
        .data_json();
        assert_eq!(empty["status"], "complete");
        assert_eq!(empty["counts"]["quarantined"], 0);
        assert_eq!(empty["quarantine"]["inspected"], 0);
        assert_eq!(
            empty["quarantine"]["quarantineReasons"],
            serde_json::json!({})
        );
    }

    #[test]
    fn evidence_admission_status_marks_bounded_or_unverified_reasons_partial() {
        let mut report = super::EvidenceAdmissionStatusReport {
            counts: Some(crate::db::EvidenceAdmissionCounts {
                admitted: 3,
                quarantined: 65,
                denied: 2,
            }),
            quarantine: Some(crate::db::EvidenceQuarantineReasonReport {
                inspected: 64,
                requires_rescreen: 64,
                ..crate::db::EvidenceQuarantineReasonReport::default()
            }),
        };
        let bounded = report.data_json();
        assert_eq!(bounded["status"], "partial");
        assert_eq!(bounded["counts"]["quarantined"], 65);
        assert_eq!(bounded["counts"]["admitted"], 3);
        assert_eq!(bounded["quarantine"]["requiresRescreen"], 64);
        assert_eq!(bounded["inspectionLimits"]["maxRows"], 64);
        assert_eq!(bounded["inspectionLimits"]["maxBytes"], 262_144);

        report.counts = Some(crate::db::EvidenceAdmissionCounts {
            admitted: 3,
            quarantined: 64,
            denied: 2,
        });
        report.quarantine = Some(crate::db::EvidenceQuarantineReasonReport {
            inspected: 64,
            unverified: 1,
            requires_rescreen: 63,
            ..crate::db::EvidenceQuarantineReasonReport::default()
        });
        assert_eq!(report.data_json()["status"], "partial");

        report.quarantine = None;
        let unavailable_reasons = report.data_json();
        assert_eq!(unavailable_reasons["status"], "partial");
        assert_eq!(unavailable_reasons["counts"]["quarantined"], 64);
        assert!(unavailable_reasons["quarantine"].is_null());
    }

    fn wal_report(bytes: u64, database_bytes: u64, threshold: u64) -> WalStatusReport {
        WalStatusReport {
            bytes,
            frames: bytes / 4096,
            page_size: 4096,
            checkpoint_threshold_bytes: threshold,
            database_bytes,
        }
    }

    #[test]
    fn small_store_with_an_oversized_wal_warrants_a_checkpoint() -> TestResult {
        // The measured shape straight out of `ee init`: 5.6 MB of WAL against a
        // 2.5 MB database, nowhere near the 64 MB byte threshold.
        let report = wal_report(5_632_072, 2_510_848, 67_108_864);
        ensure(
            report.exceeds_threshold(),
            false,
            "byte threshold not reached",
        )?;
        ensure(report.exceeds_database_size(), true, "WAL exceeds database")?;
        ensure(
            report.warrants_checkpoint(),
            true,
            "checkpoint is warranted",
        )
    }

    #[test]
    fn a_wal_smaller_than_its_database_warrants_nothing() -> TestResult {
        let report = wal_report(32, 2_510_848, 67_108_864);
        ensure(report.exceeds_database_size(), false, "WAL is small")?;
        ensure(
            report.warrants_checkpoint(),
            false,
            "no checkpoint warranted",
        )
    }

    #[test]
    fn the_byte_threshold_still_fires_on_a_large_store() -> TestResult {
        // The size-ratio rule must not replace the byte rule: a huge database
        // with a 100 MB WAL passes the ratio test and still needs folding in.
        let report = wal_report(100_000_000, 900_000_000, 67_108_864);
        ensure(
            report.exceeds_database_size(),
            false,
            "WAL is below database size",
        )?;
        ensure(report.exceeds_threshold(), true, "byte threshold reached")?;
        ensure(
            report.warrants_checkpoint(),
            true,
            "checkpoint is warranted",
        )
    }

    #[test]
    fn an_unmeasurable_database_size_disables_only_the_ratio_rule() -> TestResult {
        // `database_bytes == 0` means "could not measure", not "empty file".
        // Treating it as empty would make every WAL look oversized.
        let report = wal_report(5_632_072, 0, 67_108_864);
        ensure(
            report.exceeds_database_size(),
            false,
            "unmeasured size is not a trigger",
        )?;
        ensure(report.warrants_checkpoint(), false, "no false positive")
    }

    #[test]
    fn mesh_capability_flag_decision_covers_documented_truthy_forms() -> TestResult {
        // Every documented truthy form parses to Some(true) via the shared
        // parser; enabled mesh is Ready now that live transport exists. `=1`
        // regressing to Pending is bd-y6o13.
        for raw in ["true", "1", "yes", "on"] {
            ensure(
                mesh_capability_from_flag(crate::config::parse_env_bool_flag(raw)),
                CapabilityStatus::Ready,
                &format!("truthy `{raw}`"),
            )?;
        }
        for parsed in [Some(false), None] {
            ensure(
                mesh_capability_from_flag(parsed),
                CapabilityStatus::Pending,
                "falsy/absent flag",
            )?;
        }
        ensure(
            mesh_capability_from_flag(crate::config::parse_env_bool_flag("maybe")),
            CapabilityStatus::Pending,
            "unparseable flag stays pending",
        )
    }

    fn unique_test_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join("ee-status-tests").join(format!(
            "{}-{}-{nanos}",
            label,
            std::process::id()
        ))
    }

    struct FakeRchRunner {
        output: Result<SwarmBriefCommandOutput, SwarmBriefCommandError>,
    }

    #[derive(Default)]
    struct RecordingRchRunner {
        call: std::sync::Mutex<Option<(String, Vec<String>, PathBuf, u64)>>,
    }

    #[test]
    fn flight_recorder_status_defaults_to_disabled_redacted_posture() -> TestResult {
        let report = flight_recorder_status_from_parts(
            false,
            PathBuf::from("/workspace/obs/flight_recorder"),
            FLIGHT_RECORDER_DEFAULT_RETENTION_DAYS,
            FLIGHT_RECORDER_DEFAULT_MAX_BYTES,
            true,
            false,
        );

        ensure(report.posture, FlightRecorderPosture::Disabled, "posture")?;
        ensure(report.enabled, false, "enabled")?;
        ensure(report.writing, false, "writing")?;
        ensure(report.retention_days, 7, "retention")?;
        ensure(report.max_bytes, 268_435_456, "quota")?;
        ensure(report.redaction_level, "strict", "redaction")
    }

    #[test]
    fn flight_recorder_status_blocks_git_directory_before_writes() -> TestResult {
        let report = flight_recorder_status_from_parts(
            true,
            PathBuf::from("/workspace/.git/flight_recorder"),
            7,
            FLIGHT_RECORDER_DEFAULT_MAX_BYTES,
            true,
            true,
        );

        ensure(
            report.posture,
            FlightRecorderPosture::DirectoryInsideGit,
            "posture",
        )?;
        ensure(report.writing, false, "writing")?;
        ensure(
            report.reason,
            Some("flight_recorder_directory_inside_git"),
            "reason",
        )
    }

    #[test]
    fn flight_recorder_writable_probe_allows_missing_leaf_under_existing_workspace() -> TestResult {
        let workspace = unique_test_dir("flight-recorder-writable-probe");
        let trace_dir = workspace.join("obs").join("flight_recorder");

        ensure(
            flight_recorder_directory_writable(&trace_dir),
            true,
            "missing trace leaf should be writable when an ancestor directory is writable",
        )
    }

    impl SwarmBriefCommandRunner for FakeRchRunner {
        fn run(
            &self,
            _program: &str,
            _args: &[&str],
            _cwd: &Path,
            _timeout_ms: u64,
        ) -> Result<SwarmBriefCommandOutput, SwarmBriefCommandError> {
            self.output.clone()
        }
    }

    impl SwarmBriefCommandRunner for RecordingRchRunner {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            cwd: &Path,
            timeout_ms: u64,
        ) -> Result<SwarmBriefCommandOutput, SwarmBriefCommandError> {
            let mut call = self
                .call
                .lock()
                .map_err(|_| SwarmBriefCommandError::Unavailable("lock poisoned".to_owned()))?;
            *call = Some((
                program.to_owned(),
                args.iter().map(|arg| (*arg).to_owned()).collect(),
                cwd.to_path_buf(),
                timeout_ms,
            ));
            Err(SwarmBriefCommandError::Unavailable(
                "recording runner".to_owned(),
            ))
        }
    }

    fn parse_ts(s: &str) -> Result<DateTime<Utc>, String> {
        DateTime::parse_from_rfc3339(s)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|e| format!("invalid timestamp '{s}': {e}"))
    }

    fn audit_entry(action: &str, timestamp: &str, details: Option<String>) -> StoredAuditEntry {
        StoredAuditEntry {
            id: format!("audit_{action}_{timestamp}"),
            workspace_id: Some("wsp_test".to_string()),
            timestamp: timestamp.to_string(),
            actor: None,
            action: action.to_string(),
            target_type: Some("pack".to_string()),
            target_id: Some("pack_test".to_string()),
            details,
            surface: "pack".to_string(),
            mutation_kind: action.to_string(),
            before_hash: None,
            after_hash: None,
            prev_row_hash: None,
            this_row_hash: None,
        }
    }

    #[cfg(feature = "graph")]
    fn status_skyline_memory(id: &str, confidence: f32, created_at: &str) -> StoredMemory {
        StoredMemory {
            id: id.to_owned(),
            workspace_id: "wsp_status_skyline".to_owned(),
            level: "semantic".to_owned(),
            kind: "note".to_owned(),
            content: format!("Status skyline fixture memory {id}."),
            workflow_id: None,
            confidence,
            utility: 0.5,
            importance: 0.5,
            provenance_uri: None,
            trust_class: "agent_validated".to_owned(),
            trust_subclass: None,
            provenance_chain_hash: None,
            provenance_chain_hash_version: PROVENANCE_CHAIN_HASH_VERSION.to_owned(),
            provenance_verification_status: PROVENANCE_STATUS_UNVERIFIED.to_owned(),
            provenance_verified_at: None,
            provenance_verification_note: None,
            created_at: created_at.to_owned(),
            updated_at: created_at.to_owned(),
            tombstoned_at: None,
            valid_from: None,
            valid_to: None,
        }
    }

    #[cfg(feature = "graph")]
    fn status_skyline_link(id: &str, src_memory_id: &str, dst_memory_id: &str) -> StoredMemoryLink {
        StoredMemoryLink {
            id: id.to_owned(),
            src_memory_id: src_memory_id.to_owned(),
            dst_memory_id: dst_memory_id.to_owned(),
            relation: crate::db::MemoryLinkRelation::Related.as_str().to_owned(),
            weight: 1.0,
            confidence: 1.0,
            directed: false,
            evidence_count: 1,
            last_reinforced_at: None,
            source: crate::db::MemoryLinkSource::Agent.as_str().to_owned(),
            created_at: "2026-05-01T00:00:00Z".to_owned(),
            created_by: Some("status-skyline-test".to_owned()),
            metadata_json: None,
        }
    }

    #[test]
    fn pack_budget_buckets_count_recent_pack_assembled_rows() -> TestResult {
        let now = parse_ts("2026-05-17T07:00:00Z")?;
        let entries = vec![
            audit_entry(
                audit_actions::PACK_ASSEMBLED,
                "2026-05-17T06:59:00Z",
                Some(r#"{"budget":999}"#.to_string()),
            ),
            audit_entry(
                audit_actions::PACK_ASSEMBLED,
                "2026-05-17T06:58:00Z",
                Some(r#"{"budget":1500,"adaptiveBudget":{"adaptive":true}}"#.to_string()),
            ),
            audit_entry(
                audit_actions::PACK_ASSEMBLED,
                "2026-05-17T06:57:00Z",
                Some(r#"{"budget":3000}"#.to_string()),
            ),
            audit_entry(
                audit_actions::PACK_ASSEMBLED,
                "2026-05-17T06:56:00Z",
                Some(r#"{"budget":4000,"adaptiveBudget":{"adaptive":true}}"#.to_string()),
            ),
            audit_entry(
                audit_actions::PACK_ASSEMBLED,
                "2026-05-17T06:55:00Z",
                Some(r#"{"budget":12000}"#.to_string()),
            ),
            audit_entry(
                audit_actions::PACK_ASSEMBLED,
                "2026-05-16T06:55:00Z",
                Some(r#"{"budget":12000,"adaptiveBudget":{"adaptive":true}}"#.to_string()),
            ),
            audit_entry(
                "memory.create",
                "2026-05-17T06:54:00Z",
                Some(r#"{"budget":1500}"#.to_string()),
            ),
        ];

        let report = pack_budget_buckets_from_audit_entries(&entries, now);

        ensure(report.total_invocations, 5, "total recent pack rows")?;
        ensure(report.adaptive_invocations, 2, "adaptive rows")?;
        ensure(report.non_adaptive_invocations, 3, "non-adaptive rows")?;
        ensure(report.below_one_k, 1, "below 1k")?;
        ensure(report.one_to_two_k, 1, "1-2k")?;
        ensure(report.two_to_four_k, 1, "2-4k")?;
        ensure(report.four_to_eight_k, 1, "4-8k")?;
        ensure(report.eight_k_plus, 1, "8k+")
    }

    #[test]
    fn gather_rch_worker_pressure_parses_pressure_blocker() -> TestResult {
        let runner = FakeRchRunner {
            output: Ok(SwarmBriefCommandOutput {
                stdout: r#"{
                    "data": {
                        "workers": [
                            {
                                "id": "worker-a",
                                "diskPressure": "critical",
                                "admissionImpact": "blocked",
                                "reasonCode": "disk_pressure_critical",
                                "freeGb": 0,
                                "freeRatio": 0.03
                            }
                        ]
                    }
                }"#
                .to_string(),
                stderr: String::new(),
            }),
        };

        let report = gather_rch_worker_pressure_with_runner(&runner, Some(Path::new(".")));

        ensure(
            report.status.as_str(),
            "healthy_but_pressure_blocked",
            "pressure status",
        )?;
        ensure(report.worker_count, 1, "worker count")?;
        ensure(report.usable_worker_count, 0, "usable count")?;
        ensure(report.blocked_worker_count, 1, "blocked count")
    }

    #[test]
    fn gather_rch_worker_pressure_defaults_unknown_when_unavailable() -> TestResult {
        let runner = FakeRchRunner {
            output: Err(SwarmBriefCommandError::Unavailable(
                "rch unavailable".to_string(),
            )),
        };

        let report = gather_rch_worker_pressure_with_runner(&runner, Some(Path::new(".")));

        ensure(
            report.status.as_str(),
            "pressure_unknown",
            "pressure status",
        )?;
        ensure(report.worker_count, 0, "worker count")
    }

    #[test]
    fn gather_rch_worker_pressure_uses_bounded_exact_route() -> TestResult {
        let runner = RecordingRchRunner::default();
        let workspace = Path::new("/workspace/status-probe");

        let report = gather_rch_worker_pressure_with_runner(&runner, Some(workspace));
        let call = runner
            .call
            .lock()
            .map_err(|_| "recording runner lock poisoned".to_owned())?
            .clone()
            .ok_or_else(|| "RCH runner was not called".to_owned())?;

        ensure(
            report.status,
            "pressure_unknown".to_owned(),
            "fallback status",
        )?;
        ensure(call.0, "rch".to_owned(), "RCH program")?;
        ensure(
            call.1,
            vec![
                "status".to_owned(),
                "--workers".to_owned(),
                "--jobs".to_owned(),
                "--json".to_owned(),
            ],
            "RCH arguments",
        )?;
        ensure(call.2, workspace.to_path_buf(), "RCH cwd")?;
        ensure(call.3, 500, "RCH timeout")?;
        ensure(
            RCH_WORKER_PRESSURE_TIMEOUT_MS,
            500,
            "production RCH timeout constant",
        )
    }

    #[test]
    fn tailscale_socket_override_replaces_default_candidates() -> TestResult {
        let mut config = TailscaleSocketProbeConfig::mesh_enabled();

        apply_tailscale_socket_override(
            &mut config,
            Some(" /tmp/ee-fake-tailscaled.sock ".to_owned()),
        );

        ensure(
            config.socket_candidates,
            vec![PathBuf::from("/tmp/ee-fake-tailscaled.sock")],
            "socket override should replace default socket candidates",
        )
    }

    #[test]
    fn tailscale_socket_override_ignores_blank_values() -> TestResult {
        let mut config = TailscaleSocketProbeConfig::mesh_enabled();
        let default_candidates = config.socket_candidates.clone();

        apply_tailscale_socket_override(&mut config, Some("   ".to_owned()));

        ensure(
            config.socket_candidates,
            default_candidates,
            "blank socket override should leave default candidates unchanged",
        )
    }

    fn stored_memory_fixture(
        id: &str,
        confidence: f32,
        provenance_uri: Option<&str>,
        updated_at: &str,
        tombstoned_at: Option<&str>,
    ) -> StoredMemory {
        StoredMemory {
            id: id.to_owned(),
            workspace_id: "ws_test".to_owned(),
            level: "semantic".to_owned(),
            kind: "fact".to_owned(),
            content: format!("test memory {id}"),
            workflow_id: None,
            confidence,
            utility: 0.5,
            importance: 0.5,
            provenance_uri: provenance_uri.map(str::to_owned),
            trust_class: "agent_assertion".to_owned(),
            trust_subclass: None,
            provenance_chain_hash: Some(format!("blake3:{id}")),
            provenance_chain_hash_version: PROVENANCE_CHAIN_HASH_VERSION.to_owned(),
            provenance_verification_status: PROVENANCE_STATUS_UNVERIFIED.to_owned(),
            provenance_verified_at: None,
            provenance_verification_note: None,
            created_at: updated_at.to_owned(),
            updated_at: updated_at.to_owned(),
            tombstoned_at: tombstoned_at.map(str::to_owned),
            valid_from: None,
            valid_to: None,
        }
    }

    #[test]
    fn status_report_gather_returns_valid_report() -> TestResult {
        let report = StatusReport::gather_with_options(&StatusOptions::default());

        ensure(
            report.capabilities.runtime,
            CapabilityStatus::Ready,
            "runtime should be ready",
        )?;
        ensure(
            report.capabilities.storage,
            CapabilityStatus::Pending,
            "storage not inspected without workspace",
        )?;
        ensure(
            report.capabilities.search,
            CapabilityStatus::Pending,
            "search not inspected without workspace",
        )?;
        ensure(
            report.capabilities.mesh,
            CapabilityStatus::Pending,
            "mesh should default to disabled/pending",
        )?;
        ensure(
            report.capabilities.agent_detection,
            CapabilityStatus::Ready,
            "agent detection should be ready",
        )?;
        ensure(report.runtime.engine, "asupersync", "runtime engine")?;
        ensure(report.runtime.profile, "current_thread", "runtime profile")?;
        ensure(
            report.derived_assets.len(),
            3,
            "derived assets should be reported",
        )?;
        Ok(())
    }

    #[test]
    fn summary_probe_mode_skips_external_status_sources() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        super::super::profile::reset_path_probe_calls_for_test();

        let report = StatusReport::gather_with_options(&StatusOptions {
            workspace_path: Some(temp.path().to_path_buf()),
            probe_mode: StatusProbeMode::Summary,
        });

        ensure(
            report.rch_worker_pressure.status,
            "not_collected".to_owned(),
            "summary RCH posture",
        )?;
        ensure(
            report.host_calibration.is_none(),
            true,
            "summary host calibration omitted",
        )?;
        ensure(
            report.tailscale_local.is_none(),
            true,
            "summary Tailscale probe omitted",
        )?;
        ensure(
            report.flight_recorder.posture,
            FlightRecorderPosture::NotCollected,
            "summary flight-recorder filesystem posture",
        )?;
        ensure(
            report.lexical_ram_tier.collection_status,
            "not_collected",
            "summary lexical RAM-tier posture",
        )?;
        for subsystem_id in ["flight_recorder", "rch_worker_pressure"] {
            let row = report
                .posture
                .subsystems
                .iter()
                .find(|row| row.id == subsystem_id)
                .ok_or_else(|| format!("missing {subsystem_id} posture row"))?;
            ensure(row.checks_passed, 0, "skipped source checks passed")?;
            ensure(row.reason, Some("not_collected"), "skipped source reason")?;
            ensure(
                report
                    .posture
                    .this_operation
                    .subsystems_used
                    .contains(&subsystem_id),
                false,
                "skipped source is not used",
            )?;
            ensure(
                report
                    .posture
                    .this_operation
                    .subsystems_skipped
                    .contains(&subsystem_id),
                true,
                "skipped source is listed as skipped",
            )?;
        }
        ensure(
            super::super::profile::path_probe_calls_for_test(),
            0,
            "summary status must not inspect filesystem capacity",
        )?;
        ensure(
            StatusProbeMode::Summary.includes_external(),
            false,
            "summary probe policy",
        )?;
        ensure(
            StatusProbeMode::Full.includes_external(),
            true,
            "full probe policy",
        )
    }

    #[test]
    fn workspace_status_defaults_to_full_probe_mode() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        super::super::profile::reset_path_probe_calls_for_test();

        let _report = StatusReport::gather_for_workspace(temp.path());

        ensure(
            super::super::profile::path_probe_calls_for_test(),
            1,
            "non-CLI status consumers retain full external collection",
        )
    }

    #[test]
    fn workspace_status_keeps_literal_environment_syntax_in_resolved_path() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = temp.path().join("literal-${PATH}");
        fs::create_dir_all(workspace.join(".ee")).map_err(|error| error.to_string())?;
        let workspace = workspace
            .canonicalize()
            .map_err(|error| error.to_string())?;

        let report = gather_workspace_status(Some(&workspace))
            .ok_or_else(|| "resolved workspace must produce workspace status".to_owned())?;

        ensure(report.root, workspace.clone(), "literal workspace root")?;
        ensure(
            report.canonical_root,
            workspace.clone(),
            "literal canonical workspace root",
        )?;
        ensure(
            report.config_dir,
            workspace.join(".ee"),
            "literal marker path",
        )?;
        ensure(
            report.marker_present,
            true,
            "existing literal workspace marker",
        )?;
        ensure(
            report.fingerprint,
            crate::config::workspace_fingerprint(&workspace),
            "workspace fingerprint follows the addressed filesystem root",
        )?;
        ensure(
            workspace.join(".ee/ee.db").exists(),
            false,
            "workspace status inspection does not create a store",
        )
    }

    #[test]
    fn status_read_pool_degradations_emit_acquire_timeout() -> TestResult {
        let mut degradations = Vec::new();
        let read_pool = ReadPoolStatusReport {
            ad_hoc_bypass_count: 1,
            ..ReadPoolStatusReport::default()
        };

        push_read_pool_degradations(&mut degradations, &read_pool);

        ensure(degradations.len(), 1, "degraded count")?;
        ensure(
            degradations[0].code,
            READ_POOL_ACQUIRE_TIMEOUT_CODE,
            "degraded code",
        )?;
        ensure(degradations[0].severity, "medium", "degraded severity")
    }

    #[test]
    fn status_read_pool_degradations_emit_undersized_after_full_window() -> TestResult {
        let mut degradations = Vec::new();
        let read_pool = ReadPoolStatusReport {
            acquire_wait: ReadPoolAcquireWaitReport {
                samples: READ_POOL_UNDERSIZED_SAMPLE_FLOOR,
                p50_ns: 1,
                p99_ns: READ_POOL_UNDERSIZED_P99_THRESHOLD.as_nanos(),
            },
            ..ReadPoolStatusReport::default()
        };

        push_read_pool_degradations(&mut degradations, &read_pool);

        ensure(degradations.len(), 1, "degraded count")?;
        ensure(
            degradations[0].code,
            READ_POOL_UNDERSIZED_CODE,
            "degraded code",
        )?;
        ensure(degradations[0].severity, "low", "degraded severity")
    }

    #[test]
    fn status_read_pool_degradations_wait_for_full_sample_window() -> TestResult {
        let mut degradations = Vec::new();
        let read_pool = ReadPoolStatusReport {
            acquire_wait: ReadPoolAcquireWaitReport {
                samples: READ_POOL_UNDERSIZED_SAMPLE_FLOOR - 1,
                p50_ns: 1,
                p99_ns: READ_POOL_UNDERSIZED_P99_THRESHOLD.as_nanos(),
            },
            ..ReadPoolStatusReport::default()
        };

        push_read_pool_degradations(&mut degradations, &read_pool);

        ensure(degradations.is_empty(), true, "degraded count")
    }

    #[test]
    fn cass_probe_maps_trusted_discovery_without_path_lookup_execution() -> TestResult {
        let ready = cass_discovery_to_capability(Ok(crate::cass::DiscoveredBinary::new(
            PathBuf::from("/usr/bin/cass"),
            crate::cass::DiscoverySource::Path,
        )));
        ensure(ready, CapabilityStatus::Ready, "trusted cass discovery")?;

        let pending = cass_discovery_to_capability(Err(crate::cass::CassError::BinaryNotFound {
            binary: PathBuf::from("cass"),
        }));
        ensure(pending, CapabilityStatus::Pending, "missing cass binary")?;

        let degraded = cass_discovery_to_capability(Err(crate::cass::CassError::InvalidBinary {
            binary: PathBuf::from("cass"),
            reason: "relative PATH lookup is not trusted".to_owned(),
        }));
        ensure(degraded, CapabilityStatus::Degraded, "invalid cass binary")
    }

    #[test]
    fn feedback_health_source_counts_redact_sensitive_source_ids() -> TestResult {
        let health = FeedbackSourceHealth::from(FeedbackSourceHarmfulCount {
            source_id: "file:///Users/alice/private/outcome.jsonl?api_key=redaction-fixture"
                .to_owned(),
            harmful_count: 3,
        });

        ensure(health.harmful_count, 3, "harmful count should be preserved")?;
        assert!(
            health.source_id.contains("[REDACTED_PATH]"),
            "source ID should redact path-like segments: {}",
            health.source_id
        );
        assert!(
            health.source_id.contains("[REDACTED:"),
            "source ID should redact secret-like segments: {}",
            health.source_id
        );
        assert!(
            !health.source_id.contains("/Users/alice")
                && !health.source_id.contains("redaction-fixture"),
            "source ID leaked sensitive material: {}",
            health.source_id
        );
        Ok(())
    }

    #[test]
    fn feedback_health_source_counts_preserve_safe_source_ids() -> TestResult {
        let health = FeedbackSourceHealth::from(FeedbackSourceHarmfulCount {
            source_id: "agent://run/public-feedback".to_owned(),
            harmful_count: 1,
        });

        ensure(
            health.source_id,
            "agent://run/public-feedback".to_owned(),
            "safe source IDs should remain readable",
        )
    }

    #[test]
    fn status_report_includes_deferred_agent_inventory() -> TestResult {
        let report = StatusReport::gather_with_options(&StatusOptions::default());

        ensure(
            report.agent_inventory.status.as_str(),
            "not_inspected",
            "agent inventory status",
        )?;
        ensure(
            report.agent_inventory.inspection_command,
            "ee agent status --json",
            "agent inventory inspection command",
        )?;
        ensure(
            report.agent_inventory.installed_agents.is_empty(),
            true,
            "status report should not expose machine-specific roots",
        )
    }

    #[test]
    fn status_report_includes_degradations_for_uninspected_subsystems() -> TestResult {
        let report = StatusReport::gather_with_options(&StatusOptions::default());

        ensure(report.degradations.len(), 3, "three degradations expected")?;

        let storage_deg = report
            .degradations
            .iter()
            .find(|d| d.code == "storage_not_inspected");
        ensure(storage_deg.is_some(), true, "storage degradation exists")?;

        let search_deg = report
            .degradations
            .iter()
            .find(|d| d.code == "search_not_inspected");
        ensure(search_deg.is_some(), true, "search degradation exists")?;

        let memory_health_deg = report
            .degradations
            .iter()
            .find(|d| d.code == "memory_health_unavailable");
        ensure(
            memory_health_deg.is_some(),
            true,
            "memory health degradation exists",
        )?;

        Ok(())
    }

    #[test]
    fn degraded_storage_capability_reports_specific_and_broad_codes() -> TestResult {
        let mut degradations = Vec::new();
        push_storage_capability_degradation(
            &mut degradations,
            CapabilityStatus::Degraded,
            Some(Path::new(".")),
        );

        ensure(
            degradations
                .iter()
                .map(|degradation| degradation.code)
                .collect(),
            vec!["storage_degraded", "storage_unavailable"],
            "storage degraded aliases",
        )?;
        ensure(
            degradations
                .iter()
                .map(|degradation| degradation.severity)
                .collect(),
            vec!["medium", "high"],
            "storage degraded severities",
        )
    }

    #[test]
    fn status_storage_posture_reports_uncommitted_write_replay_required() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ee_dir = temp.path().join(".ee");
        std::fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        let connection =
            DbConnection::open_file(ee_dir.join("ee.db")).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        super::super::write_owner::mark_write_replay_required(temp.path())
            .map_err(|error| error.to_string())?;

        let report = StatusReport::gather_for_workspace(temp.path());
        let storage = report
            .posture
            .subsystems
            .iter()
            .find(|subsystem| subsystem.id == "storage")
            .ok_or_else(|| "missing storage posture row".to_string())?;

        ensure(
            report.capabilities.storage,
            CapabilityStatus::Ready,
            "storage capability remains ready",
        )?;
        ensure(
            storage.status,
            SubsystemPostureStatus::DegradedRecoverable,
            "storage posture is recoverable",
        )?;
        ensure(
            storage.reason,
            Some("uncommitted_write_replay_required"),
            "storage replay reason",
        )
    }

    #[test]
    fn status_memory_health_uses_one_consistent_snapshot_across_writer_commit() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ee_dir = temp.path().join(".ee");
        std::fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        let database_path = ee_dir.join("ee.db");
        let writer = DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        writer.migrate().map_err(|error| error.to_string())?;
        let canonical_workspace = temp
            .path()
            .canonicalize()
            .unwrap_or_else(|_| temp.path().to_path_buf());
        let workspace_id = stable_workspace_id(&canonical_workspace);
        writer
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: canonical_workspace.display().to_string(),
                    name: Some("status-snapshot-consistency".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;

        let read_pool = registered_process_read_pool(
            DatabaseConfig::file(database_path.clone()),
            PoolConfig::default_single(),
        );
        let snapshot = read_pool
            .pin_snapshot()
            .map_err(|error| error.to_string())?;
        let connection = snapshot
            .checked_connection()
            .map_err(|error| error.to_string())?;
        let (before, _) = gather_memory_health_with_connection(Some(temp.path()), Some(connection));
        ensure(before.total_count, 0_u32, "snapshot starts empty")?;

        writer
            .insert_memory(
                "mem_00000000000000000000000041",
                &crate::db::CreateMemoryInput {
                    workspace_id: workspace_id.clone(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: "Status must report one coherent database generation.".to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.8,
                    importance: 0.7,
                    provenance_uri: None,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|error| error.to_string())?;

        let (during, _) = gather_memory_health_with_connection(Some(temp.path()), Some(connection));
        ensure(
            during.total_count,
            0_u32,
            "pinned status snapshot excludes concurrent commit",
        )?;
        snapshot.commit().map_err(|error| error.to_string())?;

        let (after, _) = gather_memory_health_with_connection(Some(temp.path()), None);
        ensure(
            after.total_count,
            1_u32,
            "new status snapshot observes committed memory",
        )
    }

    #[test]
    fn status_index_probe_reuses_pinned_snapshot_without_nested_transaction() -> TestResult {
        for filename in ["ee.db", "shared-status.db"] {
            let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
            let ee_dir = temp.path().join(".ee");
            std::fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
            let database_path = ee_dir.join(filename);
            let writer =
                DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
            writer.migrate().map_err(|error| error.to_string())?;
            let canonical_workspace = temp
                .path()
                .canonicalize()
                .unwrap_or_else(|_| temp.path().to_path_buf());
            let workspace_id = stable_workspace_id(&canonical_workspace);
            writer
                .insert_workspace(
                    &workspace_id,
                    &CreateWorkspaceInput {
                        path: canonical_workspace.display().to_string(),
                        name: Some("status-index-snapshot".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            let _embedder_guard =
                crate::core::index::install_test_hash_workspace_embedder(&workspace_id);

            let read_pool = registered_process_read_pool(
                DatabaseConfig::file(database_path),
                PoolConfig::default_single(),
            );
            let snapshot = read_pool
                .pin_snapshot()
                .map_err(|error| error.to_string())?;
            let connection = snapshot
                .checked_connection()
                .map_err(|error| error.to_string())?;
            let status = gather_status_index_status(Some(temp.path()), Some(connection))
                .ok_or_else(|| "explicit workspace must produce an index status probe".to_owned())?
                .map_err(|_error| {
                    "pinned status snapshot must not start a nested evidence transaction".to_owned()
                })?;

            ensure(
                &status.health,
                &IndexHealth::Missing,
                "missing fixture index",
            )?;
            ensure(status.db_memory_count, 0_u32, "empty fixture memory count")?;
            let index_status = Ok(status);
            let admission = super::gather_evidence_admission_status(
                Some(temp.path()),
                Some(connection),
                Some(&index_status),
            );
            ensure(
                admission.data_json()["status"].as_str(),
                Some("complete"),
                "evidence inspection uses the pinned connection's actual database path",
            )?;
            ensure(
                admission.counts,
                Some(crate::db::EvidenceAdmissionCounts::default()),
                "empty evidence totals belong to the same snapshot",
            )?;
            ensure(
                admission.quarantine,
                Some(crate::db::EvidenceQuarantineReasonReport::default()),
                "empty quarantine needs no body scan or nested transaction",
            )?;
            snapshot.commit().map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    #[test]
    fn maintenance_wal_checkpoint_clears_growth_degradation() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let ee_dir = temp.path().join(".ee");
        std::fs::create_dir_all(&ee_dir).map_err(|error| error.to_string())?;
        let database_path = ee_dir.join("ee.db");
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;

        connection
            .execute_raw("PRAGMA wal_autocheckpoint = 0")
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw(
                "CREATE TABLE checkpoint_fixture (id INTEGER PRIMARY KEY, value TEXT NOT NULL)",
            )
            .map_err(|error| error.to_string())?;
        for index in 0..64 {
            connection
                .execute_raw(&format!(
                    "INSERT INTO checkpoint_fixture (value) VALUES ('value-{index}')"
                ))
                .map_err(|error| error.to_string())?;
        }

        let before = connection.wal_status().map_err(|error| error.to_string())?;
        if before.bytes == 0 {
            return Err("checkpoint fixture did not create a WAL sidecar".to_owned());
        }
        let threshold = before.bytes.saturating_sub(1).max(1);
        let before_report = WalStatusReport::from_wal_status(before, threshold);
        let mut before_degradations = Vec::new();
        push_wal_degradations(&mut before_degradations, &before_report);
        ensure(
            before_degradations
                .iter()
                .any(|entry| entry.code == WAL_GROWTH_EXCEEDS_THRESHOLD_CODE),
            true,
            "WAL growth degradation exists before checkpoint",
        )?;

        let checkpoint = connection
            .wal_checkpoint(crate::db::WalCheckpointMode::Truncate)
            .map_err(|error| error.to_string())?;
        if checkpoint.busy {
            return Err("single-connection checkpoint should not report busy".to_owned());
        }
        let after_report = WalStatusReport::from_wal_status(checkpoint.after, threshold);
        let mut after_degradations = Vec::new();
        push_wal_degradations(&mut after_degradations, &after_report);
        ensure(
            after_degradations.iter().all(|entry| {
                entry.code != WAL_GROWTH_EXCEEDS_THRESHOLD_CODE
                    && entry.code != WAL_GROWTH_NO_WRITER_CODE
            }),
            true,
            "WAL growth degradations are cleared after checkpoint",
        )
    }

    #[test]
    fn degraded_search_capability_reports_specific_and_broad_codes() -> TestResult {
        let mut degradations = Vec::new();
        push_search_capability_degradation(
            &mut degradations,
            CapabilityStatus::Degraded,
            Some(Path::new(".")),
            SearchSemanticPosture::NotProbed,
        );

        ensure(
            degradations
                .iter()
                .map(|degradation| degradation.code)
                .collect(),
            vec!["search_index_degraded", "search_unavailable"],
            "search degraded aliases",
        )?;
        ensure(
            degradations
                .iter()
                .map(|degradation| degradation.severity)
                .collect(),
            vec!["medium", "medium"],
            "search degraded severities",
        )
    }

    #[cfg(unix)]
    #[test]
    fn index_publication_contention_keeps_status_watermarks_and_repair_unknown() -> TestResult {
        use rustix::fs::{FlockOperation, flock};

        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = root
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let ee_dir = workspace.join(".ee");
        std::fs::create_dir(&ee_dir).map_err(|error| error.to_string())?;
        let publisher = std::fs::File::open(&ee_dir).map_err(|error| error.to_string())?;
        flock(&publisher, FlockOperation::NonBlockingLockExclusive)
            .map_err(|error| error.to_string())?;

        let cached = gather_status_index_status(Some(&workspace), None);
        assert!(matches!(
            cached.as_ref(),
            Some(Err(IndexStatusError::GenerationInspectionUnavailable(_)))
        ));
        assert_eq!(
            search_semantic_posture_from_index_status(cached.as_ref()),
            SearchSemanticPosture::NotProbed
        );
        let assets = gather_derived_assets_with_index_status(
            Some(&workspace),
            &gather_graph_snapshot_artifact(None),
            cached.as_ref(),
        );
        let search = assets
            .iter()
            .find(|asset| asset.name == SEARCH_INDEX_ASSET_NAME)
            .ok_or_else(|| "missing search asset".to_owned())?;
        assert_eq!(search.status, DerivedAssetStatus::Unavailable);
        assert_eq!(search.source_high_watermark, None);
        assert_eq!(search.asset_high_watermark, None);
        assert_eq!(search.high_watermark_lag, None);
        assert_eq!(search.repair, Some(SEARCH_INDEX_STATUS_COMMAND));
        assert_eq!(
            maintenance_posture_fallback(&assets),
            Some(SEARCH_INDEX_STATUS_COMMAND)
        );
        assert_eq!(
            pack_posture_fallback(
                SubsystemPostureStatus::Ok,
                SubsystemPostureStatus::DegradedRecoverable,
                Some(SEARCH_INDEX_STATUS_COMMAND),
            ),
            Some(SEARCH_INDEX_STATUS_COMMAND)
        );

        let mut degradations = Vec::new();
        push_search_capability_degradation(
            &mut degradations,
            CapabilityStatus::Degraded,
            Some(&workspace),
            SearchSemanticPosture::NotProbed,
        );
        assert!(degradations.iter().all(|entry| {
            !entry.message.contains("missing")
                && !entry.message.contains("corrupt")
                && !entry.repair.contains("rebuild")
        }));
        assert!(!ee_dir.join("index").exists());
        assert!(!ee_dir.join("ee.db").exists());
        Ok(())
    }

    #[test]
    fn maintenance_repair_targets_the_measured_stale_asset() {
        let mut index = index_report_with_embedding(None);
        index.health = IndexHealth::Stale;
        index.repair_hint = Some(SEARCH_INDEX_REBUILD_COMMAND);
        let stale_index = DerivedAssetReport::from_index_status(&index);
        assert_eq!(
            maintenance_posture_fallback(&[stale_index]),
            Some(SEARCH_INDEX_REBUILD_COMMAND)
        );
        assert_eq!(
            pack_posture_fallback(
                SubsystemPostureStatus::Ok,
                SubsystemPostureStatus::DegradedRecoverable,
                Some(SEARCH_LEXICAL_ONLY_REPAIR),
            ),
            Some(SEARCH_INDEX_REBUILD_COMMAND),
            "a measured lexical-only index retains the search repair in pack posture"
        );

        let mut graph = gather_graph_snapshot_artifact(None);
        graph.status = DerivedAssetStatus::Stale;
        assert_eq!(
            maintenance_posture_fallback(&[DerivedAssetReport::from_graph_snapshot_artifact(
                &graph
            )]),
            Some(GRAPH_SNAPSHOT_REFRESH_COMMAND),
            "a stale graph snapshot must not recommend rebuilding the search index"
        );
    }

    #[test]
    fn degraded_toon_output_reports_unavailable_code() -> TestResult {
        let mut degradations = Vec::new();
        push_toon_output_capability_degradation(&mut degradations, CapabilityStatus::Degraded);

        ensure(
            degradations
                .iter()
                .map(|degradation| degradation.code)
                .collect(),
            vec!["toon_unavailable"],
            "toon degraded code",
        )?;
        ensure(
            degradations
                .iter()
                .map(|degradation| degradation.repair)
                .collect(),
            vec!["Unset `EE_DISABLE_TOON` or use `--format json`."],
            "toon degraded repair",
        )
    }

    /// bd-reality-core-convergence-1azkt.34 planted negative.
    ///
    /// This is the acceptance item the 2026-09-05 pass explicitly left
    /// unexecuted: *"a build without the `graph` feature still reports the
    /// build-time `graph_feature_disabled`, not the config code."* Before this
    /// gate a graph-less build emitted BOTH, and the config code's repair —
    /// `ee config set graph.feature.skyline.enabled true` — cannot help on a
    /// binary with no graph feature. That is the symmetric twin of the defect
    /// bd-…​.31 fixed in the other direction.
    ///
    /// The graph-availability input is a parameter rather than a read of
    /// `EE_DIAG_FORCE_CAPABILITY_GAP`, so this runs on the DEFAULT build and in
    /// the default CI lane. A `#[cfg(not(feature = "graph"))]` test would be
    /// invisible there, and mutating a process-global env var inside a `#[test]`
    /// would race every other test in the binary.
    #[test]
    fn status_skyline_config_degradation_yields_to_a_build_time_graph_gap() -> TestResult {
        // Graph available + config disabled: the config code is the right and
        // only answer. This arm is what makes the negative below meaningful —
        // without it, a function that never emitted anything would also pass.
        let mut enabled_build = Vec::new();
        push_status_skyline_feature_disabled_degradation(
            &mut enabled_build,
            SkylineFeatureFlag::Read(false),
            false,
        );
        ensure(
            enabled_build
                .iter()
                .map(|degradation| degradation.code)
                .collect::<Vec<_>>(),
            vec!["graph_skyline_disabled"],
            "a graph-enabled build must still explain the config choice",
        )?;
        ensure(
            enabled_build
                .iter()
                .map(|degradation| degradation.repair)
                .collect::<Vec<_>>(),
            vec!["ee config set graph.feature.skyline.enabled true"],
            "the config repair must stay actionable on a graph-enabled build",
        )?;

        // Graph absent for build reasons: the config code must not appear. The
        // build-time code is pushed by push_graph_capability_degradation, which
        // is asserted separately below.
        let mut graph_less_build = Vec::new();
        push_status_skyline_feature_disabled_degradation(
            &mut graph_less_build,
            SkylineFeatureFlag::Read(false),
            true,
        );
        ensure(
            graph_less_build.is_empty(),
            true,
            "a graph-less build must not advise setting a config key that cannot help",
        )?;

        // And the build-time code IS what such a build reports.
        let mut capability = Vec::new();
        push_graph_capability_degradation(&mut capability, GraphComputeStatus::Unavailable);
        ensure(
            capability
                .iter()
                .map(|degradation| degradation.code)
                .collect::<Vec<_>>(),
            vec!["graph_feature_disabled"],
            "a graph-less build must report the build-time code",
        )?;

        // Composed: exactly one explanation, and it is the build-time one.
        let mut combined = Vec::new();
        push_graph_capability_degradation(&mut combined, GraphComputeStatus::Unavailable);
        push_status_skyline_feature_disabled_degradation(
            &mut combined,
            SkylineFeatureFlag::Read(false),
            true,
        );
        ensure(
            combined
                .iter()
                .map(|degradation| degradation.code)
                .collect::<Vec<_>>(),
            vec!["graph_feature_disabled"],
            "a graph-less build must report the build-time code and no config code",
        )?;

        // The suppression is scoped to the disabled case only: an enabled
        // config, an unset one, and no workspace at all still emit nothing, so
        // the gate cannot be credited for silence it did not cause.
        for enabled in [
            SkylineFeatureFlag::Read(true),
            SkylineFeatureFlag::Unset,
            SkylineFeatureFlag::NoWorkspace,
        ] {
            let mut other = Vec::new();
            push_status_skyline_feature_disabled_degradation(&mut other, enabled, false);
            ensure(
                other.is_empty(),
                true,
                "only an explicitly disabled config emits the skyline code",
            )?;
        }

        // The state that used to be silent. An unreadable config is reported
        // with its OWN code, never as `graph_skyline_disabled`, because the
        // reader never learned whether the operator turned the section off.
        // Without this arm the Unreadable branch could be deleted and every
        // other assertion here would still pass. bd-l7t9x.
        let mut unreadable = Vec::new();
        push_status_skyline_feature_disabled_degradation(
            &mut unreadable,
            SkylineFeatureFlag::Unreadable,
            false,
        );
        ensure(
            unreadable
                .iter()
                .map(|degradation| degradation.code)
                .collect::<Vec<_>>(),
            vec!["graph_skyline_flag_unreadable"],
            "an unreadable skyline config must report its own code",
        )?;
        ensure(
            unreadable
                .iter()
                .map(|degradation| degradation.severity)
                .collect::<Vec<_>>(),
            vec!["medium"],
            "an unreadable config is not an info-level choice",
        )?;

        // And it is suppressed on a graph-less build for the same reason the
        // config code is: the config is not why the skyline is missing there.
        let mut unreadable_graph_less = Vec::new();
        push_status_skyline_feature_disabled_degradation(
            &mut unreadable_graph_less,
            SkylineFeatureFlag::Unreadable,
            true,
        );
        ensure(
            unreadable_graph_less.is_empty(),
            true,
            "a graph-less build must not advise reading a config that cannot help",
        )?;
        Ok(())
    }

    /// The build predicate must agree with the report the status surface
    /// actually computes, or the two degradations could disagree within one
    /// response.
    #[test]
    fn graph_capability_predicate_matches_the_compute_report_1azkt_34() -> TestResult {
        let report = gather_graph_compute(None);
        ensure(
            graph_capability_unavailable_for_build(),
            matches!(report.status, GraphComputeStatus::Unavailable),
            "skyline gate and graph compute report must agree on availability",
        )
    }

    #[test]
    fn status_skyline_reports_degenerate_communities() -> TestResult {
        let mut degradations = Vec::new();
        push_skyline_degenerate_communities_degradation(&mut degradations, Some(2));

        let skyline_deg = degradations
            .iter()
            .find(|degradation| degradation.code == GRAPH_SKYLINE_DEGENERATE_COMMUNITIES_CODE)
            .ok_or_else(|| "missing skyline degenerate communities degradation".to_string())?;

        ensure(skyline_deg.severity, "info", "skyline severity")?;
        ensure(
            skyline_deg.message.contains("degenerate"),
            true,
            "skyline message mentions degenerate",
        )?;
        ensure(
            skyline_deg.message.contains("communities"),
            true,
            "skyline message mentions communities",
        )?;

        let mut sufficient = Vec::new();
        push_skyline_degenerate_communities_degradation(&mut sufficient, Some(3));
        ensure(
            sufficient.is_empty(),
            true,
            "three communities is sufficient",
        )
    }

    #[cfg(feature = "graph")]
    #[test]
    fn status_skyline_builds_rows_from_visible_link_communities() -> TestResult {
        let links = vec![
            status_skyline_link(
                "link_status_skyline_0000000000001",
                "mem_status_skyline_a1",
                "mem_status_skyline_a2",
            ),
            status_skyline_link(
                "link_status_skyline_0000000000002",
                "mem_status_skyline_b1",
                "mem_status_skyline_b2",
            ),
        ];
        let memories = vec![
            status_skyline_memory("mem_status_skyline_a1", 0.6, "2026-05-01T00:00:00Z"),
            status_skyline_memory("mem_status_skyline_a2", 0.8, "2026-05-01T00:00:00Z"),
            status_skyline_memory("mem_status_skyline_b1", 0.9, "2026-05-02T00:00:00Z"),
            status_skyline_memory("mem_status_skyline_b2", 1.0, "2026-05-02T00:00:00Z"),
        ];
        let as_of = parse_ts("2026-05-03T00:00:00Z")?;

        let skyline = status_skyline_from_links(&links, &memories, as_of);

        ensure(skyline.community_count, 2, "community count")?;
        ensure(skyline.rows.len(), 2, "skyline row count")?;
        ensure(
            skyline.rows.iter().all(|row| row.memory_count == 2),
            true,
            "each community row has two memories",
        )?;
        ensure(
            skyline
                .rows
                .iter()
                .any(|row| (row.mean_trust - 0.7).abs() <= 0.000_1),
            true,
            "first community mean trust surfaced",
        )?;
        ensure(
            skyline
                .rows
                .iter()
                .any(|row| (row.mean_age_days - 2.0).abs() <= 0.000_1),
            true,
            "first community mean age surfaced",
        )?;
        ensure(
            skyline
                .rows
                .iter()
                .all(|row| !row.structural_health.is_empty()),
            true,
            "structural health labels are populated",
        )
    }

    #[cfg(feature = "graph")]
    #[test]
    fn status_skyline_report_populates_rows_when_enabled() -> TestResult {
        const MEMORY_A: &str = "mem_00000000000000000000002003";
        const MEMORY_B: &str = "mem_00000000000000000000002004";

        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let config_dir = temp.path().join(".ee");
        std::fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        std::fs::write(
            config_dir.join("config.toml"),
            "[graph.feature.skyline]\nenabled = true\n",
        )
        .map_err(|error| error.to_string())?;
        let database_path = config_dir.join("ee.db");
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let canonical_workspace = temp
            .path()
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let workspace_id = stable_workspace_id(&canonical_workspace);
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: canonical_workspace.to_string_lossy().into_owned(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;
        for memory_id in [MEMORY_A, MEMORY_B] {
            connection
                .insert_memory(
                    memory_id,
                    &crate::db::CreateMemoryInput {
                        workspace_id: workspace_id.clone(),
                        level: "semantic".to_owned(),
                        kind: "note".to_owned(),
                        content: format!("Status skyline enabled fixture {memory_id}."),
                        workflow_id: None,
                        confidence: 0.8,
                        utility: 0.5,
                        importance: 0.5,
                        provenance_uri: None,
                        trust_class: "agent_validated".to_owned(),
                        trust_subclass: None,
                        tags: Vec::new(),
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;
        }
        connection
            .insert_memory_link(
                "link_00000000000000000000002005",
                &crate::db::CreateMemoryLinkInput {
                    src_memory_id: MEMORY_A.to_owned(),
                    dst_memory_id: MEMORY_B.to_owned(),
                    relation: crate::db::MemoryLinkRelation::Related,
                    weight: 1.0,
                    confidence: 1.0,
                    directed: false,
                    evidence_count: 1,
                    last_reinforced_at: None,
                    source: crate::db::MemoryLinkSource::Agent,
                    created_by: Some("status-skyline-test".to_owned()),
                    metadata_json: None,
                },
            )
            .map_err(|error| error.to_string())?;

        let report = StatusSkylineReport::gather_for_workspace(Some(temp.path()));

        ensure(report.summary.community_count, 1, "report community count")?;
        ensure(report.skyline.len(), 1, "report skyline row count")?;
        ensure(
            report.degraded.iter().all(|degradation| {
                degradation.code != "graph_skyline_disabled"
                    || !degradation.message.contains("Knowledge skyline status")
            }),
            true,
            "enabled status skyline should not emit feature-disabled degradation",
        )
    }

    #[test]
    fn status_skyline_respects_runtime_feature_flag() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let disabled_report = StatusReport::gather_for_workspace(temp.path());
        let disabled = disabled_report
            .degradations
            .iter()
            .find(|degradation| {
                degradation.code == "graph_skyline_disabled"
                    && degradation.message.contains("Knowledge skyline status")
            })
            .ok_or_else(|| "status skyline should emit disabled degradation".to_string())?;
        ensure(disabled.severity, "info", "disabled skyline severity")?;
        ensure(
            disabled.repair,
            "ee config set graph.feature.skyline.enabled true",
            "disabled skyline repair",
        )?;

        let config_dir = temp.path().join(".ee");
        std::fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        std::fs::write(
            config_dir.join("config.toml"),
            "[graph.feature.skyline]\nenabled = true\n",
        )
        .map_err(|error| error.to_string())?;

        let enabled_report = StatusReport::gather_for_workspace(temp.path());
        ensure(
            enabled_report.degradations.iter().all(|degradation| {
                degradation.code != "graph_skyline_disabled"
                    || !degradation.message.contains("Knowledge skyline status")
            }),
            true,
            "enabled skyline should not emit disabled degradation",
        )
    }

    #[test]
    fn lexical_ram_tier_status_prefers_merged_workspace_config() -> TestResult {
        let workspace_path = Path::new("/tmp/ee-status-lexical-ram-tier-config");
        let config = lexical_ram_tier_config_for_status_with(
            Some(workspace_path),
            |path| {
                assert_eq!(path, workspace_path);
                Some(crate::config::SearchLexicalRamTierConfig {
                    enabled: Some(true),
                    request_hugepages: Some(true),
                    populate_on_open: Some(false),
                })
            },
            |name| match name {
                LEXICAL_RAM_TIER_PIN_RAM_ENV => Some("false".to_owned()),
                LEXICAL_RAM_TIER_HUGEPAGES_ENV => Some("false".to_owned()),
                _ => None,
            },
        );

        ensure(config.enabled, true, "config enabled")?;
        ensure(config.request_hugepages, true, "config hugepages")?;
        ensure(config.populate_on_open, false, "config populate")
    }

    #[test]
    fn lexical_ram_tier_status_uses_env_when_config_load_fails() -> TestResult {
        let config = lexical_ram_tier_config_for_status_with(
            Some(Path::new("/tmp/ee-status-lexical-ram-tier-env")),
            |_path| None,
            |name| match name {
                LEXICAL_RAM_TIER_PIN_RAM_ENV => Some("on".to_owned()),
                LEXICAL_RAM_TIER_HUGEPAGES_ENV => Some("yes".to_owned()),
                _ => None,
            },
        );

        ensure(config.enabled, true, "env enabled")?;
        ensure(config.request_hugepages, true, "env hugepages")?;
        ensure(config.populate_on_open, true, "env populate")
    }

    #[test]
    fn lexical_ram_tier_status_reads_workspace_config_file() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let config_dir = temp.path().join(".ee");
        std::fs::create_dir_all(&config_dir).map_err(|error| error.to_string())?;
        std::fs::write(
            config_dir.join("config.toml"),
            "[search.lexical_ram_tier]\npopulate_on_open = false\n",
        )
        .map_err(|error| error.to_string())?;

        let config = lexical_ram_tier_config_for_status(Some(temp.path()));
        ensure(config.populate_on_open, false, "workspace config populate")
    }

    #[test]
    fn lexical_ram_tier_status_routes_macos_unavailable_code() -> TestResult {
        let report =
            lexical_ram_tier_degradation_report_for_code(LEXICAL_RAM_UNAVAILABLE_ON_MACOS_CODE)
                .ok_or_else(|| {
                    format!(
                        "expected status degradation for {LEXICAL_RAM_UNAVAILABLE_ON_MACOS_CODE}"
                    )
                })?;

        ensure(
            report.code,
            LEXICAL_RAM_UNAVAILABLE_ON_MACOS_CODE,
            "macos code",
        )?;
        ensure(report.severity, "info", "macos severity")?;
        ensure(
            report.message.contains("Lexical RAM-tier"),
            true,
            "message mentions lexical RAM-tier",
        )?;
        ensure(
            report.message.contains("macOS"),
            true,
            "message mentions macOS",
        )?;
        ensure(
            report.repair.contains("Linux"),
            true,
            "repair mentions Linux",
        )
    }

    #[test]
    fn mesh_storage_status_report_counts_policy_failures_without_peer_labels() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let workspace_path = Path::new("/tmp/ee-status-mesh-storage");
        let workspace_id = stable_workspace_id(workspace_path);
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().into_owned(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_mesh_import_ledger_event(&crate::db::InsertMeshImportLedgerEventInput {
                workspace_id,
                event_id: "mesh_evt_status_policy_denied".to_owned(),
                origin_node_id: "node_remote_status".to_owned(),
                origin_workspace_id: "wsp_remote_private".to_owned(),
                producer_peer_id: Some("peer_builder_one".to_owned()),
                seq: 1,
                prev_event_hash: None,
                event_hash: format!("blake3:{}", "a".repeat(64)),
                event_kind: "create".to_owned(),
                logical_memory_id: "mem_remote_status_rule".to_owned(),
                content_hash: format!("blake3:{}", "b".repeat(64)),
                material_lane: "body".to_owned(),
                redaction_class: "secretDenied".to_owned(),
                trust_lane: "peerAgent".to_owned(),
                import_decision: "deny".to_owned(),
                local_memory_id: None,
                body_cache_key: None,
                policy_failure_surface_json: Some(
                    r#"{"schema":"ee.mesh.policy_failure_surface.v1","code":"mesh_peer_policy_denied","action":"deny","reason":"peer_policy_redaction_denied","policyRef":"mesh_pol_status","materialLane":"body","redaction":"deny","trustLane":"peerAgent"}"#
                        .to_owned(),
                ),
                policy_decision_json: Some(
                    r#"{"schema":"ee.mesh.policy_decision.v1","direction":"inbound","action":"deny","reason":"peer_policy_redaction_denied","policyRef":"mesh_pol_status","materialLane":"body","redaction":"deny","trustLane":"peerAgent","importTrustClass":"agent_validated","bodyFetchAllowed":false,"localTruthSideEffectsAllowed":false,"searchOrGraphSideEffectsAllowed":false,"failure":{"schema":"ee.mesh.policy_failure_surface.v1","code":"mesh_peer_policy_denied","action":"deny","reason":"peer_policy_redaction_denied","policyRef":"mesh_pol_status","materialLane":"body","redaction":"deny","trustLane":"peerAgent"}}"#
                        .to_owned(),
                ),
                event_json: r#"{"schema":"ee.mesh.event.v1","eventKind":"create"}"#.to_owned(),
                imported_at: Some("2026-05-16T21:40:00Z".to_owned()),
            })
            .map_err(|error| error.to_string())?;

        let report = gather_mesh_storage_status_from_connection(&connection, workspace_path)
            .ok_or_else(|| "mesh storage status should be inspected".to_owned())?;

        ensure(report.imported_event_count, 1, "imported event count")?;
        ensure(
            report.policy_decision_event_count,
            1,
            "policy decision count",
        )?;
        ensure(report.policy_failure_event_count, 1, "policy failure count")?;
        ensure(report.has_rows(), true, "mesh storage has rows")?;
        ensure(report.peer_count, 0, "peer labels are not surfaced")
    }

    #[test]
    fn memory_health_score_components_are_conservative() -> TestResult {
        let report = MemoryHealthReport::healthy_fixture();
        let components = report
            .score_components
            .ok_or_else(|| "healthy fixture should have score components".to_string())?;

        ensure(components.active_ratio > 0.94, true, "active ratio")?;
        ensure(
            (0.89..0.90).contains(&components.freshness_score),
            true,
            "freshness score",
        )?;
        ensure(components.confidence_score, 0.85, "confidence component")?;
        ensure(components.provenance_score, 0.92, "provenance component")?;
        ensure(
            (0.80..0.81).contains(
                &report
                    .health_score
                    .ok_or_else(|| "healthy fixture should have health score".to_string())?,
            ),
            true,
            "aggregate health score",
        )
    }

    #[test]
    fn memory_health_score_treats_missing_evidence_as_zero() -> TestResult {
        let report = MemoryHealthReport {
            status: MemoryHealthStatus::Degraded,
            total_count: 12,
            active_count: 12,
            tombstoned_count: 0,
            stale_count: 0,
            average_confidence: None,
            provenance_coverage: None,
            health_score: None,
            score_components: None,
        }
        .with_conservative_score();

        ensure(report.health_score, Some(0.0), "missing evidence score")
    }

    #[test]
    fn memory_health_score_treats_invalid_evidence_as_zero() -> TestResult {
        let report = MemoryHealthReport {
            status: MemoryHealthStatus::Degraded,
            total_count: 12,
            active_count: 12,
            tombstoned_count: 0,
            stale_count: 0,
            average_confidence: Some(f32::NAN),
            provenance_coverage: Some(f32::INFINITY),
            health_score: None,
            score_components: None,
        }
        .with_conservative_score();

        let components = report
            .score_components
            .ok_or_else(|| "non-empty report should have score components".to_string())?;
        ensure(components.confidence_score, 0.0, "invalid confidence")?;
        ensure(components.provenance_score, 0.0, "invalid provenance")?;
        ensure(report.health_score, Some(0.0), "invalid evidence score")
    }

    #[test]
    fn memory_health_from_rows_counts_persisted_memory_metrics() -> TestResult {
        let now = parse_ts("2026-05-03T00:00:00Z")?;
        let rows = vec![
            stored_memory_fixture(
                "mem_fresh",
                0.8,
                Some("cass://session/1"),
                "2026-04-30T00:00:00Z",
                None,
            ),
            stored_memory_fixture("mem_stale", 0.4, None, "2026-03-01T00:00:00Z", None),
            stored_memory_fixture(
                "mem_tombstoned",
                0.9,
                Some("cass://session/2"),
                "2026-04-28T00:00:00Z",
                Some("2026-05-01T00:00:00Z"),
            ),
        ];

        let report = memory_health_from_rows(&rows, now);

        ensure(
            report.status,
            MemoryHealthStatus::Degraded,
            "mixed memory health status",
        )?;
        ensure(report.total_count, 3, "total count")?;
        ensure(report.active_count, 2, "active count")?;
        ensure(report.tombstoned_count, 1, "tombstoned count")?;
        ensure(report.stale_count, 0, "stale count")?;
        ensure(
            report.average_confidence,
            Some(0.6),
            "average active confidence",
        )?;
        ensure(
            report.provenance_coverage,
            Some(0.5),
            "active provenance coverage",
        )?;

        let components = report
            .score_components
            .ok_or_else(|| "non-empty memory health should include components".to_owned())?;
        ensure(components.active_ratio, 2.0 / 3.0, "active ratio")?;
        ensure(
            (0.88..0.89).contains(&components.freshness_score),
            true,
            "freshness",
        )?;
        ensure(
            components.freshness_sourced_from,
            MEMORY_DECAY_SOURCE,
            "freshness source",
        )?;
        ensure(components.confidence_score, 0.6, "confidence score")?;
        ensure(components.provenance_score, 0.5, "provenance score")?;
        ensure(components.tombstone_penalty, 1.0 / 3.0, "tombstone penalty")
    }

    #[test]
    fn explicit_human_memories_count_as_attested_but_tombstones_still_degrade() -> TestResult {
        // bd-jmlzs: `ee remember` without --source stores trust_class
        // human_explicit and no provenance URI. That is an attested source.
        let now = parse_ts("2026-05-03T00:00:00Z")?;
        let explicit = |id: &str, tombstoned_at: Option<&str>| {
            let mut memory =
                stored_memory_fixture(id, 0.8, None, "2026-05-02T00:00:00Z", tombstoned_at);
            memory.trust_class = TrustClass::HumanExplicit.as_str().to_owned();
            memory
        };

        let fresh: Vec<StoredMemory> = (0..8)
            .map(|index| explicit(&format!("mem_explicit_{index}"), None))
            .collect();
        let report = memory_health_from_rows(&fresh, now);
        ensure(report.provenance_coverage, Some(1.0), "explicit coverage")?;
        ensure(
            report.status,
            MemoryHealthStatus::Healthy,
            "fresh explicit store",
        )?;

        // Same rows, but agent assertions: no URI is still no attested source,
        // so the arm above is keyed on the trust class, not on anything else.
        let asserted: Vec<StoredMemory> = (0..8)
            .map(|index| {
                stored_memory_fixture(
                    &format!("mem_asserted_{index}"),
                    0.8,
                    None,
                    "2026-05-02T00:00:00Z",
                    None,
                )
            })
            .collect();
        let report = memory_health_from_rows(&asserted, now);
        ensure(report.provenance_coverage, Some(0.0), "asserted coverage")?;
        ensure(
            report.status,
            MemoryHealthStatus::Degraded,
            "unattested store",
        )?;

        // Explicit rows, tombstoned majority: must still degrade.
        let mut tombstoned: Vec<StoredMemory> = (0..6)
            .map(|index| explicit(&format!("mem_gone_{index}"), Some("2026-05-02T12:00:00Z")))
            .collect();
        tombstoned.extend((0..2).map(|index| explicit(&format!("mem_kept_{index}"), None)));
        let report = memory_health_from_rows(&tombstoned, now);
        ensure(report.provenance_coverage, Some(1.0), "live rows attested")?;
        ensure(
            report.status,
            MemoryHealthStatus::Degraded,
            "tombstoned majority",
        )
    }

    #[test]
    fn gather_memory_health_reads_workspace_database_rows() -> TestResult {
        let fixture = StatusBenchFixture::prepare(StatusBenchScale {
            name: "memory_health_test",
            memory_count: 3,
        })?;

        let (report, degradations) = gather_memory_health(Some(fixture.workspace_path()));

        ensure(degradations.is_empty(), true, "no unavailable degradation")?;
        ensure(report.status, MemoryHealthStatus::Healthy, "status")?;
        ensure(report.total_count, 3, "total count")?;
        ensure(report.active_count, 3, "active count")?;
        ensure(report.tombstoned_count, 0, "tombstoned count")?;
        ensure(report.average_confidence, Some(0.6), "average confidence")?;
        ensure(report.provenance_coverage, Some(1.0), "provenance coverage")?;
        ensure(report.health_score, Some(0.6), "conservative score")
    }

    #[test]
    fn gather_memory_health_surfaces_audit_access_read_failure() -> TestResult {
        let fixture = StatusBenchFixture::prepare(StatusBenchScale {
            name: "memory_health_audit_drop_test",
            memory_count: 1,
        })?;
        let database_path = fixture.workspace_path().join(".ee").join("ee.db");
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        connection
            .execute("DROP TABLE audit_log;", &[])
            .map_err(|error| error.to_string())?;
        drop(connection);

        let (report, degradations) = gather_memory_health(Some(fixture.workspace_path()));
        ensure(report.total_count, 1, "total count preserved")?;
        ensure(degradations.len(), 1, "one degradation emitted")?;
        ensure(
            degradations[0].code,
            "memory_health_unavailable",
            "audit access failure degradation code",
        )?;
        ensure(
            degradations[0]
                .message
                .contains("audit rows could not be read"),
            true,
            "audit access failure degradation message",
        )
    }

    #[test]
    fn empty_memory_health_has_no_score() -> TestResult {
        let report = MemoryHealthReport {
            status: MemoryHealthStatus::Empty,
            total_count: 0,
            active_count: 0,
            tombstoned_count: 0,
            stale_count: 0,
            average_confidence: None,
            provenance_coverage: None,
            health_score: None,
            score_components: None,
        }
        .with_conservative_score();

        ensure(report.health_score, None, "empty health score")?;
        ensure(report.score_components, None, "empty score components")
    }

    #[test]
    fn status_report_version_matches_cargo_metadata() -> TestResult {
        let report = StatusReport::gather();
        ensure(
            report.version,
            env!("CARGO_PKG_VERSION"),
            "version from cargo",
        )
    }

    #[test]
    fn high_watermark_lag_handles_missing_and_current_values() -> TestResult {
        ensure(high_watermark_lag(Some(12), Some(9)), Some(3), "stale lag")?;
        ensure(
            high_watermark_lag(Some(9), Some(12)),
            Some(0),
            "ahead lag saturates",
        )?;
        ensure(
            high_watermark_lag(Some(12), None),
            Some(12),
            "missing asset lag",
        )?;
        ensure(high_watermark_lag(None, Some(9)), None, "unknown source")
    }

    #[test]
    fn derived_asset_from_index_status_reports_high_watermark_lag() -> TestResult {
        let report = super::super::index::IndexStatusReport {
            health: IndexHealth::Stale,
            index_dir: PathBuf::from("/tmp/index"),
            database_path: PathBuf::from("/tmp/ee.db"),
            index_exists: true,
            index_file_count: 2,
            index_size_bytes: 128,
            db_memory_count: 4,
            db_session_count: 1,
            db_artifact_count: 0,
            db_rule_count: 0,
            db_evidence_count: 0,
            db_evidence_admitted_count: 0,
            db_evidence_quarantined_count: 0,
            db_evidence_denied_count: 0,
            db_generation: Some(12),
            index_generation: Some(9),
            expected_corpus_revision: "blake3:test".to_owned(),
            actual_corpus_revision: Some("blake3:legacy".to_owned()),
            index_document_count: Some(5),
            index_document_counts: None,
            last_rebuild_at: Some("2026-04-30T12:00:00Z".to_string()),
            last_check_error: None,
            repair_hint: Some("ee index rebuild --workspace ."),
            elapsed_ms: 1.0,
            embedding: None,
        };

        let asset = DerivedAssetReport::from_index_status(&report);

        ensure(asset.name, "search_index", "name")?;
        ensure(asset.status, DerivedAssetStatus::Stale, "status")?;
        ensure(
            asset.source_high_watermark,
            Some(12),
            "source high watermark",
        )?;
        ensure(asset.asset_high_watermark, Some(9), "asset high watermark")?;
        ensure(asset.high_watermark_lag, Some(3), "lag")?;
        ensure(
            asset.repair,
            Some("ee index rebuild --workspace ."),
            "repair",
        )?;
        ensure(
            asset.freshness.verdict.as_str(),
            "rebuild_needed",
            "freshness verdict",
        )?;
        ensure(
            asset.freshness.invalidates,
            vec![SEARCH_INDEX_ASSET_NAME],
            "freshness invalidates",
        )
    }

    // bd-status-search-lexical-honesty-ejdpo: `ee status` reported
    // `search: ok` whenever the index was healthy, even when every retrieval
    // was served lexical-only because the embedder had fallen back to the
    // deterministic hash backend. These pin the honest posture instead.

    fn index_report_with_embedding(
        embedding: Option<super::super::index::EmbeddingPosture>,
    ) -> super::super::index::IndexStatusReport {
        super::super::index::IndexStatusReport {
            health: IndexHealth::Ready,
            index_dir: PathBuf::from("/tmp/index"),
            database_path: PathBuf::from("/tmp/ee.db"),
            index_exists: true,
            index_file_count: 1,
            index_size_bytes: 1024,
            db_memory_count: 3,
            db_session_count: 0,
            db_artifact_count: 0,
            db_rule_count: 0,
            db_evidence_count: 0,
            db_evidence_admitted_count: 0,
            db_evidence_quarantined_count: 0,
            db_evidence_denied_count: 0,
            db_generation: Some(3),
            index_generation: Some(3),
            expected_corpus_revision: "blake3:test".to_owned(),
            actual_corpus_revision: Some("blake3:test".to_owned()),
            index_document_count: Some(3),
            index_document_counts: None,
            last_rebuild_at: None,
            last_check_error: None,
            repair_hint: None,
            elapsed_ms: 1.0,
            embedding,
        }
    }

    fn embedding_posture(
        semantic: bool,
        embedded: usize,
        total: usize,
    ) -> super::super::index::EmbeddingPosture {
        super::super::index::EmbeddingPosture {
            schema: crate::models::schema::EMBEDDING_POSTURE_SCHEMA_V1,
            mode: if semantic {
                crate::models::schema::EMBEDDING_POSTURE_MODE_NEURAL_LOCAL
            } else {
                crate::models::schema::EMBEDDING_POSTURE_MODE_DETERMINISTIC_HASH
            },
            semantic,
            source: if semantic {
                "neural_local".to_owned()
            } else {
                "frankensearch_hash_fallback".to_owned()
            },
            fast_model_id: "test-fast".to_owned(),
            fast_dimension: 128,
            quality_model_id: None,
            quality_dimension: None,
            deterministic: true,
            registered_model_count: 0,
            available_model_count: 0,
            selected_registry_model: None,
            vector_coverage: super::super::index::EmbeddingVectorCoverage { embedded, total },
        }
    }

    #[test]
    fn hash_fallback_embedder_reports_hash_fallback_semantic_posture() -> TestResult {
        let report = index_report_with_embedding(Some(embedding_posture(false, 0, 3)));

        ensure(
            search_semantic_posture_from_index_status(Some(&Ok(report))),
            SearchSemanticPosture::HashFallback,
            "deterministic-hash embedder cannot serve semantic evidence",
        )
    }

    #[test]
    fn hash_fallback_keeps_search_ok_but_reports_a_repair_that_fetches_the_model() -> TestResult {
        // ADR 0081 D1: an honest hash fallback must not degrade the core row
        // (so neither pack nor overall), but it stays visible (D4) with the
        // repair that actually changes it (bd-rzfov).
        ensure(
            search_posture_status(
                CapabilityStatus::Ready,
                SubsystemPostureStatus::Ok,
                SearchSemanticPosture::HashFallback,
            ),
            SubsystemPostureStatus::Ok,
            "hash fallback search row",
        )?;
        ensure(
            search_posture_reason(
                CapabilityStatus::Ready,
                SubsystemPostureStatus::Ok,
                SearchSemanticPosture::HashFallback,
            ),
            None,
            "hash fallback row reason",
        )?;
        let mut degradations = Vec::new();
        push_search_capability_degradation(
            &mut degradations,
            CapabilityStatus::Ready,
            Some(Path::new(".")),
            SearchSemanticPosture::HashFallback,
        );
        ensure(
            degradations
                .iter()
                .map(|degradation| degradation.code)
                .collect::<Vec<_>>(),
            vec![super::super::index::EMBED_MODEL_UNAVAILABLE_CODE],
            "hash fallback stays visible in degraded[]",
        )?;
        let repair = degradations
            .first()
            .map(|degradation| degradation.repair)
            .unwrap_or_default();
        ensure(
            repair.contains("ee model fetch") && repair.contains("ee index rebuild"),
            true,
            "hash fallback repair fetches the model before rebuilding",
        )?;
        // The zero-vectors case keeps bd-status-search-lexical-honesty-ejdpo's
        // verdict: a rebuild does embed the corpus there.
        ensure(
            search_posture_status(
                CapabilityStatus::Ready,
                SubsystemPostureStatus::Ok,
                SearchSemanticPosture::LexicalOnly,
            ),
            SubsystemPostureStatus::DegradedRecoverable,
            "semantic embedder with nothing embedded stays degraded",
        )
    }

    #[test]
    fn semantic_embedder_with_no_indexed_vectors_reports_lexical_only() -> TestResult {
        let report = index_report_with_embedding(Some(embedding_posture(true, 0, 3)));

        ensure(
            search_semantic_posture_from_index_status(Some(&Ok(report))),
            SearchSemanticPosture::LexicalOnly,
            "a semantic embedder with zero embedded vectors still retrieves lexical-only",
        )
    }

    #[test]
    fn semantic_embedder_with_vectors_reports_available_semantic_posture() -> TestResult {
        let report = index_report_with_embedding(Some(embedding_posture(true, 3, 3)));

        ensure(
            search_semantic_posture_from_index_status(Some(&Ok(report))),
            SearchSemanticPosture::Available,
            "a covered semantic corpus is available",
        )
    }

    #[test]
    fn empty_corpus_under_semantic_embedder_is_available_not_lexical_only() -> TestResult {
        // Nothing indexed yet means no recall to lose. Reporting a degraded
        // search subsystem here would be a false alarm on every fresh
        // workspace.
        let report = index_report_with_embedding(Some(embedding_posture(true, 0, 0)));

        ensure(
            search_semantic_posture_from_index_status(Some(&Ok(report))),
            SearchSemanticPosture::Available,
            "empty corpus is not a lexical-only degradation",
        )
    }

    #[test]
    fn unprobed_or_failed_index_status_reports_not_probed_semantic_posture() -> TestResult {
        ensure(
            search_semantic_posture_from_index_status(None),
            SearchSemanticPosture::NotProbed,
            "absent index status",
        )?;
        ensure(
            search_semantic_posture_from_index_status(Some(&Err(
                IndexStatusError::GenerationInspectionUnavailable(
                    "publication in progress".to_owned(),
                ),
            ))),
            SearchSemanticPosture::NotProbed,
            "failed index status probe",
        )?;
        ensure(
            search_semantic_posture_from_index_status(Some(&Ok(index_report_with_embedding(None)))),
            SearchSemanticPosture::NotProbed,
            "index status without an embedding posture",
        )
    }

    #[test]
    fn ready_index_and_workspace_status_agree_on_semantic_degradations() {
        for (semantic, embedded, total, expected_code, expected_severity) in [
            (
                false,
                0,
                3,
                Some("embed_model_unavailable"),
                Some("warning"),
            ),
            // Hash vectors do not provide semantic retrieval, even with full coverage.
            (
                false,
                3,
                3,
                Some("embed_model_unavailable"),
                Some("warning"),
            ),
            (true, 0, 3, Some("search_lexical_only"), Some("medium")),
            (true, 3, 3, None, None),
            (true, 1, 3, None, None),
            (true, 0, 0, None, None),
        ] {
            let report =
                index_report_with_embedding(Some(embedding_posture(semantic, embedded, total)));
            let posture = search_semantic_posture_from_index_status(Some(&Ok(report.clone())));
            let mut status_degraded = Vec::new();
            push_search_capability_degradation(
                &mut status_degraded,
                CapabilityStatus::Ready,
                Some(Path::new(".")),
                posture,
            );
            let data = report.data_json();
            assert_eq!(
                data["health"], "ready",
                "lexical index health remains ready"
            );
            assert_eq!(data["degradationCode"].as_str(), expected_code);
            assert_eq!(data["degraded"][0]["severity"].as_str(), expected_severity);
            assert_eq!(
                status_degraded.first().map(|entry| entry.code),
                expected_code
            );
            assert_eq!(
                data["degraded"],
                serde_json::json!(
                    status_degraded
                        .iter()
                        .map(|entry| {
                            serde_json::json!({
                                "code": entry.code,
                                "severity": entry.severity,
                                "message": entry.message,
                                "repair": entry.repair,
                            })
                        })
                        .collect::<Vec<_>>()
                ),
                "both diagnostics describe the same measured retrieval capability",
            );
            if let Some(code) = expected_code {
                let repair = data["degraded"][0]["repair"]
                    .as_str()
                    .expect("repair is present");
                assert!(repair.contains("ee index rebuild"));
                assert_eq!(
                    repair.contains("ee model fetch"),
                    code == "embed_model_unavailable"
                );
                assert!(report.human_summary().contains(repair));
            }
        }
    }

    #[test]
    fn pending_or_unconfirmed_models_are_not_reported_as_unavailable() {
        for (mode, source, semantic) in [
            (
                crate::models::schema::EMBEDDING_POSTURE_MODE_NEURAL_LOCAL_PENDING,
                "ee_model2vec_download_pending",
                false,
            ),
            (
                crate::models::schema::EMBEDDING_POSTURE_MODE_NEURAL_REMOTE_BLOCKED,
                "remote_dimension_unprobed",
                false,
            ),
            (
                crate::models::schema::EMBEDDING_POSTURE_MODE_NEURAL_LOCAL_UNCONFIRMED,
                "neural_local_unconfirmed",
                true,
            ),
        ] {
            let mut embedding = embedding_posture(semantic, 0, 3);
            embedding.mode = mode;
            embedding.source = source.to_owned();
            let report = index_report_with_embedding(Some(embedding));
            assert_eq!(
                search_semantic_posture_from_index_status(Some(&Ok(report.clone()))),
                SearchSemanticPosture::NotProbed,
                "{mode}",
            );
            assert_eq!(
                report.data_json()["degraded"],
                serde_json::json!([]),
                "{mode}"
            );
            assert!(report.data_json()["degradationCode"].is_null(), "{mode}");
        }
        let unmeasured = index_report_with_embedding(None).data_json();
        assert_eq!(unmeasured["degraded"], serde_json::json!([]));
        assert!(unmeasured["degradationCode"].is_null());
    }

    #[test]
    fn structural_index_failures_keep_their_repair_before_semantic_readiness() {
        for (health, expected_code) in [
            (IndexHealth::Missing, "index_missing"),
            (IndexHealth::Stale, "index_stale"),
            (IndexHealth::Corrupt, "index_corrupt"),
        ] {
            let mut report = index_report_with_embedding(Some(embedding_posture(false, 0, 3)));
            report.health = health;
            let data = report.data_json();
            assert_eq!(data["health"], health.as_str());
            assert_eq!(data["degradationCode"], expected_code);
            assert_eq!(
                data["degraded"]
                    .as_array()
                    .expect("degradation array")
                    .len(),
                1
            );
            assert_eq!(data["degraded"][0]["code"], expected_code);
            assert_eq!(
                data["degraded"][0]["repair"],
                "ee index rebuild --workspace ."
            );
            assert!(
                report
                    .human_summary()
                    .contains("Semantic retrieval: not assessed (index needs repair)")
            );
            report.embedding = Some(embedding_posture(true, 3, 3));
            assert!(
                !report
                    .human_summary()
                    .contains("Semantic retrieval: available")
            );
        }
    }

    #[test]
    fn ready_search_with_lexical_only_retrieval_is_degraded_with_rebuild_repair() -> TestResult {
        ensure(
            search_posture_status(
                CapabilityStatus::Ready,
                SubsystemPostureStatus::Ok,
                SearchSemanticPosture::LexicalOnly,
            ),
            SubsystemPostureStatus::DegradedRecoverable,
            "lexical-only search is not ok",
        )?;
        ensure(
            search_posture_reason(
                CapabilityStatus::Ready,
                SubsystemPostureStatus::Ok,
                SearchSemanticPosture::LexicalOnly,
            ),
            Some("lexical_only"),
            "lexical-only posture reason",
        )?;
        ensure(
            search_posture_fallback(
                CapabilityStatus::Ready,
                SubsystemPostureStatus::Ok,
                SearchSemanticPosture::LexicalOnly,
            ),
            Some("ee index rebuild --workspace ."),
            "lexical-only posture names the rebuild command",
        )
    }

    #[test]
    fn ready_search_with_semantic_retrieval_stays_ok_and_silent() -> TestResult {
        for semantic in [
            SearchSemanticPosture::Available,
            SearchSemanticPosture::NotProbed,
        ] {
            ensure(
                search_posture_status(
                    CapabilityStatus::Ready,
                    SubsystemPostureStatus::Ok,
                    semantic,
                ),
                SubsystemPostureStatus::Ok,
                "ready search posture",
            )?;
            ensure(
                search_posture_reason(
                    CapabilityStatus::Ready,
                    SubsystemPostureStatus::Ok,
                    semantic,
                ),
                None,
                "ready search emits no reason",
            )?;
            ensure(
                search_posture_fallback(
                    CapabilityStatus::Ready,
                    SubsystemPostureStatus::Ok,
                    semantic,
                ),
                None,
                "ready search emits no fallback",
            )?;
        }
        Ok(())
    }

    #[test]
    fn lexical_only_search_degrades_the_pack_subsystem_too() -> TestResult {
        // Pack quality is a direct consumer of retrieval quality, so a
        // lexical-only search subsystem must not leave `pack` reporting ok.
        let search_status = search_posture_status(
            CapabilityStatus::Ready,
            SubsystemPostureStatus::Ok,
            SearchSemanticPosture::LexicalOnly,
        );

        ensure(
            pack_posture_status(SubsystemPostureStatus::Ok, search_status),
            SubsystemPostureStatus::DegradedRecoverable,
            "pack posture follows lexical-only search",
        )
    }

    #[test]
    fn stale_model_receipt_emits_an_advisory_with_the_fetch_repair() -> TestResult {
        let mut fresh = Vec::new();
        push_embed_model_receipt_stale_degradation(&mut fresh, false);
        ensure(fresh.is_empty(), true, "a valid receipt emits nothing")?;

        let mut stale = Vec::new();
        push_embed_model_receipt_stale_degradation(&mut stale, true);
        ensure(
            stale
                .iter()
                .map(|degradation| (degradation.code, degradation.severity))
                .collect::<Vec<_>>(),
            vec![(EMBED_MODEL_RECEIPT_STALE_CODE, "low")],
            "stale receipt code and severity",
        )?;
        ensure(
            stale.first().is_some_and(|degradation| {
                degradation
                    .repair
                    .contains("ee model fetch embedding-default")
            }),
            true,
            "stale receipt repair re-mints through fetch",
        )
    }

    #[test]
    fn lexical_only_search_emits_the_degraded_code_with_a_rebuild_repair() -> TestResult {
        let mut degradations = Vec::new();
        push_search_capability_degradation(
            &mut degradations,
            CapabilityStatus::Ready,
            Some(Path::new(".")),
            SearchSemanticPosture::LexicalOnly,
        );

        ensure(
            degradations
                .iter()
                .map(|degradation| degradation.code)
                .collect::<Vec<_>>(),
            vec![SEARCH_LEXICAL_ONLY_CODE],
            "lexical-only degraded code",
        )?;
        ensure(
            degradations.first().map(|degradation| degradation.severity),
            Some("medium"),
            "lexical-only severity",
        )?;
        ensure(
            degradations
                .first()
                .is_some_and(|degradation| degradation.repair.contains("ee index rebuild")),
            true,
            "lexical-only degradation names the rebuild command",
        )?;
        ensure(
            degradations
                .first()
                .is_some_and(|degradation| degradation.message.contains("lexical fallback")),
            true,
            "lexical-only degradation explains the retrieval mode",
        )
    }

    #[test]
    fn healthy_semantic_search_emits_no_capability_degradation() -> TestResult {
        for semantic in [
            SearchSemanticPosture::Available,
            SearchSemanticPosture::NotProbed,
        ] {
            let mut degradations = Vec::new();
            push_search_capability_degradation(
                &mut degradations,
                CapabilityStatus::Ready,
                Some(Path::new(".")),
                semantic,
            );
            ensure(
                degradations.len(),
                0,
                "ready search with usable semantic retrieval stays silent",
            )?;
        }
        Ok(())
    }

    #[test]
    fn derived_asset_from_ready_empty_index_has_no_rebuild_repair() -> TestResult {
        let report = super::super::index::IndexStatusReport {
            health: IndexHealth::Ready,
            index_dir: PathBuf::from("/tmp/index"),
            database_path: PathBuf::from("/tmp/ee.db"),
            index_exists: true,
            index_file_count: 0,
            index_size_bytes: 0,
            db_memory_count: 0,
            db_session_count: 0,
            db_artifact_count: 0,
            db_rule_count: 0,
            db_evidence_count: 0,
            db_evidence_admitted_count: 0,
            db_evidence_quarantined_count: 0,
            db_evidence_denied_count: 0,
            db_generation: Some(0),
            index_generation: None,
            expected_corpus_revision: "blake3:test".to_owned(),
            actual_corpus_revision: Some("blake3:test".to_owned()),
            index_document_count: Some(0),
            index_document_counts: None,
            last_rebuild_at: None,
            last_check_error: None,
            repair_hint: None,
            elapsed_ms: 1.0,
            embedding: None,
        };

        let asset = DerivedAssetReport::from_index_status(&report);

        ensure(asset.status, DerivedAssetStatus::Current, "status")?;
        ensure(asset.repair, None, "ready index repair hint")?;
        ensure(
            asset.freshness.verdict.as_str(),
            "fresh",
            "freshness verdict",
        )
    }

    #[test]
    fn graph_compute_report_separates_live_algorithm_availability() -> TestResult {
        let report = gather_graph_compute(None);

        ensure(
            report.status,
            GraphComputeStatus::Available,
            "graph compute status",
        )?;
        ensure(
            report.live_compute_supported,
            true,
            "live compute supported",
        )?;
        ensure(
            report.available_algorithms.contains(&"pagerank"),
            true,
            "pagerank listed",
        )?;
        ensure(
            report.result_cache.status,
            "not_inspected",
            "cache not inspected without workspace",
        )
    }

    #[test]
    fn graph_snapshot_artifact_reports_empty_without_persisted_snapshot() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let workspace_path = Path::new("/tmp/ee-status-graph-empty");
        let workspace_id = stable_workspace_id(workspace_path);
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().into_owned(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;

        let report = gather_graph_snapshot_artifact_from_connection(&connection, workspace_path);
        let asset = DerivedAssetReport::from_graph_snapshot_artifact(&report);

        ensure(report.status, DerivedAssetStatus::Empty, "artifact status")?;
        ensure(report.memory_graph.node_count, 0, "node count")?;
        ensure(report.memory_graph.edge_count, 0, "edge count")?;
        ensure(
            report.memory_graph.availability,
            GRAPH_LIVE_COMPUTE_AVAILABLE,
            "live availability",
        )?;
        ensure(asset.name, GRAPH_SNAPSHOT_ASSET_NAME, "asset name")?;
        ensure(asset.kind, GRAPH_SNAPSHOT_ASSET_KIND, "asset kind")?;
        ensure(
            asset.freshness.verdict.as_str(),
            "missing",
            "graph freshness verdict",
        )?;
        ensure(
            asset.freshness.invalidates,
            vec![GRAPH_SNAPSHOT_ASSET_NAME],
            "graph freshness invalidates",
        )
    }

    #[test]
    fn graph_snapshot_artifact_unavailable_does_not_report_known_source_watermark() -> TestResult {
        let report = graph_snapshot_artifact_report(
            DerivedAssetStatus::Unavailable,
            None,
            None,
            None,
            GraphSnapshotMemoryGraphReport {
                node_count: 0,
                edge_count: 0,
                generation: 0,
                matches_db_generation: false,
                availability: GRAPH_LIVE_COMPUTE_AVAILABLE,
            },
        );

        let asset = DerivedAssetReport::from_graph_snapshot_artifact(&report);

        ensure(asset.status, DerivedAssetStatus::Unavailable, "status")?;
        ensure(asset.source_high_watermark, None, "source high watermark")?;
        ensure(asset.high_watermark_lag, None, "lag")?;
        ensure(
            asset.freshness.verdict.as_str(),
            "unavailable",
            "freshness verdict",
        )
    }

    #[test]
    fn graph_snapshot_artifact_not_inspected_does_not_report_known_source_watermark() -> TestResult
    {
        let report = graph_snapshot_artifact_report(
            DerivedAssetStatus::NotInspected,
            None,
            None,
            None,
            GraphSnapshotMemoryGraphReport {
                node_count: 0,
                edge_count: 0,
                generation: 0,
                matches_db_generation: false,
                availability: GRAPH_LIVE_COMPUTE_AVAILABLE,
            },
        );

        let asset = DerivedAssetReport::from_graph_snapshot_artifact(&report);

        ensure(asset.status, DerivedAssetStatus::NotInspected, "status")?;
        ensure(asset.source_high_watermark, None, "source high watermark")?;
        ensure(asset.high_watermark_lag, None, "lag")?;
        ensure(
            asset.freshness.verdict.as_str(),
            "not_inspected",
            "freshness verdict",
        )
    }

    #[test]
    fn memory_graph_generation_ignores_denied_mesh_links() -> TestResult {
        const MEMORY_A: &str = "mem_00000000000000000000000001";
        const MEMORY_B: &str = "mem_00000000000000000000000002";
        const MEMORY_C: &str = "mem_00000000000000000000000003";
        const LOCAL_LINK: &str = "link_00000000000000000000000001";
        const DENIED_LINK: &str = "link_00000000000000000000000002";

        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let workspace_path = Path::new("/tmp/ee-status-graph-mesh-filter");
        let workspace_id = stable_workspace_id(workspace_path);
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().into_owned(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;
        for (memory_id, content) in [
            (MEMORY_A, "Local graph source A"),
            (MEMORY_B, "Local graph source B"),
            (MEMORY_C, "Denied mesh graph source C"),
        ] {
            connection
                .insert_memory(
                    memory_id,
                    &crate::db::CreateMemoryInput {
                        workspace_id: workspace_id.clone(),
                        level: "semantic".to_owned(),
                        kind: "note".to_owned(),
                        content: content.to_owned(),
                        workflow_id: None,
                        confidence: 0.8,
                        utility: 0.5,
                        importance: 0.5,
                        provenance_uri: None,
                        trust_class: "human_explicit".to_owned(),
                        trust_subclass: None,
                        tags: Vec::new(),
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;
        }
        connection
            .insert_memory_link(
                LOCAL_LINK,
                &crate::db::CreateMemoryLinkInput {
                    src_memory_id: MEMORY_A.to_owned(),
                    dst_memory_id: MEMORY_B.to_owned(),
                    relation: crate::db::MemoryLinkRelation::Supports,
                    weight: 1.0,
                    confidence: 1.0,
                    directed: false,
                    evidence_count: 1,
                    last_reinforced_at: None,
                    source: crate::db::MemoryLinkSource::Agent,
                    created_by: Some("status-mesh-test".to_owned()),
                    metadata_json: None,
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory_link(
                DENIED_LINK,
                &crate::db::CreateMemoryLinkInput {
                    src_memory_id: MEMORY_B.to_owned(),
                    dst_memory_id: MEMORY_C.to_owned(),
                    relation: crate::db::MemoryLinkRelation::Supports,
                    weight: 1.0,
                    confidence: 1.0,
                    directed: false,
                    evidence_count: 1,
                    last_reinforced_at: None,
                    source: crate::db::MemoryLinkSource::Agent,
                    created_by: Some("status-mesh-test".to_owned()),
                    metadata_json: Some(status_denied_mesh_link_metadata()),
                },
            )
            .map_err(|error| error.to_string())?;

        let (generation, node_count, edge_count) =
            memory_graph_generation(&connection).map_err(|error| error.to_string())?;

        ensure(generation, 1, "visible graph generation")?;
        ensure(node_count, 2, "visible node count")?;
        ensure(edge_count, 1, "visible edge count")
    }

    #[test]
    fn graph_snapshot_artifact_reports_current_persisted_snapshot() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let workspace_path = Path::new("/tmp/ee-status-graph-current");
        let workspace_id = stable_workspace_id(workspace_path);
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.to_string_lossy().into_owned(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_graph_snapshot(
                "gsnap_0000000000000000000000001",
                &crate::db::CreateGraphSnapshotInput {
                    workspace_id,
                    snapshot_version: 1,
                    schema_version: "ee.graph.snapshot_validation.v1".to_owned(),
                    graph_type: GraphSnapshotType::MemoryLinks,
                    node_count: 0,
                    edge_count: 0,
                    metrics_json: "{}".to_owned(),
                    content_hash: "blake3:empty".to_owned(),
                    source_generation: 0,
                    expires_at: None,
                },
            )
            .map_err(|error| error.to_string())?;

        let report = gather_graph_snapshot_artifact_from_connection(&connection, workspace_path);

        ensure(
            report.status,
            DerivedAssetStatus::Current,
            "artifact status",
        )?;
        ensure(
            report.memory_graph.matches_db_generation,
            true,
            "generation match",
        )?;
        ensure(report.snapshot_generation, Some(0), "snapshot generation")?;
        ensure(report.last_built_at.is_some(), true, "last built timestamp")
    }

    #[test]
    fn status_gather_inspects_current_workspace_by_default() -> TestResult {
        let report = StatusReport::gather();
        let search_index = report
            .derived_assets
            .iter()
            .find(|asset| asset.name == "search_index")
            .ok_or_else(|| "missing search_index asset".to_string())?;

        // After fix: gather() uses current directory as workspace, so status
        // should be something other than NotInspected (e.g., Missing, Ready, Degraded).
        ensure(
            search_index.status != DerivedAssetStatus::NotInspected,
            true,
            "search index should be inspected when current dir is workspace",
        )
    }

    #[test]
    fn derived_assets_include_pack_l2_freshness_surface() -> TestResult {
        let report = gather_derived_assets(None, &gather_graph_snapshot_artifact(None));
        let pack_l2 = report
            .iter()
            .find(|asset| asset.name == PACK_L2_CACHE_ASSET_NAME)
            .ok_or_else(|| "missing pack L2 asset".to_string())?;

        ensure(pack_l2.kind, PACK_L2_CACHE_ASSET_KIND, "pack L2 kind")?;
        ensure(
            pack_l2.freshness.verdict.as_str(),
            "not_inspected",
            "pack L2 freshness verdict",
        )?;
        ensure(
            pack_l2.freshness.schema,
            crate::core::derived_asset_freshness::DERIVED_ASSET_FRESHNESS_SCHEMA_V1,
            "pack L2 freshness schema",
        )?;
        ensure(
            pack_l2.freshness.repair_action,
            PACK_L2_CACHE_REPAIR_COMMAND,
            "pack L2 repair action requires task placeholder",
        )
    }

    fn make_ttl_policy(
        id: &str,
        review_state: &str,
        threshold_seconds: u64,
        action: &str,
        auto_promote_enabled: bool,
    ) -> StoredCurationTtlPolicy {
        StoredCurationTtlPolicy {
            id: id.to_owned(),
            review_state: review_state.to_owned(),
            threshold_seconds,
            action: action.to_owned(),
            requires_evidence_count: 0,
            requires_distinct_sessions: 0,
            requires_no_harmful_within_seconds: None,
            auto_promote_enabled,
            created_at: "2026-01-01T00:00:00Z".to_owned(),
        }
    }

    fn make_candidate(
        id: &str,
        review_state: &str,
        created_at: &str,
        state_entered_at: Option<&str>,
        ttl_policy_id: Option<&str>,
        reviewed_at: Option<&str>,
    ) -> StoredCurationCandidate {
        StoredCurationCandidate {
            id: id.to_owned(),
            workspace_id: "wsp_test".to_owned(),
            candidate_type: "promote".to_owned(),
            target_memory_id: Some("mem_test".to_owned()),
            proposed_content: None,
            proposed_confidence: Some(0.8),
            proposed_trust_class: None,
            source_type: "feedback_event".to_owned(),
            source_id: None,
            reason: "Test candidate".to_owned(),
            confidence: 0.7,
            status: "pending".to_owned(),
            created_at: created_at.to_owned(),
            reviewed_at: reviewed_at.map(|s| s.to_owned()),
            reviewed_by: None,
            applied_at: None,
            ttl_expires_at: None,
            review_state: review_state.to_owned(),
            snoozed_until: None,
            merged_into_candidate_id: None,
            state_entered_at: state_entered_at.map(|s| s.to_owned()),
            last_action_at: None,
            ttl_policy_id: ttl_policy_id.map(|s| s.to_owned()),
            derivation_source_refs_json: None,
            derivation_metadata_json: None,
        }
    }

    fn status_denied_mesh_link_metadata() -> String {
        serde_json::json!({
            "mesh": {
                "workspaceScopeDecision": "deny",
                "materialLane": "graphSignal",
                "cachedMaterialId": "mesh_status_denied",
                "originWorkspaceId": "wsp_remote_private",
                "originWorkspaceLabel": "/Users/alice/private/repo",
                "producerPeerId": "peer_builder_one",
                "producerPeerLabel": "/Users/alice/private/peer-agent",
                "importDecisionId": "mesh_status_decision_denied",
                "trustLane": "quarantined",
                "redactionPosture": "metadata_only"
            }
        })
        .to_string()
    }

    #[test]
    fn curation_health_empty_candidates_returns_empty_status() -> TestResult {
        let policies = vec![make_ttl_policy(
            "policy_new",
            "new",
            1209600,
            "snooze",
            false,
        )];
        let now = chrono::Utc::now();

        let report = curation_health_from_rows(&[], &policies, now);

        ensure(report.status, CurationHealthStatus::Empty, "empty status")?;
        ensure(report.total_count, 0, "total count")?;
        ensure(report.policy_count, 1, "policy count")
    }

    #[test]
    fn curation_health_healthy_when_all_within_ttl() -> TestResult {
        let now = parse_ts("2026-05-01T12:00:00Z")?;
        let policies = vec![make_ttl_policy(
            "policy_new",
            "new",
            1209600,
            "snooze",
            false,
        )];
        let candidates = vec![make_candidate(
            "curate_1",
            "new",
            "2026-04-25T12:00:00Z",
            Some("2026-04-25T12:00:00Z"),
            Some("policy_new"),
            None,
        )];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(
            report.status,
            CurationHealthStatus::Healthy,
            "healthy status",
        )?;
        ensure(report.due_count, 0, "no due candidates")?;
        ensure(report.pending_count, 1, "one pending")?;
        ensure(
            report.next_scheduled_at.is_some(),
            true,
            "next scheduled should be set",
        )
    }

    #[test]
    fn curation_health_due_when_past_ttl_threshold() -> TestResult {
        let now = parse_ts("2026-05-20T12:00:00Z")?;
        let policies = vec![make_ttl_policy(
            "policy_new",
            "new",
            1209600,
            "snooze",
            false,
        )];
        let candidates = vec![make_candidate(
            "curate_1",
            "new",
            "2026-04-01T12:00:00Z",
            Some("2026-04-01T12:00:00Z"),
            Some("policy_new"),
            None,
        )];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(report.status, CurationHealthStatus::Due, "due status")?;
        ensure(report.due_count, 1, "one due candidate")
    }

    #[test]
    fn curation_health_boundary_ttl_minus_one_second_not_due() -> TestResult {
        let state_entered = parse_ts("2026-04-01T12:00:00Z")?;
        let ttl_seconds = 1209600_u64;
        let now = state_entered
            + chrono::Duration::seconds(i64::try_from(ttl_seconds).map_err(|e| e.to_string())? - 1);
        let policies = vec![make_ttl_policy(
            "policy_new",
            "new",
            ttl_seconds,
            "snooze",
            false,
        )];
        let candidates = vec![make_candidate(
            "curate_1",
            "new",
            "2026-04-01T12:00:00Z",
            Some("2026-04-01T12:00:00Z"),
            Some("policy_new"),
            None,
        )];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(report.status, CurationHealthStatus::Healthy, "not due yet")?;
        ensure(report.due_count, 0, "zero due at TTL-1s")
    }

    #[test]
    fn curation_health_boundary_ttl_exactly_is_due() -> TestResult {
        let state_entered = parse_ts("2026-04-01T12:00:00Z")?;
        let ttl_seconds = 1209600_u64;
        let now = state_entered
            + chrono::Duration::seconds(i64::try_from(ttl_seconds).map_err(|e| e.to_string())?);
        let policies = vec![make_ttl_policy(
            "policy_new",
            "new",
            ttl_seconds,
            "snooze",
            false,
        )];
        let candidates = vec![make_candidate(
            "curate_1",
            "new",
            "2026-04-01T12:00:00Z",
            Some("2026-04-01T12:00:00Z"),
            Some("policy_new"),
            None,
        )];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(report.status, CurationHealthStatus::Due, "due at exact TTL")?;
        ensure(report.due_count, 1, "one due at TTL exactly")
    }

    #[test]
    fn curation_health_boundary_ttl_plus_one_second_is_due() -> TestResult {
        let state_entered = parse_ts("2026-04-01T12:00:00Z")?;
        let ttl_seconds = 1209600_u64;
        let now = state_entered
            + chrono::Duration::seconds(i64::try_from(ttl_seconds).map_err(|e| e.to_string())? + 1);
        let policies = vec![make_ttl_policy(
            "policy_new",
            "new",
            ttl_seconds,
            "snooze",
            false,
        )];
        let candidates = vec![make_candidate(
            "curate_1",
            "new",
            "2026-04-01T12:00:00Z",
            Some("2026-04-01T12:00:00Z"),
            Some("policy_new"),
            None,
        )];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(report.status, CurationHealthStatus::Due, "due past TTL")?;
        ensure(report.due_count, 1, "one due at TTL+1s")
    }

    #[test]
    fn curation_health_legacy_candidate_without_state_entered_at_falls_back() -> TestResult {
        let now = parse_ts("2026-05-20T12:00:00Z")?;
        let policies = vec![make_ttl_policy(
            "policy_new",
            "new",
            1209600,
            "snooze",
            false,
        )];
        let candidates = vec![make_candidate(
            "curate_1",
            "new",
            "2026-04-01T12:00:00Z",
            None,
            Some("policy_new"),
            None,
        )];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(
            report.status,
            CurationHealthStatus::Due,
            "due using created_at fallback",
        )?;
        ensure(report.due_count, 1, "one due from fallback")
    }

    #[test]
    fn curation_health_escalated_when_escalate_action_fires() -> TestResult {
        let now = parse_ts("2026-05-20T12:00:00Z")?;
        let policies = vec![make_ttl_policy(
            "policy_harmful",
            "rejected",
            604800,
            "escalate",
            false,
        )];
        let candidates = vec![make_candidate(
            "curate_1",
            "rejected",
            "2026-04-01T12:00:00Z",
            Some("2026-04-01T12:00:00Z"),
            Some("policy_harmful"),
            Some("2026-04-01T12:00:00Z"),
        )];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(report.status, CurationHealthStatus::Escalated, "escalated")?;
        ensure(report.escalation_count, 1, "one escalation")
    }

    #[test]
    fn curation_health_blocked_when_policy_missing() -> TestResult {
        let now = parse_ts("2026-05-01T12:00:00Z")?;
        let policies = vec![];
        let candidates = vec![make_candidate(
            "curate_1",
            "new",
            "2026-04-01T12:00:00Z",
            Some("2026-04-01T12:00:00Z"),
            Some("nonexistent_policy"),
            None,
        )];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(report.status, CurationHealthStatus::Degraded, "degraded")?;
        ensure(report.blocked_count, 1, "one blocked")
    }

    #[test]
    fn curation_health_counts_auto_promote_enabled_policies() -> TestResult {
        let now = chrono::Utc::now();
        let policies = vec![
            make_ttl_policy("p1", "new", 1209600, "snooze", false),
            make_ttl_policy("p2", "validated", 2592000, "prompt_promote", true),
            make_ttl_policy("p3", "snoozed", 7776000, "retire_with_audit", false),
        ];

        let report = curation_health_from_rows(&[], &policies, now);

        ensure(report.policy_count, 3, "three policies")?;
        ensure(
            report.auto_promote_enabled_count,
            1,
            "one auto-promote enabled",
        )
    }

    #[test]
    fn curation_health_computes_mean_review_latency() -> TestResult {
        let now = chrono::Utc::now();
        let policies = vec![make_ttl_policy(
            "policy_new",
            "new",
            1209600,
            "snooze",
            false,
        )];
        let mut c1 = make_candidate(
            "curate_1",
            "accepted",
            "2026-04-01T12:00:00Z",
            Some("2026-04-01T12:00:00Z"),
            Some("policy_new"),
            Some("2026-04-05T12:00:00Z"),
        );
        c1.review_state = "accepted".to_owned();
        let mut c2 = make_candidate(
            "curate_2",
            "accepted",
            "2026-04-01T12:00:00Z",
            Some("2026-04-01T12:00:00Z"),
            Some("policy_new"),
            Some("2026-04-09T12:00:00Z"),
        );
        c2.review_state = "accepted".to_owned();

        let report = curation_health_from_rows(&[c1, c2], &policies, now);

        ensure(report.accepted_count, 2, "two accepted")?;
        ensure(
            report.mean_review_latency_days,
            Some(6),
            "mean latency 6 days",
        )
    }

    #[test]
    fn curation_health_tracks_oldest_pending_age() -> TestResult {
        let now = parse_ts("2026-05-01T12:00:00Z")?;
        let policies = vec![make_ttl_policy(
            "policy_new",
            "new",
            9999999,
            "snooze",
            false,
        )];
        let candidates = vec![
            make_candidate(
                "curate_1",
                "new",
                "2026-04-20T12:00:00Z",
                Some("2026-04-20T12:00:00Z"),
                Some("policy_new"),
                None,
            ),
            make_candidate(
                "curate_2",
                "new",
                "2026-04-01T12:00:00Z",
                Some("2026-04-01T12:00:00Z"),
                Some("policy_new"),
                None,
            ),
        ];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(
            report.oldest_pending_age_days,
            Some(30),
            "oldest is 30 days",
        )
    }

    #[test]
    fn curation_health_degradations_reports_escalations() -> TestResult {
        let health = CurationHealthReport {
            status: CurationHealthStatus::Escalated,
            total_count: 1,
            pending_count: 0,
            accepted_count: 0,
            snoozed_count: 0,
            rejected_count: 1,
            due_count: 1,
            prompt_count: 0,
            escalation_count: 1,
            blocked_count: 0,
            policy_count: 1,
            auto_promote_enabled_count: 0,
            oldest_pending_age_days: None,
            mean_review_latency_days: None,
            next_scheduled_at: None,
        };

        let degradations = curation_health_degradations(&health);

        ensure(degradations.len(), 1, "one degradation")?;
        ensure(
            degradations[0].code,
            "curation_harmful_candidate_escalated",
            "escalation code",
        )
    }

    #[test]
    fn curation_health_prompt_promote_counted_separately() -> TestResult {
        let now = parse_ts("2026-06-01T12:00:00Z")?;
        let policies = vec![make_ttl_policy(
            "policy_validated",
            "validated",
            2592000,
            "prompt_promote",
            true,
        )];
        let candidates = vec![make_candidate(
            "curate_1",
            "validated",
            "2026-04-01T12:00:00Z",
            Some("2026-04-01T12:00:00Z"),
            Some("policy_validated"),
            Some("2026-04-02T12:00:00Z"),
        )];

        let report = curation_health_from_rows(&candidates, &policies, now);

        ensure(report.due_count, 1, "one due")?;
        ensure(report.prompt_count, 1, "one prompt_promote")
    }
}
