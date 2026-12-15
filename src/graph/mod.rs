use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::fmt;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};

use crate::core::degraded_aggregation::{
    AggregatedDegradation, DegradationAggregationInput, aggregate_degraded_entries,
};
use crate::core::graph_audit::{
    ResultEvictedInputs, ResultEvictedReason, SnapshotArchivedInputs, SnapshotArchivedReason,
    SnapshotRefreshedInputs, build_result_evicted_payload, build_snapshot_archived_payload,
    build_snapshot_refreshed_payload, graph_algorithm_result_audit_target_id,
    insert_graph_audit_payload,
};
use crate::core::graph_memory_budget::{
    LARGE_GRAPH_UNCACHED_CODE, MemoryBudgetPolicy, SnapshotAdmissionDecision,
    check_snapshot_admission, estimate_snapshot_bytes,
};
use crate::core::graph_telemetry::{
    CacheEvictEvent, CacheEvictReason, SnapshotRefreshEvent, emit_cache_evict,
    emit_snapshot_refresh,
};
use crate::db::{
    AcquireLockResult, AdvisoryLockId, CreateGraphAlgorithmWitnessInput, CreateGraphSnapshotInput,
    DbOperation,
};
use crate::db::{
    DbConnection, DbError, GraphSnapshotStatus, GraphSnapshotType, StoredGraphAlgorithmResult,
    StoredGraphSnapshot, StoredMemoryLink,
};
use crate::models::MemoryId;
use crate::models::{CapabilityStatus, GRAPH_MODULE_SCHEMA_V1};
use crate::util::radix_ulid_sort::{
    compare_ulid_payload_or_lexical, sort_by_ulid_payload_or_lexical,
};

pub use fnx_algorithms::{
    BetweennessCentralityResult, PageRankResult, betweenness_centrality_directed, pagerank_directed,
};
pub use fnx_classes::{AttrMap, Graph, digraph::DiGraph};
use fnx_runtime::{CgseValue, CompatibilityMode};
use sqlmodel_core::{Row, Value};

pub mod algorithms;
pub mod anchor_projection;
pub mod bipartite_provenance;
pub mod causal;
pub mod cooperative_refresh;
pub mod decay;
pub mod dominance;
pub mod gomory_hu;
pub mod health;
pub mod hits;
pub mod minhash_rank;
pub mod numa_pin;
pub mod pack_dna;
pub mod ppr;
pub mod ppr_prefetch_cache;
pub mod result_cache_keys;
pub mod scale_policy;
pub mod skyline;
pub mod structural;

pub const SUBSYSTEM: &str = "graph";
pub const MODULE_CONTRACT: &str = GRAPH_MODULE_SCHEMA_V1;
pub const REQUIRED_GRAPH_ENGINE: &str = "franken_networkx";
pub const GRAPH_ALGORITHM_WITNESS_SCHEMA_V1: &str = "ee.graph.algorithm_witness.v1";
pub const GRAPH_ALGORITHM_RESULT_CACHE_KEY_SCHEMA_V1: &str =
    "ee.graph.algorithm_result_cache_key.v1";
pub const GRAPH_REMOTE_PROJECTION_STALE_CODE: &str = "graph_remote_projection_stale";

pub type GraphResult<T> = std::result::Result<T, GraphError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComplexityWitnessCounters {
    pub elapsed_ms: u64,
    pub sampling_choice: String,
    pub decision_path_hash: String,
    pub compatibility_mode: CompatibilityMode,
    pub nodes_touched: Option<u64>,
    pub edges_scanned: Option<u64>,
    pub queue_peak: Option<u64>,
    pub final_residual_l1_bits: Option<u64>,
}

impl ComplexityWitnessCounters {
    #[must_use]
    pub fn strict(
        elapsed_ms: u64,
        sampling_choice: impl Into<String>,
        decision_path_hash: impl Into<String>,
    ) -> Self {
        Self {
            elapsed_ms,
            sampling_choice: sampling_choice.into(),
            decision_path_hash: decision_path_hash.into(),
            compatibility_mode: CompatibilityMode::Strict,
            nodes_touched: None,
            edges_scanned: None,
            queue_peak: None,
            final_residual_l1_bits: None,
        }
    }

    #[must_use]
    pub fn strict_with_fnx_counters(
        elapsed_ms: u64,
        sampling_choice: impl Into<String>,
        decision_path_hash: impl Into<String>,
        nodes_touched: usize,
        edges_scanned: usize,
        queue_peak: usize,
    ) -> Self {
        Self {
            elapsed_ms,
            sampling_choice: sampling_choice.into(),
            decision_path_hash: decision_path_hash.into(),
            compatibility_mode: CompatibilityMode::Strict,
            nodes_touched: Some(u64_from_usize_saturating(nodes_touched)),
            edges_scanned: Some(u64_from_usize_saturating(edges_scanned)),
            queue_peak: Some(u64_from_usize_saturating(queue_peak)),
            final_residual_l1_bits: None,
        }
    }

    #[must_use]
    pub fn with_final_residual_l1(mut self, final_residual_l1: Option<f64>) -> Self {
        self.final_residual_l1_bits = match final_residual_l1 {
            Some(value) if value.is_finite() && value >= 0.0 => Some(value.to_bits()),
            _ => None,
        };
        self
    }
}

fn u64_from_usize_saturating(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

pub use result_cache_keys::{graph_algorithm_legacy_json_params_hash, graph_algorithm_params_hash};

pub fn emit_complexity_witness(
    conn: &DbConnection,
    workspace_id: &str,
    snapshot_id: &str,
    name: &str,
    snapshot_version: u64,
    params: &serde_json::Value,
    observed_counters: &ComplexityWitnessCounters,
) -> GraphResult<()> {
    if let Err(error) = persist_complexity_witness(
        conn,
        workspace_id,
        snapshot_id,
        name,
        snapshot_version,
        params,
        observed_counters,
    ) {
        tracing::warn!(
            target: "ee::graph",
            workspace_id,
            snapshot_id,
            algorithm = name,
            error = %error,
            "graph algorithm complexity witness persistence failed"
        );
    }

    Ok(())
}

fn persist_complexity_witness(
    conn: &DbConnection,
    workspace_id: &str,
    snapshot_id: &str,
    name: &str,
    snapshot_version: u64,
    params: &serde_json::Value,
    observed_counters: &ComplexityWitnessCounters,
) -> GraphResult<()> {
    let params_json = serde_json::to_string(params)
        .map_err(|error| GraphError::json("serialize graph algorithm witness params", error))?;
    let snapshot = conn
        .get_graph_snapshot(snapshot_id)
        .map_err(|error| GraphError::storage("load graph algorithm witness snapshot", error))?
        .ok_or_else(|| GraphError::GraphEngine {
            operation: "load graph algorithm witness snapshot",
            source: format!("graph snapshot {snapshot_id} does not exist"),
        })?;
    let mut observed_counter_fields = serde_json::Map::new();
    observed_counter_fields.insert(
        "elapsed_ms".to_owned(),
        serde_json::Value::from(observed_counters.elapsed_ms),
    );
    observed_counter_fields.insert(
        "nodes_touched".to_owned(),
        observed_counters
            .nodes_touched
            .map_or(serde_json::Value::Null, serde_json::Value::from),
    );
    observed_counter_fields.insert(
        "edges_scanned".to_owned(),
        observed_counters
            .edges_scanned
            .map_or(serde_json::Value::Null, serde_json::Value::from),
    );
    observed_counter_fields.insert(
        "queue_peak".to_owned(),
        observed_counters
            .queue_peak
            .map_or(serde_json::Value::Null, serde_json::Value::from),
    );
    if let Some(final_residual_l1_bits) = observed_counters.final_residual_l1_bits {
        observed_counter_fields.insert(
            "final_residual_l1".to_owned(),
            serde_json::Value::from(f64::from_bits(final_residual_l1_bits)),
        );
    }

    let witness_json = serde_json::to_string(&serde_json::json!({
        "schema": GRAPH_ALGORITHM_WITNESS_SCHEMA_V1,
        "algorithm": name,
        "snapshot_id": snapshot_id,
        "snapshot_version": snapshot_version,
        "snapshot_content_hash": snapshot.content_hash,
        "params": params,
        "compatibility_mode": observed_counters.compatibility_mode,
        "elapsed_ms": observed_counters.elapsed_ms,
        "sampling_choice": observed_counters.sampling_choice.as_str(),
        "decision_path_hash": observed_counters.decision_path_hash.as_str(),
        "observed_counters": observed_counter_fields,
    }))
    .map_err(|error| GraphError::json("serialize graph algorithm witness", error))?;

    conn.insert_graph_algorithm_witness(&CreateGraphAlgorithmWitnessInput {
        workspace_id: workspace_id.to_string(),
        snapshot_id: snapshot_id.to_string(),
        algorithm: name.to_string(),
        params_json,
        witness_json,
    })
    .map_err(|error| GraphError::storage("persist graph algorithm witness", error))
}

#[derive(Debug)]
pub enum GraphError {
    Storage {
        operation: &'static str,
        source: Box<DbError>,
    },
    Json {
        operation: &'static str,
        source: Box<serde_json::Error>,
    },
    GraphEngine {
        operation: &'static str,
        source: String,
    },
    AlgorithmCancelled {
        algorithm: String,
        reason: String,
    },
    AlgorithmTimeout {
        algorithm: String,
        timeout_ms: u64,
    },
    NumericOverflow {
        field: &'static str,
        value: String,
    },
    SnapshotLockHeld {
        workspace_id: String,
        holder_id: String,
        acquired_at: String,
    },
    SnapshotLockUnavailable {
        workspace_id: String,
    },
    SnapshotVersionOverflow,
    InvalidSnapshotMetrics {
        reason: String,
    },
}

impl GraphError {
    fn storage(operation: &'static str, source: DbError) -> Self {
        Self::Storage {
            operation,
            source: Box::new(source),
        }
    }

    fn json(operation: &'static str, source: serde_json::Error) -> Self {
        Self::Json {
            operation,
            source: Box::new(source),
        }
    }

    fn numeric_overflow(field: &'static str, value: impl fmt::Display) -> Self {
        Self::NumericOverflow {
            field,
            value: value.to_string(),
        }
    }

    fn invalid_snapshot_metrics(reason: impl Into<String>) -> Self {
        Self::InvalidSnapshotMetrics {
            reason: reason.into(),
        }
    }

    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Storage { .. } => "graph_storage",
            Self::Json { .. } => "graph_json",
            Self::GraphEngine { .. } => "graph_engine",
            Self::AlgorithmCancelled { .. } => "graph_algorithm_cancelled",
            Self::AlgorithmTimeout { .. } => "graph_algorithm_timeout",
            Self::NumericOverflow { .. } => "graph_numeric_overflow",
            Self::SnapshotLockHeld { .. } => "graph_snapshot_lock_held",
            Self::SnapshotLockUnavailable { .. } => "graph_snapshot_lock_unavailable",
            Self::SnapshotVersionOverflow => "graph_snapshot_version_overflow",
            Self::InvalidSnapshotMetrics { .. } => "graph_snapshot_metrics_invalid",
        }
    }

    #[must_use]
    pub const fn repair_hint(&self) -> &'static str {
        match self {
            Self::Storage { .. } => "Run `ee doctor --json` to inspect graph storage health.",
            Self::Json { .. } | Self::InvalidSnapshotMetrics { .. } => {
                "Run `ee graph centrality-refresh` to regenerate graph snapshot metrics."
            }
            Self::GraphEngine { .. } => {
                "Validate memory link rows and rebuild the graph projection."
            }
            Self::AlgorithmCancelled { .. } => {
                "Retry the graph operation after the parent request is active."
            }
            Self::AlgorithmTimeout { .. } => {
                "Run the graph operation in background mode or reduce the graph input size."
            }
            Self::NumericOverflow { .. } | Self::SnapshotVersionOverflow => {
                "Archive old graph snapshots or reduce the graph snapshot input size."
            }
            Self::SnapshotLockHeld { .. } | Self::SnapshotLockUnavailable { .. } => {
                "Retry after the current graph snapshot writer exits."
            }
        }
    }
}

impl fmt::Display for GraphError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage { operation, source } => {
                write!(f, "graph {operation} failed: {source}")
            }
            Self::Json { operation, source } => {
                write!(f, "graph {operation} failed: {source}")
            }
            Self::GraphEngine { operation, source } => {
                write!(f, "graph {operation} failed: {source}")
            }
            Self::AlgorithmCancelled { algorithm, reason } => {
                write!(f, "graph algorithm {algorithm} was cancelled: {reason}")
            }
            Self::AlgorithmTimeout {
                algorithm,
                timeout_ms,
            } => write!(
                f,
                "graph algorithm {algorithm} exceeded timeout budget of {timeout_ms} ms"
            ),
            Self::NumericOverflow { field, value } => {
                write!(
                    f,
                    "graph {field} value {value} exceeds supported numeric range"
                )
            }
            Self::SnapshotLockHeld {
                workspace_id,
                holder_id,
                acquired_at,
            } => write!(
                f,
                "graph snapshot write lock for workspace {workspace_id} is held by {holder_id} since {acquired_at}"
            ),
            Self::SnapshotLockUnavailable { workspace_id } => write!(
                f,
                "graph snapshot write lock for workspace {workspace_id} could not be acquired"
            ),
            Self::SnapshotVersionOverflow => f.write_str("graph snapshot version overflowed"),
            Self::InvalidSnapshotMetrics { reason } => {
                write!(f, "graph snapshot metrics_json is invalid: {reason}")
            }
        }
    }
}

impl Error for GraphError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Storage { source, .. } => Some(source.as_ref()),
            Self::Json { source, .. } => Some(source.as_ref()),
            Self::GraphEngine { .. }
            | Self::AlgorithmCancelled { .. }
            | Self::AlgorithmTimeout { .. }
            | Self::NumericOverflow { .. }
            | Self::SnapshotLockHeld { .. }
            | Self::SnapshotLockUnavailable { .. }
            | Self::SnapshotVersionOverflow
            | Self::InvalidSnapshotMetrics { .. } => None,
        }
    }
}

static GRAPH_CAPABILITIES: [GraphCapability; 6] = [
    GraphCapability::ready(
        GraphCapabilityName::ModuleBoundary,
        GraphSurface::Status,
        "Graph module is present.",
    ),
    GraphCapability::ready(
        GraphCapabilityName::FrankenNetworkXDependency,
        GraphSurface::Projection,
        "FrankenNetworkX dependency is wired.",
    ),
    GraphCapability::ready(
        GraphCapabilityName::MemoryLinkTable,
        GraphSurface::Storage,
        "memory_links storage migration is available.",
    ),
    GraphCapability::ready(
        GraphCapabilityName::ProjectionBuilder,
        GraphSurface::Projection,
        "Graph projection from memory links is wired.",
    ),
    GraphCapability::ready(
        GraphCapabilityName::CentralityMetrics,
        GraphSurface::Analytics,
        "PageRank and betweenness centrality metrics available.",
    ),
    GraphCapability::pending(
        GraphCapabilityName::JsonGraph,
        GraphSurface::Query,
        "Expose graph metrics through stable JSON response envelope.",
    ),
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphModuleReadiness {
    contract: &'static str,
    subsystem: &'static str,
    graph_engine: &'static str,
    capabilities: &'static [GraphCapability],
}

impl GraphModuleReadiness {
    #[must_use]
    pub const fn contract(&self) -> &'static str {
        self.contract
    }

    #[must_use]
    pub const fn subsystem(&self) -> &'static str {
        self.subsystem
    }

    #[must_use]
    pub const fn graph_engine(&self) -> &'static str {
        self.graph_engine
    }

    #[must_use]
    pub const fn capabilities(&self) -> &'static [GraphCapability] {
        self.capabilities
    }

    #[must_use]
    pub fn status(&self) -> CapabilityStatus {
        if self
            .capabilities
            .iter()
            .all(|capability| capability.status() == CapabilityStatus::Ready)
        {
            CapabilityStatus::Ready
        } else {
            CapabilityStatus::Pending
        }
    }

    pub fn missing_capabilities(&self) -> impl Iterator<Item = GraphCapability> + '_ {
        self.capabilities
            .iter()
            .copied()
            .filter(|capability| capability.status() != CapabilityStatus::Ready)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GraphCapability {
    name: GraphCapabilityName,
    surface: GraphSurface,
    status: CapabilityStatus,
    repair: &'static str,
}

impl GraphCapability {
    const fn ready(name: GraphCapabilityName, surface: GraphSurface, repair: &'static str) -> Self {
        Self {
            name,
            surface,
            status: CapabilityStatus::Ready,
            repair,
        }
    }

    const fn pending(
        name: GraphCapabilityName,
        surface: GraphSurface,
        repair: &'static str,
    ) -> Self {
        Self {
            name,
            surface,
            status: CapabilityStatus::Pending,
            repair,
        }
    }

    #[must_use]
    pub const fn name(self) -> GraphCapabilityName {
        self.name
    }

    #[must_use]
    pub const fn surface(self) -> GraphSurface {
        self.surface
    }

    #[must_use]
    pub const fn status(self) -> CapabilityStatus {
        self.status
    }

    #[must_use]
    pub const fn repair(self) -> &'static str {
        self.repair
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphCapabilityName {
    ModuleBoundary,
    FrankenNetworkXDependency,
    MemoryLinkTable,
    ProjectionBuilder,
    CentralityMetrics,
    JsonGraph,
}

impl GraphCapabilityName {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ModuleBoundary => "module_boundary",
            Self::FrankenNetworkXDependency => "frankennetworkx_dependency",
            Self::MemoryLinkTable => "memory_link_table",
            Self::ProjectionBuilder => "projection_builder",
            Self::CentralityMetrics => "centrality_metrics",
            Self::JsonGraph => "json_graph",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphSurface {
    Status,
    Storage,
    Projection,
    Analytics,
    Query,
}

impl GraphSurface {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Storage => "storage",
            Self::Projection => "projection",
            Self::Analytics => "analytics",
            Self::Query => "query",
        }
    }
}

#[must_use]
pub const fn subsystem_name() -> &'static str {
    SUBSYSTEM
}

#[must_use]
pub const fn module_readiness() -> GraphModuleReadiness {
    GraphModuleReadiness {
        contract: MODULE_CONTRACT,
        subsystem: SUBSYSTEM,
        graph_engine: REQUIRED_GRAPH_ENGINE,
        capabilities: &GRAPH_CAPABILITIES,
    }
}

// ---------------------------------------------------------------------------
// Autolink Candidate Generation (EE-168)
// ---------------------------------------------------------------------------

/// A memory summary used by deterministic autolink candidate generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutolinkMemoryInput {
    pub memory_id: String,
    pub tags: Vec<String>,
    pub evidence_count: u32,
}

/// A memory-to-entity summary used by deterministic CoMention candidate generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoMentionMemoryInput {
    pub memory_id: String,
    pub entity_ids: Vec<String>,
    pub evidence_count: u32,
}

/// An existing memory edge used to suppress duplicate autolink suggestions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutolinkExistingEdge {
    pub src_memory_id: String,
    pub dst_memory_id: String,
    pub relation: String,
}

/// Options for tag co-occurrence autolink candidate generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutolinkCandidateOptions {
    pub min_shared_tags: usize,
    pub common_tag_max_count: u32,
    pub max_candidates: Option<usize>,
}

impl Default for AutolinkCandidateOptions {
    fn default() -> Self {
        Self {
            min_shared_tags: 2,
            common_tag_max_count: 8,
            max_candidates: None,
        }
    }
}

/// Options for entity co-mention autolink candidate generation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoMentionCandidateOptions {
    pub min_shared_entities: usize,
    pub common_entity_max_count: u32,
    pub max_candidates: Option<usize>,
}

impl Default for CoMentionCandidateOptions {
    fn default() -> Self {
        Self {
            min_shared_entities: 1,
            common_entity_max_count: 8,
            max_candidates: None,
        }
    }
}

/// A dry-run candidate memory link proposed from explainable graph features.
#[derive(Clone, Debug, PartialEq)]
pub struct AutolinkCandidate {
    pub src_memory_id: String,
    pub dst_memory_id: String,
    pub relation: String,
    pub source: String,
    pub directed: bool,
    pub weight: f64,
    pub confidence: f64,
    pub shared_tags: Vec<String>,
    pub shared_entities: Vec<String>,
    pub evidence_count: u32,
    pub metadata_json: String,
}

/// Generate deterministic dry-run `co_tag` memory link candidates.
///
/// This function does not write to storage. Callers that later apply candidates
/// must do so through an explicit audited maintenance path.
#[must_use]
pub fn generate_autolink_candidates(
    memories: &[AutolinkMemoryInput],
    existing_edges: &[AutolinkExistingEdge],
    options: &AutolinkCandidateOptions,
) -> Vec<AutolinkCandidate> {
    let mut normalized_memories: Vec<_> = memories
        .iter()
        .map(NormalizedAutolinkMemory::from_input)
        .filter(|memory| !memory.tags.is_empty())
        .collect();
    normalized_memories
        .sort_by(|left, right| compare_ulid_payload_or_lexical(left.memory_id, right.memory_id));

    let tag_counts = tag_frequencies(&normalized_memories);
    let existing_pairs = existing_relation_pairs(existing_edges, "co_tag");
    let mut candidates = Vec::new();

    for (left_index, left) in normalized_memories.iter().enumerate() {
        for right in normalized_memories.iter().skip(left_index + 1) {
            if left.memory_id == right.memory_id {
                continue;
            }

            let (src_memory_id, dst_memory_id) =
                canonical_memory_pair(left.memory_id, right.memory_id);
            if existing_pairs.contains(&(src_memory_id, dst_memory_id)) {
                continue;
            }

            let shared_tags: Vec<String> = left.tags.intersection(&right.tags).cloned().collect();
            if shared_tags.len() < options.min_shared_tags {
                continue;
            }

            let common_tag_count =
                count_common_tags(&shared_tags, &tag_counts, options.common_tag_max_count);
            if common_tag_count == shared_tags.len() {
                continue;
            }

            let specificity = tag_specificity(&shared_tags, &tag_counts);
            let evidence_count = left.evidence_count.saturating_add(right.evidence_count);
            let weight = autolink_score(
                shared_tags.len(),
                specificity,
                common_tag_count,
                evidence_count,
            );
            let confidence = round_score((0.45 + weight * 0.5).clamp(0.0, 0.95));
            let tag_frequency_metadata = shared_tag_frequency_metadata(&shared_tags, &tag_counts);

            candidates.push(AutolinkCandidate {
                src_memory_id: src_memory_id.to_owned(),
                dst_memory_id: dst_memory_id.to_owned(),
                relation: "co_tag".to_owned(),
                source: "auto".to_owned(),
                directed: false,
                weight,
                confidence,
                evidence_count,
                metadata_json: serde_json::json!({
                    "strategy": "tag_cooccurrence",
                    "dryRun": true,
                    "sharedTags": &shared_tags,
                    "tagFrequencies": tag_frequency_metadata,
                    "commonTagMaxCount": options.common_tag_max_count,
                    "commonTagCount": common_tag_count,
                })
                .to_string(),
                shared_tags,
                shared_entities: Vec::new(),
            });
        }
    }

    candidates.sort_by(compare_autolink_candidates);
    if let Some(limit) = options.max_candidates {
        candidates.truncate(limit);
    }
    candidates
}

/// Generate deterministic dry-run `co_mention` memory link candidates.
///
/// A CoMention candidate links two memories that reference the same normalized
/// entity memory IDs. This is report-only; callers must persist accepted links
/// through an audited graph maintenance path.
#[must_use]
pub fn generate_co_mention_candidates(
    memories: &[CoMentionMemoryInput],
    existing_edges: &[AutolinkExistingEdge],
    options: &CoMentionCandidateOptions,
) -> Vec<AutolinkCandidate> {
    let mut normalized_memories: Vec<_> = memories
        .iter()
        .map(NormalizedCoMentionMemory::from_input)
        .filter(|memory| !memory.entity_ids.is_empty())
        .collect();
    normalized_memories
        .sort_by(|left, right| compare_ulid_payload_or_lexical(left.memory_id, right.memory_id));

    let entity_counts = entity_frequencies(&normalized_memories);
    let existing_pairs = existing_relation_pairs(existing_edges, "co_mention");
    let mut candidates = Vec::new();

    for (left_index, left) in normalized_memories.iter().enumerate() {
        for right in normalized_memories.iter().skip(left_index + 1) {
            if left.memory_id == right.memory_id {
                continue;
            }

            let (src_memory_id, dst_memory_id) =
                canonical_memory_pair(left.memory_id, right.memory_id);
            if existing_pairs.contains(&(src_memory_id, dst_memory_id)) {
                continue;
            }

            let shared_entities: Vec<String> = left
                .entity_ids
                .intersection(&right.entity_ids)
                .cloned()
                .collect();
            if shared_entities.len() < options.min_shared_entities {
                continue;
            }

            let common_entity_count = count_common_entities(
                &shared_entities,
                &entity_counts,
                options.common_entity_max_count,
            );
            if common_entity_count == shared_entities.len() {
                continue;
            }

            let specificity = entity_specificity(&shared_entities, &entity_counts);
            let evidence_count = left.evidence_count.saturating_add(right.evidence_count);
            let weight = co_mention_score(
                shared_entities.len(),
                specificity,
                common_entity_count,
                evidence_count,
            );
            let confidence = round_score((0.5 + weight * 0.45).clamp(0.0, 0.95));
            let entity_frequency_metadata =
                shared_entity_frequency_metadata(&shared_entities, &entity_counts);

            candidates.push(AutolinkCandidate {
                src_memory_id: src_memory_id.to_owned(),
                dst_memory_id: dst_memory_id.to_owned(),
                relation: "co_mention".to_owned(),
                source: "auto".to_owned(),
                directed: false,
                weight,
                confidence,
                shared_tags: Vec::new(),
                shared_entities: shared_entities.clone(),
                evidence_count,
                metadata_json: serde_json::json!({
                    "strategy": "entity_co_mention",
                    "dryRun": true,
                    "sharedEntities": &shared_entities,
                    "entityFrequencies": entity_frequency_metadata,
                    "commonEntityMaxCount": options.common_entity_max_count,
                    "commonEntityCount": common_entity_count,
                })
                .to_string(),
            });
        }
    }

    candidates.sort_by(compare_autolink_candidates);
    if let Some(limit) = options.max_candidates {
        candidates.truncate(limit);
    }
    candidates
}

#[derive(Clone, Debug)]
struct NormalizedAutolinkMemory<'a> {
    memory_id: &'a str,
    tags: BTreeSet<String>,
    evidence_count: u32,
}

impl<'a> NormalizedAutolinkMemory<'a> {
    fn from_input(input: &'a AutolinkMemoryInput) -> Self {
        Self {
            memory_id: input.memory_id.as_str(),
            tags: input
                .tags
                .iter()
                .filter_map(|tag| normalize_autolink_tag(tag))
                .collect(),
            evidence_count: input.evidence_count,
        }
    }
}

#[derive(Clone, Debug)]
struct NormalizedCoMentionMemory<'a> {
    memory_id: &'a str,
    entity_ids: BTreeSet<String>,
    evidence_count: u32,
}

impl<'a> NormalizedCoMentionMemory<'a> {
    fn from_input(input: &'a CoMentionMemoryInput) -> Self {
        Self {
            memory_id: input.memory_id.as_str(),
            entity_ids: input
                .entity_ids
                .iter()
                .filter_map(|entity_id| normalize_entity_id(entity_id))
                .collect(),
            evidence_count: input.evidence_count,
        }
    }
}

fn normalize_autolink_tag(tag: &str) -> Option<String> {
    let normalized = tag
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-");
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn normalize_entity_id(entity_id: &str) -> Option<String> {
    let normalized = entity_id.trim();
    if normalized.is_empty() {
        None
    } else {
        Some(normalized.to_owned())
    }
}

fn tag_frequencies(memories: &[NormalizedAutolinkMemory<'_>]) -> BTreeMap<String, u32> {
    let mut counts = BTreeMap::new();
    for memory in memories {
        for tag in &memory.tags {
            let count = counts.entry(tag.clone()).or_insert(0);
            *count += 1;
        }
    }
    counts
}

fn entity_frequencies(memories: &[NormalizedCoMentionMemory<'_>]) -> BTreeMap<String, u32> {
    let mut counts = BTreeMap::new();
    for memory in memories {
        for entity_id in &memory.entity_ids {
            let count = counts.entry(entity_id.clone()).or_insert(0);
            *count += 1;
        }
    }
    counts
}

fn existing_relation_pairs<'a>(
    existing_edges: &'a [AutolinkExistingEdge],
    relation: &str,
) -> BTreeSet<(&'a str, &'a str)> {
    existing_edges
        .iter()
        .filter(|edge| edge.relation == relation)
        .map(|edge| canonical_memory_pair(&edge.src_memory_id, &edge.dst_memory_id))
        .collect()
}

fn canonical_memory_pair<'a>(left: &'a str, right: &'a str) -> (&'a str, &'a str) {
    if compare_ulid_payload_or_lexical(left, right) != std::cmp::Ordering::Greater {
        (left, right)
    } else {
        (right, left)
    }
}

fn tag_specificity(shared_tags: &[String], tag_counts: &BTreeMap<String, u32>) -> f64 {
    shared_tags
        .iter()
        .map(|tag| {
            tag_counts
                .get(tag)
                .copied()
                .filter(|count| *count > 0)
                .map_or(0.0, |count| 1.0 / f64::from(count))
        })
        .sum()
}

fn count_common_tags(
    shared_tags: &[String],
    tag_counts: &BTreeMap<String, u32>,
    common_tag_max_count: u32,
) -> usize {
    shared_tags
        .iter()
        .filter(|tag| {
            tag_counts
                .get(*tag)
                .copied()
                .is_some_and(|count| count > common_tag_max_count)
        })
        .count()
}

fn count_common_entities(
    shared_entities: &[String],
    entity_counts: &BTreeMap<String, u32>,
    common_entity_max_count: u32,
) -> usize {
    shared_entities
        .iter()
        .filter(|entity_id| {
            entity_counts
                .get(*entity_id)
                .copied()
                .is_some_and(|count| count > common_entity_max_count)
        })
        .count()
}

fn shared_tag_frequency_metadata(
    shared_tags: &[String],
    tag_counts: &BTreeMap<String, u32>,
) -> BTreeMap<String, u32> {
    shared_tags
        .iter()
        .map(|tag| (tag.clone(), tag_counts.get(tag).copied().unwrap_or(0)))
        .collect()
}

fn shared_entity_frequency_metadata(
    shared_entities: &[String],
    entity_counts: &BTreeMap<String, u32>,
) -> BTreeMap<String, u32> {
    shared_entities
        .iter()
        .map(|entity_id| {
            (
                entity_id.clone(),
                entity_counts.get(entity_id).copied().unwrap_or(0),
            )
        })
        .collect()
}

fn entity_specificity(shared_entities: &[String], entity_counts: &BTreeMap<String, u32>) -> f64 {
    shared_entities
        .iter()
        .map(|entity_id| {
            entity_counts
                .get(entity_id)
                .copied()
                .filter(|count| *count > 0)
                .map_or(0.0, |count| 1.0 / f64::from(count))
        })
        .sum()
}

fn autolink_score(
    shared_tag_count: usize,
    specificity: f64,
    common_tag_count: usize,
    evidence_count: u32,
) -> f64 {
    let shared_count = u32::try_from(shared_tag_count).unwrap_or(u32::MAX);
    let common_count = u32::try_from(common_tag_count).unwrap_or(u32::MAX);
    let shared_component = (f64::from(shared_count) * 0.25).min(0.6);
    let specificity_component = (specificity * 0.15).min(0.3);
    let evidence_component = (f64::from(evidence_count.min(10)) * 0.01).min(0.1);
    let common_penalty = f64::from(common_count) * 0.05;
    round_score(
        (shared_component + specificity_component + evidence_component - common_penalty)
            .clamp(0.05, 0.99),
    )
}

fn co_mention_score(
    shared_entity_count: usize,
    specificity: f64,
    common_entity_count: usize,
    evidence_count: u32,
) -> f64 {
    let shared_count = u32::try_from(shared_entity_count).unwrap_or(u32::MAX);
    let common_count = u32::try_from(common_entity_count).unwrap_or(u32::MAX);
    let shared_component = (f64::from(shared_count) * 0.35).min(0.7);
    let specificity_component = (specificity * 0.15).min(0.2);
    let evidence_component = (f64::from(evidence_count.min(10)) * 0.01).min(0.1);
    let common_penalty = f64::from(common_count) * 0.08;
    round_score(
        (shared_component + specificity_component + evidence_component - common_penalty)
            .clamp(0.05, 0.99),
    )
}

fn round_score(value: f64) -> f64 {
    if value.is_finite() {
        (value * 1000.0).round() / 1000.0
    } else {
        0.0
    }
}

fn compare_autolink_candidates(
    left: &AutolinkCandidate,
    right: &AutolinkCandidate,
) -> std::cmp::Ordering {
    right
        .weight
        .total_cmp(&left.weight)
        .then_with(|| {
            right
                .shared_tags
                .len()
                .max(right.shared_entities.len())
                .cmp(&left.shared_tags.len().max(left.shared_entities.len()))
        })
        .then_with(|| left.relation.cmp(&right.relation))
        .then_with(|| compare_ulid_payload_or_lexical(&left.src_memory_id, &right.src_memory_id))
        .then_with(|| compare_ulid_payload_or_lexical(&left.dst_memory_id, &right.dst_memory_id))
}

// ---------------------------------------------------------------------------
// Graph Projection (EE-164)
// ---------------------------------------------------------------------------

/// Result of building a memory graph projection.
///
/// `snapshot_version` is 0 for live projections built directly from the
/// database via `build_memory_graph`. When a projection is restored from
/// a persisted graph snapshot (see steward / graph snapshot loading code),
/// this field carries the version recorded in that snapshot's manifest.
/// This enables Pack DNA and other explanatory surfaces to correctly
/// report which graph snapshot produced their results (critical for
/// `pack replay`, determinism, and forensic analysis).
#[derive(Debug, Clone)]
pub struct MemoryGraphProjection {
    /// The directed graph of memory relationships.
    pub graph: DiGraph,
    /// Number of nodes (memories) in the graph.
    pub node_count: usize,
    /// Number of edges (links) in the graph.
    pub edge_count: usize,
    /// Elapsed time to build the projection in milliseconds.
    pub build_ms: f64,
    /// Graph snapshot version this projection came from (0 = live build).
    pub snapshot_version: u64,
}

/// Origin metadata attached to graph edges that may have been materialized from
/// cached mesh memory. Local edges deliberately use the same shape so graph
/// surfaces can distinguish local evidence from cached peer evidence without
/// consulting raw memory-link metadata.
#[derive(Debug, Clone, Eq, PartialEq)]
pub struct GraphProjectionEdgeOrigin {
    pub origin_kind: String,
    pub origin_node: Option<String>,
    pub origin_workspace_id: Option<String>,
    pub producer_peer_id: Option<String>,
    pub cached_material_id: Option<String>,
    pub material_lane: Option<String>,
    pub trust_lane: Option<String>,
    pub redaction_posture: Option<String>,
    pub provenance: Option<String>,
    pub remote_graph_stale: bool,
}

impl GraphProjectionEdgeOrigin {
    #[must_use]
    pub fn local() -> Self {
        Self {
            origin_kind: "local".to_owned(),
            origin_node: None,
            origin_workspace_id: None,
            producer_peer_id: None,
            cached_material_id: None,
            material_lane: None,
            trust_lane: None,
            redaction_posture: None,
            provenance: None,
            remote_graph_stale: false,
        }
    }

    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "originKind": self.origin_kind,
            "originNode": self.origin_node,
            "originWorkspaceId": self.origin_workspace_id,
            "producerPeerId": self.producer_peer_id,
            "cachedMaterialId": self.cached_material_id,
            "materialLane": self.material_lane,
            "trustLane": self.trust_lane,
            "redactionPosture": self.redaction_posture,
            "provenance": self.provenance,
            "remoteGraphStale": self.remote_graph_stale,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
struct CausalEvidenceGraphRow {
    edge_id: String,
    failure_id: String,
    candidate_cause_id: String,
    contribution_score: f64,
    evidence_count: u32,
    computed_at: String,
    method: String,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct RevisionDagMemoryRow {
    memory_id: String,
    logical_id: String,
    valid_from: DateTime<Utc>,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct RevisionDagDerivedFromRow {
    link_id: String,
    src_memory_id: String,
    dst_memory_id: String,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct RuleProvenanceRow {
    rule_id: String,
    memory_id: String,
    role: String,
}

#[derive(Debug, Clone, PartialEq)]
struct ContradictionSubgraphRow {
    link_id: String,
    src_memory_id: String,
    dst_memory_id: String,
    relation: String,
    weight: f64,
    confidence: f64,
    directed: bool,
    evidence_count: u32,
    source: String,
    typed_field: Option<String>,
    typed_value_hash: Option<String>,
    contribution_score: Option<f64>,
}

#[derive(Debug, Clone, Eq, PartialEq)]
struct TypedMemoryGraphRow {
    memory_id: String,
    workspace_id: String,
    kind: String,
    fields: BTreeMap<String, String>,
}

/// An edge derived from a memory's typed fields rather than from a row in
/// `memory_links`, e.g. a decision's `supersedes`.
///
/// `pub(crate)` so the CLI's algorithm surfaces can project these alongside
/// explicit links (bd-3tofq); before that they were visible only to
/// `build_memory_graph`, which those surfaces do not call.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct TypedMemoryGraphEdge {
    edge_id: String,
    pub(crate) src_memory_id: String,
    pub(crate) dst_memory_id: String,
    relation: String,
    typed_field: String,
    typed_value_hash: String,
    pub(crate) weight: f64,
    pub(crate) confidence: f64,
    pub(crate) directed: bool,
    evidence_count: u32,
    contribution_score: f64,
}

/// Options for building a memory graph.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProjectionOptions {
    /// Maximum links to process (for testing/debugging).
    pub link_limit: Option<u32>,
    /// Minimum weight threshold for including edges.
    pub min_weight: Option<f32>,
    /// Minimum confidence threshold for including edges.
    pub min_confidence: Option<f32>,
}

/// Options for building a bounded seed-neighborhood graph projection.
#[derive(Debug, Clone)]
pub struct FrontierProjectionOptions {
    /// Maximum incident-neighborhood expansion depth from the seed memories.
    pub max_depth: usize,
    /// Maximum distinct source links to include in the projection.
    pub max_edges: usize,
    /// Minimum weight threshold for including edges.
    pub min_weight: Option<f32>,
    /// Minimum confidence threshold for including edges.
    pub min_confidence: Option<f32>,
}

/// Keep source rows and their review authority on one database view. Borrowed
/// transactions remain entirely owned by the caller; an owned view is read-only
/// and must finish before optional result-cache or witness writes.
pub(crate) struct GraphReadSnapshot<'a> {
    connection: &'a DbConnection,
    active: bool,
}

impl<'a> GraphReadSnapshot<'a> {
    pub(crate) fn begin_or_borrow(connection: &'a DbConnection) -> GraphResult<Self> {
        let active = match connection.begin_read_snapshot() {
            Ok(()) => true,
            Err(error) if crate::db::db_error_is_nested_transaction(&error) => false,
            Err(error) => return Err(GraphError::storage("begin graph source snapshot", error)),
        };
        let snapshot = Self { connection, active };
        // BEGIN DEFERRED alone does not establish the first-read boundary.
        connection
            .query("SELECT name FROM sqlite_master LIMIT 1", &[])
            .map_err(|error| GraphError::storage("pin graph source snapshot", error))?;
        Ok(snapshot)
    }

    #[cfg(test)]
    pub(crate) const fn owns_snapshot(&self) -> bool {
        self.active
    }

    pub(crate) fn finish(mut self) -> GraphResult<()> {
        if self.active {
            self.connection
                .rollback_read_snapshot()
                .map_err(|error| GraphError::storage("release graph source snapshot", error))?;
            self.active = false;
        }
        Ok(())
    }
}

impl Drop for GraphReadSnapshot<'_> {
    fn drop(&mut self) {
        if self.active && self.connection.rollback_read_snapshot().is_err() {
            tracing::error!(target: "ee::graph", "could not release graph source snapshot");
        }
    }
}

/// Build a graph projection from memory links in the database.
///
/// Each memory becomes a node. Each memory_link becomes a directed edge
/// from src_memory_id to dst_memory_id, with weight and confidence as
/// edge attributes.
pub fn build_memory_graph(
    conn: &DbConnection,
    options: &ProjectionOptions,
) -> GraphResult<MemoryGraphProjection> {
    let snapshot = GraphReadSnapshot::begin_or_borrow(conn)?;
    let links = graph_projection_links(conn, options)?;
    let typed_edges = typed_memory_graph_edges(conn, None)?;
    // Live build from DB → version 0 (not from a persisted snapshot)
    let projection = build_memory_graph_from_links_and_typed_edges(&links, &typed_edges, 0)?;
    snapshot.finish()?;
    Ok(projection)
}

/// Build a bounded graph projection around a seed frontier.
///
/// This avoids loading every `memory_links` row for explain-only surfaces that
/// operate on a small pack/query seed set.
pub fn build_memory_graph_for_frontier(
    conn: &DbConnection,
    seed_memory_ids: &[String],
    options: &FrontierProjectionOptions,
) -> GraphResult<MemoryGraphProjection> {
    let snapshot = GraphReadSnapshot::begin_or_borrow(conn)?;
    let mut frontier = seed_memory_ids.iter().cloned().collect::<BTreeSet<_>>();
    let mut visited = BTreeSet::new();
    let mut links_by_id = BTreeMap::new();
    let projection_options = ProjectionOptions {
        link_limit: None,
        min_weight: options.min_weight,
        min_confidence: options.min_confidence,
    };

    for _ in 0..options.max_depth {
        if frontier.is_empty() || links_by_id.len() >= options.max_edges {
            break;
        }

        let frontier_refs = frontier.iter().map(String::as_str).collect::<Vec<_>>();
        let incident_links = conn
            .list_memory_links_for_memories(&frontier_refs, None)
            .map_err(|error| GraphError::storage("query memory link frontier", error))?;
        let incident_links = filter_pending_review_links(conn, incident_links)?;
        visited.extend(frontier.iter().cloned());

        let mut next_frontier = BTreeSet::new();
        for link in incident_links {
            if !graph_link_matches_options(&link, &projection_options)
                || !memory_link_mesh_metadata_visible(link.metadata_json.as_deref())
            {
                continue;
            }

            if !links_by_id.contains_key(&link.id) && links_by_id.len() >= options.max_edges {
                break;
            }
            next_frontier.insert(link.src_memory_id.clone());
            next_frontier.insert(link.dst_memory_id.clone());
            links_by_id.entry(link.id.clone()).or_insert(link);
        }

        next_frontier.retain(|memory_id| !visited.contains(memory_id));
        frontier = next_frontier;
    }

    let mut links = links_by_id.into_values().collect::<Vec<_>>();
    links.sort_by(|left, right| {
        left.relation
            .cmp(&right.relation)
            .then_with(|| left.src_memory_id.cmp(&right.src_memory_id))
            .then_with(|| left.dst_memory_id.cmp(&right.dst_memory_id))
            .then_with(|| left.id.cmp(&right.id))
    });
    let frontier_scope = seed_memory_ids.iter().cloned().collect::<BTreeSet<_>>();
    let workspace_ids = workspace_ids_for_memory_ids(conn, &frontier_scope)?;
    let remaining_edge_budget = options.max_edges.saturating_sub(links.len());
    let mut typed_edges = typed_memory_graph_edges(conn, Some(&workspace_ids))?
        .into_iter()
        .filter(|edge| {
            frontier_scope.contains(&edge.src_memory_id)
                || frontier_scope.contains(&edge.dst_memory_id)
                || visited.contains(&edge.src_memory_id)
                || visited.contains(&edge.dst_memory_id)
        })
        .collect::<Vec<_>>();
    typed_edges.truncate(remaining_edge_budget);
    let projection = build_memory_graph_from_links_and_typed_edges(&links, &typed_edges, 0)?;
    snapshot.finish()?;
    Ok(projection)
}

/// Build the causal-evidence typed subgraph from persisted ledger rows.
///
/// The resulting graph has a node for each `failure_id` and
/// `candidate_cause_id`, and one directed edge from the observed failure to
/// the candidate cause. Edge attributes preserve the persisted contribution
/// score, evidence count, method, row id, and computation timestamp.
pub fn build_causal_evidence_graph_from_table(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<DiGraph> {
    let rows = causal_evidence_graph_rows(conn, workspace_id)?;
    let workspace_ids = BTreeSet::from([workspace_id.to_owned()]);
    let typed_edges = typed_memory_graph_edges(conn, Some(&workspace_ids))?;
    build_causal_evidence_graph_from_rows_and_typed_edges(&rows, &typed_edges)
}

/// Build the memory revision DAG for a workspace from logical revision chains.
///
/// Nodes are memory IDs. Edges inside a shared `logical_id` chain point from
/// older to newer rows by the `valid_from` instant, then the `created_at` instant
/// and memory ID. Timestamp comparisons preserve nanoseconds and normalize UTC
/// offsets. Explicit `derived_from` links add cross-chain provenance edges. The
/// resulting directed graph must be acyclic.
pub fn build_revision_dag_from_logical_ids(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<DiGraph> {
    let memory_rows = revision_dag_memory_rows(conn, workspace_id)?;
    let derived_from_rows = revision_dag_derived_from_rows(conn, workspace_id)?;
    build_revision_dag_from_rows(&memory_rows, &derived_from_rows)
}

/// Build the rule-provenance bipartite graph for a workspace.
///
/// Rule nodes and memory nodes are tagged with a `bipartite_partition`
/// attribute. Edges come from `rule_source_memories`; the current table shape
/// only persists source evidence, so every emitted edge has `rule_role=source`.
pub fn build_rule_provenance_bipartite_from_tables(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<Graph> {
    let rows = rule_provenance_rows(conn, workspace_id)?;
    build_rule_provenance_bipartite_from_rows(&rows)
}

/// Build a directed subgraph containing contradiction-family links.
///
/// Undirected `memory_links` rows are represented as reciprocal directed edges
/// so this filtered view preserves the same traversal semantics as the main
/// memory-link projection. Typed failure fields emit the same edge shape so
/// live and persisted contradiction graph surfaces stay aligned.
pub fn build_contradiction_subgraph_from_memory_links(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<DiGraph> {
    let rows = contradiction_subgraph_rows_with_typed_edges(conn, workspace_id)?;
    build_contradiction_subgraph_from_rows(&rows)
}

fn contradiction_subgraph_rows_with_typed_edges(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<Vec<ContradictionSubgraphRow>> {
    let mut rows = contradiction_subgraph_rows(conn, workspace_id)?;
    rows.extend(typed_contradiction_subgraph_rows(conn, workspace_id)?);
    Ok(rows)
}

fn build_causal_evidence_graph_from_rows(rows: &[CausalEvidenceGraphRow]) -> GraphResult<DiGraph> {
    build_causal_evidence_graph_from_rows_and_typed_edges(rows, &[])
}

fn build_causal_evidence_graph_from_rows_and_typed_edges(
    rows: &[CausalEvidenceGraphRow],
    typed_edges: &[TypedMemoryGraphEdge],
) -> GraphResult<DiGraph> {
    let mut graph = DiGraph::new(CompatibilityMode::Strict);
    for row in rows {
        graph.add_node(&row.failure_id);
        graph.add_node(&row.candidate_cause_id);
        graph
            .add_edge_with_attrs(
                &row.failure_id,
                &row.candidate_cause_id,
                causal_evidence_edge_attrs(row),
            )
            .map_err(|error| GraphError::GraphEngine {
                operation: "add causal evidence edge",
                source: error.to_string(),
            })?;
    }
    for edge in typed_edges
        .iter()
        .filter(|edge| edge.relation != "supersedes" && edge.contribution_score > 0.0)
    {
        add_typed_causal_edge(&mut graph, edge, &edge.src_memory_id, &edge.dst_memory_id)?;
        if !edge.directed {
            add_typed_causal_edge(&mut graph, edge, &edge.dst_memory_id, &edge.src_memory_id)?;
        }
    }
    Ok(graph)
}

fn build_revision_dag_from_rows(
    memory_rows: &[RevisionDagMemoryRow],
    derived_from_rows: &[RevisionDagDerivedFromRow],
) -> GraphResult<DiGraph> {
    let mut graph = DiGraph::new(CompatibilityMode::Strict);
    let mut chains: BTreeMap<String, Vec<&RevisionDagMemoryRow>> = BTreeMap::new();
    let mut memory_ids = BTreeSet::new();
    let mut adjacency: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();

    for row in memory_rows {
        graph.add_node(&row.memory_id);
        memory_ids.insert(row.memory_id.clone());
        chains.entry(row.logical_id.clone()).or_default().push(row);
    }

    for chain_rows in chains.values_mut() {
        chain_rows.sort_by(|left, right| {
            left.valid_from
                .cmp(&right.valid_from)
                .then_with(|| left.created_at.cmp(&right.created_at))
                .then_with(|| compare_ulid_payload_or_lexical(&left.memory_id, &right.memory_id))
        });

        for pair in chain_rows.windows(2) {
            let older = pair[0];
            let newer = pair[1];
            add_revision_dag_edge(
                &mut graph,
                &mut adjacency,
                &older.memory_id,
                &newer.memory_id,
                revision_supersedes_edge_attrs(&older.logical_id),
            )?;
        }
    }

    for row in derived_from_rows {
        if memory_ids.contains(&row.src_memory_id) && memory_ids.contains(&row.dst_memory_id) {
            add_revision_dag_edge(
                &mut graph,
                &mut adjacency,
                &row.src_memory_id,
                &row.dst_memory_id,
                revision_derived_from_edge_attrs(&row.link_id),
            )?;
        }
    }

    if revision_dag_has_cycle(&memory_ids, &adjacency) {
        return Err(GraphError::GraphEngine {
            operation: "validate revision DAG acyclic",
            source: "revision DAG contains a directed cycle".to_string(),
        });
    }

    Ok(graph)
}

fn build_rule_provenance_bipartite_from_rows(rows: &[RuleProvenanceRow]) -> GraphResult<Graph> {
    let mut graph = Graph::new(CompatibilityMode::Strict);
    for row in rows {
        graph.add_node_with_attrs(row.rule_id.as_str(), rule_provenance_node_attrs("rule"));
        graph.add_node_with_attrs(row.memory_id.as_str(), rule_provenance_node_attrs("memory"));
        graph
            .add_edge_with_attrs(
                row.rule_id.as_str(),
                row.memory_id.as_str(),
                rule_provenance_edge_attrs(row),
            )
            .map_err(|error| GraphError::GraphEngine {
                operation: "add rule provenance edge",
                source: error.to_string(),
            })?;
    }
    Ok(graph)
}

fn build_contradiction_subgraph_from_rows(
    rows: &[ContradictionSubgraphRow],
) -> GraphResult<DiGraph> {
    let mut graph = DiGraph::new(CompatibilityMode::Strict);
    for row in rows {
        add_contradiction_edge(&mut graph, &row.src_memory_id, &row.dst_memory_id, row)?;
        if !row.directed {
            add_contradiction_edge(&mut graph, &row.dst_memory_id, &row.src_memory_id, row)?;
        }
    }
    Ok(graph)
}

/// Deterministic content hash for a causal-evidence graph projection.
#[must_use]
pub fn causal_evidence_graph_content_hash(graph: &DiGraph) -> String {
    let edges = graph
        .edges_ordered_borrowed()
        .into_iter()
        .map(|(source, target, attrs)| {
            serde_json::json!({
                "source": source,
                "target": target,
                "attrs": attrs
                    .iter()
                    .map(|(key, value)| (key.clone(), cgse_value_to_json(value)))
                    .collect::<BTreeMap<_, _>>(),
            })
        })
        .collect::<Vec<_>>();
    let nodes = graph.nodes_ordered().into_iter().collect::<Vec<_>>();
    let payload = serde_json::json!({
        "schema": "ee.graph.causal_evidence_projection.v1",
        "graphType": GraphSnapshotType::CausalEvidence.as_str(),
        "nodes": nodes,
        "edges": edges,
    });
    let payload_json = serde_json::to_string(&payload)
        .unwrap_or_else(|_| "{\"schema\":\"ee.graph.causal_evidence_projection.v1\"}".to_string());
    graph_snapshot_content_hash(GraphSnapshotType::CausalEvidence, &payload_json)
}

fn causal_evidence_graph_rows(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<Vec<CausalEvidenceGraphRow>> {
    conn.query(
        "SELECT id, failure_id, candidate_cause_id, contribution_score, evidence_uris_json, computed_at, method
         FROM causal_evidence
         WHERE workspace_id = ?1
         ORDER BY failure_id ASC, candidate_cause_id ASC, contribution_score DESC, computed_at ASC, id ASC",
        &[Value::Text(workspace_id.to_string())],
    )
    .map_err(|error| GraphError::storage("query causal evidence graph rows", error))?
    .iter()
    .map(causal_evidence_graph_row_from_row)
    .collect()
}

fn causal_evidence_graph_row_from_row(row: &Row) -> GraphResult<CausalEvidenceGraphRow> {
    let evidence_uris_json = graph_row_text(row, 4, "causal_evidence.evidence_uris_json")?;
    let evidence_count = serde_json::from_str::<Vec<String>>(&evidence_uris_json)
        .map_err(|error| GraphError::json("parse causal evidence URIs", error))?
        .len()
        .try_into()
        .map_err(|_| GraphError::NumericOverflow {
            field: "evidence_count",
            value: usize::MAX.to_string(),
        })?;
    Ok(CausalEvidenceGraphRow {
        edge_id: graph_row_text(row, 0, "causal_evidence.id")?,
        failure_id: graph_row_text(row, 1, "causal_evidence.failure_id")?,
        candidate_cause_id: graph_row_text(row, 2, "causal_evidence.candidate_cause_id")?,
        contribution_score: graph_row_f64(row, 3, "causal_evidence.contribution_score")?
            .clamp(0.0, 1.0),
        evidence_count,
        computed_at: graph_row_text(row, 5, "causal_evidence.computed_at")?,
        method: graph_row_text(row, 6, "causal_evidence.method")?,
    })
}

fn rule_provenance_rows(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<Vec<RuleProvenanceRow>> {
    conn.query(
        "SELECT rsm.rule_id, rsm.memory_id, 'source' AS rule_role
         FROM rule_source_memories rsm
         JOIN procedural_rules rules ON rules.id = rsm.rule_id
         JOIN memories memory ON memory.id = rsm.memory_id
         WHERE rules.workspace_id = ?1
           AND memory.workspace_id = ?1
           AND rules.tombstoned_at IS NULL
           AND memory.tombstoned_at IS NULL
         ORDER BY rsm.rule_id ASC, rsm.memory_id ASC",
        &[Value::Text(workspace_id.to_string())],
    )
    .map_err(|error| GraphError::storage("query rule provenance rows", error))?
    .iter()
    .map(rule_provenance_row_from_row)
    .collect()
}

fn rule_provenance_row_from_row(row: &Row) -> GraphResult<RuleProvenanceRow> {
    Ok(RuleProvenanceRow {
        rule_id: graph_row_text(row, 0, "rule_source_memories.rule_id")?,
        memory_id: graph_row_text(row, 1, "rule_source_memories.memory_id")?,
        role: graph_row_text(row, 2, "rule_source_memories.rule_role")?,
    })
}

fn contradiction_subgraph_rows(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<Vec<ContradictionSubgraphRow>> {
    conn.query(
        "SELECT links.id, links.src_memory_id, links.dst_memory_id, links.relation, links.weight, links.confidence,
                links.directed, links.evidence_count, links.source
         FROM memory_links links
         JOIN memories src ON src.id = links.src_memory_id
         JOIN memories dst ON dst.id = links.dst_memory_id
         WHERE links.relation IN ('contradicts', 'supersedes')
           AND src.workspace_id = ?1
           AND dst.workspace_id = ?1
           AND src.tombstoned_at IS NULL
           AND dst.tombstoned_at IS NULL
         ORDER BY links.relation ASC, links.src_memory_id ASC, links.dst_memory_id ASC, links.id ASC",
        &[Value::Text(workspace_id.to_string())],
    )
    .map_err(|error| GraphError::storage("query contradiction subgraph rows", error))?
    .iter()
    .map(contradiction_subgraph_row_from_row)
    .collect()
}

fn contradiction_subgraph_row_from_row(row: &Row) -> GraphResult<ContradictionSubgraphRow> {
    let directed = match row.get(6) {
        Some(Value::Int(value)) => *value != 0,
        Some(Value::BigInt(value)) => *value != 0,
        Some(value) => {
            return Err(GraphError::GraphEngine {
                operation: "parse contradiction directed flag",
                source: format!("unexpected value {value:?}"),
            });
        }
        None => {
            return Err(GraphError::GraphEngine {
                operation: "parse contradiction directed flag",
                source: "missing memory_links.directed".to_string(),
            });
        }
    };
    let evidence_count = match row.get(7) {
        Some(Value::Int(value)) => u32::try_from(*value),
        Some(Value::BigInt(value)) => u32::try_from(*value),
        Some(value) => {
            return Err(GraphError::GraphEngine {
                operation: "parse contradiction evidence count",
                source: format!("unexpected value {value:?}"),
            });
        }
        None => {
            return Err(GraphError::GraphEngine {
                operation: "parse contradiction evidence count",
                source: "missing memory_links.evidence_count".to_string(),
            });
        }
    }
    .map_err(|_| GraphError::NumericOverflow {
        field: "evidence_count",
        value: u64::from(u32::MAX).saturating_add(1).to_string(),
    })?;

    Ok(ContradictionSubgraphRow {
        link_id: graph_row_text(row, 0, "memory_links.id")?,
        src_memory_id: graph_row_text(row, 1, "memory_links.src_memory_id")?,
        dst_memory_id: graph_row_text(row, 2, "memory_links.dst_memory_id")?,
        relation: graph_row_text(row, 3, "memory_links.relation")?,
        weight: graph_row_f64(row, 4, "memory_links.weight")?.clamp(0.0, 1.0),
        confidence: graph_row_f64(row, 5, "memory_links.confidence")?.clamp(0.0, 1.0),
        directed,
        evidence_count,
        source: graph_row_text(row, 8, "memory_links.source")?,
        typed_field: None,
        typed_value_hash: None,
        contribution_score: None,
    })
}

fn typed_contradiction_subgraph_rows(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<Vec<ContradictionSubgraphRow>> {
    let workspace_ids = BTreeSet::from([workspace_id.to_owned()]);
    typed_memory_graph_edges(conn, Some(&workspace_ids)).map(|edges| {
        edges
            .into_iter()
            .map(|edge| ContradictionSubgraphRow {
                link_id: edge.edge_id,
                src_memory_id: edge.src_memory_id,
                dst_memory_id: edge.dst_memory_id,
                relation: edge.relation,
                weight: edge.weight,
                confidence: edge.confidence,
                directed: edge.directed,
                evidence_count: edge.evidence_count,
                source: "typed_fields".to_owned(),
                typed_field: Some(edge.typed_field),
                typed_value_hash: Some(edge.typed_value_hash),
                contribution_score: Some(edge.contribution_score),
            })
            .collect()
    })
}

fn revision_dag_memory_rows(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<Vec<RevisionDagMemoryRow>> {
    conn.query(
        "SELECT id, COALESCE(logical_id, id) AS logical_id, COALESCE(valid_from, created_at) AS valid_from, created_at
         FROM memories
         WHERE workspace_id = ?1 AND tombstoned_at IS NULL
         ORDER BY logical_id ASC, id ASC",
        &[Value::Text(workspace_id.to_string())],
    )
    .map_err(|error| GraphError::storage("query revision DAG memory rows", error))?
    .iter()
    .map(revision_dag_memory_row_from_row)
    .collect()
}

fn revision_dag_memory_row_from_row(row: &Row) -> GraphResult<RevisionDagMemoryRow> {
    let memory_id = graph_row_text(row, 0, "memories.id")?;
    let parse_timestamp = |index, column| -> GraphResult<DateTime<Utc>> {
        let value = graph_row_text(row, index, column)?;
        DateTime::parse_from_rfc3339(&value)
            .map(|instant| instant.with_timezone(&Utc))
            .map_err(|error| {
                GraphError::storage(
                    "parse revision DAG memory timestamp",
                    DbError::MalformedRow {
                        operation: DbOperation::Query,
                        message: format!("memory {memory_id} {column} must be RFC 3339: {error}"),
                    },
                )
            })
    };
    // Parse once before sorting: text order differs across offsets and between
    // whole/fractional seconds, and integer-second keys would discard precision.
    let valid_from = parse_timestamp(2, "memories.valid_from")?;
    let created_at = parse_timestamp(3, "memories.created_at")?;
    Ok(RevisionDagMemoryRow {
        memory_id,
        logical_id: graph_row_text(row, 1, "memories.logical_id")?,
        valid_from,
        created_at,
    })
}

fn revision_dag_derived_from_rows(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<Vec<RevisionDagDerivedFromRow>> {
    conn.query(
        "SELECT links.id, links.src_memory_id, links.dst_memory_id
         FROM memory_links links
         JOIN memories src ON src.id = links.src_memory_id
         JOIN memories dst ON dst.id = links.dst_memory_id
         WHERE links.relation = 'derived_from'
           AND src.workspace_id = ?1
           AND dst.workspace_id = ?1
           AND src.tombstoned_at IS NULL
           AND dst.tombstoned_at IS NULL
         ORDER BY links.src_memory_id ASC, links.dst_memory_id ASC, links.id ASC",
        &[Value::Text(workspace_id.to_string())],
    )
    .map_err(|error| GraphError::storage("query revision DAG derived_from rows", error))?
    .iter()
    .map(revision_dag_derived_from_row_from_row)
    .collect()
}

fn revision_dag_derived_from_row_from_row(row: &Row) -> GraphResult<RevisionDagDerivedFromRow> {
    Ok(RevisionDagDerivedFromRow {
        link_id: graph_row_text(row, 0, "memory_links.id")?,
        src_memory_id: graph_row_text(row, 1, "memory_links.src_memory_id")?,
        dst_memory_id: graph_row_text(row, 2, "memory_links.dst_memory_id")?,
    })
}

fn causal_evidence_edge_attrs(row: &CausalEvidenceGraphRow) -> AttrMap {
    let mut attrs = AttrMap::new();
    attrs.insert(
        "contribution_score".to_string(),
        CgseValue::Float(row.contribution_score),
    );
    attrs.insert("method".to_string(), CgseValue::String(row.method.clone()));
    attrs.insert(
        "evidence_count".to_string(),
        CgseValue::Int(i64::from(row.evidence_count)),
    );
    attrs.insert(
        "edge_id".to_string(),
        CgseValue::String(row.edge_id.clone()),
    );
    attrs.insert(
        "computed_at".to_string(),
        CgseValue::String(row.computed_at.clone()),
    );
    attrs
}

fn typed_causal_edge_attrs(edge: &TypedMemoryGraphEdge) -> AttrMap {
    let mut attrs = AttrMap::new();
    attrs.insert(
        "contribution_score".to_string(),
        CgseValue::Float(edge.contribution_score),
    );
    attrs.insert(
        "method".to_string(),
        CgseValue::String(edge.relation.clone()),
    );
    attrs.insert(
        "evidence_count".to_string(),
        CgseValue::Int(i64::from(edge.evidence_count)),
    );
    attrs.insert(
        "edge_id".to_string(),
        CgseValue::String(edge.edge_id.clone()),
    );
    attrs.insert(
        "source".to_string(),
        CgseValue::String("typed_fields".to_owned()),
    );
    attrs.insert(
        "relation".to_string(),
        CgseValue::String(edge.relation.clone()),
    );
    attrs.insert(
        "typed_field".to_string(),
        CgseValue::String(edge.typed_field.clone()),
    );
    attrs.insert(
        "typed_value_hash".to_string(),
        CgseValue::String(edge.typed_value_hash.clone()),
    );
    attrs
}

fn add_typed_causal_edge(
    graph: &mut DiGraph,
    edge: &TypedMemoryGraphEdge,
    src_memory_id: &str,
    dst_memory_id: &str,
) -> GraphResult<()> {
    if graph.has_edge(src_memory_id, dst_memory_id) {
        return Ok(());
    }
    graph.add_node(src_memory_id);
    graph.add_node(dst_memory_id);
    graph
        .add_edge_with_attrs(src_memory_id, dst_memory_id, typed_causal_edge_attrs(edge))
        .map_err(|error| GraphError::GraphEngine {
            operation: "add typed causal edge",
            source: error.to_string(),
        })
}

fn revision_supersedes_edge_attrs(logical_id: &str) -> AttrMap {
    let mut attrs = AttrMap::new();
    attrs.insert(
        "transition_kind".to_string(),
        CgseValue::String("supersedes".to_string()),
    );
    attrs.insert(
        "logical_id".to_string(),
        CgseValue::String(logical_id.to_string()),
    );
    attrs
}

fn revision_derived_from_edge_attrs(link_id: &str) -> AttrMap {
    let mut attrs = AttrMap::new();
    attrs.insert(
        "transition_kind".to_string(),
        CgseValue::String("derived_from".to_string()),
    );
    attrs.insert(
        "link_id".to_string(),
        CgseValue::String(link_id.to_string()),
    );
    attrs
}

fn rule_provenance_node_attrs(partition: &str) -> AttrMap {
    let mut attrs = AttrMap::new();
    attrs.insert(
        "bipartite_partition".to_string(),
        CgseValue::String(partition.to_string()),
    );
    attrs
}

fn rule_provenance_edge_attrs(row: &RuleProvenanceRow) -> AttrMap {
    let mut attrs = AttrMap::new();
    attrs.insert("rule_role".to_string(), CgseValue::String(row.role.clone()));
    attrs
}

fn contradiction_edge_attrs(row: &ContradictionSubgraphRow) -> AttrMap {
    let mut attrs = AttrMap::new();
    attrs.insert(
        "relation".to_string(),
        CgseValue::String(row.relation.clone()),
    );
    attrs.insert(
        "link_id".to_string(),
        CgseValue::String(row.link_id.clone()),
    );
    attrs.insert("weight".to_string(), CgseValue::Float(row.weight));
    attrs.insert("confidence".to_string(), CgseValue::Float(row.confidence));
    attrs.insert("directed".to_string(), CgseValue::Bool(row.directed));
    attrs.insert(
        "evidence_count".to_string(),
        CgseValue::Int(i64::from(row.evidence_count)),
    );
    attrs.insert("source".to_string(), CgseValue::String(row.source.clone()));
    if let Some(field) = &row.typed_field {
        attrs.insert("typed_field".to_string(), CgseValue::String(field.clone()));
    }
    if let Some(value_hash) = &row.typed_value_hash {
        attrs.insert(
            "typed_value_hash".to_string(),
            CgseValue::String(value_hash.clone()),
        );
    }
    if let Some(score) = row.contribution_score {
        attrs.insert("contribution_score".to_string(), CgseValue::Float(score));
    }
    attrs
}

fn add_contradiction_edge(
    graph: &mut DiGraph,
    src_memory_id: &str,
    dst_memory_id: &str,
    row: &ContradictionSubgraphRow,
) -> GraphResult<()> {
    graph
        .add_edge_with_attrs(src_memory_id, dst_memory_id, contradiction_edge_attrs(row))
        .map_err(|error| GraphError::GraphEngine {
            operation: "add contradiction edge",
            source: error.to_string(),
        })
}

fn add_revision_dag_edge(
    graph: &mut DiGraph,
    adjacency: &mut BTreeMap<String, BTreeSet<String>>,
    src_memory_id: &str,
    dst_memory_id: &str,
    attrs: AttrMap,
) -> GraphResult<()> {
    graph
        .add_edge_with_attrs(src_memory_id, dst_memory_id, attrs)
        .map_err(|error| GraphError::GraphEngine {
            operation: "add revision DAG edge",
            source: error.to_string(),
        })?;
    adjacency
        .entry(src_memory_id.to_string())
        .or_default()
        .insert(dst_memory_id.to_string());
    Ok(())
}

fn revision_dag_has_cycle(
    memory_ids: &BTreeSet<String>,
    adjacency: &BTreeMap<String, BTreeSet<String>>,
) -> bool {
    fn visit(
        node: &str,
        adjacency: &BTreeMap<String, BTreeSet<String>>,
        visiting: &mut BTreeSet<String>,
        visited: &mut BTreeSet<String>,
    ) -> bool {
        if visited.contains(node) {
            return false;
        }
        if !visiting.insert(node.to_string()) {
            return true;
        }
        if let Some(successors) = adjacency.get(node) {
            for successor in successors {
                if visit(successor, adjacency, visiting, visited) {
                    return true;
                }
            }
        }
        visiting.remove(node);
        visited.insert(node.to_string());
        false
    }

    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    memory_ids
        .iter()
        .any(|memory_id| visit(memory_id, adjacency, &mut visiting, &mut visited))
}

fn build_memory_graph_from_links(
    links: &[StoredMemoryLink],
    snapshot_version: u64,
) -> GraphResult<MemoryGraphProjection> {
    build_memory_graph_from_links_and_typed_edges(links, &[], snapshot_version)
}

pub(crate) fn build_memory_graph_from_links_and_typed_edges(
    links: &[StoredMemoryLink],
    typed_edges: &[TypedMemoryGraphEdge],
    snapshot_version: u64,
) -> GraphResult<MemoryGraphProjection> {
    use std::time::Instant;

    let start = Instant::now();

    let mut graph = DiGraph::new(CompatibilityMode::Strict);
    for link in links {
        let attrs = graph_projection_edge_attrs(link);

        graph.add_node(&link.src_memory_id);
        graph.add_node(&link.dst_memory_id);

        if link.directed {
            add_projection_edge(&mut graph, &link.src_memory_id, &link.dst_memory_id, attrs)?;
        } else {
            let attrs_rev = attrs.clone();
            add_projection_edge(&mut graph, &link.src_memory_id, &link.dst_memory_id, attrs)?;
            add_projection_edge(
                &mut graph,
                &link.dst_memory_id,
                &link.src_memory_id,
                attrs_rev,
            )?;
        }
    }
    for edge in typed_edges {
        add_typed_projection_edge(&mut graph, edge, &edge.src_memory_id, &edge.dst_memory_id)?;
        if !edge.directed {
            add_typed_projection_edge(&mut graph, edge, &edge.dst_memory_id, &edge.src_memory_id)?;
        }
    }

    let build_ms = start.elapsed().as_secs_f64() * 1000.0;
    let node_count = graph.node_count();
    let edge_count = graph.edge_count();

    Ok(MemoryGraphProjection {
        graph,
        node_count,
        edge_count,
        build_ms,
        snapshot_version,
    })
}

fn graph_projection_edge_attrs(link: &StoredMemoryLink) -> AttrMap {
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
    attrs.insert("source".to_string(), CgseValue::String(link.source.clone()));
    attrs.insert(
        "evidence_count".to_string(),
        CgseValue::Int(i64::from(link.evidence_count)),
    );
    if let Some(ref reinforced) = link.last_reinforced_at {
        attrs.insert(
            "last_reinforced_at".to_string(),
            CgseValue::String(reinforced.clone()),
        );
    }

    let origin = graph_projection_edge_origin(link.metadata_json.as_deref());
    attrs.insert(
        "graph_origin".to_string(),
        CgseValue::String(origin.origin_kind.clone()),
    );
    if let Some(value) = origin.origin_node {
        attrs.insert("origin_node".to_string(), CgseValue::String(value));
    }
    if let Some(value) = origin.origin_workspace_id {
        attrs.insert("origin_workspace_id".to_string(), CgseValue::String(value));
    }
    if let Some(value) = origin.producer_peer_id {
        attrs.insert("producer_peer_id".to_string(), CgseValue::String(value));
    }
    if let Some(value) = origin.cached_material_id {
        attrs.insert("cached_material_id".to_string(), CgseValue::String(value));
    }
    if let Some(value) = origin.material_lane {
        attrs.insert("material_lane".to_string(), CgseValue::String(value));
    }
    if let Some(value) = origin.trust_lane {
        attrs.insert("trust_lane".to_string(), CgseValue::String(value));
    }
    if let Some(value) = origin.redaction_posture {
        attrs.insert("redaction_posture".to_string(), CgseValue::String(value));
    }
    if let Some(value) = origin.provenance {
        attrs.insert("provenance".to_string(), CgseValue::String(value));
    }
    attrs.insert(
        "remote_graph_stale".to_string(),
        CgseValue::Bool(origin.remote_graph_stale),
    );

    attrs
}

/// Canonical attribute shape for a typed-field edge. Shared with the CLI's
/// algorithm surfaces (bd-3tofq) so a typed edge carries the same
/// `source = "typed_fields"` marking wherever it is projected.
pub(crate) fn typed_projection_edge_attrs(edge: &TypedMemoryGraphEdge) -> AttrMap {
    let mut attrs = AttrMap::new();
    attrs.insert("weight".to_string(), CgseValue::Float(edge.weight));
    attrs.insert("confidence".to_string(), CgseValue::Float(edge.confidence));
    attrs.insert(
        "relation".to_string(),
        CgseValue::String(edge.relation.clone()),
    );
    attrs.insert(
        "source".to_string(),
        CgseValue::String("typed_fields".to_owned()),
    );
    attrs.insert(
        "evidence_count".to_string(),
        CgseValue::Int(i64::from(edge.evidence_count)),
    );
    attrs.insert("directed".to_string(), CgseValue::Bool(edge.directed));
    attrs.insert(
        "graph_origin".to_string(),
        CgseValue::String("typed_fields".to_owned()),
    );
    attrs.insert(
        "typed_field".to_string(),
        CgseValue::String(edge.typed_field.clone()),
    );
    attrs.insert(
        "typed_value_hash".to_string(),
        CgseValue::String(edge.typed_value_hash.clone()),
    );
    attrs.insert(
        "edge_id".to_string(),
        CgseValue::String(edge.edge_id.clone()),
    );
    attrs.insert(
        "contribution_score".to_string(),
        CgseValue::Float(edge.contribution_score),
    );
    attrs
}

fn add_typed_projection_edge(
    graph: &mut DiGraph,
    edge: &TypedMemoryGraphEdge,
    src_memory_id: &str,
    dst_memory_id: &str,
) -> GraphResult<()> {
    if graph.has_edge(src_memory_id, dst_memory_id) {
        return Ok(());
    }
    graph.add_node(src_memory_id);
    graph.add_node(dst_memory_id);
    graph
        .add_edge_with_attrs(
            src_memory_id,
            dst_memory_id,
            typed_projection_edge_attrs(edge),
        )
        .map_err(|error| GraphError::GraphEngine {
            operation: "add typed projection edge",
            source: error.to_string(),
        })
}

/// Load the typed-field-derived edges for a workspace scope.
///
/// `pub(crate)` for the CLI's algorithm surfaces (bd-3tofq). Note that the
/// underlying row query filters `tombstoned_at IS NULL` unconditionally, so
/// these edges never carry a tombstoned memory even when a caller opted into
/// tombstoned LINKS.
pub(crate) fn typed_memory_graph_edges(
    conn: &DbConnection,
    workspace_filter: Option<&BTreeSet<String>>,
) -> GraphResult<Vec<TypedMemoryGraphEdge>> {
    if workspace_filter.is_some_and(BTreeSet::is_empty) {
        return Ok(Vec::new());
    }

    let snapshot = GraphReadSnapshot::begin_or_borrow(conn)?;
    let mut active_memory_workspaces = active_memory_workspace_ids(conn, workspace_filter)?;
    let held = pending_review_graph_memories_by_owner(conn, &active_memory_workspaces)?;
    active_memory_workspaces.retain(|id, _| !held.contains(id));
    let rows = typed_memory_graph_rows(conn, workspace_filter, &active_memory_workspaces)?;
    let edges = build_typed_memory_graph_edges(&rows, &active_memory_workspaces);
    snapshot.finish()?;
    Ok(edges)
}

fn active_memory_workspace_ids(
    conn: &DbConnection,
    workspace_filter: Option<&BTreeSet<String>>,
) -> GraphResult<BTreeMap<String, String>> {
    let mut sql = String::from(
        "SELECT id, workspace_id
         FROM memories
         WHERE tombstoned_at IS NULL",
    );
    let mut params = Vec::new();
    append_workspace_filter(&mut sql, &mut params, workspace_filter);
    sql.push_str(" ORDER BY workspace_id ASC, id ASC");

    conn.query(&sql, &params)
        .map_err(|error| GraphError::storage("query active memory workspace ids", error))?
        .iter()
        .map(|row| {
            Ok((
                graph_row_text(row, 0, "memories.id")?,
                graph_row_text(row, 1, "memories.workspace_id")?,
            ))
        })
        .collect()
}

fn workspace_ids_for_memory_ids(
    conn: &DbConnection,
    memory_ids: &BTreeSet<String>,
) -> GraphResult<BTreeSet<String>> {
    if memory_ids.is_empty() {
        return Ok(BTreeSet::new());
    }

    let mut sql = String::from(
        "SELECT DISTINCT workspace_id
         FROM memories
         WHERE tombstoned_at IS NULL",
    );
    let mut params = Vec::new();
    append_text_set_filter(&mut sql, &mut params, "id", memory_ids);
    sql.push_str(" ORDER BY workspace_id ASC");

    conn.query(&sql, &params)
        .map_err(|error| GraphError::storage("query workspace ids for memory ids", error))?
        .iter()
        .map(|row| graph_row_text(row, 0, "memories.workspace_id"))
        .collect()
}

fn typed_memory_graph_rows(
    conn: &DbConnection,
    workspace_filter: Option<&BTreeSet<String>>,
    admitted_memory_workspaces: &BTreeMap<String, String>,
) -> GraphResult<Vec<TypedMemoryGraphRow>> {
    let mut sql = String::from(
        "SELECT id, workspace_id, kind, typed_fields_json
         FROM memories
         WHERE tombstoned_at IS NULL
           AND typed_fields_json IS NOT NULL",
    );
    let mut params = Vec::new();
    append_workspace_filter(&mut sql, &mut params, workspace_filter);
    sql.push_str(" ORDER BY workspace_id ASC, kind ASC, id ASC");

    let rows = conn
        .query(&sql, &params)
        .map_err(|error| GraphError::storage("query typed memory graph rows", error))?;

    let mut admitted = Vec::new();
    for row in &rows {
        let id = graph_row_text(row, 0, "memories.id")?;
        if admitted_memory_workspaces.contains_key(&id) {
            admitted.push(typed_memory_graph_row_from_row(row)?);
        }
    }
    Ok(admitted)
}

fn append_workspace_filter(
    sql: &mut String,
    params: &mut Vec<Value>,
    workspace_filter: Option<&BTreeSet<String>>,
) {
    let Some(workspaces) = workspace_filter else {
        return;
    };
    if workspaces.is_empty() {
        sql.push_str(" AND 1 = 0");
        return;
    }

    append_text_set_filter(sql, params, "workspace_id", workspaces);
}

fn append_text_set_filter(
    sql: &mut String,
    params: &mut Vec<Value>,
    column: &'static str,
    values: &BTreeSet<String>,
) {
    sql.push_str(" AND ");
    sql.push_str(column);
    sql.push_str(" IN (");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            sql.push_str(", ");
        }
        sql.push('?');
        sql.push_str(&(params.len() + 1).to_string());
        params.push(Value::Text(value.clone()));
    }
    sql.push(')');
}

fn typed_memory_graph_row_from_row(row: &Row) -> GraphResult<TypedMemoryGraphRow> {
    Ok(TypedMemoryGraphRow {
        memory_id: graph_row_text(row, 0, "memories.id")?,
        workspace_id: graph_row_text(row, 1, "memories.workspace_id")?,
        kind: graph_row_text(row, 2, "memories.kind")?,
        fields: typed_memory_fields_from_json(&graph_row_text(
            row,
            3,
            "memories.typed_fields_json",
        )?)?,
    })
}

fn typed_memory_fields_from_json(raw_json: &str) -> GraphResult<BTreeMap<String, String>> {
    let parsed = serde_json::from_str::<serde_json::Value>(raw_json)
        .map_err(|error| GraphError::json("parse typed memory fields", error))?;
    let fields = parsed.get("fields").unwrap_or(&parsed);
    let Some(object) = fields.as_object() else {
        return Ok(BTreeMap::new());
    };
    Ok(object
        .iter()
        .filter_map(|(field, value)| {
            value
                .as_str()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(|value| (field.clone(), value.to_owned()))
        })
        .collect())
}

fn build_typed_memory_graph_edges(
    rows: &[TypedMemoryGraphRow],
    active_memory_workspaces: &BTreeMap<String, String>,
) -> Vec<TypedMemoryGraphEdge> {
    let mut edges = BTreeMap::<String, TypedMemoryGraphEdge>::new();

    for row in rows.iter().filter(|row| row.kind == "decision") {
        let Some(target_id) = row.fields.get("supersedes") else {
            continue;
        };
        if row.memory_id == *target_id || target_id.parse::<MemoryId>().is_err() {
            continue;
        }
        if active_memory_workspaces.get(target_id) != Some(&row.workspace_id) {
            continue;
        }
        insert_typed_memory_graph_edge(
            &mut edges,
            row,
            target_id,
            "supersedes",
            "supersedes",
            target_id,
            true,
            0.80,
            0.85,
            0.0,
        );
    }

    insert_grouped_failure_typed_edges(
        &mut edges,
        rows,
        "family",
        "failure_family",
        0.55,
        0.75,
        0.25,
    );
    insert_grouped_failure_typed_edges(
        &mut edges,
        rows,
        "reverted_at_sha",
        "failure_reverted_at_sha",
        0.65,
        0.80,
        0.35,
    );

    edges.into_values().collect()
}

fn insert_grouped_failure_typed_edges(
    edges: &mut BTreeMap<String, TypedMemoryGraphEdge>,
    rows: &[TypedMemoryGraphRow],
    field: &'static str,
    relation: &'static str,
    weight: f64,
    confidence: f64,
    contribution_score: f64,
) {
    let mut groups = BTreeMap::<(String, String), Vec<&TypedMemoryGraphRow>>::new();
    for row in rows.iter().filter(|row| row.kind == "failure") {
        let Some(value) = row.fields.get(field) else {
            continue;
        };
        let key = normalize_typed_memory_edge_value(value);
        if key.is_empty() {
            continue;
        }
        groups
            .entry((row.workspace_id.clone(), key))
            .or_default()
            .push(row);
    }

    for mut group_rows in groups.into_values() {
        group_rows.sort_by(|left, right| {
            compare_ulid_payload_or_lexical(&left.memory_id, &right.memory_id)
        });
        for index in 0..group_rows.len() {
            for peer in group_rows.iter().skip(index + 1) {
                insert_typed_memory_graph_edge(
                    edges,
                    group_rows[index],
                    &peer.memory_id,
                    relation,
                    field,
                    group_rows[index]
                        .fields
                        .get(field)
                        .map_or("", String::as_str),
                    false,
                    weight,
                    confidence,
                    contribution_score,
                );
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_typed_memory_graph_edge(
    edges: &mut BTreeMap<String, TypedMemoryGraphEdge>,
    src: &TypedMemoryGraphRow,
    dst_memory_id: &str,
    relation: &str,
    typed_field: &str,
    typed_value: &str,
    directed: bool,
    weight: f64,
    confidence: f64,
    contribution_score: f64,
) {
    if src.memory_id == dst_memory_id {
        return;
    }
    let typed_value_hash = typed_memory_edge_value_hash(typed_value);
    let edge_id = format!(
        "typed_edge:{}:{}:{}:{}",
        relation,
        src.memory_id,
        dst_memory_id,
        typed_value_hash
            .strip_prefix("blake3:")
            .unwrap_or(&typed_value_hash)
    );
    edges
        .entry(edge_id.clone())
        .or_insert(TypedMemoryGraphEdge {
            edge_id,
            src_memory_id: src.memory_id.clone(),
            dst_memory_id: dst_memory_id.to_owned(),
            relation: relation.to_owned(),
            typed_field: typed_field.to_owned(),
            typed_value_hash,
            weight,
            confidence,
            directed,
            evidence_count: 1,
            contribution_score,
        });
}

fn normalize_typed_memory_edge_value(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn typed_memory_edge_value_hash(value: &str) -> String {
    let normalized = normalize_typed_memory_edge_value(value);
    let hash = blake3::hash(normalized.as_bytes());
    let hex = hash.to_hex();
    format!("blake3:{}", &hex[..16])
}

fn graph_row_text(row: &Row, index: usize, column: &'static str) -> GraphResult<String> {
    row.get(index)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| GraphError::InvalidSnapshotMetrics {
            reason: format!("{column} column at index {index} is not text"),
        })
}

fn graph_row_f64(row: &Row, index: usize, column: &'static str) -> GraphResult<f64> {
    row.get(index)
        .and_then(Value::as_f64)
        .ok_or_else(|| GraphError::InvalidSnapshotMetrics {
            reason: format!("{column} column at index {index} is not numeric"),
        })
}

fn cgse_value_to_json(value: &CgseValue) -> serde_json::Value {
    match value {
        CgseValue::Bool(value) => serde_json::Value::Bool(*value),
        CgseValue::Int(value) => serde_json::Value::Number((*value).into()),
        CgseValue::Float(value) => serde_json::Number::from_f64(*value)
            .map_or(serde_json::Value::Null, serde_json::Value::Number),
        CgseValue::String(value) => serde_json::Value::String(value.clone()),
        // fnx 0.4's AttrMap iterates in insertion order, and serde_json keeps
        // insertion order here (preserve_order). Sort so content hashes keep
        // the key order the old BTreeMap gave them.
        CgseValue::Map(value) => serde_json::Value::Object(
            value
                .iter()
                .map(|(key, value)| (key.clone(), cgse_value_to_json(value)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
    }
}

pub(crate) fn graph_projection_links(
    conn: &DbConnection,
    options: &ProjectionOptions,
) -> GraphResult<Vec<StoredMemoryLink>> {
    graph_projection_links_in_scope(conn, None, options)
}

fn graph_projection_links_in_scope(
    conn: &DbConnection,
    workspace_id: Option<&str>,
    options: &ProjectionOptions,
) -> GraphResult<Vec<StoredMemoryLink>> {
    let snapshot = GraphReadSnapshot::begin_or_borrow(conn)?;
    let links = conn
        .list_projection_memory_links(workspace_id, options.link_limit)
        .map_err(|error| GraphError::storage("query memory links", error))?;
    let links = links
        .into_iter()
        .filter(|link| {
            graph_link_matches_options(link, options)
                && memory_link_mesh_metadata_visible(link.metadata_json.as_deref())
        })
        .collect();
    let links = filter_pending_review_links(conn, links)?;
    snapshot.finish()?;
    Ok(links)
}

/// A stored edge cannot authorize influence from a memory held for review.
/// Apply current source authority before graph construction and cache identity,
/// including when the edge predates the hold. The caller owns the read view.
fn filter_pending_review_links(
    conn: &DbConnection,
    links: Vec<StoredMemoryLink>,
) -> GraphResult<Vec<StoredMemoryLink>> {
    let candidates = links
        .iter()
        .flat_map(|link| [link.src_memory_id.as_str(), link.dst_memory_id.as_str()])
        .collect::<BTreeSet<_>>();
    let held = pending_review_graph_memory_ids(conn, &candidates)?;
    Ok(links
        .into_iter()
        .filter(|link| !held.contains(&link.src_memory_id) && !held.contains(&link.dst_memory_id))
        .collect())
}

fn pending_review_graph_memory_ids(
    conn: &DbConnection,
    candidates: &BTreeSet<&str>,
) -> GraphResult<BTreeSet<String>> {
    let mut owners = BTreeMap::new();
    let ids = candidates.iter().copied().collect::<Vec<_>>();
    // Endpoint ownership, not an edge's label or a foreign quarantine row,
    // selects review authority. Read only IDs in bounded parameter batches.
    for page in ids.chunks(256) {
        let slots = (1..=page.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let params = page
            .iter()
            .map(|id| Value::Text((*id).to_owned()))
            .collect::<Vec<_>>();
        let rows = conn
            .query(
                &format!(
                    "SELECT id, workspace_id FROM memories WHERE id IN ({slots}) ORDER BY workspace_id ASC, id ASC"
                ),
                &params,
            )
            .map_err(|error| GraphError::storage("query graph endpoint ownership", error))?;
        for row in rows {
            let id = graph_row_text(&row, 0, "memories.id")?;
            let workspace = graph_row_text(&row, 1, "memories.workspace_id")?;
            owners.insert(id, workspace);
        }
    }
    pending_review_graph_memories_by_owner(conn, &owners)
}

fn pending_review_graph_memories_by_owner(
    conn: &DbConnection,
    owners: &BTreeMap<String, String>,
) -> GraphResult<BTreeSet<String>> {
    let mut by_workspace = BTreeMap::<&str, Vec<&str>>::new();
    for (id, workspace) in owners {
        by_workspace.entry(workspace).or_default().push(id);
    }
    let mut held = BTreeSet::new();
    for (workspace, ids) in by_workspace {
        held.extend(
            conn.pending_memory_review_ids(workspace, &ids)
                .map_err(|error| {
                    GraphError::storage("verify graph memory review authority", error)
                })?,
        );
    }
    Ok(held)
}

fn graph_link_matches_options(link: &StoredMemoryLink, options: &ProjectionOptions) -> bool {
    options
        .min_weight
        .is_none_or(|min_weight| link.weight >= min_weight)
        && options
            .min_confidence
            .is_none_or(|min_confidence| link.confidence >= min_confidence)
}

pub(crate) fn memory_link_mesh_metadata_visible(metadata_json: Option<&str>) -> bool {
    let Some(metadata_json) = metadata_json else {
        return true;
    };
    let Ok(metadata) = serde_json::from_str::<serde_json::Value>(metadata_json) else {
        return false;
    };
    if !graph_link_metadata_contains_mesh_marker(&metadata) {
        return true;
    }
    let workspace_scope_decision_allows = graph_link_mesh_string(
        &metadata,
        &["workspaceScopeDecision", "workspace_scope_decision"],
    ) == Some("allow");
    if !workspace_scope_decision_allows {
        return false;
    }
    if graph_link_metadata_has_policy_decision(&metadata)
        && graph_link_mesh_policy_decision_kind(&metadata) != Some("allow")
    {
        return false;
    }

    graph_link_mesh_string(&metadata, &["cachedMaterialId", "cached_material_id"]).is_some()
        && graph_link_mesh_string(&metadata, &["originWorkspaceId", "origin_workspace_id"])
            .is_some()
        && graph_link_mesh_string(&metadata, &["producerPeerId", "producer_peer_id"]).is_some()
        && graph_link_mesh_string(&metadata, &["materialLane", "material_lane"])
            .is_some_and(graph_link_mesh_lane_is_known)
        && graph_link_mesh_string(&metadata, &["trustLane", "trust_lane"]).is_some()
        && graph_link_mesh_string(&metadata, &["redactionPosture", "redaction_posture"]).is_some()
}

fn graph_projection_edge_origin(metadata_json: Option<&str>) -> GraphProjectionEdgeOrigin {
    let Some(metadata_json) = metadata_json else {
        return GraphProjectionEdgeOrigin::local();
    };
    let Ok(metadata) = serde_json::from_str::<serde_json::Value>(metadata_json) else {
        return GraphProjectionEdgeOrigin::local();
    };
    if !graph_link_metadata_contains_mesh_marker(&metadata) {
        return GraphProjectionEdgeOrigin::local();
    }

    let origin_workspace_id =
        graph_link_mesh_string(&metadata, &["originWorkspaceId", "origin_workspace_id"])
            .map(str::to_owned);
    let producer_peer_id =
        graph_link_mesh_string(&metadata, &["producerPeerId", "producer_peer_id"])
            .map(str::to_owned);
    let cached_material_id =
        graph_link_mesh_string(&metadata, &["cachedMaterialId", "cached_material_id"])
            .map(str::to_owned);
    let material_lane =
        graph_link_mesh_string(&metadata, &["materialLane", "material_lane"]).map(str::to_owned);
    let trust_lane =
        graph_link_mesh_string(&metadata, &["trustLane", "trust_lane"]).map(str::to_owned);
    let redaction_posture =
        graph_link_mesh_string(&metadata, &["redactionPosture", "redaction_posture"])
            .map(str::to_owned);
    let origin_node = graph_link_mesh_string(&metadata, &["originNode", "origin_node"])
        .map(str::to_owned)
        .or_else(|| producer_peer_id.clone());
    let provenance = match (producer_peer_id.as_deref(), cached_material_id.as_deref()) {
        (Some(peer), Some(material)) => Some(format!("mesh://{peer}/{material}")),
        _ => cached_material_id
            .as_deref()
            .map(|material| format!("mesh-cache://{material}")),
    };

    GraphProjectionEdgeOrigin {
        origin_kind: "remote_cached".to_owned(),
        origin_node,
        origin_workspace_id,
        producer_peer_id,
        cached_material_id,
        material_lane,
        trust_lane,
        redaction_posture,
        provenance,
        remote_graph_stale: graph_link_mesh_remote_graph_stale(&metadata),
    }
}

fn graph_link_metadata_contains_mesh_marker(metadata: &serde_json::Value) -> bool {
    [
        "mesh",
        "workspaceScopeDecision",
        "workspace_scope_decision",
        "cachedMaterialId",
        "cached_material_id",
        "originWorkspaceId",
        "origin_workspace_id",
        "producerPeerId",
        "producer_peer_id",
        "policyDecision",
        "policy_decision",
        "policyDecisionJson",
        "policy_decision_json",
        "policyFailureSurface",
        "policy_failure_surface",
    ]
    .iter()
    .any(|key| metadata.get(key).is_some())
}

fn graph_link_metadata_has_policy_decision(metadata: &serde_json::Value) -> bool {
    graph_link_mesh_policy_decision(metadata).is_some()
        || graph_link_mesh_string(metadata, &["policyDecisionJson", "policy_decision_json"])
            .is_some()
}

fn graph_link_mesh_policy_decision_kind(metadata: &serde_json::Value) -> Option<&str> {
    let policy_decision = graph_link_mesh_policy_decision(metadata)?;
    if graph_link_json_string(policy_decision, "schema")? != "ee.mesh.policy_decision.v1" {
        return None;
    }
    if graph_link_json_string(policy_decision, "direction")? != "inbound" {
        return None;
    }
    graph_link_json_string(policy_decision, "action")
}

fn graph_link_mesh_policy_decision(metadata: &serde_json::Value) -> Option<&serde_json::Value> {
    metadata
        .get("policyDecision")
        .or_else(|| metadata.get("policy_decision"))
        .or_else(|| {
            metadata.get("mesh").and_then(|mesh| {
                mesh.get("policyDecision")
                    .or_else(|| mesh.get("policy_decision"))
            })
        })
}

fn graph_link_mesh_string<'a>(metadata: &'a serde_json::Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|key| graph_link_json_string(metadata, key))
        .or_else(|| {
            metadata.get("mesh").and_then(|mesh| {
                keys.iter()
                    .find_map(|key| graph_link_json_string(mesh, key))
            })
        })
}

fn graph_link_json_string<'a>(metadata: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    metadata
        .get(key)
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
}

fn graph_link_mesh_lane_is_known(lane: &str) -> bool {
    matches!(
        lane,
        "metadata" | "body" | "embedding" | "graphSignal" | "curationSignal"
    )
}

fn graph_link_mesh_remote_graph_stale(metadata: &serde_json::Value) -> bool {
    graph_link_mesh_bool(
        metadata,
        &[
            "remoteGraphStale",
            "remote_graph_stale",
            "graphDataStale",
            "graph_data_stale",
            "cacheStale",
            "cache_stale",
            "stale",
        ],
    ) || graph_link_mesh_string(
        metadata,
        &[
            "remoteGraphStatus",
            "remote_graph_status",
            "graphDataStatus",
            "graph_data_status",
            "cacheStatus",
            "cache_status",
            "snapshotStatus",
            "snapshot_status",
        ],
    )
    .is_some_and(|status| {
        matches!(
            status,
            "stale" | "expired" | "outdated" | "invalid" | "invalidated"
        )
    })
}

fn graph_link_mesh_bool(metadata: &serde_json::Value, keys: &[&str]) -> bool {
    keys.iter()
        .find_map(|key| graph_link_json_bool(metadata, key))
        .or_else(|| {
            metadata
                .get("mesh")
                .and_then(|mesh| keys.iter().find_map(|key| graph_link_json_bool(mesh, key)))
        })
        .unwrap_or(false)
}

fn graph_link_json_bool(metadata: &serde_json::Value, key: &str) -> Option<bool> {
    metadata.get(key).and_then(serde_json::Value::as_bool)
}

fn add_projection_edge(
    graph: &mut DiGraph,
    src_memory_id: &str,
    dst_memory_id: &str,
    attrs: AttrMap,
) -> GraphResult<()> {
    graph
        .add_edge_with_attrs(src_memory_id, dst_memory_id, attrs)
        .map_err(|error| GraphError::GraphEngine {
            operation: "add projection edge",
            source: error.to_string(),
        })
}

/// Compute PageRank centrality on a memory graph projection.
pub fn compute_pagerank(projection: &MemoryGraphProjection) -> GraphResult<PageRankResult> {
    compute_pagerank_with_policy(projection, algorithms::PprPolicy::default())
}

/// Compute PageRank centrality with explicit graph runtime policy.
pub fn compute_pagerank_with_policy(
    projection: &MemoryGraphProjection,
    policy: algorithms::PprPolicy,
) -> GraphResult<PageRankResult> {
    let cx = algorithms::current_or_testing_cx();
    let graph = projection.graph.clone();
    algorithms::run_with_budget(
        &cx,
        "pagerank",
        algorithms::DEFAULT_BACKGROUND_BUDGET,
        move || algorithms::run_pagerank_with_policy(&graph, policy),
    )
}

/// Compute betweenness centrality on a memory graph projection.
pub fn compute_betweenness(
    projection: &MemoryGraphProjection,
) -> GraphResult<BetweennessCentralityResult> {
    let cx = algorithms::current_or_testing_cx();
    let graph = projection.graph.clone();
    algorithms::run_with_budget(
        &cx,
        "betweenness_centrality",
        algorithms::DEFAULT_BACKGROUND_BUDGET,
        move || betweenness_centrality_directed(&graph),
    )
}

/// Compute deterministic integer minhash-rank centrality for top-K nodes on a
/// memory graph projection.
pub fn compute_minhash_rank_top_k(
    projection: &MemoryGraphProjection,
    top_k: usize,
) -> GraphResult<minhash_rank::MinHashRankResult> {
    let policy = minhash_rank::MinHashRankPolicy {
        top_k: top_k.max(1),
        ..minhash_rank::MinHashRankPolicy::default()
    };
    minhash_rank::compute_minhash_rank_with_policy(&projection.graph, policy)
}

// ---------------------------------------------------------------------------
// Centrality Refresh Job (EE-165)
// ---------------------------------------------------------------------------

/// Schema for centrality refresh response envelope.
pub const CENTRALITY_REFRESH_SCHEMA_V1: &str = "ee.graph.centrality_refresh.v1";
const GRAPH_SNAPSHOT_WRITE_LOCK_TTL_SECS: u64 = 300;
#[cfg(not(test))]
const GRAPH_SNAPSHOT_WRITE_LOCK_ATTEMPTS: usize = 128;
#[cfg(test)]
const GRAPH_SNAPSHOT_WRITE_LOCK_ATTEMPTS: usize = 16;
const GRAPH_SNAPSHOT_WRITE_LOCK_REASON: &str = "graph snapshot write";

/// Status of a centrality refresh operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CentralityRefreshStatus {
    /// Centrality metrics were successfully computed.
    Refreshed,
    /// Operation completed but the graph was empty.
    EmptyGraph,
    /// Operation skipped because the graph would exceed memory budget.
    MemoryBudgetRefused,
    /// Operation would refresh but dry_run was enabled.
    DryRun,
    /// Graph feature is not enabled.
    GraphFeatureDisabled,
}

impl CentralityRefreshStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Refreshed => "refreshed",
            Self::EmptyGraph => "empty_graph",
            Self::MemoryBudgetRefused => "memory_budget_refused",
            Self::DryRun => "dry_run",
            Self::GraphFeatureDisabled => "graph_feature_disabled",
        }
    }
}

/// Per-algorithm outcome for a centrality refresh.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CentralityAlgorithmStatus {
    /// Algorithm ran and produced metrics.
    Computed,
    /// Algorithm was intentionally skipped before execution.
    Skipped,
    /// Algorithm exceeded its caller-supplied budget.
    TimedOut,
    /// Algorithm observed cancellation before producing metrics.
    Cancelled,
    /// Algorithm failed for a non-timeout, non-cancellation reason.
    Failed,
}

impl CentralityAlgorithmStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Computed => "computed",
            Self::Skipped => "skipped",
            Self::TimedOut => "timed_out",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub(crate) const fn from_refresh_status(status: CentralityRefreshStatus) -> Self {
        match status {
            CentralityRefreshStatus::Refreshed => Self::Computed,
            CentralityRefreshStatus::EmptyGraph
            | CentralityRefreshStatus::MemoryBudgetRefused
            | CentralityRefreshStatus::DryRun
            | CentralityRefreshStatus::GraphFeatureDisabled => Self::Skipped,
        }
    }

    #[must_use]
    pub(crate) fn from_graph_result<T>(result: &GraphResult<T>) -> Self {
        match result {
            Ok(_) => Self::Computed,
            Err(GraphError::AlgorithmTimeout { .. }) => Self::TimedOut,
            Err(GraphError::AlgorithmCancelled { .. }) => Self::Cancelled,
            Err(_) => Self::Failed,
        }
    }

    #[must_use]
    pub(crate) fn from_str(value: &str) -> Option<Self> {
        match value {
            "computed" => Some(Self::Computed),
            "skipped" => Some(Self::Skipped),
            "timed_out" => Some(Self::TimedOut),
            "cancelled" => Some(Self::Cancelled),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Options for centrality refresh operation.
#[derive(Clone, Debug, Default)]
pub struct CentralityRefreshOptions {
    /// Report what would be done without computing.
    pub dry_run: bool,
    /// Minimum link weight to include.
    pub min_weight: Option<f32>,
    /// Minimum link confidence to include.
    pub min_confidence: Option<f32>,
    /// Maximum links to process.
    pub link_limit: Option<u32>,
    /// Admission policy for graph snapshot and algorithm memory use.
    pub memory_budget_policy: MemoryBudgetPolicy,
    /// Run independent centrality algorithms through the cooperative refresh path.
    pub cooperative: bool,
}

/// Individual memory centrality scores.
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryCentralityScore {
    pub memory_id: String,
    pub pagerank: f64,
    pub betweenness: f64,
    pub hub: f64,
    pub authority: f64,
}

/// Report from a centrality refresh operation.
#[derive(Clone, Debug)]
pub struct CentralityRefreshReport {
    pub version: &'static str,
    pub status: CentralityRefreshStatus,
    pub pagerank_status: CentralityAlgorithmStatus,
    pub betweenness_status: CentralityAlgorithmStatus,
    pub hits_status: CentralityAlgorithmStatus,
    pub dry_run: bool,
    pub node_count: usize,
    pub edge_count: usize,
    pub projection_ms: f64,
    pub pagerank_ms: f64,
    pub betweenness_ms: f64,
    pub hits_ms: f64,
    pub total_ms: f64,
    pub scores: Vec<MemoryCentralityScore>,
    pub top_pagerank: Vec<MemoryCentralityScore>,
    pub top_betweenness: Vec<MemoryCentralityScore>,
    pub top_hubs: Vec<MemoryCentralityScore>,
    pub top_authorities: Vec<MemoryCentralityScore>,
}

/// Snapshot metadata produced by a graph refresh job.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphRefreshSnapshot {
    pub id: String,
    pub graph_type: GraphSnapshotType,
    pub snapshot_version: u32,
    pub source_generation: u32,
    pub content_hash: String,
    pub status: GraphSnapshotStatus,
}

/// Report from the durable graph refresh job.
#[derive(Clone, Debug)]
pub struct GraphRefreshJobReport {
    pub centrality: CentralityRefreshReport,
    pub workspace_id: String,
    pub snapshot: Option<GraphRefreshSnapshot>,
}

/// Report from refreshing one or more graph snapshots.
#[derive(Clone, Debug)]
pub struct GraphSnapshotRefreshBatchReport {
    pub workspace_id: String,
    pub reports: Vec<(GraphSnapshotType, GraphRefreshJobReport)>,
}

impl CentralityRefreshReport {
    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = match self.status {
            CentralityRefreshStatus::Refreshed => "Centrality refresh completed\n\n".to_string(),
            CentralityRefreshStatus::EmptyGraph => {
                return "Centrality refresh skipped: graph is empty (no memory links)\n"
                    .to_string();
            }
            CentralityRefreshStatus::MemoryBudgetRefused => {
                return "Centrality refresh skipped: graph memory budget refused snapshot build\n\
                        Next: raise graph.memory.snapshot_cap_mb or shrink the workspace\n"
                    .to_string();
            }
            CentralityRefreshStatus::DryRun => "DRY RUN: Would refresh centrality\n\n".to_string(),
            CentralityRefreshStatus::GraphFeatureDisabled => {
                return "Centrality refresh skipped: graph feature is not enabled\n\
                        Next: Rebuild with `--features graph`\n"
                    .to_string();
            }
        };

        output.push_str(&format!("  Nodes: {}\n", self.node_count));
        output.push_str(&format!("  Edges: {}\n", self.edge_count));
        output.push_str(&format!(
            "  Time: {:.1}ms (projection: {:.1}ms, pagerank: {:.1}ms, betweenness: {:.1}ms, hits: {:.1}ms)\n",
            self.total_ms,
            self.projection_ms,
            self.pagerank_ms,
            self.betweenness_ms,
            self.hits_ms
        ));
        output.push_str(&format!(
            "  Algorithms: pagerank={}, betweenness={}, hits={}\n",
            self.pagerank_status.as_str(),
            self.betweenness_status.as_str(),
            self.hits_status.as_str()
        ));

        if !self.top_pagerank.is_empty() {
            output.push_str("\n  Top PageRank:\n");
            for (i, score) in self.top_pagerank.iter().take(5).enumerate() {
                output.push_str(&format!(
                    "    {}. {} (pr={:.4})\n",
                    i + 1,
                    score.memory_id,
                    score.pagerank
                ));
            }
        }

        if !self.top_betweenness.is_empty() {
            output.push_str("\n  Top Betweenness:\n");
            for (i, score) in self.top_betweenness.iter().take(5).enumerate() {
                output.push_str(&format!(
                    "    {}. {} (bc={:.4})\n",
                    i + 1,
                    score.memory_id,
                    score.betweenness
                ));
            }
        }

        if !self.top_hubs.is_empty() {
            output.push_str("\n  Top Hubs:\n");
            for (i, score) in self.top_hubs.iter().take(5).enumerate() {
                output.push_str(&format!(
                    "    {}. {} (hub={:.4})\n",
                    i + 1,
                    score.memory_id,
                    score.hub
                ));
            }
        }

        if !self.top_authorities.is_empty() {
            output.push_str("\n  Top Authorities:\n");
            for (i, score) in self.top_authorities.iter().take(5).enumerate() {
                output.push_str(&format!(
                    "    {}. {} (auth={:.4})\n",
                    i + 1,
                    score.memory_id,
                    score.authority
                ));
            }
        }

        output
    }

    #[must_use]
    pub fn toon_output(&self) -> String {
        format!(
            "CENTRALITY_REFRESH|{}|{}|{}|{:.1}",
            self.status.as_str(),
            self.node_count,
            self.edge_count,
            self.total_ms
        )
    }

    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        let scores: Vec<serde_json::Value> = self
            .scores
            .iter()
            .map(|s| {
                serde_json::json!({
                    "memoryId": s.memory_id,
                    "pagerank": score_json(s.pagerank),
                    "betweenness": score_json(s.betweenness),
                    "hub": score_json(s.hub),
                    "authority": score_json(s.authority),
                    "metricStatus": {
                        "pagerank": self.pagerank_status.as_str(),
                        "betweenness": self.betweenness_status.as_str(),
                        "hub": self.hits_status.as_str(),
                        "authority": self.hits_status.as_str(),
                    },
                })
            })
            .collect();

        let top_pagerank: Vec<serde_json::Value> = self
            .top_pagerank
            .iter()
            .take(10)
            .map(|s| {
                serde_json::json!({
                    "memoryId": s.memory_id,
                    "pagerank": score_json(s.pagerank),
                })
            })
            .collect();

        let top_betweenness: Vec<serde_json::Value> = self
            .top_betweenness
            .iter()
            .take(10)
            .map(|s| {
                serde_json::json!({
                    "memoryId": s.memory_id,
                    "betweenness": score_json(s.betweenness),
                })
            })
            .collect();

        let top_hubs: Vec<serde_json::Value> = self
            .top_hubs
            .iter()
            .take(10)
            .map(|s| {
                serde_json::json!({
                    "memoryId": s.memory_id,
                    "hub": score_json(s.hub),
                })
            })
            .collect();

        let top_authorities: Vec<serde_json::Value> = self
            .top_authorities
            .iter()
            .take(10)
            .map(|s| {
                serde_json::json!({
                    "memoryId": s.memory_id,
                    "authority": score_json(s.authority),
                })
            })
            .collect();

        let mut data = serde_json::json!({
            "command": "graph centrality refresh",
            "version": self.version,
            "status": self.status.as_str(),
            "algorithmStatus": self.algorithm_status_json(),
            "dryRun": self.dry_run,
            "graph": {
                "nodeCount": self.node_count,
                "edgeCount": self.edge_count,
            },
            "timing": {
                "projectionMs": score_json(self.projection_ms),
                "pagerankMs": score_json(self.pagerank_ms),
                "betweennessMs": score_json(self.betweenness_ms),
                "hitsMs": score_json(self.hits_ms),
                "totalMs": score_json(self.total_ms),
            },
            "scores": scores,
            "topPagerank": top_pagerank,
            "topBetweenness": top_betweenness,
            "topHubs": top_hubs,
            "topAuthorities": top_authorities,
        });

        let degraded = centrality_refresh_degraded(self.status);
        if !degraded.is_empty() {
            if let Some(object) = data.as_object_mut() {
                object.insert(
                    "degraded".to_owned(),
                    serde_json::to_value(degraded).unwrap_or_else(|_| serde_json::json!([])),
                );
            }
        }

        data
    }

    #[must_use]
    fn algorithm_status_json(&self) -> serde_json::Value {
        serde_json::json!({
            "pagerank": self.pagerank_status.as_str(),
            "betweenness": self.betweenness_status.as_str(),
            "hits": self.hits_status.as_str(),
        })
    }
}

fn centrality_refresh_degraded(status: CentralityRefreshStatus) -> Vec<AggregatedDegradation> {
    if status != CentralityRefreshStatus::MemoryBudgetRefused {
        return Vec::new();
    }
    aggregate_degraded_entries([DegradationAggregationInput::new(
        "graph_centrality_refresh",
        LARGE_GRAPH_UNCACHED_CODE,
        "high",
        "Graph snapshot estimate exceeds the configured cap; centrality refresh skipped before allocation.",
        "raise graph.memory.snapshot_cap_mb or shrink the workspace",
    )])
}

impl GraphRefreshSnapshot {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "graphType": self.graph_type.as_str(),
            "snapshotVersion": self.snapshot_version,
            "sourceGeneration": self.source_generation,
            "contentHash": self.content_hash,
            "status": self.status.as_str(),
        })
    }
}

impl GraphRefreshJobReport {
    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = self.centrality.human_summary();
        if let Some(snapshot) = &self.snapshot {
            output.push_str("\nSnapshot:\n");
            output.push_str(&format!("  ID: {}\n", snapshot.id));
            output.push_str(&format!("  Version: {}\n", snapshot.snapshot_version));
            output.push_str(&format!(
                "  Source generation: {}\n",
                snapshot.source_generation
            ));
            output.push_str(&format!("  Content hash: {}\n", snapshot.content_hash));
        }
        output
    }

    #[must_use]
    pub fn toon_output(&self) -> String {
        self.centrality.toon_output()
    }

    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        let mut data = self.centrality.data_json();
        if let Some(object) = data.as_object_mut() {
            object.insert(
                "workspaceId".to_owned(),
                serde_json::Value::String(self.workspace_id.clone()),
            );
            object.insert(
                "snapshot".to_owned(),
                self.snapshot
                    .as_ref()
                    .map(GraphRefreshSnapshot::data_json)
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        data
    }
}

impl GraphSnapshotRefreshBatchReport {
    #[must_use]
    pub fn human_summary(&self) -> String {
        self.reports
            .iter()
            .map(|(graph_type, report)| {
                format!("Graph: {}\n{}", graph_type.as_str(), report.human_summary())
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[must_use]
    pub fn toon_output(&self) -> String {
        self.reports
            .iter()
            .map(|(graph_type, report)| {
                format!(
                    "GRAPH_SNAPSHOT_REFRESH|{}|{}",
                    graph_type.as_str(),
                    report.toon_output()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        serde_json::json!({
            "command": "graph snapshot refresh",
            "workspaceId": self.workspace_id,
            "reports": self.reports.iter().map(|(graph_type, report)| {
                let mut data = report.data_json();
                if let Some(object) = data.as_object_mut() {
                    object.insert(
                        "graphType".to_owned(),
                        serde_json::Value::String(graph_type.as_str().to_owned()),
                    );
                }
                data
            }).collect::<Vec<_>>(),
        })
    }
}

fn score_json(value: f64) -> serde_json::Value {
    let rounded = (value * 10_000.0).round() / 10_000.0;
    serde_json::Number::from_f64(rounded).map_or(serde_json::Value::Null, serde_json::Value::Number)
}

/// Run the graph refresh job and persist a rebuildable graph snapshot.
///
/// Dry runs, initially empty graphs, and disabled graph builds are report-only.
/// An empty graph replaces an existing snapshot so removed links cannot retain
/// their old scores. A refreshed
/// graph writes one versioned `memory_links` graph snapshot containing topology
/// plus centrality scores for deterministic export and validation.
pub fn refresh_graph_snapshot(
    conn: &DbConnection,
    workspace_id: &str,
    options: &CentralityRefreshOptions,
) -> GraphResult<GraphRefreshJobReport> {
    if options.dry_run {
        let (centrality, _) =
            refresh_centrality_with_source_links(conn, Some(workspace_id), options)?;
        Ok(GraphRefreshJobReport {
            centrality,
            workspace_id: workspace_id.to_owned(),
            snapshot: None,
        })
    } else {
        refresh_graph_snapshot_locked(conn, workspace_id, options)
    }
}

/// Refresh a specific typed graph snapshot.
///
/// `memory_links` preserves the existing centrality-refresh behavior. Other
/// graph types persist deterministic topology snapshots built from their
/// source-of-truth tables. When those sources become empty, a durable refresh
/// replaces an existing snapshot so removed evidence cannot remain active.
pub fn refresh_graph_snapshot_by_type(
    conn: &DbConnection,
    workspace_id: &str,
    graph_type: GraphSnapshotType,
    options: &CentralityRefreshOptions,
) -> GraphResult<GraphRefreshJobReport> {
    if graph_type == GraphSnapshotType::MemoryLinks {
        return refresh_graph_snapshot(conn, workspace_id, options);
    }
    refresh_typed_graph_snapshot(conn, workspace_id, graph_type, options)
}

fn refresh_typed_graph_snapshot(
    conn: &DbConnection,
    workspace_id: &str,
    graph_type: GraphSnapshotType,
    options: &CentralityRefreshOptions,
) -> GraphResult<GraphRefreshJobReport> {
    if options.dry_run {
        return refresh_typed_graph_snapshot_with_owner(
            conn,
            workspace_id,
            graph_type,
            options,
            None,
        );
    }

    let write_owner = acquire_graph_snapshot_write_owner(conn, workspace_id, graph_type)?;
    refresh_typed_graph_snapshot_with_owner(
        conn,
        workspace_id,
        graph_type,
        options,
        Some(&write_owner),
    )
}

fn refresh_typed_graph_snapshot_with_owner(
    conn: &DbConnection,
    workspace_id: &str,
    graph_type: GraphSnapshotType,
    options: &CentralityRefreshOptions,
    write_owner: Option<&GraphSnapshotWriteOwner<'_>>,
) -> GraphResult<GraphRefreshJobReport> {
    use std::time::Instant;

    let total_start = Instant::now();
    let projection_start = Instant::now();
    let topology = typed_graph_snapshot_topology(conn, workspace_id, graph_type)?;
    let projection_ms = projection_start.elapsed().as_secs_f64() * 1000.0;
    let budget_preflight = graph_snapshot_budget_preflight_with_policy(
        topology.node_count,
        topology.edge_count,
        &options.memory_budget_policy,
    );
    let status = if budget_preflight.refused() {
        CentralityRefreshStatus::MemoryBudgetRefused
    } else if options.dry_run {
        CentralityRefreshStatus::DryRun
    } else if topology.node_count == 0 {
        CentralityRefreshStatus::EmptyGraph
    } else {
        CentralityRefreshStatus::Refreshed
    };
    let algorithm_status = CentralityAlgorithmStatus::from_refresh_status(status);
    let centrality = CentralityRefreshReport {
        version: env!("CARGO_PKG_VERSION"),
        status,
        pagerank_status: algorithm_status,
        betweenness_status: algorithm_status,
        hits_status: algorithm_status,
        dry_run: options.dry_run,
        node_count: topology.node_count,
        edge_count: topology.edge_count,
        projection_ms,
        pagerank_ms: 0.0,
        betweenness_ms: 0.0,
        hits_ms: 0.0,
        total_ms: total_start.elapsed().as_secs_f64() * 1000.0,
        scores: Vec::new(),
        top_pagerank: Vec::new(),
        top_betweenness: Vec::new(),
        top_hubs: Vec::new(),
        top_authorities: Vec::new(),
    };
    let mut report = GraphRefreshJobReport {
        centrality,
        workspace_id: workspace_id.to_owned(),
        snapshot: None,
    };

    let replaces_empty_source = report.centrality.status == CentralityRefreshStatus::EmptyGraph
        && conn
            .get_latest_graph_snapshot(workspace_id, graph_type)
            .map_err(|error| GraphError::storage("inspect empty typed graph replacement", error))?
            .is_some();
    if report.centrality.status == CentralityRefreshStatus::Refreshed || replaces_empty_source {
        let persistence = GraphSnapshotPersistenceInput {
            graph_type,
            node_count: u32::try_from(topology.node_count)
                .map_err(|_| GraphError::numeric_overflow("node count", topology.node_count))?,
            edge_count: u32::try_from(topology.edge_count)
                .map_err(|_| GraphError::numeric_overflow("edge count", topology.edge_count))?,
            content_hash: graph_snapshot_content_hash(graph_type, &topology.metrics_json),
            metrics_json: topology.metrics_json,
            source_generation: topology.source_generation,
            build_time_ms: float_millis_to_u64_saturating(report.centrality.total_ms),
        };
        let write_owner = write_owner.ok_or_else(|| GraphError::GraphEngine {
            operation: "persist typed graph snapshot",
            source: "missing graph snapshot write owner".to_string(),
        })?;
        report.snapshot = Some(with_graph_snapshot_transaction(
            conn,
            "typed graph snapshot transaction",
            || persist_graph_snapshot_in_transaction(conn, workspace_id, persistence, write_owner),
        )?);
    }

    emit_graph_snapshot_refresh_telemetry_if_persisted(&report);
    Ok(report)
}

fn refresh_graph_snapshot_locked(
    conn: &DbConnection,
    workspace_id: &str,
    options: &CentralityRefreshOptions,
) -> GraphResult<GraphRefreshJobReport> {
    let write_owner =
        acquire_graph_snapshot_write_owner(conn, workspace_id, GraphSnapshotType::MemoryLinks)?;

    with_graph_snapshot_transaction(conn, "graph snapshot refresh transaction", || {
        refresh_graph_snapshot_in_transaction(conn, workspace_id, options, &write_owner)
    })
    .inspect(emit_graph_snapshot_refresh_telemetry_if_persisted)
}

fn refresh_graph_snapshot_in_transaction(
    conn: &DbConnection,
    workspace_id: &str,
    options: &CentralityRefreshOptions,
    write_owner: &GraphSnapshotWriteOwner<'_>,
) -> GraphResult<GraphRefreshJobReport> {
    let (centrality, links) =
        refresh_centrality_with_source_links(conn, Some(workspace_id), options)?;
    let mut report = GraphRefreshJobReport {
        centrality,
        workspace_id: workspace_id.to_owned(),
        snapshot: None,
    };

    let replaces_empty_source = report.centrality.status == CentralityRefreshStatus::EmptyGraph
        && conn
            .get_latest_graph_snapshot(workspace_id, GraphSnapshotType::MemoryLinks)
            .map_err(|error| GraphError::storage("inspect empty graph replacement", error))?
            .is_some();
    if report.centrality.status != CentralityRefreshStatus::Refreshed && !replaces_empty_source {
        return Ok(report);
    }

    let persistence = graph_snapshot_persistence_input(&report.centrality, &links, options)?;
    let snapshot =
        persist_graph_snapshot_in_transaction(conn, workspace_id, persistence, write_owner)?;

    emit_centrality_refresh_witnesses(conn, workspace_id, &snapshot, &report.centrality)?;
    report.snapshot = Some(snapshot);
    Ok(report)
}

fn emit_graph_snapshot_refresh_telemetry_if_persisted(report: &GraphRefreshJobReport) {
    let Some(snapshot) = report.snapshot.as_ref() else {
        return;
    };
    emit_snapshot_refresh(SnapshotRefreshEvent {
        graph_type: snapshot.graph_type.as_str(),
        snapshot_version: u64::from(snapshot.snapshot_version),
        build_ms: float_millis_to_u64_saturating(report.centrality.total_ms),
        node_count: report.centrality.node_count,
        edge_count: report.centrality.edge_count,
        lock_wait_ms: 0,
    });
}

fn emit_centrality_refresh_witnesses(
    conn: &DbConnection,
    workspace_id: &str,
    snapshot: &GraphRefreshSnapshot,
    centrality: &CentralityRefreshReport,
) -> GraphResult<()> {
    if centrality.status != CentralityRefreshStatus::Refreshed {
        return Ok(());
    }

    let pagerank_params = serde_json::json!({
        "alpha": algorithms::DEFAULT_PPR_ALPHA,
        "maxIterations": algorithms::DEFAULT_PAGERANK_MAX_ITERATIONS,
        "tolerance": algorithms::DEFAULT_PAGERANK_TOLERANCE,
    });
    let decision_path_hash =
        graph_algorithm_params_hash("pagerank", &snapshot.content_hash, &pagerank_params)?;

    emit_complexity_witness(
        conn,
        workspace_id,
        &snapshot.id,
        "pagerank",
        u64::from(snapshot.snapshot_version),
        &pagerank_params,
        &ComplexityWitnessCounters::strict(
            float_millis_to_u64_saturating(centrality.pagerank_ms),
            "exact",
            decision_path_hash,
        ),
    )
}

fn float_millis_to_u64_saturating(value: f64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    if value >= u64::MAX as f64 {
        return u64::MAX;
    }
    value.round() as u64
}

fn graph_snapshot_persistence_input(
    centrality: &CentralityRefreshReport,
    links: &[StoredMemoryLink],
    options: &CentralityRefreshOptions,
) -> GraphResult<GraphSnapshotPersistenceInput> {
    let graph_type = GraphSnapshotType::MemoryLinks;
    let projection = ProjectionOptions {
        link_limit: options.link_limit,
        min_weight: options.min_weight,
        min_confidence: options.min_confidence,
    };
    let metrics_json = graph_snapshot_metrics_json(graph_type, centrality, links, &projection)?;
    let content_hash = graph_snapshot_content_hash(graph_type, &metrics_json);
    let source_generation = u32::try_from(links.len())
        .map_err(|_| GraphError::numeric_overflow("source link count", links.len()))?;
    Ok(GraphSnapshotPersistenceInput {
        graph_type,
        node_count: u32::try_from(centrality.node_count)
            .map_err(|_| GraphError::numeric_overflow("node count", centrality.node_count))?,
        edge_count: u32::try_from(centrality.edge_count)
            .map_err(|_| GraphError::numeric_overflow("edge count", centrality.edge_count))?,
        metrics_json,
        content_hash,
        source_generation,
        build_time_ms: float_millis_to_u64_saturating(centrality.total_ms),
    })
}

struct GraphSnapshotPersistenceInput {
    graph_type: GraphSnapshotType,
    node_count: u32,
    edge_count: u32,
    metrics_json: String,
    content_hash: String,
    source_generation: u32,
    build_time_ms: u64,
}

struct GraphSnapshotWriteOwner<'a> {
    conn: &'a DbConnection,
    lock_id: AdvisoryLockId,
    holder_id: String,
    ttl_secs: u64,
}

impl Drop for GraphSnapshotWriteOwner<'_> {
    fn drop(&mut self) {
        let mut last_error = None;
        for attempt in 0..GRAPH_SNAPSHOT_WRITE_LOCK_ATTEMPTS {
            match self
                .conn
                .release_advisory_lock(&self.lock_id, &self.holder_id)
            {
                Ok(_) => return,
                Err(error) => {
                    last_error = Some(error);
                    if attempt + 1 < GRAPH_SNAPSHOT_WRITE_LOCK_ATTEMPTS {
                        std::thread::sleep(graph_snapshot_write_lock_backoff(attempt));
                    }
                }
            }
        }
        if let Some(error) = last_error {
            tracing::warn!(
                target: "ee::graph",
                resource_type = self.lock_id.resource_type(),
                workspace_id = self.lock_id.resource_id(),
                holder_id = self.holder_id.as_str(),
                lock_ttl_secs = self.ttl_secs,
                recovery = "the advisory lock is expiring; retry after the TTL or inspect ee_advisory_locks",
                error = %error,
                "graph snapshot write lock release failed after retries"
            );
        }
    }
}

#[cfg(test)]
fn persist_graph_snapshot(
    conn: &DbConnection,
    workspace_id: &str,
    input: GraphSnapshotPersistenceInput,
) -> GraphResult<GraphRefreshSnapshot> {
    let graph_type = input.graph_type;
    let write_owner = acquire_graph_snapshot_write_owner(conn, workspace_id, graph_type)?;

    with_graph_snapshot_transaction(conn, "graph snapshot transaction", || {
        persist_graph_snapshot_in_transaction(conn, workspace_id, input, &write_owner)
    })
}

fn with_graph_snapshot_transaction<T>(
    conn: &DbConnection,
    operation: &'static str,
    write: impl FnOnce() -> GraphResult<T>,
) -> GraphResult<T> {
    let mut graph_error = None;
    match conn.with_transaction(|| match write() {
        Ok(value) => Ok(value),
        Err(error) => {
            graph_error = Some(error);
            Err(DbError::MalformedRow {
                operation: DbOperation::Execute,
                message: format!("{operation} failed"),
            })
        }
    }) {
        Ok(value) => Ok(value),
        Err(error) => match graph_error {
            Some(error) => Err(error),
            None => Err(GraphError::storage(operation, error)),
        },
    }
}

fn acquire_graph_snapshot_write_owner<'a>(
    conn: &'a DbConnection,
    workspace_id: &str,
    graph_type: GraphSnapshotType,
) -> GraphResult<GraphSnapshotWriteOwner<'a>> {
    if let Err(error) = conn.ensure_advisory_locks_table() {
        return Err(GraphError::storage(
            "ensure graph snapshot lock table",
            error,
        ));
    }

    let lock_id = graph_snapshot_write_lock_id(workspace_id, graph_type);
    let holder_id = generate_graph_snapshot_holder_id();
    let mut last_conflict = None;
    let mut last_error = None;

    for attempt in 0..GRAPH_SNAPSHOT_WRITE_LOCK_ATTEMPTS {
        match conn.acquire_advisory_lock(
            &lock_id,
            &holder_id,
            Some(GRAPH_SNAPSHOT_WRITE_LOCK_TTL_SECS),
            Some(GRAPH_SNAPSHOT_WRITE_LOCK_REASON),
        ) {
            Ok(AcquireLockResult::Acquired(_)) | Ok(AcquireLockResult::Expired { .. }) => {
                return Ok(GraphSnapshotWriteOwner {
                    conn,
                    lock_id,
                    holder_id,
                    ttl_secs: GRAPH_SNAPSHOT_WRITE_LOCK_TTL_SECS,
                });
            }
            Ok(AcquireLockResult::AlreadyHeld {
                holder_id,
                acquired_at,
            }) => {
                last_conflict = Some((holder_id, acquired_at));
                std::thread::sleep(graph_snapshot_write_lock_backoff(attempt));
            }
            Err(error) => {
                last_error = Some(error);
                std::thread::sleep(graph_snapshot_write_lock_backoff(attempt));
            }
        }
    }

    if let Some((holder_id, acquired_at)) = last_conflict {
        return Err(GraphError::SnapshotLockHeld {
            workspace_id: workspace_id.to_owned(),
            holder_id,
            acquired_at,
        });
    }
    if let Some(error) = last_error {
        return Err(GraphError::storage(
            "acquire graph snapshot write lock",
            error,
        ));
    }

    Err(GraphError::SnapshotLockUnavailable {
        workspace_id: workspace_id.to_owned(),
    })
}

fn graph_snapshot_write_lock_id(
    workspace_id: &str,
    graph_type: GraphSnapshotType,
) -> AdvisoryLockId {
    AdvisoryLockId::new(
        "graph_snapshot",
        format!("{workspace_id}:{}", graph_type.as_str()),
    )
}

fn graph_snapshot_write_lock_backoff(attempt: usize) -> Duration {
    let shift = attempt.min(6);
    Duration::from_millis(5_u64.saturating_mul(1_u64 << shift))
}

fn generate_graph_snapshot_holder_id() -> String {
    format!(
        "ee-graph-snapshot-{}-{}",
        std::process::id(),
        MemoryId::now()
    )
}

fn persist_graph_snapshot_in_transaction(
    conn: &DbConnection,
    workspace_id: &str,
    input: GraphSnapshotPersistenceInput,
    _write_owner: &GraphSnapshotWriteOwner<'_>,
) -> GraphResult<GraphRefreshSnapshot> {
    let snapshot_version = next_graph_snapshot_version(conn, workspace_id, input.graph_type)?;
    let snapshot_id = generate_graph_snapshot_id();
    let snapshots_to_archive = conn
        .list_graph_snapshots(workspace_id, Some(input.graph_type), u32::MAX)
        .map_err(|error| GraphError::storage("list graph snapshots for archival audit", error))?
        .into_iter()
        .filter(|snapshot| snapshot.status == GraphSnapshotStatus::Valid)
        .collect::<Vec<_>>();
    let archived_at = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);

    let archived_count = conn
        .archive_valid_graph_snapshots(workspace_id, input.graph_type)
        .map_err(|error| GraphError::storage("archive previous graph snapshots", error))?;
    let archived_audit_count = usize::try_from(archived_count)
        .unwrap_or(usize::MAX)
        .min(snapshots_to_archive.len());
    insert_graph_snapshot_archived_audits(
        conn,
        workspace_id,
        &snapshots_to_archive[..archived_audit_count],
        &archived_at,
        SnapshotArchivedReason::NewerSnapshot,
    )?;
    let results_to_evict = graph_algorithm_results_for_snapshots(
        conn,
        workspace_id,
        &snapshots_to_archive[..archived_audit_count],
    )?;

    let content_hash = input.content_hash.clone();
    conn.insert_graph_snapshot(
        &snapshot_id,
        &CreateGraphSnapshotInput {
            workspace_id: workspace_id.to_owned(),
            snapshot_version,
            schema_version: GRAPH_EXPORT_SCHEMA_V1.to_owned(),
            graph_type: input.graph_type,
            node_count: input.node_count,
            edge_count: input.edge_count,
            metrics_json: input.metrics_json,
            content_hash: content_hash.clone(),
            source_generation: input.source_generation,
            expires_at: None,
        },
    )
    .map_err(|error| GraphError::storage("persist graph snapshot", error))?;
    let snapshot = GraphRefreshSnapshot {
        id: snapshot_id,
        graph_type: input.graph_type,
        snapshot_version,
        source_generation: input.source_generation,
        content_hash,
        status: GraphSnapshotStatus::Valid,
    };
    insert_graph_snapshot_refreshed_audit(
        conn,
        workspace_id,
        &snapshot,
        input.build_time_ms,
        usize::try_from(input.node_count).unwrap_or(usize::MAX),
        usize::try_from(input.edge_count).unwrap_or(usize::MAX),
    )?;

    let evicted_algorithm_results = conn
        .evict_stale_graph_algorithm_results(workspace_id, input.graph_type)
        .map_err(|error| GraphError::storage("evict stale graph algorithm results", error))?;
    let evicted_audit_count = usize::try_from(evicted_algorithm_results)
        .unwrap_or(usize::MAX)
        .min(results_to_evict.len());
    insert_graph_algorithm_result_evicted_audits(
        conn,
        workspace_id,
        &results_to_evict[..evicted_audit_count],
        ResultEvictedReason::SnapshotInvalidated,
    )?;
    if evicted_algorithm_results > 0 {
        emit_cache_evict(CacheEvictEvent {
            reason: CacheEvictReason::SnapshotArchived,
            count: u32::try_from(evicted_algorithm_results).unwrap_or(u32::MAX),
        });
    }

    Ok(snapshot)
}

fn insert_graph_snapshot_refreshed_audit(
    conn: &DbConnection,
    workspace_id: &str,
    snapshot: &GraphRefreshSnapshot,
    build_time_ms: u64,
    node_count: usize,
    edge_count: usize,
) -> GraphResult<()> {
    let payload = build_snapshot_refreshed_payload(SnapshotRefreshedInputs {
        snapshot_id: snapshot.id.as_str(),
        graph_type: snapshot.graph_type.as_str(),
        snapshot_version: u64::from(snapshot.snapshot_version),
        content_hash: snapshot.content_hash.as_str(),
        build_time_ms,
        node_count,
        edge_count,
    });
    insert_graph_audit_payload(conn, workspace_id, SUBSYSTEM, payload)
        .map_err(|error| GraphError::storage("insert graph snapshot refresh audit", error))
}

fn insert_graph_snapshot_archived_audits(
    conn: &DbConnection,
    workspace_id: &str,
    snapshots: &[StoredGraphSnapshot],
    archived_at: &str,
    reason: SnapshotArchivedReason,
) -> GraphResult<()> {
    for snapshot in snapshots {
        let payload = build_snapshot_archived_payload(SnapshotArchivedInputs {
            snapshot_id: snapshot.id.as_str(),
            archived_at,
            reason,
        });
        insert_graph_audit_payload(conn, workspace_id, SUBSYSTEM, payload)
            .map_err(|error| GraphError::storage("insert graph snapshot archive audit", error))?;
    }
    Ok(())
}

fn graph_algorithm_results_for_snapshots(
    conn: &DbConnection,
    workspace_id: &str,
    snapshots: &[StoredGraphSnapshot],
) -> GraphResult<Vec<StoredGraphAlgorithmResult>> {
    let mut rows = Vec::new();
    for snapshot in snapshots {
        rows.extend(
            conn.list_graph_algorithm_results(workspace_id, &snapshot.id, None)
                .map_err(|error| {
                    GraphError::storage("list graph algorithm results for eviction audit", error)
                })?,
        );
    }
    Ok(rows)
}

fn insert_graph_algorithm_result_evicted_audits(
    conn: &DbConnection,
    workspace_id: &str,
    results: &[StoredGraphAlgorithmResult],
    reason: ResultEvictedReason,
) -> GraphResult<()> {
    for result in results {
        let witness_id = graph_algorithm_result_audit_target_id(
            result.snapshot_id.as_str(),
            result.algorithm.as_str(),
            result.params_hash.as_str(),
        );
        let payload = build_result_evicted_payload(ResultEvictedInputs {
            witness_id: witness_id.as_str(),
            reason,
        });
        insert_graph_audit_payload(conn, workspace_id, SUBSYSTEM, payload).map_err(|error| {
            GraphError::storage("insert graph algorithm result eviction audit", error)
        })?;
    }
    Ok(())
}

/// Refresh centrality metrics for all memories in the graph.
///
/// This builds a fresh projection from memory_links, computes PageRank,
/// betweenness, and HITS centrality, and returns a report with all scores.
pub fn refresh_centrality(
    conn: &DbConnection,
    options: &CentralityRefreshOptions,
) -> GraphResult<CentralityRefreshReport> {
    let (centrality, _) = refresh_centrality_with_source_links(conn, None, options)?;
    Ok(centrality)
}

fn refresh_centrality_with_source_links(
    conn: &DbConnection,
    workspace_id: Option<&str>,
    options: &CentralityRefreshOptions,
) -> GraphResult<(CentralityRefreshReport, Vec<StoredMemoryLink>)> {
    let projection_opts = ProjectionOptions {
        link_limit: options.link_limit,
        min_weight: options.min_weight,
        min_confidence: options.min_confidence,
    };
    let links = graph_projection_links_in_scope(conn, workspace_id, &projection_opts)?;
    let centrality = refresh_centrality_from_links(
        &links,
        options.dry_run,
        &options.memory_budget_policy,
        options.cooperative,
    )?;
    Ok((centrality, links))
}

fn refresh_centrality_from_links(
    links: &[StoredMemoryLink],
    dry_run: bool,
    memory_budget_policy: &MemoryBudgetPolicy,
    cooperative: bool,
) -> GraphResult<CentralityRefreshReport> {
    use std::time::Instant;

    let total_start = Instant::now();
    let budget_preflight = memory_link_snapshot_budget_preflight(links, memory_budget_policy);

    if budget_preflight.refused() {
        return Ok(memory_budget_refused_centrality_report(
            budget_preflight,
            dry_run,
            total_start.elapsed().as_secs_f64() * 1000.0,
        ));
    }

    if dry_run {
        return Ok(CentralityRefreshReport {
            version: env!("CARGO_PKG_VERSION"),
            status: CentralityRefreshStatus::DryRun,
            pagerank_status: CentralityAlgorithmStatus::Skipped,
            betweenness_status: CentralityAlgorithmStatus::Skipped,
            hits_status: CentralityAlgorithmStatus::Skipped,
            dry_run: true,
            node_count: budget_preflight.node_count,
            edge_count: budget_preflight.edge_count,
            projection_ms: 0.0,
            pagerank_ms: 0.0,
            betweenness_ms: 0.0,
            hits_ms: 0.0,
            total_ms: total_start.elapsed().as_secs_f64() * 1000.0,
            scores: vec![],
            top_pagerank: vec![],
            top_betweenness: vec![],
            top_hubs: vec![],
            top_authorities: vec![],
        });
    }

    let projection = build_memory_graph_from_links(links, 0)?;

    if projection.node_count == 0 {
        return Ok(CentralityRefreshReport {
            version: env!("CARGO_PKG_VERSION"),
            status: CentralityRefreshStatus::EmptyGraph,
            pagerank_status: CentralityAlgorithmStatus::Skipped,
            betweenness_status: CentralityAlgorithmStatus::Skipped,
            hits_status: CentralityAlgorithmStatus::Skipped,
            dry_run: false,
            node_count: 0,
            edge_count: 0,
            projection_ms: projection.build_ms,
            pagerank_ms: 0.0,
            betweenness_ms: 0.0,
            hits_ms: 0.0,
            total_ms: total_start.elapsed().as_secs_f64() * 1000.0,
            scores: vec![],
            top_pagerank: vec![],
            top_betweenness: vec![],
            top_hubs: vec![],
            top_authorities: vec![],
        });
    }

    if cooperative {
        return cooperative_refresh::refresh_centrality_cooperative(
            &algorithms::current_or_testing_cx(),
            &projection,
            total_start,
            algorithms::DEFAULT_BACKGROUND_BUDGET,
        );
    }

    compute_centrality_from_projection(&projection, total_start)
}

fn compute_centrality_from_projection(
    projection: &MemoryGraphProjection,
    total_start: std::time::Instant,
) -> GraphResult<CentralityRefreshReport> {
    let pagerank_start = std::time::Instant::now();
    let pagerank = compute_pagerank(projection)?;
    let pagerank_ms = pagerank_start.elapsed().as_secs_f64() * 1000.0;

    let betweenness_start = std::time::Instant::now();
    let betweenness = compute_betweenness(projection)?;
    let betweenness_ms = betweenness_start.elapsed().as_secs_f64() * 1000.0;

    let hits_start = std::time::Instant::now();
    let hits = crate::graph::hits::compute_hits(&projection.graph)?;
    let hits_ms = hits_start.elapsed().as_secs_f64() * 1000.0;

    let mut scores = merge_centrality_scores(&pagerank.scores, &betweenness.scores, &hits);

    sort_scores_by_metric_desc_then_memory_id(&mut scores, |score| score.pagerank);

    let mut top_pagerank = scores.clone();
    top_pagerank.truncate(10);

    let mut top_betweenness = scores.clone();
    sort_scores_by_metric_desc_then_memory_id(&mut top_betweenness, |score| score.betweenness);
    top_betweenness.truncate(10);

    let mut top_hubs = scores.clone();
    sort_scores_by_metric_desc_then_memory_id(&mut top_hubs, |score| score.hub);
    top_hubs.truncate(10);

    let mut top_authorities = scores.clone();
    sort_scores_by_metric_desc_then_memory_id(&mut top_authorities, |score| score.authority);
    top_authorities.truncate(10);

    let total_ms = total_start.elapsed().as_secs_f64() * 1000.0;

    Ok(CentralityRefreshReport {
        version: env!("CARGO_PKG_VERSION"),
        status: CentralityRefreshStatus::Refreshed,
        pagerank_status: CentralityAlgorithmStatus::Computed,
        betweenness_status: CentralityAlgorithmStatus::Computed,
        hits_status: CentralityAlgorithmStatus::Computed,
        dry_run: false,
        node_count: projection.node_count,
        edge_count: projection.edge_count,
        projection_ms: projection.build_ms,
        pagerank_ms,
        betweenness_ms,
        hits_ms,
        total_ms,
        scores,
        top_pagerank,
        top_betweenness,
        top_hubs,
        top_authorities,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GraphSnapshotBudgetPreflight {
    node_count: usize,
    edge_count: usize,
    decision: SnapshotAdmissionDecision,
}

impl GraphSnapshotBudgetPreflight {
    #[must_use]
    fn refused(self) -> bool {
        matches!(self.decision, SnapshotAdmissionDecision::Refuse(_))
    }
}

fn memory_link_snapshot_budget_preflight(
    links: &[StoredMemoryLink],
    policy: &MemoryBudgetPolicy,
) -> GraphSnapshotBudgetPreflight {
    let (node_count, edge_count) = memory_link_snapshot_shape(links);
    graph_snapshot_budget_preflight_with_policy(node_count, edge_count, policy)
}

fn memory_link_snapshot_shape(links: &[StoredMemoryLink]) -> (usize, usize) {
    let mut nodes = BTreeSet::new();
    let mut edge_count = 0usize;
    for link in links {
        nodes.insert(link.src_memory_id.as_str());
        nodes.insert(link.dst_memory_id.as_str());
        edge_count = edge_count.saturating_add(if link.directed { 1 } else { 2 });
    }
    (nodes.len(), edge_count)
}

#[cfg(test)]
fn graph_snapshot_budget_preflight(
    node_count: usize,
    edge_count: usize,
) -> GraphSnapshotBudgetPreflight {
    graph_snapshot_budget_preflight_with_policy(
        node_count,
        edge_count,
        &MemoryBudgetPolicy::defaults(),
    )
}

fn graph_snapshot_budget_preflight_with_policy(
    node_count: usize,
    edge_count: usize,
    policy: &MemoryBudgetPolicy,
) -> GraphSnapshotBudgetPreflight {
    let estimate_bytes = estimate_snapshot_bytes(node_count, edge_count);
    GraphSnapshotBudgetPreflight {
        node_count,
        edge_count,
        decision: check_snapshot_admission(estimate_bytes, policy),
    }
}

fn memory_budget_refused_centrality_report(
    preflight: GraphSnapshotBudgetPreflight,
    dry_run: bool,
    total_ms: f64,
) -> CentralityRefreshReport {
    CentralityRefreshReport {
        version: env!("CARGO_PKG_VERSION"),
        status: CentralityRefreshStatus::MemoryBudgetRefused,
        pagerank_status: CentralityAlgorithmStatus::Skipped,
        betweenness_status: CentralityAlgorithmStatus::Skipped,
        hits_status: CentralityAlgorithmStatus::Skipped,
        dry_run,
        node_count: preflight.node_count,
        edge_count: preflight.edge_count,
        projection_ms: 0.0,
        pagerank_ms: 0.0,
        betweenness_ms: 0.0,
        hits_ms: 0.0,
        total_ms,
        scores: Vec::new(),
        top_pagerank: Vec::new(),
        top_betweenness: Vec::new(),
        top_hubs: Vec::new(),
        top_authorities: Vec::new(),
    }
}

pub(crate) fn sort_scores_by_metric_desc_then_memory_id(
    scores: &mut Vec<MemoryCentralityScore>,
    metric: impl Fn(&MemoryCentralityScore) -> f64,
) {
    sort_scores_by_metrics_desc_then_memory_id(scores, metric, |_| 0.0);
}

fn sort_scores_by_metrics_desc_then_memory_id(
    scores: &mut Vec<MemoryCentralityScore>,
    primary: impl Fn(&MemoryCentralityScore) -> f64,
    secondary: impl Fn(&MemoryCentralityScore) -> f64,
) {
    sort_by_ulid_payload_or_lexical(scores, |score| score.memory_id.as_str());
    // `total_cmp` over the previous `partial_cmp(...).unwrap_or(Equal)`
    // in both chained stages. The chained-stable-sort pattern here is
    // (memory_id ASC) → (secondary DESC) → (primary DESC); each stage
    // relies on Rust's `sort_by` being stable to preserve the prior
    // order on ties. But Rust's `sort_by` only guarantees stability
    // when the comparator is a total order — `partial_cmp(NaN, x)`
    // returns `None` and `unwrap_or(Equal)` collapses every NaN-vs-
    // finite pair onto the same equivalence class without an in-
    // comparator tiebreaker (these closures sort on a single f64
    // metric), so the result violates transitivity when any score is
    // NaN. `sort_by`'s API documents the resulting order as
    // "unspecified" in that case, which would silently scramble the
    // PageRank / betweenness / HITS / authority rank emitted by every
    // centrality surface that flows through this helper.
    //
    // `total_cmp` is a total order on f64 (NaN sorts to one extreme
    // by sign bit, deterministically). With stable `sort_by`, NaN
    // entries cluster at the high end (we're sorting `secondary(right)
    // vs secondary(left)` for descending order, so positive-NaN lands
    // at the high-rank end) but the memory_id-ASC pre-sort from
    // `sort_by_ulid_payload_or_lexical` is still preserved as the
    // ultimate tiebreak. Same defense-in-depth pattern that
    // `src/core/conformal.rs:158`, `src/core/focus_suggest.rs:569`,
    // `src/core/plan.rs:1355`, and `src/core/situation.rs:1268`
    // migrated to.
    scores.sort_by(|left, right| secondary(right).total_cmp(&secondary(left)));
    scores.sort_by(|left, right| primary(right).total_cmp(&primary(left)));
}

pub(crate) fn merge_centrality_scores(
    pagerank_scores: &[fnx_algorithms::CentralityScore],
    betweenness_scores: &[fnx_algorithms::CentralityScore],
    hits: &crate::graph::hits::HitsScores,
) -> Vec<MemoryCentralityScore> {
    let mut betweenness_by_node = HashMap::with_capacity(betweenness_scores.len());
    for score in betweenness_scores {
        betweenness_by_node
            .entry(score.node.as_str())
            .or_insert(score.score);
    }

    pagerank_scores
        .iter()
        .map(|score| MemoryCentralityScore {
            memory_id: score.node.clone(),
            pagerank: score.score,
            betweenness: betweenness_by_node
                .get(score.node.as_str())
                .copied()
                .unwrap_or(0.0),
            hub: hits.hubs.get(score.node.as_str()).copied().unwrap_or(0.0),
            authority: hits
                .authorities
                .get(score.node.as_str())
                .copied()
                .unwrap_or(0.0),
        })
        .collect()
}

fn graph_snapshot_metrics_json(
    graph_type: GraphSnapshotType,
    centrality: &CentralityRefreshReport,
    links: &[StoredMemoryLink],
    projection: &ProjectionOptions,
) -> GraphResult<String> {
    if !projection.min_weight.is_none_or(f32::is_finite)
        || !projection.min_confidence.is_none_or(f32::is_finite)
    {
        return Err(GraphError::invalid_snapshot_metrics(
            "graph source projection thresholds must be finite",
        ));
    }
    let scores_by_memory: BTreeMap<&str, &MemoryCentralityScore> = centrality
        .scores
        .iter()
        .map(|score| (score.memory_id.as_str(), score))
        .collect();

    let nodes: Vec<_> = scores_by_memory
        .iter()
        .map(|(memory_id, score)| {
            serde_json::json!({
                "id": memory_id,
                "memoryId": memory_id,
                "label": memory_id,
                "pagerank": score_json(score.pagerank),
                "betweenness": score_json(score.betweenness),
                "hub": score_json(score.hub),
                "authority": score_json(score.authority),
                "metricStatus": {
                    "pagerank": centrality.pagerank_status.as_str(),
                    "betweenness": centrality.betweenness_status.as_str(),
                    "hub": centrality.hits_status.as_str(),
                    "authority": centrality.hits_status.as_str(),
                },
            })
        })
        .collect();

    let edges = graph_snapshot_edges(links);
    let remote_graph = graph_snapshot_remote_graph_summary(links);

    let metrics = serde_json::json!({
        "schema": "ee.graph.snapshot.metrics.v2",
        "graphType": graph_type.as_str(),
        "sourceProjection": projection,
        "graph": {
            "nodes": nodes.clone(),
            "edges": edges.clone(),
            "remoteGraph": remote_graph.clone(),
        },
        "nodes": nodes,
        "edges": edges,
        "remoteGraph": remote_graph,
        "centrality": {
            "status": centrality.status.as_str(),
            "algorithmStatus": centrality.algorithm_status_json(),
            "topPagerank": centrality
                .top_pagerank
                .iter()
                .map(|score| score.memory_id.clone())
                .collect::<Vec<_>>(),
            "topBetweenness": centrality
                .top_betweenness
                .iter()
                .map(|score| score.memory_id.clone())
                .collect::<Vec<_>>(),
        },
    });

    serde_json::to_string(&metrics)
        .map_err(|error| GraphError::json("serialize graph snapshot metrics", error))
}

fn graph_snapshot_edges(links: &[StoredMemoryLink]) -> Vec<serde_json::Value> {
    links
        .iter()
        .map(|link| {
            let origin = graph_projection_edge_origin(link.metadata_json.as_deref());
            serde_json::json!({
                "id": link.id,
                "source": link.src_memory_id,
                "target": link.dst_memory_id,
                "sourceMemoryId": link.src_memory_id,
                "targetMemoryId": link.dst_memory_id,
                "relation": link.relation,
                "directed": link.directed,
                "weight": link.weight,
                "confidence": link.confidence,
                "evidenceCount": link.evidence_count,
                "sourceKind": link.source,
                "origin": origin.data_json(),
            })
        })
        .collect()
}

fn graph_snapshot_remote_graph_summary(links: &[StoredMemoryLink]) -> serde_json::Value {
    let mut cached_edge_count = 0usize;
    let mut stale_edge_count = 0usize;
    let mut origin_nodes = BTreeSet::new();
    let mut origin_workspace_ids = BTreeSet::new();
    let mut producer_peer_ids = BTreeSet::new();
    let mut material_lanes = BTreeSet::new();
    let mut trust_lanes = BTreeSet::new();
    let mut provenance = BTreeSet::new();

    for link in links {
        let origin = graph_projection_edge_origin(link.metadata_json.as_deref());
        if origin.origin_kind != "remote_cached" {
            continue;
        }
        cached_edge_count += 1;
        if origin.remote_graph_stale {
            stale_edge_count += 1;
        }
        if let Some(value) = origin.origin_node {
            origin_nodes.insert(value);
        }
        if let Some(value) = origin.origin_workspace_id {
            origin_workspace_ids.insert(value);
        }
        if let Some(value) = origin.producer_peer_id {
            producer_peer_ids.insert(value);
        }
        if let Some(value) = origin.material_lane {
            material_lanes.insert(value);
        }
        if let Some(value) = origin.trust_lane {
            trust_lanes.insert(value);
        }
        if let Some(value) = origin.provenance {
            provenance.insert(value);
        }
    }

    let degraded_codes = if stale_edge_count > 0 {
        vec![GRAPH_REMOTE_PROJECTION_STALE_CODE]
    } else {
        Vec::new()
    };

    serde_json::json!({
        "status": if stale_edge_count > 0 { "stale" } else { "current" },
        "cachedEdgeCount": cached_edge_count,
        "staleEdgeCount": stale_edge_count,
        "originNodes": origin_nodes.into_iter().collect::<Vec<_>>(),
        "originWorkspaceIds": origin_workspace_ids.into_iter().collect::<Vec<_>>(),
        "producerPeerIds": producer_peer_ids.into_iter().collect::<Vec<_>>(),
        "materialLanes": material_lanes.into_iter().collect::<Vec<_>>(),
        "trustLanes": trust_lanes.into_iter().collect::<Vec<_>>(),
        "provenance": provenance.into_iter().collect::<Vec<_>>(),
        "degradedCodes": degraded_codes,
    })
}

struct TypedGraphSnapshotTopology {
    node_count: usize,
    edge_count: usize,
    source_generation: u32,
    metrics_json: String,
}

fn typed_graph_snapshot_topology(
    conn: &DbConnection,
    workspace_id: &str,
    graph_type: GraphSnapshotType,
) -> GraphResult<TypedGraphSnapshotTopology> {
    match graph_type {
        GraphSnapshotType::CausalEvidence => {
            let rows = causal_evidence_graph_rows(conn, workspace_id)?;
            let graph = build_causal_evidence_graph_from_rows(&rows)?;
            typed_directed_graph_snapshot_topology(graph_type, &graph, rows.len())
        }
        GraphSnapshotType::RevisionDag => {
            let memory_rows = revision_dag_memory_rows(conn, workspace_id)?;
            let derived_from_rows = revision_dag_derived_from_rows(conn, workspace_id)?;
            let graph = build_revision_dag_from_rows(&memory_rows, &derived_from_rows)?;
            typed_directed_graph_snapshot_topology(
                graph_type,
                &graph,
                memory_rows.len().saturating_add(derived_from_rows.len()),
            )
        }
        GraphSnapshotType::RuleProvenance => {
            let rows = rule_provenance_rows(conn, workspace_id)?;
            let graph = build_rule_provenance_bipartite_from_rows(&rows)?;
            typed_undirected_graph_snapshot_topology(graph_type, &graph, rows.len())
        }
        GraphSnapshotType::ContradictionSubgraph => {
            let rows = contradiction_subgraph_rows_with_typed_edges(conn, workspace_id)?;
            let graph = build_contradiction_subgraph_from_rows(&rows)?;
            typed_directed_graph_snapshot_topology(graph_type, &graph, rows.len())
        }
        GraphSnapshotType::MemoryLinks => Err(GraphError::GraphEngine {
            operation: "refresh typed graph snapshot",
            source: "memory_links uses centrality refresh, not standard refresh".to_owned(),
        }),
        other => Err(GraphError::GraphEngine {
            operation: "refresh typed graph snapshot",
            source: format!("unsupported graph snapshot type {}", other.as_str()),
        }),
    }
}

fn typed_directed_graph_snapshot_topology(
    graph_type: GraphSnapshotType,
    graph: &DiGraph,
    source_row_count: usize,
) -> GraphResult<TypedGraphSnapshotTopology> {
    typed_graph_snapshot_topology_from_parts(
        graph_type,
        graph.nodes_ordered().into_iter().collect(),
        graph.edges_ordered_borrowed().into_iter().collect(),
        source_row_count,
    )
}

fn typed_undirected_graph_snapshot_topology(
    graph_type: GraphSnapshotType,
    graph: &Graph,
    source_row_count: usize,
) -> GraphResult<TypedGraphSnapshotTopology> {
    typed_graph_snapshot_topology_from_parts(
        graph_type,
        graph.nodes_ordered().into_iter().collect(),
        graph.edges_ordered_borrowed().into_iter().collect(),
        source_row_count,
    )
}

fn typed_graph_snapshot_topology_from_parts(
    graph_type: GraphSnapshotType,
    nodes_ordered: Vec<&str>,
    edges_ordered: Vec<(&str, &str, &AttrMap)>,
    source_row_count: usize,
) -> GraphResult<TypedGraphSnapshotTopology> {
    let nodes = nodes_ordered
        .iter()
        .map(|node| {
            serde_json::json!({
                "id": node,
                "label": node,
            })
        })
        .collect::<Vec<_>>();
    let edges = edges_ordered
        .iter()
        .enumerate()
        .map(|(index, (source, target, attrs))| {
            serde_json::json!({
                "id": format!("{}:{index}", graph_type.as_str()),
                "source": source,
                "target": target,
                "attrs": attrs
                    .iter()
                    .map(|(key, value)| (key.clone(), cgse_value_to_json(value)))
                    .collect::<BTreeMap<_, _>>(),
            })
        })
        .collect::<Vec<_>>();
    let metrics = serde_json::json!({
        "schema": "ee.graph.snapshot.metrics.v1",
        "graphType": graph_type.as_str(),
        "graph": {
            "nodes": nodes.clone(),
            "edges": edges.clone(),
        },
        "nodes": nodes,
        "edges": edges,
        "centrality": {
            "status": "not_applicable",
            "topPagerank": [],
            "topBetweenness": [],
        },
    });
    let metrics_json = serde_json::to_string(&metrics)
        .map_err(|error| GraphError::json("serialize typed graph snapshot metrics", error))?;
    let source_generation = u32::try_from(source_row_count)
        .map_err(|_| GraphError::numeric_overflow("source row count", source_row_count))?;
    Ok(TypedGraphSnapshotTopology {
        node_count: nodes_ordered.len(),
        edge_count: edges_ordered.len(),
        source_generation,
        metrics_json,
    })
}

fn graph_snapshot_content_hash(graph_type: GraphSnapshotType, metrics_json: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(graph_type.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(metrics_json.as_bytes());
    format!("blake3:{}", hasher.finalize().to_hex())
}

fn next_graph_snapshot_version(
    conn: &DbConnection,
    workspace_id: &str,
    graph_type: GraphSnapshotType,
) -> GraphResult<u32> {
    match conn
        .get_latest_graph_snapshot(workspace_id, graph_type)
        .map_err(|error| GraphError::storage("inspect latest graph snapshot", error))?
    {
        Some(snapshot) => snapshot
            .snapshot_version
            .checked_add(1)
            .ok_or(GraphError::SnapshotVersionOverflow),
        None => Ok(1),
    }
}

fn generate_graph_snapshot_id() -> String {
    let memory_id = MemoryId::now().to_string();
    let payload = memory_id.trim_start_matches("mem_");
    let prefix: String = payload.chars().take(25).collect();
    format!("gsnap_{prefix}")
}

// ============================================================================
// EE-167: Graph Feature Enrichment
// ============================================================================

/// Schema for graph feature enrichment reports.
pub const GRAPH_FEATURE_ENRICHMENT_SCHEMA_V1: &str = "ee.graph.feature_enrichment.v1";
const GRAPH_PAGERANK_WEIGHT: f64 = 0.6;
const GRAPH_BETWEENNESS_WEIGHT: f64 = 0.4;
const GRAPH_COMBINED_SCORE_FORMULA: &str =
    "combined_score = 0.6 * pagerank.normalized + 0.4 * betweenness.normalized";
const GRAPH_SELECTION_BOOST_FORMULA: &str =
    "selection_boost = combined_score * bounded_selection_boost_cap(max_selection_boost)";

/// Status of graph feature enrichment over centrality outputs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphFeatureEnrichmentStatus {
    Enriched,
    Empty,
    ScoresUnavailable,
}

impl GraphFeatureEnrichmentStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Enriched => "enriched",
            Self::Empty => "empty",
            Self::ScoresUnavailable => "scores_unavailable",
        }
    }
}

/// Options controlling deterministic graph feature enrichment.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphFeatureEnrichmentOptions {
    pub max_features: usize,
    pub min_combined_score: f64,
    pub max_selection_boost: f64,
}

impl Default for GraphFeatureEnrichmentOptions {
    fn default() -> Self {
        Self {
            max_features: 10,
            min_combined_score: 0.01,
            max_selection_boost: 0.15,
        }
    }
}

/// A bounded, explainable graph-derived feature for a memory.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphEnrichedFeature {
    pub memory_id: String,
    pub combined_score: f64,
    pub selection_boost: f64,
    pub combined_score_formula: &'static str,
    pub selection_boost_formula: &'static str,
    pub pagerank: f64,
    pub pagerank_normalized: f64,
    pub pagerank_rank: Option<usize>,
    pub betweenness: f64,
    pub betweenness_normalized: f64,
    pub betweenness_rank: Option<usize>,
    pub metric_components: Vec<GraphMetricComponent>,
    pub labels: Vec<String>,
    pub reasons: Vec<String>,
}

/// Deterministic graph metric component used to compute a selection boost.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphMetricComponent {
    pub name: &'static str,
    pub source_field: &'static str,
    pub raw_score: f64,
    pub normalized_score: f64,
    pub rank: Option<usize>,
    pub weight: f64,
    pub contribution: f64,
    pub formula: &'static str,
}

/// Machine-readable degraded metadata for graph feature enrichment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphFeatureEnrichmentDegradation {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: String,
    pub repair: String,
}

fn aggregate_graph_feature_enrichment_degraded(
    degraded: &[GraphFeatureEnrichmentDegradation],
) -> Vec<AggregatedDegradation> {
    aggregate_degraded_entries(degraded.iter().map(|entry| {
        DegradationAggregationInput::new(
            "graph_feature_enrichment",
            entry.code,
            entry.severity,
            entry.message.clone(),
            entry.repair.clone(),
        )
    }))
}

/// Pinned source metadata for graph feature enrichment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphFeatureEnrichmentSource {
    pub kind: &'static str,
    pub workspace_id: Option<String>,
    pub graph_type: Option<String>,
    pub snapshot: Option<GraphFeatureEnrichmentSnapshot>,
}

/// Snapshot witness used to prove enrichment came from persisted graph state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphFeatureEnrichmentSnapshot {
    pub id: String,
    pub schema_version: String,
    pub snapshot_version: u32,
    pub source_generation: u32,
    pub status: String,
    pub content_hash: String,
    pub created_at: String,
}

/// Report from graph feature enrichment.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphFeatureEnrichmentReport {
    pub schema: &'static str,
    pub version: &'static str,
    pub status: GraphFeatureEnrichmentStatus,
    pub source_status: CentralityRefreshStatus,
    pub source: GraphFeatureEnrichmentSource,
    pub limited: bool,
    pub max_features: usize,
    pub max_selection_boost: f64,
    pub features: Vec<GraphEnrichedFeature>,
    pub degraded: Vec<GraphFeatureEnrichmentDegradation>,
}

impl GraphFeatureEnrichmentReport {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        let features: Vec<_> = self
            .features
            .iter()
            .map(|feature| {
                let metric_components: Vec<_> = feature
                    .metric_components
                    .iter()
                    .map(|component| {
                        serde_json::json!({
                            "name": component.name,
                            "sourceField": component.source_field,
                            "rawScore": score_json(component.raw_score),
                            "normalizedScore": score_json(component.normalized_score),
                            "rank": component.rank,
                            "weight": score_json(component.weight),
                            "contribution": score_json(component.contribution),
                            "formula": component.formula,
                        })
                    })
                    .collect();
                serde_json::json!({
                    "memoryId": feature.memory_id,
                    "combinedScore": score_json(feature.combined_score),
                    "selectionBoost": score_json(feature.selection_boost),
                    "combinedScoreFormula": feature.combined_score_formula,
                    "selectionBoostFormula": feature.selection_boost_formula,
                    "pagerank": {
                        "raw": score_json(feature.pagerank),
                        "normalized": score_json(feature.pagerank_normalized),
                        "rank": feature.pagerank_rank,
                    },
                    "betweenness": {
                        "raw": score_json(feature.betweenness),
                        "normalized": score_json(feature.betweenness_normalized),
                        "rank": feature.betweenness_rank,
                    },
                    "metricComponents": metric_components,
                    "labels": feature.labels,
                    "reasons": feature.reasons,
                })
            })
            .collect();
        let degraded = aggregate_graph_feature_enrichment_degraded(&self.degraded);
        let snapshot = self.source.snapshot.as_ref().map(|snapshot| {
            serde_json::json!({
                "id": snapshot.id,
                "schemaVersion": snapshot.schema_version,
                "snapshotVersion": snapshot.snapshot_version,
                "sourceGeneration": snapshot.source_generation,
                "status": snapshot.status,
                "contentHash": snapshot.content_hash,
                "createdAt": snapshot.created_at,
            })
        });

        serde_json::json!({
            "schema": self.schema,
            "command": "graph feature-enrichment",
            "version": self.version,
            "status": self.status.as_str(),
            "sourceStatus": self.source_status.as_str(),
            "source": {
                "kind": self.source.kind,
                "workspaceId": self.source.workspace_id,
                "graphType": self.source.graph_type,
                "snapshot": snapshot,
            },
            "limited": self.limited,
            "maxFeatures": self.max_features,
            "maxSelectionBoost": score_json(self.max_selection_boost),
            "summary": {
                "featureCount": self.features.len(),
                "degradedCount": degraded.len(),
            },
            "features": features,
            "degraded": degraded,
        })
    }
}

/// Enrich memory records with bounded graph-derived features.
///
/// The output is deterministic and intentionally capped so graph signals can
/// explain selection without dominating lexical, semantic, or explicit evidence.
#[must_use]
pub fn enrich_graph_features(
    centrality: &CentralityRefreshReport,
    options: &GraphFeatureEnrichmentOptions,
) -> GraphFeatureEnrichmentReport {
    enrich_graph_features_with_source(
        centrality,
        options,
        GraphFeatureEnrichmentSource {
            kind: "live_centrality",
            workspace_id: None,
            graph_type: None,
            snapshot: None,
        },
    )
}

/// Enrich memory records from a persisted graph snapshot.
///
/// This keeps feature enrichment pinned to the graph state persisted by
/// `ee graph centrality-refresh`, so concurrent memory-link changes cannot
/// alter the feature report after snapshot export.
#[must_use]
pub fn enrich_graph_features_from_graph_snapshot(
    snapshot: Option<&StoredGraphSnapshot>,
    workspace_id: &str,
    graph_type: GraphSnapshotType,
    options: &GraphFeatureEnrichmentOptions,
) -> GraphFeatureEnrichmentReport {
    let source = graph_feature_snapshot_source(workspace_id, graph_type, snapshot);
    let Some(snapshot) = snapshot else {
        return snapshot_graph_feature_unavailable_report(
            source,
            options,
            "graph_snapshot_missing",
            "medium",
            "No persisted graph snapshot exists for feature enrichment.",
            "ee graph centrality-refresh",
        );
    };

    if snapshot.graph_type != graph_type
        || matches!(
            snapshot.status,
            GraphSnapshotStatus::Invalid | GraphSnapshotStatus::Archived
        )
    {
        return snapshot_graph_feature_unavailable_report(
            source,
            options,
            "graph_snapshot_unusable",
            "medium",
            format!(
                "Graph snapshot {} has graph type {} and status {}.",
                snapshot.id,
                snapshot.graph_type.as_str(),
                snapshot.status.as_str()
            ),
            "ee graph centrality-refresh",
        );
    }

    let mut degraded = Vec::new();
    if snapshot.status == GraphSnapshotStatus::Stale {
        degraded.push(GraphFeatureEnrichmentDegradation {
            code: "graph_snapshot_stale",
            severity: "medium",
            message: "Graph snapshot is marked stale; enrichment may lag source memory links."
                .to_owned(),
            repair: "ee graph centrality-refresh".to_owned(),
        });
    }

    let centrality = match graph_snapshot_centrality_report(snapshot) {
        Ok(centrality) => centrality,
        Err(error) => {
            return snapshot_graph_feature_unavailable_report(
                source,
                options,
                "graph_snapshot_scores_unavailable",
                "medium",
                error.to_string(),
                "ee graph centrality-refresh",
            );
        }
    };

    let mut report = enrich_graph_features_with_source(&centrality, options, source);
    report.degraded.extend(degraded);
    report
}

fn enrich_graph_features_with_source(
    centrality: &CentralityRefreshReport,
    options: &GraphFeatureEnrichmentOptions,
    source: GraphFeatureEnrichmentSource,
) -> GraphFeatureEnrichmentReport {
    if centrality.status != CentralityRefreshStatus::Refreshed {
        return unavailable_graph_feature_report(centrality.status, options, source);
    }

    let pagerank_max = max_finite_score(centrality.scores.iter().map(|score| score.pagerank));
    let betweenness_max = max_finite_score(centrality.scores.iter().map(|score| score.betweenness));
    let pagerank_ranks = centrality_rank_map(&centrality.scores, |score| score.pagerank);
    let betweenness_ranks = centrality_rank_map(&centrality.scores, |score| score.betweenness);

    let mut features: Vec<_> = centrality
        .scores
        .iter()
        .filter_map(|score| {
            enriched_feature_for_score(
                score,
                pagerank_max,
                betweenness_max,
                &pagerank_ranks,
                &betweenness_ranks,
                options,
            )
        })
        .collect();
    features.sort_by(compare_enriched_features);

    let original_count = features.len();
    features.truncate(options.max_features);

    GraphFeatureEnrichmentReport {
        schema: GRAPH_FEATURE_ENRICHMENT_SCHEMA_V1,
        version: env!("CARGO_PKG_VERSION"),
        status: if features.is_empty() {
            GraphFeatureEnrichmentStatus::Empty
        } else {
            GraphFeatureEnrichmentStatus::Enriched
        },
        source_status: centrality.status,
        source,
        limited: features.len() < original_count,
        max_features: options.max_features,
        max_selection_boost: bounded_selection_boost_cap(options.max_selection_boost),
        features,
        degraded: Vec::new(),
    }
}

fn unavailable_graph_feature_report(
    source_status: CentralityRefreshStatus,
    options: &GraphFeatureEnrichmentOptions,
    source: GraphFeatureEnrichmentSource,
) -> GraphFeatureEnrichmentReport {
    let (code, severity, message, repair) = match source_status {
        CentralityRefreshStatus::GraphFeatureDisabled => (
            "graph_feature_disabled",
            "medium",
            "Graph feature enrichment is unavailable because the graph feature is disabled.",
            "Rebuild with `--features graph` or use non-graph retrieval features.",
        ),
        CentralityRefreshStatus::DryRun => (
            "centrality_dry_run",
            "low",
            "Graph centrality refresh was a dry run and did not produce scores.",
            "Run `ee graph centrality-refresh` without `--dry-run` before enrichment.",
        ),
        CentralityRefreshStatus::EmptyGraph => (
            "empty_graph",
            "low",
            "Graph feature enrichment has no memory links to score.",
            "Create memory links or run autolink maintenance before enrichment.",
        ),
        CentralityRefreshStatus::MemoryBudgetRefused => (
            LARGE_GRAPH_UNCACHED_CODE,
            "high",
            "Graph feature enrichment is unavailable because centrality refresh was skipped by the graph memory budget.",
            "raise graph.memory.snapshot_cap_mb or shrink the workspace",
        ),
        CentralityRefreshStatus::Refreshed => (
            "centrality_scores_empty",
            "low",
            "Graph centrality refresh produced no scores.",
            "Rebuild graph centrality after memory links are present.",
        ),
    };

    GraphFeatureEnrichmentReport {
        schema: GRAPH_FEATURE_ENRICHMENT_SCHEMA_V1,
        version: env!("CARGO_PKG_VERSION"),
        status: GraphFeatureEnrichmentStatus::ScoresUnavailable,
        source_status,
        source,
        limited: false,
        max_features: options.max_features,
        max_selection_boost: bounded_selection_boost_cap(options.max_selection_boost),
        features: Vec::new(),
        degraded: vec![GraphFeatureEnrichmentDegradation {
            code,
            severity,
            message: message.to_owned(),
            repair: repair.to_owned(),
        }],
    }
}

fn graph_feature_snapshot_source(
    workspace_id: &str,
    graph_type: GraphSnapshotType,
    snapshot: Option<&StoredGraphSnapshot>,
) -> GraphFeatureEnrichmentSource {
    GraphFeatureEnrichmentSource {
        kind: "graph_snapshot",
        workspace_id: Some(workspace_id.to_owned()),
        graph_type: Some(graph_type.as_str().to_owned()),
        snapshot: snapshot.map(|snapshot| GraphFeatureEnrichmentSnapshot {
            id: snapshot.id.clone(),
            schema_version: snapshot.schema_version.clone(),
            snapshot_version: snapshot.snapshot_version,
            source_generation: snapshot.source_generation,
            status: snapshot.status.as_str().to_owned(),
            content_hash: snapshot.content_hash.clone(),
            created_at: snapshot.created_at.clone(),
        }),
    }
}

fn snapshot_graph_feature_unavailable_report(
    source: GraphFeatureEnrichmentSource,
    options: &GraphFeatureEnrichmentOptions,
    code: &'static str,
    severity: &'static str,
    message: impl Into<String>,
    repair: impl Into<String>,
) -> GraphFeatureEnrichmentReport {
    GraphFeatureEnrichmentReport {
        schema: GRAPH_FEATURE_ENRICHMENT_SCHEMA_V1,
        version: env!("CARGO_PKG_VERSION"),
        status: GraphFeatureEnrichmentStatus::ScoresUnavailable,
        source_status: CentralityRefreshStatus::EmptyGraph,
        source,
        limited: false,
        max_features: options.max_features,
        max_selection_boost: bounded_selection_boost_cap(options.max_selection_boost),
        features: Vec::new(),
        degraded: vec![GraphFeatureEnrichmentDegradation {
            code,
            severity,
            message: message.into(),
            repair: repair.into(),
        }],
    }
}

pub fn graph_snapshot_centrality_report(
    snapshot: &StoredGraphSnapshot,
) -> GraphResult<CentralityRefreshReport> {
    let value: serde_json::Value = serde_json::from_str(&snapshot.metrics_json)
        .map_err(|error| GraphError::json("parse graph snapshot metrics_json", error))?;
    if is_explicit_empty_memory_snapshot(&value)
        && snapshot.node_count == 0
        && snapshot.edge_count == 0
        && snapshot.source_generation == 0
    {
        return Ok(CentralityRefreshReport {
            version: env!("CARGO_PKG_VERSION"),
            status: CentralityRefreshStatus::EmptyGraph,
            pagerank_status: CentralityAlgorithmStatus::Skipped,
            betweenness_status: CentralityAlgorithmStatus::Skipped,
            hits_status: CentralityAlgorithmStatus::Skipped,
            dry_run: false,
            node_count: 0,
            edge_count: 0,
            projection_ms: 0.0,
            pagerank_ms: 0.0,
            betweenness_ms: 0.0,
            hits_ms: 0.0,
            total_ms: 0.0,
            scores: Vec::new(),
            top_pagerank: Vec::new(),
            top_betweenness: Vec::new(),
            top_hubs: Vec::new(),
            top_authorities: Vec::new(),
        });
    }
    let nodes = value
        .get("nodes")
        .or_else(|| value.pointer("/graph/nodes"))
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| GraphError::invalid_snapshot_metrics("missing centrality nodes"))?;

    let mut parsed_nodes = Vec::new();
    for node in nodes {
        let Some(memory_id) = first_string(node, &["memoryId", "id", "nodeId"]) else {
            continue;
        };
        parsed_nodes.push(SnapshotCentralityNode {
            memory_id,
            pagerank: first_number(node, &["pagerank", "pageRank"]),
            betweenness: first_number(node, &["betweenness", "betweennessCentrality"]),
            hub: first_number(node, &["hub", "hubScore"]),
            authority: first_number(node, &["authority", "authorityScore"]),
        });
    }

    if parsed_nodes.is_empty() {
        return Err(GraphError::invalid_snapshot_metrics(
            "missing memory centrality scores",
        ));
    }

    let explicit_pagerank_status = centrality_algorithm_status_from_metrics(&value, "pagerank")?;
    let explicit_betweenness_status =
        centrality_algorithm_status_from_metrics(&value, "betweenness")?;
    let explicit_hits_status = centrality_algorithm_status_from_metrics(&value, "hits")?;
    let mut pagerank_status = explicit_pagerank_status
        .unwrap_or_else(|| infer_single_metric_status(&parsed_nodes, |node| node.pagerank));
    let mut betweenness_status = explicit_betweenness_status
        .unwrap_or_else(|| infer_single_metric_status(&parsed_nodes, |node| node.betweenness));
    let mut hits_status =
        explicit_hits_status.unwrap_or_else(|| infer_hits_metric_status(&parsed_nodes));

    let compute_pagerank =
        explicit_pagerank_status.is_none() && pagerank_status == CentralityAlgorithmStatus::Skipped;
    let compute_betweenness = explicit_betweenness_status.is_none()
        && betweenness_status == CentralityAlgorithmStatus::Skipped;
    let compute_hits =
        explicit_hits_status.is_none() && hits_status == CentralityAlgorithmStatus::Skipped;
    if compute_pagerank || compute_betweenness || compute_hits {
        let computed = compute_centrality_from_snapshot_topology(snapshot)?;
        let computed_by_memory: BTreeMap<_, _> = computed
            .scores
            .into_iter()
            .map(|score| (score.memory_id.clone(), score))
            .collect();
        for node in &mut parsed_nodes {
            let computed_score = computed_by_memory.get(&node.memory_id).ok_or_else(|| {
                GraphError::invalid_snapshot_metrics(format!(
                    "topology centrality omitted memory {}",
                    node.memory_id
                ))
            })?;
            if compute_pagerank {
                node.pagerank = Some(computed_score.pagerank);
            }
            if compute_betweenness {
                node.betweenness = Some(computed_score.betweenness);
            }
            if compute_hits {
                node.hub = Some(computed_score.hub);
                node.authority = Some(computed_score.authority);
            }
        }
        if compute_pagerank {
            pagerank_status = computed.pagerank_status;
        }
        if compute_betweenness {
            betweenness_status = computed.betweenness_status;
        }
        if compute_hits {
            hits_status = computed.hits_status;
        }
    }

    if pagerank_status != CentralityAlgorithmStatus::Computed
        && betweenness_status != CentralityAlgorithmStatus::Computed
        && hits_status != CentralityAlgorithmStatus::Computed
    {
        return Err(GraphError::invalid_snapshot_metrics(
            "missing computed centrality scores",
        ));
    }

    let mut scores_by_memory = BTreeMap::new();
    for node in parsed_nodes {
        let pagerank =
            snapshot_metric_value(node.pagerank, pagerank_status, "pagerank", &node.memory_id)?;
        let betweenness = snapshot_metric_value(
            node.betweenness,
            betweenness_status,
            "betweenness",
            &node.memory_id,
        )?;
        let hub = snapshot_metric_value(node.hub, hits_status, "hub", &node.memory_id)?;
        let authority =
            snapshot_metric_value(node.authority, hits_status, "authority", &node.memory_id)?;
        scores_by_memory.insert(
            node.memory_id.clone(),
            MemoryCentralityScore {
                memory_id: node.memory_id,
                pagerank,
                betweenness,
                hub,
                authority,
            },
        );
    }

    if scores_by_memory.is_empty() {
        return Err(GraphError::invalid_snapshot_metrics(
            "missing memory centrality scores",
        ));
    }

    let mut scores: Vec<_> = scores_by_memory.into_values().collect();
    sort_scores_by_metrics_desc_then_memory_id(
        &mut scores,
        |score| score.pagerank,
        |score| score.betweenness,
    );

    let mut top_pagerank = scores.clone();
    if pagerank_status == CentralityAlgorithmStatus::Computed {
        top_pagerank.truncate(10);
    } else {
        top_pagerank.clear();
    }

    let mut top_betweenness = scores.clone();
    if betweenness_status == CentralityAlgorithmStatus::Computed {
        sort_scores_by_metrics_desc_then_memory_id(
            &mut top_betweenness,
            |score| score.betweenness,
            |score| score.pagerank,
        );
        top_betweenness.truncate(10);
    } else {
        top_betweenness.clear();
    }

    let mut top_hubs = scores.clone();
    if hits_status == CentralityAlgorithmStatus::Computed {
        sort_scores_by_metrics_desc_then_memory_id(
            &mut top_hubs,
            |score| score.hub,
            |score| score.pagerank,
        );
        top_hubs.truncate(10);
    } else {
        top_hubs.clear();
    }

    let mut top_authorities = scores.clone();
    if hits_status == CentralityAlgorithmStatus::Computed {
        sort_scores_by_metrics_desc_then_memory_id(
            &mut top_authorities,
            |score| score.authority,
            |score| score.pagerank,
        );
        top_authorities.truncate(10);
    } else {
        top_authorities.clear();
    }

    Ok(CentralityRefreshReport {
        version: env!("CARGO_PKG_VERSION"),
        status: CentralityRefreshStatus::Refreshed,
        pagerank_status,
        betweenness_status,
        hits_status,
        dry_run: false,
        node_count: snapshot.node_count as usize,
        edge_count: snapshot.edge_count as usize,
        projection_ms: 0.0,
        pagerank_ms: 0.0,
        betweenness_ms: 0.0,
        hits_ms: 0.0,
        total_ms: 0.0,
        scores,
        top_pagerank,
        top_betweenness,
        top_hubs,
        top_authorities,
    })
}

#[derive(Debug)]
struct SnapshotCentralityNode {
    memory_id: String,
    pagerank: Option<f64>,
    betweenness: Option<f64>,
    hub: Option<f64>,
    authority: Option<f64>,
}

fn compute_centrality_from_snapshot_topology(
    snapshot: &StoredGraphSnapshot,
) -> GraphResult<CentralityRefreshReport> {
    let total_start = std::time::Instant::now();
    let projection = graph_snapshot_topology_projection(snapshot)?;
    if projection.node_count == 0 {
        return Ok(CentralityRefreshReport {
            version: env!("CARGO_PKG_VERSION"),
            status: CentralityRefreshStatus::EmptyGraph,
            pagerank_status: CentralityAlgorithmStatus::Skipped,
            betweenness_status: CentralityAlgorithmStatus::Skipped,
            hits_status: CentralityAlgorithmStatus::Skipped,
            dry_run: false,
            node_count: 0,
            edge_count: 0,
            projection_ms: projection.build_ms,
            pagerank_ms: 0.0,
            betweenness_ms: 0.0,
            hits_ms: 0.0,
            total_ms: total_start.elapsed().as_secs_f64() * 1000.0,
            scores: Vec::new(),
            top_pagerank: Vec::new(),
            top_betweenness: Vec::new(),
            top_hubs: Vec::new(),
            top_authorities: Vec::new(),
        });
    }
    compute_centrality_from_projection(&projection, total_start)
}

fn graph_snapshot_topology_projection(
    snapshot: &StoredGraphSnapshot,
) -> GraphResult<MemoryGraphProjection> {
    let build_start = std::time::Instant::now();
    let document = parse_graph_snapshot_metrics(&snapshot.metrics_json)?;
    let mut graph = DiGraph::new(CompatibilityMode::Strict);
    for node in &document.nodes {
        graph.add_node(node.id.as_str());
    }

    let mut edge_count = 0usize;
    for edge in &document.edges {
        let attrs = snapshot_projection_edge_attrs(edge);
        add_projection_edge(&mut graph, &edge.source, &edge.target, attrs.clone())?;
        edge_count = edge_count.saturating_add(1);
        if !edge.directed && edge.source != edge.target {
            add_projection_edge(&mut graph, &edge.target, &edge.source, attrs)?;
            edge_count = edge_count.saturating_add(1);
        }
    }

    Ok(MemoryGraphProjection {
        node_count: graph.nodes_ordered().len(),
        edge_count,
        build_ms: build_start.elapsed().as_secs_f64() * 1000.0,
        snapshot_version: u64::from(snapshot.snapshot_version),
        graph,
    })
}

fn snapshot_projection_edge_attrs(edge: &ParsedGraphEdge) -> AttrMap {
    let mut attrs = AttrMap::new();
    attrs.insert(
        "relation".to_owned(),
        CgseValue::String(edge.relation.clone()),
    );
    attrs
}

fn snapshot_metric_value(
    value: Option<f64>,
    status: CentralityAlgorithmStatus,
    metric: &'static str,
    memory_id: &str,
) -> GraphResult<f64> {
    match value {
        Some(value) if value.is_finite() => Ok(value),
        Some(_) => Err(GraphError::invalid_snapshot_metrics(format!(
            "non-finite {metric} score for {memory_id}"
        ))),
        None if status == CentralityAlgorithmStatus::Computed => {
            Err(GraphError::invalid_snapshot_metrics(format!(
                "missing computed {metric} score for {memory_id}"
            )))
        }
        None => Ok(0.0),
    }
}

fn infer_single_metric_status(
    nodes: &[SnapshotCentralityNode],
    metric: fn(&SnapshotCentralityNode) -> Option<f64>,
) -> CentralityAlgorithmStatus {
    if nodes.iter().any(|node| metric(node).is_some()) {
        CentralityAlgorithmStatus::Computed
    } else {
        CentralityAlgorithmStatus::Skipped
    }
}

fn infer_hits_metric_status(nodes: &[SnapshotCentralityNode]) -> CentralityAlgorithmStatus {
    if nodes
        .iter()
        .any(|node| node.hub.is_some() || node.authority.is_some())
    {
        CentralityAlgorithmStatus::Computed
    } else {
        CentralityAlgorithmStatus::Skipped
    }
}

fn centrality_algorithm_status_from_metrics(
    value: &serde_json::Value,
    algorithm: &str,
) -> GraphResult<Option<CentralityAlgorithmStatus>> {
    let Some(raw_status) = value
        .pointer("/centrality/algorithmStatus")
        .and_then(|statuses| statuses.get(algorithm))
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(None);
    };
    CentralityAlgorithmStatus::from_str(raw_status)
        .map(Some)
        .ok_or_else(|| {
            GraphError::invalid_snapshot_metrics(format!(
                "invalid {algorithm} algorithm status {raw_status:?}"
            ))
        })
}

fn enriched_feature_for_score(
    score: &MemoryCentralityScore,
    pagerank_max: f64,
    betweenness_max: f64,
    pagerank_ranks: &BTreeMap<String, usize>,
    betweenness_ranks: &BTreeMap<String, usize>,
    options: &GraphFeatureEnrichmentOptions,
) -> Option<GraphEnrichedFeature> {
    let pagerank_normalized = normalize_graph_score(score.pagerank, pagerank_max);
    let betweenness_normalized = normalize_graph_score(score.betweenness, betweenness_max);
    let pagerank_contribution = round_score(pagerank_normalized * GRAPH_PAGERANK_WEIGHT);
    let betweenness_contribution = round_score(betweenness_normalized * GRAPH_BETWEENNESS_WEIGHT);
    let combined_score = round_score(
        (pagerank_normalized * GRAPH_PAGERANK_WEIGHT)
            + (betweenness_normalized * GRAPH_BETWEENNESS_WEIGHT),
    );
    if combined_score < options.min_combined_score {
        return None;
    }

    let selection_boost =
        round_score(combined_score * bounded_selection_boost_cap(options.max_selection_boost));
    let pagerank_rank = pagerank_ranks.get(&score.memory_id).copied();
    let betweenness_rank = betweenness_ranks.get(&score.memory_id).copied();
    let labels = graph_feature_labels(
        combined_score,
        pagerank_normalized,
        pagerank_rank,
        betweenness_normalized,
        betweenness_rank,
    );
    let reasons = graph_feature_reasons(
        pagerank_normalized,
        pagerank_rank,
        betweenness_normalized,
        betweenness_rank,
    );
    let metric_components = vec![
        GraphMetricComponent {
            name: "pagerank",
            source_field: "scores[].pagerank",
            raw_score: score.pagerank,
            normalized_score: pagerank_normalized,
            rank: pagerank_rank,
            weight: GRAPH_PAGERANK_WEIGHT,
            contribution: pagerank_contribution,
            formula: "pagerank_contribution = pagerank.normalized * 0.6",
        },
        GraphMetricComponent {
            name: "betweenness",
            source_field: "scores[].betweenness",
            raw_score: score.betweenness,
            normalized_score: betweenness_normalized,
            rank: betweenness_rank,
            weight: GRAPH_BETWEENNESS_WEIGHT,
            contribution: betweenness_contribution,
            formula: "betweenness_contribution = betweenness.normalized * 0.4",
        },
    ];

    Some(GraphEnrichedFeature {
        memory_id: score.memory_id.clone(),
        combined_score,
        selection_boost,
        combined_score_formula: GRAPH_COMBINED_SCORE_FORMULA,
        selection_boost_formula: GRAPH_SELECTION_BOOST_FORMULA,
        pagerank: score.pagerank,
        pagerank_normalized,
        pagerank_rank,
        betweenness: score.betweenness,
        betweenness_normalized,
        betweenness_rank,
        metric_components,
        labels,
        reasons,
    })
}

fn max_finite_score(values: impl Iterator<Item = f64>) -> f64 {
    values
        .filter(|value| value.is_finite())
        .fold(0.0_f64, |a, b| if b.is_nan() { a } else { a.max(b) })
}

fn normalize_graph_score(value: f64, max_value: f64) -> f64 {
    if value.is_finite() && max_value.is_finite() && max_value > 0.0 {
        round_score((value / max_value).clamp(0.0, 1.0))
    } else {
        0.0
    }
}

fn centrality_rank_map(
    scores: &[MemoryCentralityScore],
    score_fn: fn(&MemoryCentralityScore) -> f64,
) -> BTreeMap<String, usize> {
    let mut ranked: Vec<_> = scores
        .iter()
        .filter(|score| score_fn(score).is_finite() && score_fn(score) > 0.0)
        .collect();
    ranked.sort_by(|left, right| {
        score_fn(right)
            .total_cmp(&score_fn(left))
            .then_with(|| compare_ulid_payload_or_lexical(&left.memory_id, &right.memory_id))
    });

    ranked
        .into_iter()
        .enumerate()
        .map(|(index, score)| (score.memory_id.clone(), index + 1))
        .collect()
}

fn graph_feature_labels(
    combined_score: f64,
    pagerank_normalized: f64,
    pagerank_rank: Option<usize>,
    betweenness_normalized: f64,
    betweenness_rank: Option<usize>,
) -> Vec<String> {
    let mut labels = Vec::new();
    if pagerank_rank.is_some_and(|rank| rank <= 3) && pagerank_normalized >= 0.5 {
        labels.push("hub".to_owned());
    }
    if betweenness_rank.is_some_and(|rank| rank <= 3) && betweenness_normalized >= 0.5 {
        labels.push("bridge".to_owned());
    }
    if combined_score >= 0.75 {
        labels.push("high_graph_signal".to_owned());
    } else {
        labels.push("supporting_graph_signal".to_owned());
    }
    labels
}

fn graph_feature_reasons(
    pagerank_normalized: f64,
    pagerank_rank: Option<usize>,
    betweenness_normalized: f64,
    betweenness_rank: Option<usize>,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(rank) = pagerank_rank {
        reasons.push(format!(
            "PageRank rank {rank} with normalized score {:.3}.",
            pagerank_normalized
        ));
    }
    if let Some(rank) = betweenness_rank {
        reasons.push(format!(
            "Betweenness rank {rank} with normalized score {:.3}.",
            betweenness_normalized
        ));
    }
    if reasons.is_empty() {
        reasons.push("Graph signal present but below centrality rank threshold.".to_owned());
    }
    reasons
}

fn bounded_selection_boost_cap(value: f64) -> f64 {
    if value.is_finite() {
        round_score(value.clamp(0.0, 0.2))
    } else {
        0.0
    }
}

fn compare_enriched_features(
    left: &GraphEnrichedFeature,
    right: &GraphEnrichedFeature,
) -> std::cmp::Ordering {
    right
        .selection_boost
        .total_cmp(&left.selection_boost)
        .then_with(|| right.combined_score.total_cmp(&left.combined_score))
        .then_with(|| compare_ulid_payload_or_lexical(&left.memory_id, &right.memory_id))
}

// ============================================================================
// EE-268: Graph Snapshot Version Validation
// ============================================================================

/// Schema for graph snapshot validation reports.
pub const SNAPSHOT_VALIDATION_SCHEMA_V1: &str = "ee.graph.snapshot_validation.v1";

/// Result of snapshot version validation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnapshotValidationResult {
    /// Snapshot is valid and current.
    Valid,
    /// Snapshot is explicitly stale or differs from the current source.
    Stale,
    /// Snapshot content hash does not match recomputed hash.
    HashMismatch,
    /// Snapshot schema version is incompatible.
    SchemaIncompatible,
    /// Snapshot not found for the given criteria.
    NotFound,
    /// Snapshot has been marked as invalid or archived.
    Invalidated,
}

impl SnapshotValidationResult {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Stale => "stale",
            Self::HashMismatch => "hash_mismatch",
            Self::SchemaIncompatible => "schema_incompatible",
            Self::NotFound => "not_found",
            Self::Invalidated => "invalidated",
        }
    }

    #[must_use]
    pub const fn is_usable(self) -> bool {
        matches!(self, Self::Valid)
    }

    #[must_use]
    pub const fn requires_refresh(self) -> bool {
        matches!(self, Self::Stale | Self::HashMismatch | Self::NotFound)
    }
}

impl std::fmt::Display for SnapshotValidationResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Options for validating a graph snapshot.
#[derive(Clone, Debug)]
pub struct SnapshotValidationOptions {
    /// Workspace ID to validate snapshots for.
    pub workspace_id: String,
    /// Graph type to validate.
    pub graph_type: crate::db::GraphSnapshotType,
    /// Current source generation to compare against.
    pub current_generation: u32,
    /// Expected schema version.
    pub expected_schema_version: String,
    /// Whether to verify content hash.
    pub verify_hash: bool,
}

impl Default for SnapshotValidationOptions {
    fn default() -> Self {
        Self {
            workspace_id: String::new(),
            graph_type: crate::db::GraphSnapshotType::MemoryLinks,
            current_generation: 0,
            expected_schema_version: SNAPSHOT_VALIDATION_SCHEMA_V1.to_owned(),
            verify_hash: true,
        }
    }
}

/// Report from validating a graph snapshot.
#[derive(Clone, Debug)]
pub struct SnapshotValidationReport {
    pub schema: &'static str,
    pub version: &'static str,
    pub result: SnapshotValidationResult,
    pub workspace_id: String,
    pub graph_type: String,
    pub snapshot_id: Option<String>,
    pub snapshot_version: Option<u32>,
    pub snapshot_generation: Option<u32>,
    pub current_generation: u32,
    pub generation_delta: Option<i64>,
    pub schema_compatible: bool,
    pub hash_verified: Option<bool>,
    pub repair_hint: Option<String>,
}

impl SnapshotValidationReport {
    #[must_use]
    pub fn not_found(options: &SnapshotValidationOptions) -> Self {
        Self {
            schema: SNAPSHOT_VALIDATION_SCHEMA_V1,
            version: env!("CARGO_PKG_VERSION"),
            result: SnapshotValidationResult::NotFound,
            workspace_id: options.workspace_id.clone(),
            graph_type: options.graph_type.as_str().to_owned(),
            snapshot_id: None,
            snapshot_version: None,
            snapshot_generation: None,
            current_generation: options.current_generation,
            generation_delta: None,
            schema_compatible: false,
            hash_verified: None,
            repair_hint: Some("Run `ee graph centrality-refresh` to create a snapshot.".to_owned()),
        }
    }

    #[must_use]
    pub fn is_usable(&self) -> bool {
        self.result.is_usable()
    }
}

/// Validate a graph snapshot against current state.
pub fn validate_snapshot(
    conn: &crate::db::DbConnection,
    options: &SnapshotValidationOptions,
) -> GraphResult<SnapshotValidationReport> {
    let snapshot = conn
        .get_latest_graph_snapshot(&options.workspace_id, options.graph_type)
        .map_err(|error| GraphError::storage("inspect latest graph snapshot", error))?;

    Ok(validate_stored_snapshot(snapshot.as_ref(), options))
}

fn validate_stored_snapshot(
    snapshot: Option<&StoredGraphSnapshot>,
    options: &SnapshotValidationOptions,
) -> SnapshotValidationReport {
    let Some(snapshot) = snapshot else {
        return SnapshotValidationReport::not_found(options);
    };

    let generation_delta =
        i64::from(options.current_generation) - i64::from(snapshot.source_generation);

    let schema_compatible = snapshot.schema_version == options.expected_schema_version
        || snapshot.schema_version.starts_with("ee.graph.");

    let hash_verified = if options.verify_hash {
        Some(
            graph_snapshot_content_hash(snapshot.graph_type, &snapshot.metrics_json)
                == snapshot.content_hash,
        )
    } else {
        None
    };

    let result = if snapshot.status == GraphSnapshotStatus::Invalid
        || snapshot.status == GraphSnapshotStatus::Archived
    {
        SnapshotValidationResult::Invalidated
    } else if !schema_compatible {
        SnapshotValidationResult::SchemaIncompatible
    } else if hash_verified == Some(false) {
        SnapshotValidationResult::HashMismatch
    } else if snapshot.status == GraphSnapshotStatus::Stale || generation_delta != 0 {
        SnapshotValidationResult::Stale
    } else {
        SnapshotValidationResult::Valid
    };

    let repair_hint = match result {
        SnapshotValidationResult::Valid => None,
        SnapshotValidationResult::Stale => Some(format!(
            "Snapshot source count {} differs from the current count {} or its status is stale. Run `ee graph centrality-refresh`.",
            snapshot.source_generation, options.current_generation
        )),
        SnapshotValidationResult::HashMismatch => {
            Some("Snapshot hash mismatch. Run `ee graph centrality-refresh`.".to_owned())
        }
        SnapshotValidationResult::SchemaIncompatible => Some(format!(
            "Snapshot schema {} is incompatible with {}. Migrate or rebuild.",
            snapshot.schema_version, options.expected_schema_version
        )),
        SnapshotValidationResult::NotFound => {
            Some("Run `ee graph centrality-refresh` to create a snapshot.".to_owned())
        }
        SnapshotValidationResult::Invalidated => {
            Some("Snapshot was invalidated. Run `ee graph centrality-refresh`.".to_owned())
        }
    };

    SnapshotValidationReport {
        schema: SNAPSHOT_VALIDATION_SCHEMA_V1,
        version: env!("CARGO_PKG_VERSION"),
        result,
        workspace_id: options.workspace_id.clone(),
        graph_type: options.graph_type.as_str().to_owned(),
        snapshot_id: Some(snapshot.id.clone()),
        snapshot_version: Some(snapshot.snapshot_version),
        snapshot_generation: Some(snapshot.source_generation),
        current_generation: options.current_generation,
        generation_delta: Some(generation_delta),
        schema_compatible,
        hash_verified,
        repair_hint,
    }
}

pub(crate) struct MemoryLinkSnapshotInspection {
    pub validation: SnapshotValidationReport,
    /// Older snapshots did not persist their filters. Equal row counts cannot
    /// establish freshness for those snapshots, so callers must say unknown.
    pub source_selection_known: bool,
}

/// Inspect the exact source projection without running graph algorithms.
/// A caller's read snapshot is preserved; otherwise this inspection owns one.
/// Publication and inspection share edge serialization, filters,
/// and mesh visibility; link counts alone cannot detect weight/endpoint edits.
pub(crate) fn inspect_memory_link_snapshot(
    conn: &DbConnection,
    workspace_id: &str,
) -> GraphResult<MemoryLinkSnapshotInspection> {
    let source_snapshot = GraphReadSnapshot::begin_or_borrow(conn)?;
    let snapshot = conn
        .get_latest_graph_snapshot(workspace_id, GraphSnapshotType::MemoryLinks)
        .map_err(|error| GraphError::storage("inspect latest graph snapshot", error))?;
    let inspection = inspect_stored_memory_link_snapshot(conn, workspace_id, snapshot.as_ref())?;
    source_snapshot.finish()?;
    Ok(inspection)
}

/// Validate the exact snapshot a consumer will use, without selecting it again.
/// Callers that select the snapshot separately should hold one read transaction.
/// A persisted `valid` status alone cannot detect subsequent link edits.
pub(crate) fn inspect_stored_memory_link_snapshot(
    conn: &DbConnection,
    workspace_id: &str,
    snapshot: Option<&StoredGraphSnapshot>,
) -> GraphResult<MemoryLinkSnapshotInspection> {
    inspect_memory_link_sources(conn, workspace_id, snapshot).map(|(inspection, _)| inspection)
}

/// Return the same admitted links that were compared with the stored edges.
/// A consumer building a graph from them must first check the inspection.
pub(crate) fn inspect_memory_link_sources(
    conn: &DbConnection,
    workspace_id: &str,
    snapshot: Option<&StoredGraphSnapshot>,
) -> GraphResult<(MemoryLinkSnapshotInspection, Vec<StoredMemoryLink>)> {
    let source_snapshot = GraphReadSnapshot::begin_or_borrow(conn)?;
    if snapshot.is_some_and(|snapshot| {
        snapshot.workspace_id != workspace_id
            || snapshot.graph_type != GraphSnapshotType::MemoryLinks
    }) {
        return Err(GraphError::invalid_snapshot_metrics(
            "graph snapshot does not belong to the requested workspace and projection",
        ));
    }
    let mut options = SnapshotValidationOptions {
        workspace_id: workspace_id.to_owned(),
        graph_type: GraphSnapshotType::MemoryLinks,
        expected_schema_version: GRAPH_EXPORT_SCHEMA_V1.to_owned(),
        ..SnapshotValidationOptions::default()
    };
    let metrics = snapshot
        .map(|snapshot| serde_json::from_str::<serde_json::Value>(&snapshot.metrics_json))
        .transpose()
        .map_err(|error| GraphError::json("read graph snapshot projection", error))?;
    let projection = metrics
        .as_ref()
        .and_then(|metrics| metrics.get("sourceProjection"))
        .cloned()
        .map(serde_json::from_value::<ProjectionOptions>)
        .transpose()
        .map_err(|error| GraphError::json("read graph source selection", error))?;
    if projection.is_some()
        && metrics
            .as_ref()
            .and_then(|metrics| metrics.get("schema"))
            .and_then(serde_json::Value::as_str)
            != Some("ee.graph.snapshot.metrics.v2")
    {
        return Err(GraphError::invalid_snapshot_metrics(
            "source projection requires graph snapshot metrics v2",
        ));
    }

    if let Some(snapshot) = snapshot
        && projection.is_none()
    {
        // Do not assume that a legacy snapshot used today's default filters.
        // Its status and bytes remain checkable; its exact source is unknown.
        options.current_generation = snapshot.source_generation;
        let mut validation = validate_stored_snapshot(Some(snapshot), &options);
        validation.generation_delta = None;
        source_snapshot.finish()?;
        return Ok((
            MemoryLinkSnapshotInspection {
                validation,
                source_selection_known: false,
            },
            Vec::new(),
        ));
    }

    let projection = projection.unwrap_or_default();
    if !projection.min_weight.is_none_or(f32::is_finite)
        || !projection.min_confidence.is_none_or(f32::is_finite)
    {
        return Err(GraphError::invalid_snapshot_metrics(
            "graph source projection thresholds must be finite",
        ));
    }
    let links = graph_projection_links_in_scope(conn, Some(workspace_id), &projection)?;
    options.current_generation =
        u32::try_from(links.len()).map_err(|_| GraphError::NumericOverflow {
            field: "source link count",
            value: links.len().to_string(),
        })?;
    let mut validation = validate_stored_snapshot(snapshot, &options);
    if validation.result == SnapshotValidationResult::Valid
        && let Some(metrics) = metrics.as_ref()
    {
        let expected = graph_snapshot_edges(&links);
        let matches = metrics
            .get("edges")
            .and_then(serde_json::Value::as_array)
            .zip(
                metrics
                    .get("graph")
                    .and_then(|graph| graph.get("edges"))
                    .and_then(serde_json::Value::as_array),
            )
            .is_some_and(|(top, nested)| {
                canonical_graph_edges(top) == canonical_graph_edges(&expected)
                    && canonical_graph_edges(nested) == canonical_graph_edges(&expected)
            });
        if !matches {
            validation.result = SnapshotValidationResult::Stale;
            validation.repair_hint = Some(
                "Snapshot links differ from the current source projection. Run `ee graph centrality-refresh`."
                    .to_owned(),
            );
        }
    }
    source_snapshot.finish()?;
    Ok((
        MemoryLinkSnapshotInspection {
            validation,
            source_selection_known: true,
        },
        links,
    ))
}

fn canonical_graph_edges(edges: &[serde_json::Value]) -> Vec<&serde_json::Value> {
    let mut edges: Vec<_> = edges.iter().collect();
    edges.sort_by(|left, right| {
        left.get("id")
            .and_then(serde_json::Value::as_str)
            .cmp(&right.get("id").and_then(serde_json::Value::as_str))
    });
    edges
}

fn is_explicit_empty_typed_snapshot(value: &serde_json::Value) -> bool {
    value.get("schema").and_then(serde_json::Value::as_str) == Some("ee.graph.snapshot.metrics.v1")
        && matches!(
            value.get("graphType").and_then(serde_json::Value::as_str),
            Some("causal_evidence" | "revision_dag" | "rule_provenance" | "contradiction_subgraph")
        )
        && value
            .pointer("/centrality/status")
            .and_then(serde_json::Value::as_str)
            == Some("not_applicable")
        && ["/nodes", "/edges", "/graph/nodes", "/graph/edges"]
            .into_iter()
            .all(|path| {
                value
                    .pointer(path)
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty)
            })
}

fn is_explicit_empty_memory_snapshot(value: &serde_json::Value) -> bool {
    value.get("schema").and_then(serde_json::Value::as_str) == Some("ee.graph.snapshot.metrics.v2")
        && value.get("graphType").and_then(serde_json::Value::as_str) == Some("memory_links")
        && value
            .pointer("/centrality/status")
            .and_then(serde_json::Value::as_str)
            == Some("empty_graph")
        && ["/nodes", "/edges", "/graph/nodes", "/graph/edges"]
            .into_iter()
            .all(|path| {
                value
                    .pointer(path)
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(Vec::is_empty)
            })
}

// ============================================================================
// EE-169: Mermaid Export From Graph Snapshots
// ============================================================================

/// Schema for graph snapshot export reports.
pub const GRAPH_EXPORT_SCHEMA_V1: &str = "ee.graph.export.v1";

/// Supported graph export artifact formats.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphExportFormat {
    Mermaid,
}

impl GraphExportFormat {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mermaid => "mermaid",
        }
    }

    #[must_use]
    pub const fn media_type(self) -> &'static str {
        match self {
            Self::Mermaid => "text/vnd.mermaid",
        }
    }
}

/// Status of a graph export operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphExportStatus {
    Exported,
    NoSnapshot,
    UnusableSnapshot,
    UnsupportedSnapshot,
}

impl GraphExportStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exported => "exported",
            Self::NoSnapshot => "no_snapshot",
            Self::UnusableSnapshot => "unusable_snapshot",
            Self::UnsupportedSnapshot => "unsupported_snapshot",
        }
    }
}

/// Options for exporting a graph snapshot.
#[derive(Clone, Debug)]
pub struct GraphExportOptions {
    pub workspace_id: String,
    pub graph_type: GraphSnapshotType,
    pub snapshot_id: Option<String>,
    pub format: GraphExportFormat,
}

impl Default for GraphExportOptions {
    fn default() -> Self {
        Self {
            workspace_id: String::new(),
            graph_type: GraphSnapshotType::MemoryLinks,
            snapshot_id: None,
            format: GraphExportFormat::Mermaid,
        }
    }
}

/// Snapshot metadata included in export reports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphExportSnapshot {
    pub id: String,
    pub schema_version: String,
    pub snapshot_version: u32,
    pub source_generation: u32,
    pub status: String,
    pub content_hash: String,
    pub created_at: String,
}

/// Machine-readable degraded metadata for export reports.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphExportDegradation {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: String,
    pub repair: String,
}

fn aggregate_graph_export_degraded(
    degraded: &[GraphExportDegradation],
) -> Vec<AggregatedDegradation> {
    aggregate_degraded_entries(degraded.iter().map(|entry| {
        DegradationAggregationInput::new(
            "graph_export",
            entry.code,
            entry.severity,
            entry.message.clone(),
            entry.repair.clone(),
        )
    }))
}

/// Report from exporting a graph snapshot.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphExportReport {
    pub schema: &'static str,
    pub version: &'static str,
    pub status: GraphExportStatus,
    pub format: GraphExportFormat,
    pub workspace_id: String,
    pub graph_type: String,
    pub snapshot: Option<GraphExportSnapshot>,
    pub node_count: usize,
    pub edge_count: usize,
    pub diagram: String,
    pub degraded: Vec<GraphExportDegradation>,
}

impl GraphExportReport {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        let snapshot = self.snapshot.as_ref().map(|snapshot| {
            serde_json::json!({
                "id": snapshot.id,
                "schemaVersion": snapshot.schema_version,
                "snapshotVersion": snapshot.snapshot_version,
                "sourceGeneration": snapshot.source_generation,
                "status": snapshot.status,
                "contentHash": snapshot.content_hash,
                "createdAt": snapshot.created_at,
            })
        });

        let degraded = aggregate_graph_export_degraded(&self.degraded);

        serde_json::json!({
            "command": "graph export",
            "version": self.version,
            "status": self.status.as_str(),
            "format": self.format.as_str(),
            "workspaceId": self.workspace_id,
            "graphType": self.graph_type,
            "snapshot": snapshot,
            "graph": {
                "nodeCount": self.node_count,
                "edgeCount": self.edge_count,
            },
            "artifact": {
                "mediaType": self.format.media_type(),
                "content": self.diagram,
            },
            "degraded": degraded,
        })
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        if self.status == GraphExportStatus::Exported {
            return self.diagram.clone();
        }

        let mut output = String::new();
        output.push_str("Graph export did not produce a live graph diagram.\n\n");
        output.push_str(&format!("Status: {}\n", self.status.as_str()));
        for degraded in &self.degraded {
            output.push_str(&format!("{}: {}\n", degraded.code, degraded.message));
            output.push_str(&format!("Next: {}\n", degraded.repair));
        }
        output
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ParsedGraphNode {
    id: String,
    label: String,
}

#[derive(Clone, Debug, PartialEq)]
struct ParsedGraphEdge {
    source: String,
    target: String,
    relation: String,
    label: String,
    directed: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct ParsedGraphDocument {
    nodes: Vec<ParsedGraphNode>,
    edges: Vec<ParsedGraphEdge>,
}

/// Export the selected graph snapshot as a deterministic artifact.
pub fn export_graph_snapshot(
    conn: &DbConnection,
    options: &GraphExportOptions,
) -> GraphResult<GraphExportReport> {
    let snapshot = if let Some(snapshot_id) = &options.snapshot_id {
        conn.get_graph_snapshot(snapshot_id)
            .map_err(|error| GraphError::storage("query graph snapshot", error))?
            .filter(|snapshot| snapshot.workspace_id == options.workspace_id)
    } else {
        conn.get_latest_graph_snapshot(&options.workspace_id, options.graph_type)
            .map_err(|error| GraphError::storage("inspect latest graph snapshot", error))?
    };

    let Some(snapshot) = snapshot else {
        return Ok(no_snapshot_report(options));
    };

    if matches!(
        snapshot.status,
        GraphSnapshotStatus::Invalid | GraphSnapshotStatus::Archived
    ) {
        return Ok(unusable_snapshot_report(options, &snapshot));
    }

    let mut degraded = Vec::new();
    if snapshot.status == GraphSnapshotStatus::Stale {
        degraded.push(GraphExportDegradation {
            code: "graph_snapshot_stale",
            severity: "medium",
            message: "Graph snapshot is marked stale; exported diagram may lag source data."
                .to_owned(),
            repair: "ee graph centrality-refresh".to_owned(),
        });
    }

    let parsed = match parse_graph_snapshot_metrics(&snapshot.metrics_json) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Ok(unsupported_snapshot_report(
                options,
                &snapshot,
                error.to_string(),
            ));
        }
    };
    let diagram = render_mermaid_graph(&parsed);

    Ok(GraphExportReport {
        schema: GRAPH_EXPORT_SCHEMA_V1,
        version: env!("CARGO_PKG_VERSION"),
        status: GraphExportStatus::Exported,
        format: options.format,
        workspace_id: options.workspace_id.clone(),
        graph_type: options.graph_type.as_str().to_owned(),
        snapshot: Some(snapshot_metadata(&snapshot)),
        node_count: parsed.nodes.len(),
        edge_count: parsed.edges.len(),
        diagram,
        degraded,
    })
}

fn no_snapshot_report(options: &GraphExportOptions) -> GraphExportReport {
    GraphExportReport {
        schema: GRAPH_EXPORT_SCHEMA_V1,
        version: env!("CARGO_PKG_VERSION"),
        status: GraphExportStatus::NoSnapshot,
        format: options.format,
        workspace_id: options.workspace_id.clone(),
        graph_type: options.graph_type.as_str().to_owned(),
        snapshot: None,
        node_count: 0,
        edge_count: 0,
        diagram: degraded_mermaid_node("graph snapshot not found"),
        degraded: vec![GraphExportDegradation {
            code: "graph_snapshot_missing",
            severity: "medium",
            message: "No graph snapshot exists for the selected workspace and graph type."
                .to_owned(),
            repair: "ee graph centrality-refresh".to_owned(),
        }],
    }
}

fn unusable_snapshot_report(
    options: &GraphExportOptions,
    snapshot: &StoredGraphSnapshot,
) -> GraphExportReport {
    GraphExportReport {
        schema: GRAPH_EXPORT_SCHEMA_V1,
        version: env!("CARGO_PKG_VERSION"),
        status: GraphExportStatus::UnusableSnapshot,
        format: options.format,
        workspace_id: options.workspace_id.clone(),
        graph_type: options.graph_type.as_str().to_owned(),
        snapshot: Some(snapshot_metadata(snapshot)),
        node_count: snapshot.node_count as usize,
        edge_count: snapshot.edge_count as usize,
        diagram: degraded_mermaid_node("graph snapshot is not exportable"),
        degraded: vec![GraphExportDegradation {
            code: "graph_snapshot_unusable",
            severity: "medium",
            message: format!(
                "Graph snapshot {} has status {}.",
                snapshot.id,
                snapshot.status.as_str()
            ),
            repair: "ee graph centrality-refresh".to_owned(),
        }],
    }
}

fn unsupported_snapshot_report(
    options: &GraphExportOptions,
    snapshot: &StoredGraphSnapshot,
    message: String,
) -> GraphExportReport {
    GraphExportReport {
        schema: GRAPH_EXPORT_SCHEMA_V1,
        version: env!("CARGO_PKG_VERSION"),
        status: GraphExportStatus::UnsupportedSnapshot,
        format: options.format,
        workspace_id: options.workspace_id.clone(),
        graph_type: options.graph_type.as_str().to_owned(),
        snapshot: Some(snapshot_metadata(snapshot)),
        node_count: snapshot.node_count as usize,
        edge_count: snapshot.edge_count as usize,
        diagram: degraded_mermaid_node("graph snapshot has no exportable topology"),
        degraded: vec![GraphExportDegradation {
            code: "graph_snapshot_topology_unavailable",
            severity: "medium",
            message: format!("Graph snapshot topology is unavailable: {message}"),
            repair: "Regenerate a graph snapshot that includes nodes and edges.".to_owned(),
        }],
    }
}

fn snapshot_metadata(snapshot: &StoredGraphSnapshot) -> GraphExportSnapshot {
    GraphExportSnapshot {
        id: snapshot.id.clone(),
        schema_version: snapshot.schema_version.clone(),
        snapshot_version: snapshot.snapshot_version,
        source_generation: snapshot.source_generation,
        status: snapshot.status.as_str().to_owned(),
        content_hash: snapshot.content_hash.clone(),
        created_at: snapshot.created_at.clone(),
    }
}

fn parse_graph_snapshot_metrics(metrics_json: &str) -> GraphResult<ParsedGraphDocument> {
    let value: serde_json::Value = serde_json::from_str(metrics_json)
        .map_err(|error| GraphError::json("parse graph snapshot metrics_json", error))?;

    let node_values = value
        .get("nodes")
        .or_else(|| value.pointer("/graph/nodes"))
        .and_then(serde_json::Value::as_array);
    let edge_values = value
        .get("edges")
        .or_else(|| value.pointer("/graph/edges"))
        .and_then(serde_json::Value::as_array);

    let mut nodes_by_id: BTreeMap<String, ParsedGraphNode> = BTreeMap::new();
    if let Some(nodes) = node_values {
        for node in nodes {
            if let Some(id) = first_string(node, &["id", "nodeId", "memoryId"]) {
                let label =
                    first_string(node, &["label", "title", "name"]).unwrap_or_else(|| id.clone());
                nodes_by_id.insert(id.clone(), ParsedGraphNode { id, label });
            }
        }
    }

    let mut edges = Vec::new();
    if let Some(edge_values) = edge_values {
        for edge in edge_values {
            let source = first_string(
                edge,
                &["source", "src", "from", "sourceMemoryId", "srcMemoryId"],
            )
            .ok_or_else(|| GraphError::invalid_snapshot_metrics("edge missing source field"))?;
            let target = first_string(
                edge,
                &["target", "dst", "to", "targetMemoryId", "dstMemoryId"],
            )
            .ok_or_else(|| GraphError::invalid_snapshot_metrics("edge missing target field"))?;
            let relation = first_string(edge, &["relation", "kind", "type"])
                .unwrap_or_else(|| "related".to_owned());
            let label = first_string(edge, &["label", "title"]).unwrap_or_else(|| relation.clone());
            let directed = first_bool(edge, &["directed"]).unwrap_or(true);

            nodes_by_id
                .entry(source.clone())
                .or_insert_with(|| ParsedGraphNode {
                    id: source.clone(),
                    label: source.clone(),
                });
            nodes_by_id
                .entry(target.clone())
                .or_insert_with(|| ParsedGraphNode {
                    id: target.clone(),
                    label: target.clone(),
                });

            edges.push(ParsedGraphEdge {
                source,
                target,
                relation,
                label,
                directed,
            });
        }
    }

    if nodes_by_id.is_empty()
        && edges.is_empty()
        && !is_explicit_empty_memory_snapshot(&value)
        && !is_explicit_empty_typed_snapshot(&value)
    {
        return Err(GraphError::invalid_snapshot_metrics(
            "missing nodes or edges",
        ));
    }

    edges.sort_by(|a, b| {
        a.source
            .cmp(&b.source)
            .then_with(|| a.target.cmp(&b.target))
            .then_with(|| a.relation.cmp(&b.relation))
            .then_with(|| a.label.cmp(&b.label))
    });

    Ok(ParsedGraphDocument {
        nodes: nodes_by_id.into_values().collect(),
        edges,
    })
}

fn first_string(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    first_string_at(value, keys).or_else(|| {
        value
            .get("attrs")
            .and_then(|attrs| first_string_at(attrs, keys))
    })
}

fn first_string_at(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|key| value.get(*key))
        .find_map(|candidate| candidate.as_str().map(ToOwned::to_owned))
}

fn first_bool(value: &serde_json::Value, keys: &[&str]) -> Option<bool> {
    first_bool_at(value, keys).or_else(|| {
        value
            .get("attrs")
            .and_then(|attrs| first_bool_at(attrs, keys))
    })
}

fn first_bool_at(value: &serde_json::Value, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .filter_map(|key| value.get(*key))
        .find_map(serde_json::Value::as_bool)
}

fn first_number(value: &serde_json::Value, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .filter_map(|key| value.get(*key))
        .find_map(serde_json::Value::as_f64)
}

fn render_mermaid_graph(document: &ParsedGraphDocument) -> String {
    let mut node_names = BTreeMap::new();
    let mut output = String::from("flowchart TD\n");

    for (index, node) in document.nodes.iter().enumerate() {
        let node_name = format!("n{}", index + 1);
        node_names.insert(node.id.clone(), node_name.clone());
        output.push_str(&format!(
            "  {}[\"{}\"]\n",
            node_name,
            escape_mermaid_text(&node.label)
        ));
    }

    for edge in &document.edges {
        let Some(source) = node_names.get(&edge.source) else {
            continue;
        };
        let Some(target) = node_names.get(&edge.target) else {
            continue;
        };
        let arrow = if edge.directed { "-->" } else { "---" };
        output.push_str(&format!(
            "  {} {}|{}| {}\n",
            source,
            arrow,
            escape_mermaid_text(&edge.label),
            target
        ));
    }

    output
}

fn degraded_mermaid_node(message: &str) -> String {
    format!(
        "flowchart TD\n  unavailable[\"{}\"]\n",
        escape_mermaid_text(message)
    )
}

fn escape_mermaid_text(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace(['\n', '\r'], " ")
}

// ============================================================================
// EE-166: Memory Graph Neighborhood
// ============================================================================

/// Schema for graph neighborhood reports.
pub const GRAPH_NEIGHBORHOOD_SCHEMA_V1: &str = "ee.graph.neighborhood.v1";

/// Direction filter for memory-link neighborhood queries.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphNeighborhoodDirection {
    Incoming,
    Outgoing,
    Both,
}

impl GraphNeighborhoodDirection {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incoming => "incoming",
            Self::Outgoing => "outgoing",
            Self::Both => "both",
        }
    }
}

/// Status of a memory-link neighborhood query.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphNeighborhoodStatus {
    Found,
    Empty,
}

impl GraphNeighborhoodStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Found => "found",
            Self::Empty => "empty",
        }
    }
}

/// Direction of an edge relative to the requested memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum RelativeNeighborhoodDirection {
    Incoming,
    Outgoing,
    Undirected,
    SelfLoop,
}

impl RelativeNeighborhoodDirection {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incoming => "incoming",
            Self::Outgoing => "outgoing",
            Self::Undirected => "undirected",
            Self::SelfLoop => "self_loop",
        }
    }
}

/// Options for querying the source-of-truth memory-link neighborhood.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphNeighborhoodOptions {
    pub memory_id: String,
    pub direction: GraphNeighborhoodDirection,
    pub relation: Option<crate::db::MemoryLinkRelation>,
    pub limit: Option<usize>,
}

impl GraphNeighborhoodOptions {
    #[must_use]
    pub fn new(memory_id: impl Into<String>) -> Self {
        Self {
            memory_id: memory_id.into(),
            direction: GraphNeighborhoodDirection::Both,
            relation: None,
            limit: None,
        }
    }
}

/// Node included in a graph neighborhood report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphNeighborhoodNode {
    pub memory_id: String,
    pub role: &'static str,
}

/// Edge included in a graph neighborhood report.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphNeighborhoodEdge {
    pub link_id: String,
    pub src_memory_id: String,
    pub dst_memory_id: String,
    pub neighbor_memory_id: String,
    pub relation: String,
    pub relative_direction: RelativeNeighborhoodDirection,
    pub directed: bool,
    pub weight: f32,
    pub confidence: f32,
    pub evidence_count: u32,
    pub source: String,
    pub created_at: String,
    pub origin: GraphProjectionEdgeOrigin,
}

/// Report returned by graph neighborhood queries.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphNeighborhoodReport {
    pub schema: &'static str,
    pub version: &'static str,
    pub status: GraphNeighborhoodStatus,
    pub memory_id: String,
    pub direction: GraphNeighborhoodDirection,
    pub relation: Option<String>,
    pub limit: Option<usize>,
    pub limited: bool,
    pub nodes: Vec<GraphNeighborhoodNode>,
    pub edges: Vec<GraphNeighborhoodEdge>,
}

impl GraphNeighborhoodReport {
    #[must_use]
    pub fn data_json(&self) -> serde_json::Value {
        let nodes: Vec<_> = self
            .nodes
            .iter()
            .map(|node| {
                serde_json::json!({
                    "memoryId": node.memory_id,
                    "role": node.role,
                })
            })
            .collect();
        let edges: Vec<_> = self
            .edges
            .iter()
            .map(|edge| {
                serde_json::json!({
                    "linkId": edge.link_id,
                    "srcMemoryId": edge.src_memory_id,
                    "dstMemoryId": edge.dst_memory_id,
                    "neighborMemoryId": edge.neighbor_memory_id,
                    "relation": edge.relation,
                    "relativeDirection": edge.relative_direction.as_str(),
                    "directed": edge.directed,
                    "weight": score_json(f64::from(edge.weight)),
                    "confidence": score_json(f64::from(edge.confidence)),
                    "evidenceCount": edge.evidence_count,
                    "source": edge.source,
                    "createdAt": edge.created_at,
                    "origin": edge.origin.data_json(),
                })
            })
            .collect();

        serde_json::json!({
            "schema": self.schema,
            "command": "graph neighborhood",
            "version": self.version,
            "status": self.status.as_str(),
            "memoryId": self.memory_id,
            "direction": self.direction.as_str(),
            "relation": self.relation,
            "limit": self.limit,
            "limited": self.limited,
            "graph": {
                "nodeCount": self.nodes.len(),
                "edgeCount": self.edges.len(),
                "neighborCount": self.nodes.iter().filter(|node| node.role == "neighbor").count(),
            },
            "nodes": nodes,
            "edges": edges,
        })
    }

    #[must_use]
    pub fn human_summary(&self) -> String {
        let mut output = format!(
            "Neighborhood for {}: {} edge(s), {} neighbor(s)\n",
            self.memory_id,
            self.edges.len(),
            self.nodes
                .iter()
                .filter(|node| node.role == "neighbor")
                .count()
        );
        for edge in &self.edges {
            let origin = if edge.origin.origin_kind == "remote_cached" {
                format!(
                    ", origin={}",
                    edge.origin
                        .origin_node
                        .as_deref()
                        .unwrap_or("remote_cached")
                )
            } else {
                String::new()
            };
            output.push_str(&format!(
                "  {} {} {} via {} ({:.3}/{:.3}{origin})\n",
                edge.relative_direction.as_str(),
                edge.src_memory_id,
                edge.dst_memory_id,
                edge.relation,
                edge.weight,
                edge.confidence
            ));
        }
        output
    }
}

/// Query the deterministic memory-link neighborhood for a memory.
///
/// This reads from FrankenSQLite/SQLModel source-of-truth rows and does not
/// require the optional FrankenNetworkX feature or mutate graph snapshots.
pub fn graph_neighborhood(
    conn: &DbConnection,
    options: &GraphNeighborhoodOptions,
) -> GraphResult<GraphNeighborhoodReport> {
    let links = conn
        .list_memory_links_for_memory(&options.memory_id, options.relation)
        .map_err(|error| GraphError::storage("query memory-link neighborhood", error))?;

    let mut edges =
        graph_neighborhood_edges_from_links(&options.memory_id, options.direction, links.iter());

    let original_edge_count = edges.len();
    if let Some(limit) = options.limit {
        edges.truncate(limit);
    }

    let mut nodes = Vec::new();
    nodes.push(GraphNeighborhoodNode {
        memory_id: options.memory_id.clone(),
        role: "center",
    });
    nodes.extend(neighborhood_nodes(&edges));

    Ok(GraphNeighborhoodReport {
        schema: GRAPH_NEIGHBORHOOD_SCHEMA_V1,
        version: env!("CARGO_PKG_VERSION"),
        status: if edges.is_empty() {
            GraphNeighborhoodStatus::Empty
        } else {
            GraphNeighborhoodStatus::Found
        },
        memory_id: options.memory_id.clone(),
        direction: options.direction,
        relation: options
            .relation
            .map(|relation| relation.as_str().to_owned()),
        limit: options.limit,
        limited: edges.len() < original_edge_count,
        nodes,
        edges,
    })
}

/// Convert preloaded source-of-truth memory links into neighborhood edges.
///
/// This preserves the public `graph neighborhood` direction, redaction, and
/// deterministic sorting semantics for callers that batch-load adjacency.
pub fn graph_neighborhood_edges_from_links<'a>(
    memory_id: &str,
    direction: GraphNeighborhoodDirection,
    links: impl IntoIterator<Item = &'a crate::db::StoredMemoryLink>,
) -> Vec<GraphNeighborhoodEdge> {
    let mut edges: Vec<GraphNeighborhoodEdge> = links
        .into_iter()
        .filter(|link| memory_link_mesh_metadata_visible(link.metadata_json.as_deref()))
        .filter_map(|link| neighborhood_edge_for_link(memory_id, direction, link))
        .collect();
    edges.sort_by(compare_neighborhood_edges);
    edges
}

fn neighborhood_edge_for_link(
    memory_id: &str,
    direction: GraphNeighborhoodDirection,
    link: &crate::db::StoredMemoryLink,
) -> Option<GraphNeighborhoodEdge> {
    let relative_direction = relative_direction_for(memory_id, link)?;
    if !direction_includes(direction, relative_direction) {
        return None;
    }

    Some(GraphNeighborhoodEdge {
        link_id: link.id.clone(),
        src_memory_id: link.src_memory_id.clone(),
        dst_memory_id: link.dst_memory_id.clone(),
        neighbor_memory_id: neighbor_memory_id(memory_id, link),
        relation: link.relation.clone(),
        relative_direction,
        directed: link.directed,
        weight: link.weight,
        confidence: link.confidence,
        evidence_count: link.evidence_count,
        source: link.source.clone(),
        created_at: link.created_at.clone(),
        origin: graph_projection_edge_origin(link.metadata_json.as_deref()),
    })
}

fn relative_direction_for(
    memory_id: &str,
    link: &crate::db::StoredMemoryLink,
) -> Option<RelativeNeighborhoodDirection> {
    if link.src_memory_id == memory_id && link.dst_memory_id == memory_id {
        return Some(RelativeNeighborhoodDirection::SelfLoop);
    }
    if !link.directed && (link.src_memory_id == memory_id || link.dst_memory_id == memory_id) {
        return Some(RelativeNeighborhoodDirection::Undirected);
    }
    if link.src_memory_id == memory_id {
        return Some(RelativeNeighborhoodDirection::Outgoing);
    }
    if link.dst_memory_id == memory_id {
        return Some(RelativeNeighborhoodDirection::Incoming);
    }
    None
}

fn direction_includes(
    requested: GraphNeighborhoodDirection,
    relative: RelativeNeighborhoodDirection,
) -> bool {
    match requested {
        GraphNeighborhoodDirection::Both => true,
        GraphNeighborhoodDirection::Incoming => matches!(
            relative,
            RelativeNeighborhoodDirection::Incoming
                | RelativeNeighborhoodDirection::Undirected
                | RelativeNeighborhoodDirection::SelfLoop
        ),
        GraphNeighborhoodDirection::Outgoing => matches!(
            relative,
            RelativeNeighborhoodDirection::Outgoing
                | RelativeNeighborhoodDirection::Undirected
                | RelativeNeighborhoodDirection::SelfLoop
        ),
    }
}

fn neighbor_memory_id(memory_id: &str, link: &crate::db::StoredMemoryLink) -> String {
    if link.src_memory_id == memory_id {
        link.dst_memory_id.clone()
    } else {
        link.src_memory_id.clone()
    }
}

fn neighborhood_nodes(edges: &[GraphNeighborhoodEdge]) -> Vec<GraphNeighborhoodNode> {
    edges
        .iter()
        .map(|edge| edge.neighbor_memory_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|memory_id| GraphNeighborhoodNode {
            memory_id,
            role: "neighbor",
        })
        .collect()
}

fn compare_neighborhood_edges(
    left: &GraphNeighborhoodEdge,
    right: &GraphNeighborhoodEdge,
) -> std::cmp::Ordering {
    left.relative_direction
        .cmp(&right.relative_direction)
        .then_with(|| {
            compare_ulid_payload_or_lexical(&left.neighbor_memory_id, &right.neighbor_memory_id)
        })
        .then_with(|| left.relation.cmp(&right.relation))
        .then_with(|| compare_ulid_payload_or_lexical(&left.src_memory_id, &right.src_memory_id))
        .then_with(|| compare_ulid_payload_or_lexical(&left.dst_memory_id, &right.dst_memory_id))
        .then_with(|| compare_ulid_payload_or_lexical(&left.link_id, &right.link_id))
}

#[cfg(test)]
pub(crate) use tests::snapshot_storage_fixture;

#[cfg(test)]
mod tests {
    use crate::core::graph_audit::{
        RESULT_EVICTED_ACTION, SNAPSHOT_ARCHIVED_ACTION, SNAPSHOT_REFRESHED_ACTION,
        SNAPSHOT_TARGET_TYPE, SnapshotArchivedReason, WITNESS_TARGET_TYPE,
        graph_algorithm_result_audit_target_id,
    };
    use crate::db::{
        CreateCausalEvidenceInput, CreateGraphAlgorithmResultInput, CreateGraphSnapshotInput,
        CreateMemoryInput, CreateMemoryLinkInput, CreateProceduralRuleInput, CreateWorkspaceInput,
        DbConnection, DbError, DbOperation, GraphSnapshotStatus, GraphSnapshotType,
        MemoryLinkRelation, MemoryLinkSource, StoredGraphSnapshot,
    };
    use proptest::prelude::*;
    use proptest::test_runner::Config as ProptestConfig;
    use std::collections::BTreeSet;
    use std::error::Error as _;
    #[cfg(feature = "graph")]
    use std::sync::Mutex;
    use std::sync::{Arc, Barrier};
    #[cfg(feature = "graph")]
    use tracing::subscriber::with_default;
    #[cfg(feature = "graph")]
    use tracing_subscriber::Layer;
    #[cfg(feature = "graph")]
    use tracing_subscriber::layer::{Context, SubscriberExt};
    #[cfg(feature = "graph")]
    use tracing_subscriber::registry::Registry;

    use super::{
        CgseValue, GraphCapabilityName, GraphError, GraphSurface, REQUIRED_GRAPH_ENGINE,
        module_readiness, subsystem_name,
    };
    use crate::models::CapabilityStatus;

    const WORKSPACE_ID: &str = "wsp_01234567890123456789012345";
    const OTHER_WORKSPACE_ID: &str = "wsp_99999999999999999999999999";
    const MEMORY_A: &str = "mem_00000000000000000000000011";
    const MEMORY_B: &str = "mem_00000000000000000000000012";
    const MEMORY_C: &str = "mem_00000000000000000000000013";
    const MEMORY_D: &str = "mem_00000000000000000000000014";
    const MEMORY_E: &str = "mem_00000000000000000000000015";
    const OTHER_MEMORY_A: &str = "mem_00000000000000000000000021";
    const OTHER_MEMORY_B: &str = "mem_00000000000000000000000022";
    const RULE_A: &str = "rule_00000000000000000000000011";
    const RULE_B: &str = "rule_00000000000000000000000012";
    const KARATE_SNAPSHOT_HASH: &str =
        "blake3:a45b1f3ca706d53664f5abdc3ab3b485ed21d28b8dc290c801d9be4d462cf201";
    const KARATE_EDGE_PAIRS: &[(u8, u8)] = &[
        (1, 2),
        (1, 3),
        (1, 4),
        (1, 5),
        (1, 6),
        (1, 7),
        (1, 8),
        (1, 9),
        (1, 11),
        (1, 12),
        (1, 13),
        (1, 14),
        (1, 18),
        (1, 20),
        (1, 22),
        (1, 32),
        (2, 3),
        (2, 4),
        (2, 8),
        (2, 14),
        (2, 18),
        (2, 20),
        (2, 22),
        (2, 31),
        (3, 4),
        (3, 8),
        (3, 9),
        (3, 10),
        (3, 14),
        (3, 28),
        (3, 29),
        (3, 33),
        (4, 8),
        (4, 13),
        (4, 14),
        (5, 7),
        (5, 11),
        (6, 7),
        (6, 11),
        (6, 17),
        (7, 17),
        (9, 31),
        (9, 33),
        (9, 34),
        (10, 34),
        (14, 34),
        (15, 33),
        (15, 34),
        (16, 33),
        (16, 34),
        (19, 33),
        (19, 34),
        (20, 34),
        (21, 33),
        (21, 34),
        (23, 33),
        (23, 34),
        (24, 26),
        (24, 28),
        (24, 30),
        (24, 33),
        (24, 34),
        (25, 26),
        (25, 28),
        (25, 32),
        (26, 32),
        (27, 30),
        (27, 34),
        (28, 34),
        (29, 32),
        (29, 34),
        (30, 33),
        (30, 34),
        (31, 33),
        (31, 34),
        (32, 33),
        (32, 34),
        (33, 34),
    ];

    #[cfg(feature = "graph")]
    #[derive(Clone)]
    pub(super) struct CapturedGraphEvent {
        pub(super) target: String,
        pub(super) fields: std::collections::BTreeMap<String, String>,
    }

    #[cfg(feature = "graph")]
    #[derive(Default, Clone)]
    struct GraphEventCaptureLayer {
        events: Arc<Mutex<Vec<CapturedGraphEvent>>>,
    }

    #[cfg(feature = "graph")]
    impl<S> Layer<S> for GraphEventCaptureLayer
    where
        S: tracing::Subscriber,
    {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            let mut captured = CapturedGraphEvent {
                target: event.metadata().target().to_owned(),
                fields: std::collections::BTreeMap::new(),
            };
            let mut visitor = GraphEventCaptureVisitor {
                fields: &mut captured.fields,
            };
            event.record(&mut visitor);
            self.events
                .lock()
                .expect("graph telemetry capture lock")
                .push(captured);
        }
    }

    #[cfg(feature = "graph")]
    struct GraphEventCaptureVisitor<'a> {
        fields: &'a mut std::collections::BTreeMap<String, String>,
    }

    #[cfg(feature = "graph")]
    impl tracing::field::Visit for GraphEventCaptureVisitor<'_> {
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

    /// Shared with the other graph test modules, such as `health`'s.
    #[cfg(feature = "graph")]
    pub(super) fn capture_graph_events<T>(
        thunk: impl FnOnce() -> T,
    ) -> (T, Vec<CapturedGraphEvent>) {
        // Keep tracing's interest cache aware of threads without a subscriber.
        let _unsubscribed_threads =
            tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
        let layer = GraphEventCaptureLayer::default();
        let events = layer.events.clone();
        let subscriber = Registry::default()
            .with(layer)
            .with(tracing_subscriber::filter::LevelFilter::TRACE);
        let result = with_default(subscriber, thunk);
        let captured = events.lock().expect("graph telemetry capture lock").clone();
        (result, captured)
    }

    fn numbered_memory_id(number: usize) -> String {
        format!("mem_{number:026}")
    }

    fn numbered_link_id(number: usize) -> String {
        format!("link_{number:026}")
    }

    type TestResult<T = ()> = Result<T, String>;

    fn graph_result<T>(result: super::GraphResult<T>) -> Result<T, String> {
        result.map_err(|error| error.to_string())
    }

    #[test]
    fn graph_error_kind_strings_are_stable() -> TestResult {
        let cases = [
            (
                GraphError::storage(
                    "query memory links",
                    DbError::MalformedRow {
                        operation: DbOperation::Query,
                        message: "bad row".to_owned(),
                    },
                ),
                "graph_storage",
            ),
            (
                GraphError::json("parse snapshot metrics", malformed_json_error()?),
                "graph_json",
            ),
            (
                GraphError::GraphEngine {
                    operation: "add projection edge",
                    source: "duplicate edge".to_owned(),
                },
                "graph_engine",
            ),
            (
                GraphError::numeric_overflow("node count", usize::MAX),
                "graph_numeric_overflow",
            ),
            (
                GraphError::SnapshotLockHeld {
                    workspace_id: WORKSPACE_ID.to_owned(),
                    holder_id: "holder".to_owned(),
                    acquired_at: "2026-05-05T00:00:00Z".to_owned(),
                },
                "graph_snapshot_lock_held",
            ),
            (
                GraphError::SnapshotLockUnavailable {
                    workspace_id: WORKSPACE_ID.to_owned(),
                },
                "graph_snapshot_lock_unavailable",
            ),
            (
                GraphError::SnapshotVersionOverflow,
                "graph_snapshot_version_overflow",
            ),
            (
                GraphError::invalid_snapshot_metrics("missing nodes"),
                "graph_snapshot_metrics_invalid",
            ),
        ];

        for (error, expected_kind) in cases {
            assert_eq!(error.kind_str(), expected_kind);
            assert!(!error.repair_hint().is_empty());
        }

        Ok(())
    }

    #[test]
    fn graph_error_preserves_storage_source() -> TestResult {
        let error = GraphError::storage(
            "query memory links",
            DbError::MalformedRow {
                operation: DbOperation::Query,
                message: "bad row".to_owned(),
            },
        );

        let Some(source) = error.source() else {
            return Err("storage cause should be preserved".to_owned());
        };
        assert!(source.to_string().contains("malformed row"));
        assert!(
            error
                .to_string()
                .contains("graph query memory links failed")
        );

        Ok(())
    }

    #[test]
    fn graph_error_preserves_json_source() -> TestResult {
        let parse_error = malformed_json_error()?;
        let error = GraphError::json("parse graph snapshot metrics_json", parse_error);

        let Some(source) = error.source() else {
            return Err("json cause should be preserved".to_owned());
        };
        assert!(source.to_string().contains("EOF"));
        assert!(
            error
                .to_string()
                .contains("graph parse graph snapshot metrics_json failed")
        );

        Ok(())
    }

    fn malformed_json_error() -> Result<serde_json::Error, String> {
        match serde_json::from_str::<serde_json::Value>("{") {
            Ok(value) => Err(format!("malformed JSON unexpectedly parsed as {value:?}")),
            Err(error) => Ok(error),
        }
    }

    fn autolink_memory(
        memory_id: &str,
        tags: &[&str],
        evidence_count: u32,
    ) -> super::AutolinkMemoryInput {
        super::AutolinkMemoryInput {
            memory_id: memory_id.to_owned(),
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            evidence_count,
        }
    }

    fn existing_cotag(src_memory_id: &str, dst_memory_id: &str) -> super::AutolinkExistingEdge {
        super::AutolinkExistingEdge {
            src_memory_id: src_memory_id.to_owned(),
            dst_memory_id: dst_memory_id.to_owned(),
            relation: "co_tag".to_owned(),
        }
    }

    fn co_mention_memory(
        memory_id: &str,
        entity_ids: &[&str],
        evidence_count: u32,
    ) -> super::CoMentionMemoryInput {
        super::CoMentionMemoryInput {
            memory_id: memory_id.to_owned(),
            entity_ids: entity_ids
                .iter()
                .map(|entity_id| (*entity_id).to_owned())
                .collect(),
            evidence_count,
        }
    }

    fn existing_co_mention(
        src_memory_id: &str,
        dst_memory_id: &str,
    ) -> super::AutolinkExistingEdge {
        super::AutolinkExistingEdge {
            src_memory_id: src_memory_id.to_owned(),
            dst_memory_id: dst_memory_id.to_owned(),
            relation: "co_mention".to_owned(),
        }
    }

    #[test]
    fn subsystem_name_is_stable() {
        assert_eq!(subsystem_name(), "graph");
    }

    #[test]
    fn module_contract_names_frankennetworkx_boundary() {
        let readiness = module_readiness();

        assert_eq!(readiness.contract(), "ee.graph.module.v1");
        assert_eq!(readiness.subsystem(), "graph");
        assert_eq!(readiness.graph_engine(), REQUIRED_GRAPH_ENGINE);
        assert_eq!(readiness.graph_engine(), "franken_networkx");
    }

    #[test]
    fn readiness_reports_pending_until_integration_lands() {
        let readiness = module_readiness();

        assert_eq!(readiness.status(), CapabilityStatus::Pending);
        assert_eq!(
            readiness
                .capabilities()
                .first()
                .map(|capability| capability.status()),
            Some(CapabilityStatus::Ready)
        );
        assert_eq!(readiness.missing_capabilities().count(), 1);
    }

    #[test]
    fn capabilities_are_in_dependency_order() {
        let names: Vec<&str> = module_readiness()
            .capabilities()
            .iter()
            .map(|capability| capability.name().as_str())
            .collect();

        assert_eq!(
            names,
            vec![
                "module_boundary",
                "frankennetworkx_dependency",
                "memory_link_table",
                "projection_builder",
                "centrality_metrics",
                "json_graph",
            ]
        );
    }

    #[test]
    fn capability_surfaces_are_stable() {
        let surfaces: Vec<&str> = module_readiness()
            .capabilities()
            .iter()
            .map(|capability| capability.surface().as_str())
            .collect();

        assert_eq!(
            surfaces,
            vec![
                "status",
                "projection",
                "storage",
                "projection",
                "analytics",
                "query",
            ]
        );
    }

    #[test]
    fn autolink_candidates_require_two_normalized_shared_tags() -> TestResult {
        let candidates = super::generate_autolink_candidates(
            &[
                autolink_memory(MEMORY_A, &[" Rust ", "CLI Design", "single"], 3),
                autolink_memory(MEMORY_B, &["rust", "cli design"], 4),
                autolink_memory(MEMORY_C, &["rust", "docs"], 2),
            ],
            &[],
            &super::AutolinkCandidateOptions::default(),
        );

        assert_eq!(candidates.len(), 1);
        let candidate = candidates
            .first()
            .ok_or_else(|| "candidate should exist".to_owned())?;
        assert_eq!(candidate.src_memory_id, MEMORY_A);
        assert_eq!(candidate.dst_memory_id, MEMORY_B);
        assert_eq!(candidate.relation, "co_tag");
        assert_eq!(candidate.source, "auto");
        assert!(!candidate.directed);
        assert_eq!(candidate.shared_tags, vec!["cli-design", "rust"]);
        assert!(candidate.metadata_json.contains("\"dryRun\":true"));
        Ok(())
    }

    #[test]
    fn autolink_candidates_dedupe_existing_cotag_edges_symmetrically() {
        let candidates = super::generate_autolink_candidates(
            &[
                autolink_memory(MEMORY_A, &["rust", "cli"], 1),
                autolink_memory(MEMORY_B, &["rust", "cli"], 1),
            ],
            &[existing_cotag(MEMORY_B, MEMORY_A)],
            &super::AutolinkCandidateOptions::default(),
        );

        assert!(candidates.is_empty());
    }

    #[test]
    fn autolink_candidates_penalize_common_tags() {
        let rare_score = super::autolink_score(2, 1.0, 0, 2);
        let broad_score = super::autolink_score(2, 0.5, 2, 2);

        assert!(
            rare_score > broad_score,
            "specific shared tags should outrank common broad tags"
        );
    }

    #[test]
    fn autolink_candidates_suppress_all_broad_tag_pairs() {
        let candidates = super::generate_autolink_candidates(
            &[
                autolink_memory(MEMORY_A, &["rust", "cli"], 1),
                autolink_memory(MEMORY_B, &["rust", "cli"], 1),
                autolink_memory(MEMORY_C, &["rust", "cli"], 1),
            ],
            &[],
            &super::AutolinkCandidateOptions {
                common_tag_max_count: 2,
                ..Default::default()
            },
        );

        assert!(
            candidates.is_empty(),
            "pairs supported only by broad tags should be suppressed"
        );
    }

    #[test]
    fn autolink_candidates_are_stably_ordered_and_limited() -> TestResult {
        let candidates = super::generate_autolink_candidates(
            &[
                autolink_memory(MEMORY_C, &["rust", "cli", "testing"], 1),
                autolink_memory(MEMORY_A, &["rust", "cli", "testing"], 1),
                autolink_memory(MEMORY_B, &["rust", "cli", "testing"], 1),
            ],
            &[],
            &super::AutolinkCandidateOptions {
                max_candidates: Some(2),
                ..Default::default()
            },
        );

        assert_eq!(candidates.len(), 2);
        let first = candidates
            .first()
            .ok_or_else(|| "first candidate should exist".to_owned())?;
        let second = candidates
            .get(1)
            .ok_or_else(|| "second candidate should exist".to_owned())?;
        assert_eq!(
            (first.src_memory_id.as_str(), first.dst_memory_id.as_str()),
            (MEMORY_A, MEMORY_B)
        );
        assert_eq!(
            (second.src_memory_id.as_str(), second.dst_memory_id.as_str()),
            (MEMORY_A, MEMORY_C)
        );
        Ok(())
    }

    #[test]
    fn co_mention_candidates_link_shared_entity_memories() -> TestResult {
        let candidates = super::generate_co_mention_candidates(
            &[
                co_mention_memory(MEMORY_A, &["mem_entity_rust", "mem_entity_cli"], 3),
                co_mention_memory(MEMORY_B, &[" mem_entity_rust ", "mem_entity_graph"], 4),
                co_mention_memory(MEMORY_C, &["mem_entity_storage"], 2),
            ],
            &[],
            &super::CoMentionCandidateOptions::default(),
        );

        assert_eq!(candidates.len(), 1);
        let candidate = candidates
            .first()
            .ok_or_else(|| "co-mention candidate should exist".to_owned())?;
        assert_eq!(candidate.src_memory_id, MEMORY_A);
        assert_eq!(candidate.dst_memory_id, MEMORY_B);
        assert_eq!(candidate.relation, "co_mention");
        assert_eq!(candidate.source, "auto");
        assert!(!candidate.directed);
        assert!(candidate.shared_tags.is_empty());
        assert_eq!(candidate.shared_entities, vec!["mem_entity_rust"]);
        assert!(candidate.metadata_json.contains("\"entity_co_mention\""));
        assert!(candidate.metadata_json.contains("\"sharedEntities\""));
        Ok(())
    }

    #[test]
    fn co_mention_candidates_dedupe_existing_edges_symmetrically() {
        let candidates = super::generate_co_mention_candidates(
            &[
                co_mention_memory(MEMORY_A, &["mem_entity_rust"], 1),
                co_mention_memory(MEMORY_B, &["mem_entity_rust"], 1),
            ],
            &[existing_co_mention(MEMORY_B, MEMORY_A)],
            &super::CoMentionCandidateOptions::default(),
        );

        assert!(candidates.is_empty());
    }

    #[test]
    fn co_mention_candidates_suppress_all_broad_entity_pairs() {
        let candidates = super::generate_co_mention_candidates(
            &[
                co_mention_memory(MEMORY_A, &["mem_entity_everything"], 1),
                co_mention_memory(MEMORY_B, &["mem_entity_everything"], 1),
                co_mention_memory(MEMORY_C, &["mem_entity_everything"], 1),
            ],
            &[],
            &super::CoMentionCandidateOptions {
                common_entity_max_count: 2,
                ..Default::default()
            },
        );

        assert!(
            candidates.is_empty(),
            "pairs supported only by broad entity mentions should be suppressed"
        );
    }

    #[test]
    fn co_mention_candidates_are_stably_ordered_and_limited() -> TestResult {
        let candidates = super::generate_co_mention_candidates(
            &[
                co_mention_memory(MEMORY_C, &["mem_entity_rust", "mem_entity_cli"], 1),
                co_mention_memory(MEMORY_A, &["mem_entity_rust", "mem_entity_cli"], 1),
                co_mention_memory(MEMORY_B, &["mem_entity_rust", "mem_entity_cli"], 1),
            ],
            &[],
            &super::CoMentionCandidateOptions {
                max_candidates: Some(2),
                ..Default::default()
            },
        );

        assert_eq!(candidates.len(), 2);
        let first = candidates
            .first()
            .ok_or_else(|| "first co-mention candidate should exist".to_owned())?;
        let second = candidates
            .get(1)
            .ok_or_else(|| "second co-mention candidate should exist".to_owned())?;
        assert_eq!(
            (first.src_memory_id.as_str(), first.dst_memory_id.as_str()),
            (MEMORY_A, MEMORY_B)
        );
        assert_eq!(
            (second.src_memory_id.as_str(), second.dst_memory_id.as_str()),
            (MEMORY_A, MEMORY_C)
        );
        Ok(())
    }

    #[test]
    fn missing_capabilities_keep_repair_metadata() {
        let missing: Vec<_> = module_readiness().missing_capabilities().collect();

        assert_eq!(
            missing.first().map(|capability| capability.name()),
            Some(GraphCapabilityName::JsonGraph)
        );
        assert_eq!(
            missing.first().map(|capability| capability.surface()),
            Some(GraphSurface::Query)
        );
        assert!(
            missing
                .first()
                .map(|capability| capability.repair().contains("JSON"))
                .unwrap_or(false)
        );
    }

    #[test]
    fn projection_builder_capabilities_ready() {
        let readiness = module_readiness();
        let cap = readiness
            .capabilities()
            .iter()
            .find(|c| c.name() == GraphCapabilityName::ProjectionBuilder);
        assert_eq!(cap.map(|c| c.status()), Some(CapabilityStatus::Ready));
    }

    #[test]
    fn centrality_metrics_capabilities_ready() {
        let readiness = module_readiness();
        let cap = readiness
            .capabilities()
            .iter()
            .find(|c| c.name() == GraphCapabilityName::CentralityMetrics);
        assert_eq!(cap.map(|c| c.status()), Some(CapabilityStatus::Ready));
    }

    #[test]
    fn graph_feature_missing_count_is_one() {
        let readiness = module_readiness();
        assert_eq!(readiness.missing_capabilities().count(), 1);
    }

    #[test]
    fn emit_complexity_witness_persists_observed_counters() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let snapshot_id = "gsnap_0000000000000000000000321";
        connection
            .insert_workspace(
                WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-graph-witness".to_string(),
                    name: Some("graph witness".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_graph_snapshot(
                snapshot_id,
                &CreateGraphSnapshotInput {
                    workspace_id: WORKSPACE_ID.to_string(),
                    snapshot_version: 7,
                    schema_version: "ee.graph.snapshot.v1".to_string(),
                    graph_type: GraphSnapshotType::MemoryLinks,
                    node_count: 3,
                    edge_count: 2,
                    metrics_json: r#"{"nodes":[],"edges":[]}"#.to_string(),
                    content_hash: "blake3:graph-witness-emit".to_string(),
                    source_generation: 7,
                    expires_at: None,
                },
            )
            .map_err(|error| error.to_string())?;

        graph_result(super::emit_complexity_witness(
            &connection,
            WORKSPACE_ID,
            snapshot_id,
            "pagerank",
            7,
            &serde_json::json!({ "damping": 0.85 }),
            &super::ComplexityWitnessCounters::strict_with_fnx_counters(
                19,
                "exact",
                "blake3:witness-decision",
                3,
                2,
                1,
            ),
        ))?;

        let rows = connection
            .list_graph_algorithm_witnesses(WORKSPACE_ID, snapshot_id, Some("pagerank"))
            .map_err(|error| error.to_string())?;
        assert_eq!(rows.len(), 1);
        let witness: serde_json::Value =
            serde_json::from_str(&rows[0].witness_json).map_err(|error| error.to_string())?;
        assert_eq!(witness["schema"], super::GRAPH_ALGORITHM_WITNESS_SCHEMA_V1);
        assert_eq!(witness["snapshot_id"], snapshot_id);
        assert_eq!(witness["snapshot_version"], 7);
        assert_eq!(
            witness["snapshot_content_hash"],
            "blake3:graph-witness-emit"
        );
        assert_eq!(witness["params"]["damping"], 0.85);
        assert_eq!(witness["compatibility_mode"], "strict");
        assert_eq!(witness["elapsed_ms"], 19);
        assert_eq!(witness["sampling_choice"], "exact");
        assert_eq!(witness["decision_path_hash"], "blake3:witness-decision");
        assert_eq!(witness["observed_counters"]["elapsed_ms"], 19);
        assert_eq!(witness["observed_counters"]["nodes_touched"], 3);
        assert_eq!(witness["observed_counters"]["edges_scanned"], 2);
        assert_eq!(witness["observed_counters"]["queue_peak"], 1);

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn graph_algorithm_params_hash_is_canonical_and_snapshot_sensitive() -> TestResult {
        let first = serde_json::json!({
            "damping": 0.85,
            "seeds": ["mem_b", "mem_a"],
            "weights": {
                "beta": 2,
                "alpha": 1
            }
        });
        let second = serde_json::json!({
            "weights": {
                "alpha": 1,
                "beta": 2
            },
            "seeds": ["mem_b", "mem_a"],
            "damping": 0.85
        });

        let first_hash = graph_result(super::graph_algorithm_params_hash(
            "pagerank",
            "blake3:snapshot-a",
            &first,
        ))?;
        let second_hash = graph_result(super::graph_algorithm_params_hash(
            "pagerank",
            "blake3:snapshot-a",
            &second,
        ))?;
        let different_snapshot_hash = graph_result(super::graph_algorithm_params_hash(
            "pagerank",
            "blake3:snapshot-b",
            &second,
        ))?;

        assert_eq!(first_hash, second_hash);
        assert_ne!(first_hash, different_snapshot_hash);
        assert!(first_hash.starts_with("blake3:"));
        Ok(())
    }

    #[test]
    fn graph_algorithm_params_hash_is_stable_across_map_insertion_orders() -> TestResult {
        let mut hash_map_params = std::collections::HashMap::new();
        hash_map_params.insert(
            "weights".to_string(),
            serde_json::json!({"beta": 2, "alpha": 1}),
        );
        hash_map_params.insert("damping".to_string(), serde_json::json!(0.85));
        hash_map_params.insert("includeDangling".to_string(), serde_json::json!(true));
        hash_map_params.insert("seeds".to_string(), serde_json::json!(["mem_b", "mem_a"]));
        let hash_map_value = serde_json::Value::Object(hash_map_params.into_iter().collect());

        let jumbled_value = serde_json::json!({
            "seeds": ["mem_b", "mem_a"],
            "includeDangling": true,
            "weights": {
                "beta": 2,
                "alpha": 1
            },
            "damping": 0.85
        });

        let mut sorted_params = std::collections::BTreeMap::new();
        sorted_params.insert("damping".to_string(), serde_json::json!(0.85));
        sorted_params.insert("includeDangling".to_string(), serde_json::json!(true));
        sorted_params.insert("seeds".to_string(), serde_json::json!(["mem_b", "mem_a"]));
        sorted_params.insert(
            "weights".to_string(),
            serde_json::json!({"alpha": 1, "beta": 2}),
        );
        let sorted_value = serde_json::Value::Object(sorted_params.into_iter().collect());

        let hash_map_hash = graph_result(super::graph_algorithm_params_hash(
            "pagerank",
            "blake3:snapshot-cachehash",
            &hash_map_value,
        ))?;
        let jumbled_hash = graph_result(super::graph_algorithm_params_hash(
            "pagerank",
            "blake3:snapshot-cachehash",
            &jumbled_value,
        ))?;
        let sorted_hash = graph_result(super::graph_algorithm_params_hash(
            "pagerank",
            "blake3:snapshot-cachehash",
            &sorted_value,
        ))?;
        let reordered_seed_hash = graph_result(super::graph_algorithm_params_hash(
            "pagerank",
            "blake3:snapshot-cachehash",
            &serde_json::json!({
                "damping": 0.85,
                "includeDangling": true,
                "seeds": ["mem_a", "mem_b"],
                "weights": {
                    "alpha": 1,
                    "beta": 2
                }
            }),
        ))?;

        assert_eq!(hash_map_hash, jumbled_hash);
        assert_eq!(jumbled_hash, sorted_hash);
        assert_ne!(
            sorted_hash, reordered_seed_hash,
            "vector order remains part of the cache key for ordered params like seed sets"
        );
        Ok(())
    }

    fn open_projection_db() -> Result<DbConnection, String> {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-graph-projection".to_string(),
                    name: Some("graph projection".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        insert_memory(&connection, MEMORY_A, "Graph source memory")?;
        insert_memory(&connection, MEMORY_B, "Graph bridge memory")?;
        insert_memory(&connection, MEMORY_C, "Graph target memory")?;
        Ok(connection)
    }

    fn open_empty_projection_db() -> Result<DbConnection, String> {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-graph-projection".to_string(),
                    name: Some("graph projection".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(connection)
    }

    fn open_revision_dag_db() -> Result<DbConnection, String> {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-revision-dag".to_string(),
                    name: Some("revision dag".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(connection)
    }

    fn insert_memory(connection: &DbConnection, id: &str, content: &str) -> TestResult {
        insert_memory_with_kind(connection, id, "fact", content)
    }

    fn insert_memory_with_kind(
        connection: &DbConnection,
        id: &str,
        kind: &str,
        content: &str,
    ) -> TestResult {
        insert_memory_in_workspace_with_kind(connection, WORKSPACE_ID, id, kind, content)
    }

    fn insert_memory_in_workspace_with_kind(
        connection: &DbConnection,
        workspace_id: &str,
        id: &str,
        kind: &str,
        content: &str,
    ) -> TestResult {
        connection
            .insert_memory(
                id,
                &CreateMemoryInput {
                    workspace_id: workspace_id.to_string(),
                    level: "semantic".to_string(),
                    kind: kind.to_string(),
                    content: content.to_string(),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.6,
                    importance: 0.5,
                    provenance_uri: None,
                    trust_class: "agent_assertion".to_string(),
                    trust_subclass: None,
                    tags: vec![],
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn insert_revision_memory(
        connection: &DbConnection,
        id: &str,
        logical_id: &str,
        content: &str,
        valid_from: &str,
    ) -> TestResult {
        connection
            .insert_memory_revision(
                id,
                logical_id,
                &CreateMemoryInput {
                    workspace_id: WORKSPACE_ID.to_string(),
                    level: "semantic".to_string(),
                    kind: "fact".to_string(),
                    content: content.to_string(),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.6,
                    importance: 0.5,
                    provenance_uri: None,
                    trust_class: "agent_assertion".to_string(),
                    trust_subclass: None,
                    tags: vec![],
                    valid_from: Some(valid_from.to_string()),
                    valid_to: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn insert_derived_link(
        connection: &DbConnection,
        id: &str,
        src: &str,
        dst: &str,
    ) -> TestResult {
        connection
            .insert_memory_link(
                id,
                &CreateMemoryLinkInput {
                    src_memory_id: src.to_string(),
                    dst_memory_id: dst.to_string(),
                    relation: MemoryLinkRelation::DerivedFrom,
                    weight: 1.0,
                    confidence: 1.0,
                    directed: true,
                    evidence_count: 1,
                    last_reinforced_at: None,
                    source: MemoryLinkSource::Agent,
                    created_by: Some("agent:test".to_string()),
                    metadata_json: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn insert_test_rule(
        connection: &DbConnection,
        id: &str,
        workspace_id: &str,
        source_memory_ids: Vec<String>,
    ) -> TestResult {
        connection
            .insert_procedural_rule(
                id,
                &CreateProceduralRuleInput {
                    workspace_id: workspace_id.to_string(),
                    content: format!("Test procedural rule {id}"),
                    confidence: 0.8,
                    utility: 0.7,
                    importance: 0.6,
                    trust_class: "agent_validated".to_string(),
                    scope: "workspace".to_string(),
                    scope_pattern: None,
                    maturity: "candidate".to_string(),
                    protected: false,
                    source_memory_ids,
                    tags: vec![],
                },
            )
            .map_err(|error| error.to_string())
    }

    fn insert_link_with_relation(
        connection: &DbConnection,
        id: &str,
        src: &str,
        dst: &str,
        relation: MemoryLinkRelation,
        directed: bool,
    ) -> TestResult {
        connection
            .insert_memory_link(
                id,
                &CreateMemoryLinkInput {
                    src_memory_id: src.to_string(),
                    dst_memory_id: dst.to_string(),
                    relation,
                    weight: 0.85,
                    confidence: 0.9,
                    directed,
                    evidence_count: 3,
                    last_reinforced_at: Some("2026-05-14T06:00:00Z".to_string()),
                    source: MemoryLinkSource::Agent,
                    created_by: Some("agent:test".to_string()),
                    metadata_json: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn insert_causal_evidence(
        connection: &DbConnection,
        id: &str,
        failure_id: &str,
        candidate_cause_id: &str,
        contribution_score: f64,
        evidence_uris: Vec<String>,
        method: &str,
    ) -> TestResult {
        connection
            .insert_causal_evidence(
                id,
                &CreateCausalEvidenceInput {
                    workspace_id: WORKSPACE_ID.to_string(),
                    failure_id: failure_id.to_string(),
                    candidate_cause_id: candidate_cause_id.to_string(),
                    contribution_score,
                    evidence_uris,
                    computed_at: Some(format!("2026-05-14T05:00:{}Z", &id[id.len() - 2..])),
                    method: method.to_string(),
                },
            )
            .map_err(|error| error.to_string())
    }

    fn seed_typed_graph_snapshot_db(
        graph_type: GraphSnapshotType,
    ) -> Result<(DbConnection, usize, usize), String> {
        match graph_type {
            GraphSnapshotType::CausalEvidence => {
                let connection = open_projection_db()?;
                insert_causal_evidence(
                    &connection,
                    "cev_101",
                    MEMORY_A,
                    MEMORY_B,
                    0.75,
                    vec!["agent-mail://typed-refresh/causal".to_string()],
                    "manual",
                )?;
                Ok((connection, 2, 1))
            }
            GraphSnapshotType::RevisionDag => {
                let connection = open_revision_dag_db()?;
                insert_revision_memory(
                    &connection,
                    MEMORY_A,
                    "logical_snapshot_rule",
                    "typed snapshot first revision",
                    "2026-05-14T01:00:00Z",
                )?;
                insert_revision_memory(
                    &connection,
                    MEMORY_B,
                    "logical_snapshot_rule",
                    "typed snapshot second revision",
                    "2026-05-14T02:00:00Z",
                )?;
                Ok((connection, 2, 1))
            }
            GraphSnapshotType::RuleProvenance => {
                let connection = open_projection_db()?;
                insert_test_rule(
                    &connection,
                    RULE_A,
                    WORKSPACE_ID,
                    vec![MEMORY_A.to_string(), MEMORY_B.to_string()],
                )?;
                Ok((connection, 3, 2))
            }
            GraphSnapshotType::ContradictionSubgraph => {
                let connection = open_projection_db()?;
                insert_link_with_relation(
                    &connection,
                    &numbered_link_id(990),
                    MEMORY_A,
                    MEMORY_B,
                    MemoryLinkRelation::Contradicts,
                    true,
                )?;
                Ok((connection, 2, 1))
            }
            other => Err(format!(
                "unsupported typed snapshot fixture graph type: {}",
                other.as_str()
            )),
        }
    }

    fn assert_rule_provenance_bipartite(graph: &super::Graph) -> TestResult {
        for (left, right, _) in graph.edges_ordered_borrowed() {
            let left_partition = graph
                .node_attrs(left)
                .and_then(|attrs| attrs.get("bipartite_partition"))
                .ok_or_else(|| format!("missing partition attr for {left}"))?;
            let right_partition = graph
                .node_attrs(right)
                .and_then(|attrs| attrs.get("bipartite_partition"))
                .ok_or_else(|| format!("missing partition attr for {right}"))?;
            assert_ne!(
                left_partition, right_partition,
                "rule provenance edge {left}-{right} must cross partitions"
            );
        }
        Ok(())
    }

    #[test]
    fn rule_provenance_bipartite_preserves_source_edges() -> TestResult {
        let connection = open_projection_db()?;
        insert_test_rule(
            &connection,
            RULE_A,
            WORKSPACE_ID,
            vec![MEMORY_A.to_string(), MEMORY_B.to_string()],
        )?;

        let graph = graph_result(super::build_rule_provenance_bipartite_from_tables(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(graph.node_count(), 3);
        assert_eq!(graph.edge_count(), 2);
        assert!(graph.has_edge(RULE_A, MEMORY_A));
        assert!(graph.has_edge(RULE_A, MEMORY_B));
        assert_eq!(graph.neighbors(RULE_A), Some(vec![MEMORY_A, MEMORY_B]));
        let rule_attrs = graph
            .node_attrs(RULE_A)
            .ok_or_else(|| "rule node attrs should exist".to_string())?;
        assert_eq!(
            rule_attrs.get("bipartite_partition"),
            Some(&CgseValue::String("rule".to_string()))
        );
        let memory_attrs = graph
            .node_attrs(MEMORY_A)
            .ok_or_else(|| "memory node attrs should exist".to_string())?;
        assert_eq!(
            memory_attrs.get("bipartite_partition"),
            Some(&CgseValue::String("memory".to_string()))
        );
        let edge_attrs = graph
            .edge_attrs(RULE_A, MEMORY_A)
            .ok_or_else(|| "rule provenance edge attrs should exist".to_string())?;
        assert_eq!(
            edge_attrs.get("rule_role"),
            Some(&CgseValue::String("source".to_string()))
        );
        assert_rule_provenance_bipartite(&graph)?;

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn rule_provenance_bipartite_filters_by_workspace() -> TestResult {
        let connection = open_projection_db()?;
        let other_workspace_id = "wsp_99999999999999999999999999";
        connection
            .insert_workspace(
                other_workspace_id,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-rule-provenance-other".to_string(),
                    name: Some("other workspace".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        insert_test_rule(
            &connection,
            RULE_B,
            other_workspace_id,
            vec![MEMORY_A.to_string()],
        )?;

        let graph = graph_result(super::build_rule_provenance_bipartite_from_tables(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(graph.node_count(), 0);
        assert_eq!(graph.edge_count(), 0);
        assert_rule_provenance_bipartite(&graph)?;

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn contradiction_subgraph_filters_to_contradict_edges() -> TestResult {
        let connection = open_projection_db()?;
        let contradiction_id = numbered_link_id(904);
        insert_link_with_relation(
            &connection,
            &contradiction_id,
            MEMORY_A,
            MEMORY_B,
            MemoryLinkRelation::Contradicts,
            true,
        )?;
        insert_link_with_relation(
            &connection,
            &numbered_link_id(905),
            MEMORY_B,
            MEMORY_C,
            MemoryLinkRelation::Supports,
            true,
        )?;

        let graph = graph_result(super::build_contradiction_subgraph_from_memory_links(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(graph.node_count(), 2);
        assert_eq!(graph.edge_count(), 1);
        assert!(graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(!graph.has_edge(MEMORY_B, MEMORY_C));
        let attrs = graph
            .edge_attrs(MEMORY_A, MEMORY_B)
            .ok_or_else(|| "contradiction edge attrs should exist".to_string())?;
        assert_eq!(
            attrs.get("relation"),
            Some(&CgseValue::String("contradicts".to_string()))
        );
        assert_eq!(
            attrs.get("link_id"),
            Some(&CgseValue::String(contradiction_id))
        );
        assert_eq!(attrs.get("evidence_count"), Some(&CgseValue::Int(3)));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn contradiction_subgraph_expands_undirected_rows() -> TestResult {
        let connection = open_projection_db()?;
        let contradiction_id = numbered_link_id(906);
        insert_link_with_relation(
            &connection,
            &contradiction_id,
            MEMORY_B,
            MEMORY_C,
            MemoryLinkRelation::Contradicts,
            false,
        )?;

        let graph = graph_result(super::build_contradiction_subgraph_from_memory_links(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(graph.node_count(), 2);
        assert_eq!(graph.edge_count(), 2);
        assert!(graph.has_edge(MEMORY_B, MEMORY_C));
        assert!(graph.has_edge(MEMORY_C, MEMORY_B));
        let attrs = graph
            .edge_attrs(MEMORY_C, MEMORY_B)
            .ok_or_else(|| "reverse contradiction edge attrs should exist".to_string())?;
        assert_eq!(attrs.get("directed"), Some(&CgseValue::Bool(false)));
        assert_eq!(
            attrs.get("link_id"),
            Some(&CgseValue::String(contradiction_id))
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn revision_dag_single_chain_orders_by_valid_from() -> TestResult {
        let connection = open_revision_dag_db()?;
        insert_revision_memory(
            &connection,
            MEMORY_C,
            "logical_release_rule",
            "third revision",
            "2026-05-14T03:00:00Z",
        )?;
        insert_revision_memory(
            &connection,
            MEMORY_A,
            "logical_release_rule",
            "first revision",
            "2026-05-14T01:00:00Z",
        )?;
        insert_revision_memory(
            &connection,
            MEMORY_B,
            "logical_release_rule",
            "second revision",
            "2026-05-14T02:00:00Z",
        )?;

        let graph = graph_result(super::build_revision_dag_from_logical_ids(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(graph.node_count(), 3);
        assert_eq!(graph.edge_count(), 2);
        assert_eq!(graph.successors(MEMORY_A), Some(vec![MEMORY_B]));
        assert_eq!(graph.successors(MEMORY_B), Some(vec![MEMORY_C]));
        let attrs = graph
            .edge_attrs(MEMORY_A, MEMORY_B)
            .ok_or_else(|| "supersedes edge attrs should exist".to_string())?;
        assert_eq!(
            attrs.get("transition_kind"),
            Some(&CgseValue::String("supersedes".to_string()))
        );
        assert_eq!(
            attrs.get("logical_id"),
            Some(&CgseValue::String("logical_release_rule".to_string()))
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn revision_dag_orders_legacy_validity_timestamps_by_instant() -> TestResult {
        let connection = open_revision_dag_db()?;
        for (id, valid_from) in [
            (MEMORY_C, "2026-05-13T20:00:00.000000002-04:00"),
            (MEMORY_A, "2026-05-14T01:30:00+02:00"),
            (MEMORY_D, "2026-05-14T00:00:00.000000001Z"),
            (MEMORY_B, "2026-05-14T00:00:00.000000010Z"),
            (MEMORY_E, "2026-05-14T00:00:00Z"),
        ] {
            insert_revision_memory(&connection, id, "logical_instants", id, valid_from)?;
            // Preserve historical spellings even if the normal writer
            // canonicalizes incoming RFC 3339 values.
            connection
                .execute_raw(&format!(
                    "UPDATE memories SET valid_from = '{valid_from}', \
                     created_at = '2026-05-14T00:00:00Z' WHERE id = '{id}'"
                ))
                .map_err(|error| error.to_string())?;
        }

        let graph = graph_result(super::build_revision_dag_from_logical_ids(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(graph.node_count(), 5);
        assert_eq!(graph.edge_count(), 4);
        for pair in [MEMORY_A, MEMORY_E, MEMORY_D, MEMORY_C, MEMORY_B].windows(2) {
            assert_eq!(graph.successors(pair[0]), Some(vec![pair[1]]));
        }

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn revision_dag_orders_equivalent_validity_by_creation_instant_then_id() -> TestResult {
        let connection = open_revision_dag_db()?;
        for (id, valid_from, created_at) in [
            (
                MEMORY_D,
                "2026-05-14T01:00:00+01:00",
                "2026-05-13T20:00:00.000000001-04:00",
            ),
            (
                MEMORY_A,
                "2026-05-14T00:00:00.000000000Z",
                "2026-05-14T01:00:00.000000002+01:00",
            ),
            (
                MEMORY_C,
                "2026-05-14T00:00:00Z",
                "2026-05-14T00:00:00.000000001Z",
            ),
            (
                MEMORY_B,
                "2026-05-13T20:00:00-04:00",
                "2026-05-14T00:00:00Z",
            ),
        ] {
            insert_revision_memory(&connection, id, "logical_ties", id, valid_from)?;
            connection
                .execute_raw(&format!(
                    "UPDATE memories SET valid_from = '{valid_from}', \
                     created_at = '{created_at}' WHERE id = '{id}'"
                ))
                .map_err(|error| error.to_string())?;
        }

        let graph = graph_result(super::build_revision_dag_from_logical_ids(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(graph.node_count(), 4);
        assert_eq!(graph.edge_count(), 3);
        // C and D have equal validity AND creation instants despite distinct
        // spellings. The existing memory-ID tie break must put C before D.
        for pair in [MEMORY_B, MEMORY_C, MEMORY_D, MEMORY_A].windows(2) {
            assert_eq!(graph.successors(pair[0]), Some(vec![pair[1]]));
        }

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn revision_dag_null_validity_falls_back_to_creation_instant() -> TestResult {
        let connection = open_revision_dag_db()?;
        for (id, created_at) in [
            (MEMORY_A, "2026-05-14T00:00:00.000000001Z"),
            (MEMORY_B, "2026-05-14T00:00:00Z"),
            (MEMORY_C, "2026-05-14T01:00:00+02:00"),
        ] {
            insert_revision_memory(&connection, id, "logical_legacy", id, created_at)?;
            connection
                .execute_raw(&format!(
                    "UPDATE memories SET valid_from = NULL, \
                     created_at = '{created_at}' WHERE id = '{id}'"
                ))
                .map_err(|error| error.to_string())?;
        }

        let graph = graph_result(super::build_revision_dag_from_logical_ids(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(graph.node_count(), 3);
        assert_eq!(graph.edge_count(), 2);
        assert_eq!(graph.successors(MEMORY_C), Some(vec![MEMORY_B]));
        assert_eq!(graph.successors(MEMORY_B), Some(vec![MEMORY_A]));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn revision_dag_rejects_malformed_stored_timestamps() -> TestResult {
        let connection = open_revision_dag_db()?;
        insert_revision_memory(
            &connection,
            MEMORY_A,
            "logical_malformed",
            "malformed revision timestamp",
            "2026-05-14T00:00:00Z",
        )?;

        for (column, invalid) in [
            ("valid_from", "not-a-timestamp"),
            ("valid_from", "2026-05-14T25:00:00Z"),
            ("created_at", "2026-02-30T00:00:00Z"),
        ] {
            connection
                .execute_raw(&format!(
                    "UPDATE memories SET valid_from = '2026-05-14T00:00:00Z', \
                     created_at = '2026-05-14T00:00:00Z' WHERE id = '{MEMORY_A}'; \
                     UPDATE memories SET {column} = '{invalid}' WHERE id = '{MEMORY_A}'"
                ))
                .map_err(|error| error.to_string())?;

            let error = super::build_revision_dag_from_logical_ids(&connection, WORKSPACE_ID)
                .err()
                .ok_or_else(|| format!("malformed {column} should be rejected"))?;
            match error {
                GraphError::Storage { operation, source } => {
                    assert_eq!(operation, "parse revision DAG memory timestamp");
                    assert!(matches!(
                        source.as_ref(),
                        DbError::MalformedRow {
                            operation: DbOperation::Query,
                            ..
                        }
                    ));
                    let message = source.to_string();
                    assert!(message.contains(MEMORY_A));
                    assert!(message.contains(column));
                    assert!(message.contains("RFC 3339"));
                }
                other => return Err(format!("expected malformed storage row, got {other}")),
            }
            assert!(
                super::typed_graph_snapshot_topology(
                    &connection,
                    WORKSPACE_ID,
                    GraphSnapshotType::RevisionDag,
                )
                .is_err()
            );
        }

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn revision_dag_multi_chain_preserves_cross_derived_edge() -> TestResult {
        let connection = open_revision_dag_db()?;
        insert_revision_memory(
            &connection,
            MEMORY_A,
            "logical_alpha",
            "alpha first",
            "2026-05-14T01:00:00Z",
        )?;
        insert_revision_memory(
            &connection,
            MEMORY_B,
            "logical_alpha",
            "alpha second",
            "2026-05-14T02:00:00Z",
        )?;
        insert_revision_memory(
            &connection,
            MEMORY_C,
            "logical_beta",
            "beta first",
            "2026-05-14T01:30:00Z",
        )?;
        insert_revision_memory(
            &connection,
            MEMORY_D,
            "logical_beta",
            "beta second",
            "2026-05-14T02:30:00Z",
        )?;
        let link_id = numbered_link_id(901);
        insert_derived_link(&connection, &link_id, MEMORY_B, MEMORY_D)?;

        let graph = graph_result(super::build_revision_dag_from_logical_ids(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(graph.node_count(), 4);
        assert_eq!(graph.edge_count(), 3);
        assert!(graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(graph.has_edge(MEMORY_C, MEMORY_D));
        assert!(graph.has_edge(MEMORY_B, MEMORY_D));
        let attrs = graph
            .edge_attrs(MEMORY_B, MEMORY_D)
            .ok_or_else(|| "derived edge attrs should exist".to_string())?;
        assert_eq!(
            attrs.get("transition_kind"),
            Some(&CgseValue::String("derived_from".to_string()))
        );
        assert_eq!(attrs.get("link_id"), Some(&CgseValue::String(link_id)));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn revision_dag_allows_branch_via_derived_from() -> TestResult {
        let connection = open_revision_dag_db()?;
        insert_revision_memory(
            &connection,
            MEMORY_A,
            "logical_alpha",
            "alpha first",
            "2026-05-14T01:00:00Z",
        )?;
        insert_revision_memory(
            &connection,
            MEMORY_B,
            "logical_alpha",
            "alpha second",
            "2026-05-14T02:00:00Z",
        )?;
        insert_revision_memory(
            &connection,
            MEMORY_C,
            "logical_branch",
            "branch target",
            "2026-05-14T03:00:00Z",
        )?;
        let link_id = numbered_link_id(902);
        insert_derived_link(&connection, &link_id, MEMORY_A, MEMORY_C)?;

        let graph = graph_result(super::build_revision_dag_from_logical_ids(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(graph.node_count(), 3);
        assert_eq!(graph.edge_count(), 2);
        assert_eq!(graph.successors(MEMORY_A), Some(vec![MEMORY_B, MEMORY_C]));
        assert!(graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(graph.has_edge(MEMORY_A, MEMORY_C));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn revision_dag_rejects_cycles() -> TestResult {
        let connection = open_revision_dag_db()?;
        insert_revision_memory(
            &connection,
            MEMORY_A,
            "logical_alpha",
            "alpha first",
            "2026-05-14T01:00:00Z",
        )?;
        insert_revision_memory(
            &connection,
            MEMORY_B,
            "logical_alpha",
            "alpha second",
            "2026-05-14T02:00:00Z",
        )?;
        let link_id = numbered_link_id(903);
        insert_derived_link(&connection, &link_id, MEMORY_B, MEMORY_A)?;

        let error = super::build_revision_dag_from_logical_ids(&connection, WORKSPACE_ID)
            .err()
            .ok_or_else(|| "cycle should be rejected".to_string())?;
        assert!(error.to_string().contains("directed cycle"));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn causal_evidence_graph_from_empty_table_is_empty() -> TestResult {
        let connection = open_projection_db()?;
        let graph = graph_result(super::build_causal_evidence_graph_from_table(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(graph.node_count(), 0);
        assert_eq!(graph.edge_count(), 0);
        assert_eq!(
            super::causal_evidence_graph_content_hash(&graph),
            super::causal_evidence_graph_content_hash(&graph)
        );
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn causal_evidence_graph_from_single_failure_preserves_edge_attrs() -> TestResult {
        let connection = open_projection_db()?;
        insert_causal_evidence(
            &connection,
            "cev_001",
            MEMORY_A,
            MEMORY_B,
            0.75,
            vec![
                "agent-mail://causal/one".to_string(),
                "agent-mail://causal/two".to_string(),
            ],
            "manual",
        )?;

        let graph = graph_result(super::build_causal_evidence_graph_from_table(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(graph.node_count(), 2);
        assert_eq!(graph.edge_count(), 1);
        assert!(graph.has_edge(MEMORY_A, MEMORY_B));
        assert_eq!(graph.successors(MEMORY_A), Some(vec![MEMORY_B]));
        let attrs = graph
            .edge_attrs(MEMORY_A, MEMORY_B)
            .ok_or_else(|| "causal edge attrs should exist".to_string())?;
        assert_eq!(
            attrs.get("contribution_score"),
            Some(&CgseValue::Float(0.75))
        );
        assert_eq!(
            attrs.get("method"),
            Some(&CgseValue::String("manual".to_string()))
        );
        assert_eq!(attrs.get("evidence_count"), Some(&CgseValue::Int(2)));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn causal_evidence_graph_from_crossing_failures_is_deterministic() -> TestResult {
        let connection = open_projection_db()?;
        insert_memory(&connection, MEMORY_D, "Shared causal graph target")?;
        insert_causal_evidence(
            &connection,
            "cev_010",
            MEMORY_A,
            MEMORY_B,
            0.9,
            vec!["agent-mail://causal/a-b".to_string()],
            "graph-inferred",
        )?;
        insert_causal_evidence(
            &connection,
            "cev_011",
            MEMORY_C,
            MEMORY_B,
            0.6,
            vec!["agent-mail://causal/c-b".to_string()],
            "cass-derived",
        )?;
        insert_causal_evidence(
            &connection,
            "cev_012",
            MEMORY_C,
            MEMORY_D,
            0.4,
            vec!["agent-mail://causal/c-d".to_string()],
            "manual",
        )?;

        let first = graph_result(super::build_causal_evidence_graph_from_table(
            &connection,
            WORKSPACE_ID,
        ))?;
        let second = graph_result(super::build_causal_evidence_graph_from_table(
            &connection,
            WORKSPACE_ID,
        ))?;

        assert_eq!(first.node_count(), 4);
        assert_eq!(first.edge_count(), 3);
        assert_eq!(first.successors(MEMORY_A), Some(vec![MEMORY_B]));
        assert_eq!(first.successors(MEMORY_C), Some(vec![MEMORY_B, MEMORY_D]));
        assert_eq!(
            super::causal_evidence_graph_content_hash(&first),
            super::causal_evidence_graph_content_hash(&second)
        );

        connection.close().map_err(|error| error.to_string())
    }

    fn insert_link(
        connection: &DbConnection,
        id: &str,
        src: &str,
        dst: &str,
        directed: bool,
        weight: f32,
        confidence: f32,
    ) -> TestResult {
        insert_link_with_metadata(connection, id, src, dst, directed, weight, confidence, None)
    }

    fn insert_link_with_metadata(
        connection: &DbConnection,
        id: &str,
        src: &str,
        dst: &str,
        directed: bool,
        weight: f32,
        confidence: f32,
        metadata_json: Option<String>,
    ) -> TestResult {
        connection
            .insert_memory_link(
                id,
                &CreateMemoryLinkInput {
                    src_memory_id: src.to_string(),
                    dst_memory_id: dst.to_string(),
                    relation: MemoryLinkRelation::Supports,
                    weight,
                    confidence,
                    directed,
                    evidence_count: 2,
                    last_reinforced_at: Some("2026-04-29T20:00:00Z".to_string()),
                    source: MemoryLinkSource::Agent,
                    created_by: Some("agent:test".to_string()),
                    metadata_json,
                },
            )
            .map_err(|error| error.to_string())
    }

    fn open_snapshot_db() -> Result<DbConnection, String> {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-graph-export".to_string(),
                    name: Some("graph export".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        Ok(connection)
    }

    fn create_snapshot_file_database(path: &std::path::Path) -> TestResult {
        let connection = DbConnection::open_file(path).map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        connection
            .insert_workspace(
                WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-graph-snapshot-linearizability".to_string(),
                    name: Some("graph snapshot linearizability".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())
    }

    fn insert_graph_snapshot(
        connection: &DbConnection,
        id: &str,
        metrics_json: &str,
    ) -> TestResult {
        insert_graph_snapshot_with_version(connection, id, metrics_json, 1)
    }

    fn insert_graph_snapshot_with_version(
        connection: &DbConnection,
        id: &str,
        metrics_json: &str,
        snapshot_version: u32,
    ) -> TestResult {
        insert_graph_snapshot_with_hash(
            connection,
            id,
            metrics_json,
            snapshot_version,
            "blake3:test-graph-export",
        )
    }

    fn insert_graph_snapshot_with_hash(
        connection: &DbConnection,
        id: &str,
        metrics_json: &str,
        snapshot_version: u32,
        content_hash: &str,
    ) -> TestResult {
        connection
            .insert_graph_snapshot(
                id,
                &CreateGraphSnapshotInput {
                    workspace_id: WORKSPACE_ID.to_string(),
                    snapshot_version,
                    schema_version: super::GRAPH_EXPORT_SCHEMA_V1.to_string(),
                    graph_type: GraphSnapshotType::MemoryLinks,
                    node_count: 3,
                    edge_count: 2,
                    metrics_json: metrics_json.to_string(),
                    content_hash: content_hash.to_string(),
                    source_generation: 7,
                    expires_at: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn projection_includes_directed_and_undirected_memory_links() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000011",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000012",
            MEMORY_B,
            MEMORY_C,
            false,
            0.7,
            0.8,
        )?;

        let projection = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;

        assert_eq!(projection.node_count, 3);
        assert_eq!(projection.edge_count, 3);
        assert!(projection.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(!projection.graph.has_edge(MEMORY_B, MEMORY_A));
        assert!(projection.graph.has_edge(MEMORY_B, MEMORY_C));
        assert!(projection.graph.has_edge(MEMORY_C, MEMORY_B));

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    fn hold_graph_memory(connection: &DbConnection, memory_id: &str) -> TestResult {
        connection
            .insert_feedback_quarantine(
                "fq_00000000000000000000000081",
                &crate::db::CreateFeedbackQuarantineInput {
                    workspace_id: WORKSPACE_ID.to_owned(),
                    source_id: "private-graph-review-source".to_owned(),
                    target_type: "memory".to_owned(),
                    target_id: memory_id.to_owned(),
                    signal: "harmful".to_owned(),
                    weight: 1.0,
                    source_type: "outcome_observed".to_owned(),
                    proposed_event_id: None,
                    recorded_at: chrono::Utc::now().to_rfc3339(),
                    reason: "private-graph-review-reason".to_owned(),
                    event_reason: None,
                    evidence_json: None,
                    session_id: None,
                    raw_event_hash: format!("blake3:{}", "a".repeat(64)),
                },
            )
            .map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn graph_source_readers_preserve_caller_transactions_and_release_owned_views() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000084",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        connection.begin().map_err(|error| error.to_string())?;
        hold_graph_memory(&connection, MEMORY_B)?;
        let borrowed = graph_result(super::GraphReadSnapshot::begin_or_borrow(&connection))?;
        assert!(!borrowed.owns_snapshot());
        graph_result(borrowed.finish())?;
        let held = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;
        assert_eq!(held.node_count, 0);
        let frontier = graph_result(super::build_memory_graph_for_frontier(
            &connection,
            &[MEMORY_A.to_owned()],
            &super::FrontierProjectionOptions {
                max_depth: 2,
                max_edges: 10,
                min_weight: None,
                min_confidence: None,
            },
        ))?;
        assert_eq!(frontier.node_count, 0);
        let inspection = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(inspection.validation.current_generation, 0);
        // Neither successful readers nor their nested guards may commit or
        // discard the caller's pending write.
        connection.rollback().map_err(|error| error.to_string())?;
        let released = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;
        assert!(released.graph.has_edge(MEMORY_A, MEMORY_B));
        let owned = graph_result(super::GraphReadSnapshot::begin_or_borrow(&connection))?;
        assert!(owned.owns_snapshot());
        graph_result(owned.finish())?;
        connection.begin().map_err(|error| error.to_string())?;
        connection.rollback().map_err(|error| error.to_string())?;

        crate::core::search::simulate_ddl(
            &connection,
            "ALTER TABLE feedback_quarantine RENAME TO unavailable_graph_review",
            "graph-withhold-feedback-quarantine-build",
        )?;
        assert!(
            super::build_memory_graph(&connection, &super::ProjectionOptions::default()).is_err()
        );
        connection.begin().map_err(|error| error.to_string())?;
        connection.rollback().map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn pending_review_blocks_stored_frontier_and_typed_edges_until_release() -> TestResult {
        let connection = open_empty_projection_db()?;
        insert_memory_with_kind(
            &connection,
            MEMORY_A,
            "decision",
            "Keep the reviewed decision.",
        )?;
        insert_memory(&connection, MEMORY_B, "Pending review bridge.")?;
        insert_memory(&connection, MEMORY_C, "Independent eligible memory.")?;
        connection
            .set_memory_typed_fields_json(
                MEMORY_A,
                Some(&format!(r#"{{"supersedes":"{MEMORY_B}"}}"#)),
            )
            .map_err(|error| error.to_string())?;
        insert_link(
            &connection,
            "link_00000000000000000000000081",
            MEMORY_A,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000082",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;
        let options = super::ProjectionOptions::default();
        let before = graph_result(super::build_memory_graph(&connection, &options))?;
        assert!(before.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(before.graph.has_edge(MEMORY_B, MEMORY_C));
        hold_graph_memory(&connection, MEMORY_B)?;
        let held = graph_result(super::build_memory_graph(&connection, &options))?;
        assert_eq!(held.node_count, 2);
        assert!(held.graph.has_edge(MEMORY_A, MEMORY_C));
        assert!(!held.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(!held.graph.has_edge(MEMORY_B, MEMORY_C));
        let frontier = graph_result(super::build_memory_graph_for_frontier(
            &connection,
            &[MEMORY_A.to_owned()],
            &super::FrontierProjectionOptions {
                max_depth: 3,
                max_edges: 10,
                min_weight: None,
                min_confidence: None,
            },
        ))?;
        assert_eq!(frontier.node_count, 2);
        assert!(!frontier.graph.has_edge(MEMORY_A, MEMORY_B));
        assert_eq!(
            connection
                .list_all_memory_links(None)
                .map_err(|error| error.to_string())?
                .len(),
            2,
            "admission preserves the original links for review"
        );
        assert!(
            connection
                .update_feedback_quarantine_status(
                    "fq_00000000000000000000000081",
                    "released",
                    Some("graph-reviewer"),
                    None,
                )
                .map_err(|error| error.to_string())?
        );
        let released = graph_result(super::build_memory_graph(&connection, &options))?;
        assert!(released.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(released.graph.has_edge(MEMORY_B, MEMORY_C));
        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn memory_link_snapshot_revalidates_pending_review_without_link_mutation() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000083",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &super::CentralityRefreshOptions::default(),
        ))?;
        assert!(
            graph_result(super::inspect_memory_link_snapshot(
                &connection,
                WORKSPACE_ID
            ))?
            .validation
            .is_usable()
        );
        hold_graph_memory(&connection, MEMORY_B)?;
        let held = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(
            held.validation.result,
            super::SnapshotValidationResult::Stale
        );
        assert_eq!(held.validation.current_generation, 0);
        connection
            .update_feedback_quarantine_status(
                "fq_00000000000000000000000081",
                "released",
                Some("graph-reviewer"),
                None,
            )
            .map_err(|error| error.to_string())?;
        assert!(
            graph_result(super::inspect_memory_link_snapshot(
                &connection,
                WORKSPACE_ID
            ))?
            .validation
            .is_usable()
        );
        crate::core::search::simulate_ddl(
            &connection,
            "ALTER TABLE feedback_quarantine RENAME TO unavailable_graph_review",
            "graph-withhold-feedback-quarantine-snapshot",
        )?;
        assert!(
            super::build_memory_graph(&connection, &super::ProjectionOptions::default()).is_err()
        );
        assert!(super::inspect_memory_link_snapshot(&connection, WORKSPACE_ID).is_err());
        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn projection_derives_decision_supersedes_typed_edge() -> TestResult {
        let connection = open_empty_projection_db()?;
        insert_memory_with_kind(
            &connection,
            MEMORY_A,
            "decision",
            "Decision: keep compact graph projections. Supersedes: mem_00000000000000000000000012.",
        )?;
        insert_memory(
            &connection,
            MEMORY_B,
            "Older memory superseded by a decision.",
        )?;
        connection
            .set_memory_typed_fields_json(
                MEMORY_A,
                Some(r#"{"supersedes":"mem_00000000000000000000000012"}"#),
            )
            .map_err(|error| error.to_string())?;

        let projection = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;

        assert_eq!(projection.node_count, 2);
        assert_eq!(projection.edge_count, 1);
        assert!(projection.graph.has_edge(MEMORY_A, MEMORY_B));
        let attrs = projection
            .graph
            .edge_attrs(MEMORY_A, MEMORY_B)
            .ok_or_else(|| "typed supersedes attrs should exist".to_string())?;
        assert_eq!(
            attrs.get("relation"),
            Some(&CgseValue::String("supersedes".to_string()))
        );
        assert_eq!(
            attrs.get("source"),
            Some(&CgseValue::String("typed_fields".to_string()))
        );
        assert_eq!(
            attrs.get("typed_field"),
            Some(&CgseValue::String("supersedes".to_string()))
        );

        let pack_input = super::pack_dna::PackDnaInput::new(
            vec![
                MEMORY_B
                    .parse::<crate::models::MemoryId>()
                    .map_err(|error| error.to_string())?,
            ],
            vec![
                MEMORY_A
                    .parse::<crate::models::MemoryId>()
                    .map_err(|error| error.to_string())?,
            ],
            vec![
                MEMORY_A
                    .parse::<crate::models::MemoryId>()
                    .map_err(|error| error.to_string())?,
            ],
        );
        let pack_dna = graph_result(super::pack_dna::compute_pack_dna(&projection, &pack_input))?;
        assert_eq!(
            pack_dna
                .dominator
                .ok_or_else(|| "typed edge should feed Pack DNA dominator".to_string())?
                .memory_id,
            MEMORY_A
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn frontier_projection_pushes_typed_edge_workspace_filter_into_query() -> TestResult {
        let connection = open_empty_projection_db()?;
        connection
            .insert_workspace(
                OTHER_WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-graph-projection-other".to_string(),
                    name: Some("graph projection other".to_string()),
                },
            )
            .map_err(|error| error.to_string())?;

        insert_memory_in_workspace_with_kind(
            &connection,
            WORKSPACE_ID,
            MEMORY_A,
            "failure",
            "Failure family: cache churn.",
        )?;
        insert_memory_in_workspace_with_kind(
            &connection,
            WORKSPACE_ID,
            MEMORY_B,
            "failure",
            "Another failure family: cache churn.",
        )?;
        insert_memory_in_workspace_with_kind(
            &connection,
            OTHER_WORKSPACE_ID,
            OTHER_MEMORY_A,
            "failure",
            "Other workspace failure family: cache churn.",
        )?;
        insert_memory_in_workspace_with_kind(
            &connection,
            OTHER_WORKSPACE_ID,
            OTHER_MEMORY_B,
            "failure",
            "Other workspace peer failure family: cache churn.",
        )?;

        for memory_id in [MEMORY_A, MEMORY_B, OTHER_MEMORY_A, OTHER_MEMORY_B] {
            connection
                .set_memory_typed_fields_json(memory_id, Some(r#"{"family":"cache churn"}"#))
                .map_err(|error| error.to_string())?;
        }

        let workspace_filter = BTreeSet::from([WORKSPACE_ID.to_string()]);
        let mut sql = String::from("SELECT id FROM memories WHERE tombstoned_at IS NULL");
        let mut params = Vec::new();
        super::append_workspace_filter(&mut sql, &mut params, Some(&workspace_filter));
        assert!(
            sql.ends_with("AND workspace_id IN (?1)"),
            "workspace filter should be pushed into SQL before row parsing: {sql}"
        );
        assert_eq!(params.len(), 1);

        let memory_filter = BTreeSet::from([MEMORY_A.to_string(), MEMORY_B.to_string()]);
        let mut memory_sql =
            String::from("SELECT workspace_id FROM memories WHERE tombstoned_at IS NULL");
        let mut memory_params = Vec::new();
        super::append_text_set_filter(&mut memory_sql, &mut memory_params, "id", &memory_filter);
        assert!(
            memory_sql.ends_with("AND id IN (?1, ?2)"),
            "seed workspace lookup should be pushed into SQL before row parsing: {memory_sql}"
        );
        assert_eq!(memory_params.len(), 2);

        let seed_workspaces = graph_result(super::workspace_ids_for_memory_ids(
            &connection,
            &memory_filter,
        ))?;
        assert_eq!(seed_workspaces, BTreeSet::from([WORKSPACE_ID.to_string()]));

        let admitted = graph_result(super::active_memory_workspace_ids(
            &connection,
            Some(&workspace_filter),
        ))?;
        let scoped_rows = graph_result(super::typed_memory_graph_rows(
            &connection,
            Some(&workspace_filter),
            &admitted,
        ))?;
        assert_eq!(
            scoped_rows
                .iter()
                .map(|row| row.memory_id.as_str())
                .collect::<Vec<_>>(),
            vec![MEMORY_A, MEMORY_B]
        );

        let projection = graph_result(super::build_memory_graph_for_frontier(
            &connection,
            &[MEMORY_A.to_string()],
            &super::FrontierProjectionOptions {
                max_depth: 1,
                max_edges: 30,
                min_weight: None,
                min_confidence: None,
            },
        ))?;

        assert!(projection.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(projection.graph.has_edge(MEMORY_B, MEMORY_A));
        assert!(!projection.graph.has_node(OTHER_MEMORY_A));
        assert!(!projection.graph.has_node(OTHER_MEMORY_B));

        let full_projection = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;
        assert!(
            full_projection
                .graph
                .has_edge(OTHER_MEMORY_A, OTHER_MEMORY_B)
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn typed_failure_edges_feed_projection_contradiction_and_causal_graphs() -> TestResult {
        let connection = open_empty_projection_db()?;
        insert_memory_with_kind(
            &connection,
            MEMORY_A,
            "failure",
            "Failure family: cache churn.",
        )?;
        insert_memory_with_kind(
            &connection,
            MEMORY_B,
            "failure",
            "Failure family: cache churn.",
        )?;
        insert_memory_with_kind(
            &connection,
            MEMORY_C,
            "failure",
            "Failure reverted at SHA 9af3c21.",
        )?;
        insert_memory_with_kind(
            &connection,
            MEMORY_D,
            "failure",
            "Another failure reverted at SHA 9af3c21.",
        )?;
        connection
            .set_memory_typed_fields_json(MEMORY_A, Some(r#"{"family":"cache churn"}"#))
            .map_err(|error| error.to_string())?;
        connection
            .set_memory_typed_fields_json(MEMORY_B, Some(r#"{"family":"Cache   Churn"}"#))
            .map_err(|error| error.to_string())?;
        connection
            .set_memory_typed_fields_json(MEMORY_C, Some(r#"{"reverted_at_sha":"9af3c21"}"#))
            .map_err(|error| error.to_string())?;
        connection
            .set_memory_typed_fields_json(MEMORY_D, Some(r#"{"reverted_at_sha":"9AF3C21"}"#))
            .map_err(|error| error.to_string())?;

        let projection = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;
        assert!(projection.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(projection.graph.has_edge(MEMORY_B, MEMORY_A));
        assert!(projection.graph.has_edge(MEMORY_C, MEMORY_D));
        let family_attrs = projection
            .graph
            .edge_attrs(MEMORY_A, MEMORY_B)
            .ok_or_else(|| "typed family attrs should exist".to_string())?;
        assert_eq!(
            family_attrs.get("relation"),
            Some(&CgseValue::String("failure_family".to_string()))
        );
        let reverted_attrs = projection
            .graph
            .edge_attrs(MEMORY_C, MEMORY_D)
            .ok_or_else(|| "typed reverted-at-sha attrs should exist".to_string())?;
        assert_eq!(
            reverted_attrs.get("relation"),
            Some(&CgseValue::String("failure_reverted_at_sha".to_string()))
        );

        let contradiction_graph = graph_result(
            super::build_contradiction_subgraph_from_memory_links(&connection, WORKSPACE_ID),
        )?;
        assert!(contradiction_graph.has_edge(MEMORY_A, MEMORY_B));
        assert_eq!(
            contradiction_graph
                .edge_attrs(MEMORY_A, MEMORY_B)
                .and_then(|attrs| attrs.get("typed_field")),
            Some(&CgseValue::String("family".to_string()))
        );

        let causal_graph = graph_result(super::build_causal_evidence_graph_from_table(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert!(causal_graph.has_edge(MEMORY_C, MEMORY_D));
        assert_eq!(
            causal_graph
                .edge_attrs(MEMORY_C, MEMORY_D)
                .and_then(|attrs| attrs.get("relation")),
            Some(&CgseValue::String("failure_reverted_at_sha".to_string()))
        );
        assert_eq!(
            causal_graph
                .edge_attrs(MEMORY_C, MEMORY_D)
                .and_then(|attrs| attrs.get("contribution_score")),
            Some(&CgseValue::Float(0.35))
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn contradiction_snapshot_refresh_persists_typed_failure_edges() -> TestResult {
        let connection = open_projection_db()?;
        insert_memory_with_kind(
            &connection,
            MEMORY_D,
            "failure",
            "Failure family: cache churn.",
        )?;
        insert_memory_with_kind(
            &connection,
            MEMORY_E,
            "failure",
            "Another failure family: cache churn.",
        )?;
        connection
            .set_memory_typed_fields_json(MEMORY_D, Some(r#"{"family":"cache churn"}"#))
            .map_err(|error| error.to_string())?;
        connection
            .set_memory_typed_fields_json(MEMORY_E, Some(r#"{"family":"Cache   Churn"}"#))
            .map_err(|error| error.to_string())?;

        let report = graph_result(super::refresh_graph_snapshot_by_type(
            &connection,
            WORKSPACE_ID,
            GraphSnapshotType::ContradictionSubgraph,
            &super::CentralityRefreshOptions::default(),
        ))?;

        assert_eq!(
            report.centrality.status,
            super::CentralityRefreshStatus::Refreshed
        );
        assert_eq!(report.centrality.node_count, 2);
        assert_eq!(report.centrality.edge_count, 2);
        let snapshot = report
            .snapshot
            .ok_or_else(|| "contradiction snapshot should persist".to_string())?;
        assert_eq!(
            snapshot.graph_type,
            GraphSnapshotType::ContradictionSubgraph
        );
        assert_eq!(snapshot.source_generation, 1);

        let latest = connection
            .get_latest_graph_snapshot(WORKSPACE_ID, GraphSnapshotType::ContradictionSubgraph)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "latest contradiction snapshot should exist".to_string())?;
        let metrics: serde_json::Value =
            serde_json::from_str(&latest.metrics_json).map_err(|error| error.to_string())?;
        let edges = metrics
            .pointer("/graph/edges")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| {
                "contradiction snapshot metrics should include graph edges".to_string()
            })?;
        assert_eq!(edges.len(), 2);
        let typed_edge = edges
            .iter()
            .find(|edge| edge["source"] == MEMORY_D && edge["target"] == MEMORY_E)
            .ok_or_else(|| "typed family edge should be persisted".to_string())?;
        assert_eq!(
            typed_edge["attrs"]["relation"],
            serde_json::Value::String("failure_family".to_string())
        );
        assert_eq!(
            typed_edge["attrs"]["source"],
            serde_json::Value::String("typed_fields".to_string())
        );
        assert_eq!(
            typed_edge["attrs"]["typed_field"],
            serde_json::Value::String("family".to_string())
        );
        assert_eq!(
            typed_edge["attrs"]["contribution_score"],
            serde_json::json!(0.25)
        );
        assert!(
            typed_edge["attrs"]["typed_value_hash"]
                .as_str()
                .is_some_and(|hash| hash.starts_with("blake3:")),
            "typed edge should carry a redacted value hash"
        );

        let export = graph_result(super::export_graph_snapshot(
            &connection,
            &super::GraphExportOptions {
                workspace_id: WORKSPACE_ID.to_string(),
                graph_type: GraphSnapshotType::ContradictionSubgraph,
                snapshot_id: Some(latest.id.clone()),
                format: super::GraphExportFormat::Mermaid,
            },
        ))?;
        assert_eq!(export.status, super::GraphExportStatus::Exported);
        assert_eq!(export.node_count, 2);
        assert_eq!(export.edge_count, 2);
        assert!(
            export.diagram.contains("failure_family"),
            "export diagram should carry typed relation label: {}",
            export.diagram
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn frontier_projection_uses_seed_neighborhood_instead_of_full_graph() -> TestResult {
        let connection = open_projection_db()?;
        insert_memory(&connection, MEMORY_D, "Unrelated graph memory")?;
        insert_link(
            &connection,
            "link_00000000000000000000000031",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000032",
            MEMORY_C,
            MEMORY_D,
            true,
            0.9,
            0.9,
        )?;

        let projection = graph_result(super::build_memory_graph_for_frontier(
            &connection,
            &[MEMORY_A.to_string()],
            &super::FrontierProjectionOptions {
                max_depth: 2,
                max_edges: 30,
                min_weight: None,
                min_confidence: None,
            },
        ))?;

        assert_eq!(projection.node_count, 2);
        assert_eq!(projection.edge_count, 1);
        assert!(projection.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(!projection.graph.has_node(MEMORY_C));
        assert!(!projection.graph.has_node(MEMORY_D));

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn frontier_projection_depth_two_does_not_overexpand_chain() -> TestResult {
        let connection = open_projection_db()?;
        insert_memory(&connection, MEMORY_D, "Outside depth-two frontier")?;
        insert_link(
            &connection,
            "link_00000000000000000000000035",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000036",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000037",
            MEMORY_C,
            MEMORY_D,
            true,
            0.9,
            0.9,
        )?;

        let projection = graph_result(super::build_memory_graph_for_frontier(
            &connection,
            &[MEMORY_A.to_string()],
            &super::FrontierProjectionOptions {
                max_depth: 2,
                max_edges: 30,
                min_weight: None,
                min_confidence: None,
            },
        ))?;

        assert_eq!(projection.node_count, 3);
        assert_eq!(projection.edge_count, 2);
        assert!(projection.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(projection.graph.has_edge(MEMORY_B, MEMORY_C));
        assert!(!projection.graph.has_node(MEMORY_D));
        assert!(!projection.graph.has_edge(MEMORY_C, MEMORY_D));

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn frontier_projection_respects_edge_cap() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000033",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000034",
            MEMORY_A,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;

        let projection = graph_result(super::build_memory_graph_for_frontier(
            &connection,
            &[MEMORY_A.to_string()],
            &super::FrontierProjectionOptions {
                max_depth: 2,
                max_edges: 1,
                min_weight: None,
                min_confidence: None,
            },
        ))?;

        assert_eq!(projection.edge_count, 1);

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn projection_filters_by_weight_and_confidence() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000021",
            MEMORY_A,
            MEMORY_B,
            true,
            0.8,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000022",
            MEMORY_B,
            MEMORY_C,
            true,
            0.2,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000023",
            MEMORY_C,
            MEMORY_A,
            true,
            0.8,
            0.3,
        )?;

        let projection = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions {
                link_limit: None,
                min_weight: Some(0.5),
                min_confidence: Some(0.8),
            },
        ))?;

        assert_eq!(projection.node_count, 2);
        assert_eq!(projection.edge_count, 1);
        assert!(projection.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(!projection.graph.has_edge(MEMORY_B, MEMORY_C));
        assert!(!projection.graph.has_edge(MEMORY_C, MEMORY_A));

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn projection_filters_non_allowed_mesh_link_metadata() -> TestResult {
        let connection = open_projection_db()?;
        insert_memory(&connection, MEMORY_D, "Filtered mesh metadata memory")?;
        insert_link(
            &connection,
            "link_00000000000000000000000024",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000025",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
            Some(mesh_link_metadata("allow", "metadata", true)),
        )?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000026",
            MEMORY_C,
            MEMORY_A,
            true,
            0.9,
            0.9,
            Some(mesh_link_metadata("deny", "metadata", true)),
        )?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000027",
            MEMORY_A,
            MEMORY_C,
            true,
            0.9,
            0.9,
            Some(mesh_link_metadata("quarantine", "curationSignal", true)),
        )?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000028",
            MEMORY_C,
            MEMORY_B,
            true,
            0.9,
            0.9,
            Some(mesh_link_metadata("allow", "metadata", false)),
        )?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000029",
            MEMORY_B,
            MEMORY_A,
            true,
            0.9,
            0.9,
            Some(mesh_link_metadata_with_policy_action(
                "allow", "metadata", true, "deny",
            )),
        )?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000030",
            MEMORY_A,
            MEMORY_D,
            true,
            0.9,
            0.9,
            Some(mesh_link_metadata_with_policy_direction(
                "allow", "metadata", true, "outbound", "allow",
            )),
        )?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000031",
            MEMORY_B,
            MEMORY_D,
            true,
            0.9,
            0.9,
            Some(mesh_link_metadata_with_policy_json_string(
                "allow", "metadata", true,
            )),
        )?;

        let projection = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;

        assert_eq!(projection.node_count, 3);
        assert_eq!(projection.edge_count, 2);
        assert!(projection.graph.has_edge(MEMORY_A, MEMORY_B));
        assert!(projection.graph.has_edge(MEMORY_B, MEMORY_C));
        assert!(!projection.graph.has_node(MEMORY_D));
        assert!(!projection.graph.has_edge(MEMORY_C, MEMORY_A));
        assert!(!projection.graph.has_edge(MEMORY_A, MEMORY_C));
        assert!(!projection.graph.has_edge(MEMORY_C, MEMORY_B));

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn projection_attaches_cached_remote_origin_edge_attrs() -> TestResult {
        let connection = open_projection_db()?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000032",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
            Some(mesh_link_metadata_with_stale_cache(
                "allow",
                "graphSignal",
                true,
            )),
        )?;

        let projection = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;
        let attrs = projection
            .graph
            .edge_attrs(MEMORY_B, MEMORY_C)
            .ok_or_else(|| "cached remote graph edge should exist".to_string())?;

        assert_eq!(
            attrs.get("graph_origin"),
            Some(&CgseValue::String("remote_cached".to_owned()))
        );
        assert_eq!(
            attrs.get("origin_node"),
            Some(&CgseValue::String("peer_builder_one".to_owned()))
        );
        assert_eq!(
            attrs.get("origin_workspace_id"),
            Some(&CgseValue::String("wsp_remote_beta".to_owned()))
        );
        assert_eq!(
            attrs.get("trust_lane"),
            Some(&CgseValue::String("mesh_metadata".to_owned()))
        );
        assert_eq!(
            attrs.get("remote_graph_stale"),
            Some(&CgseValue::Bool(true))
        );

        connection.close().map_err(|error| error.to_string())
    }

    fn mesh_link_metadata(
        workspace_scope_decision: &str,
        material_lane: &str,
        complete: bool,
    ) -> String {
        mesh_link_metadata_with_optional_policy_action(
            workspace_scope_decision,
            material_lane,
            complete,
            None,
        )
    }

    fn mesh_link_metadata_with_policy_action(
        workspace_scope_decision: &str,
        material_lane: &str,
        complete: bool,
        policy_action: &str,
    ) -> String {
        mesh_link_metadata_with_policy_direction(
            workspace_scope_decision,
            material_lane,
            complete,
            "inbound",
            policy_action,
        )
    }

    fn mesh_link_metadata_with_policy_direction(
        workspace_scope_decision: &str,
        material_lane: &str,
        complete: bool,
        policy_direction: &str,
        policy_action: &str,
    ) -> String {
        mesh_link_metadata_with_optional_policy_action(
            workspace_scope_decision,
            material_lane,
            complete,
            Some((policy_direction, policy_action)),
        )
    }

    fn mesh_link_metadata_with_policy_json_string(
        workspace_scope_decision: &str,
        material_lane: &str,
        complete: bool,
    ) -> String {
        let mut metadata = serde_json::from_str::<serde_json::Value>(
            &mesh_link_metadata_with_optional_policy_action(
                workspace_scope_decision,
                material_lane,
                complete,
                None,
            ),
        )
        .expect("mesh link metadata fixture should be valid JSON");
        if let Some(mesh) = metadata
            .get_mut("mesh")
            .and_then(serde_json::Value::as_object_mut)
        {
            mesh.insert(
                "policyDecisionJson".to_owned(),
                serde_json::json!(
                    "{\"schema\":\"ee.mesh.policy_decision.v1\",\"direction\":\"inbound\",\"action\":\"allow\"}"
                ),
            );
        }
        metadata.to_string()
    }

    fn mesh_link_metadata_with_stale_cache(
        workspace_scope_decision: &str,
        material_lane: &str,
        complete: bool,
    ) -> String {
        let mut metadata = serde_json::from_str::<serde_json::Value>(&mesh_link_metadata(
            workspace_scope_decision,
            material_lane,
            complete,
        ))
        .expect("mesh link metadata fixture should be valid JSON");
        if let Some(mesh) = metadata
            .get_mut("mesh")
            .and_then(serde_json::Value::as_object_mut)
        {
            mesh.insert("cacheStatus".to_owned(), serde_json::json!("stale"));
        }
        metadata.to_string()
    }

    fn mesh_link_metadata_with_optional_policy_action(
        workspace_scope_decision: &str,
        material_lane: &str,
        complete: bool,
        policy_action: Option<(&str, &str)>,
    ) -> String {
        let mut mesh = serde_json::json!({
            "workspaceScopeDecision": workspace_scope_decision,
            "workspaceId": "wsp_local_alpha",
            "cachedMaterialId": "mesh_link_123",
            "originWorkspaceId": "wsp_remote_beta",
            "originWorkspaceLabel": "/Users/alice/private/repo",
            "producerPeerId": "peer_builder_one",
            "producerPeerLabel": "/Users/alice/private/peer-agent",
            "materialLane": material_lane,
            "importDecisionId": "mesh_dec_456",
            "trustLane": "mesh_metadata",
            "redactionPosture": "standard"
        });
        if !complete && let Some(object) = mesh.as_object_mut() {
            object.remove("trustLane");
        }
        if let Some((policy_direction, policy_action)) = policy_action
            && let Some(object) = mesh.as_object_mut()
        {
            object.insert(
                "policyDecision".to_owned(),
                serde_json::json!({
                    "schema": "ee.mesh.policy_decision.v1",
                    "direction": policy_direction,
                    "action": policy_action,
                }),
            );
        }
        serde_json::json!({ "mesh": mesh }).to_string()
    }

    #[cfg(feature = "graph")]
    #[test]
    fn centrality_wrappers_return_scores_for_projection_nodes() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000031",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000032",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;

        let projection = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;
        let pagerank = graph_result(super::compute_pagerank(&projection))?;
        let betweenness = graph_result(super::compute_betweenness(&projection))?;

        assert_eq!(pagerank.scores.len(), projection.node_count);
        assert_eq!(betweenness.scores.len(), projection.node_count);
        assert!(pagerank.scores.iter().any(|score| score.node == MEMORY_A));
        assert!(
            betweenness
                .scores
                .iter()
                .any(|score| score.node == MEMORY_B)
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn pagerank_wrapper_uses_policy_alpha() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000033",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000034",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;

        let projection = graph_result(super::build_memory_graph(
            &connection,
            &super::ProjectionOptions::default(),
        ))?;
        let default = graph_result(super::compute_pagerank_with_policy(
            &projection,
            super::algorithms::PprPolicy::from_optional_config(None),
        ))?;
        let overridden = graph_result(super::compute_pagerank_with_policy(
            &projection,
            super::algorithms::PprPolicy::from_optional_config(Some(0.90)),
        ))?;
        let default_b_score = default
            .scores
            .iter()
            .find(|score| score.node == MEMORY_B)
            .map(|score| score.score)
            .ok_or_else(|| "default PageRank result should include MEMORY_B".to_owned())?;
        let overridden_b_score = overridden
            .scores
            .iter()
            .find(|score| score.node == MEMORY_B)
            .map(|score| score.score)
            .ok_or_else(|| "overridden PageRank result should include MEMORY_B".to_owned())?;

        assert!((default_b_score - overridden_b_score).abs() > 1.0e-6);

        connection.close().map_err(|error| error.to_string())
    }

    // -------------------------------------------------------------------------
    // Centrality Refresh Tests (EE-165)
    // -------------------------------------------------------------------------

    #[test]
    fn centrality_refresh_status_strings_are_stable() {
        use super::CentralityRefreshStatus;
        assert_eq!(CentralityRefreshStatus::Refreshed.as_str(), "refreshed");
        assert_eq!(CentralityRefreshStatus::EmptyGraph.as_str(), "empty_graph");
        assert_eq!(
            CentralityRefreshStatus::MemoryBudgetRefused.as_str(),
            "memory_budget_refused"
        );
        assert_eq!(CentralityRefreshStatus::DryRun.as_str(), "dry_run");
        assert_eq!(
            CentralityRefreshStatus::GraphFeatureDisabled.as_str(),
            "graph_feature_disabled"
        );
    }

    #[test]
    fn centrality_refresh_schema_is_versioned() {
        assert_eq!(
            super::CENTRALITY_REFRESH_SCHEMA_V1,
            "ee.graph.centrality_refresh.v1"
        );
    }

    fn centrality_report(
        status: super::CentralityRefreshStatus,
        scores: Vec<super::MemoryCentralityScore>,
    ) -> super::CentralityRefreshReport {
        super::CentralityRefreshReport {
            version: env!("CARGO_PKG_VERSION"),
            status,
            pagerank_status: super::CentralityAlgorithmStatus::from_refresh_status(status),
            betweenness_status: super::CentralityAlgorithmStatus::from_refresh_status(status),
            hits_status: super::CentralityAlgorithmStatus::from_refresh_status(status),
            dry_run: status == super::CentralityRefreshStatus::DryRun,
            node_count: scores.len(),
            edge_count: scores.len().saturating_sub(1),
            projection_ms: 1.0,
            pagerank_ms: 2.0,
            betweenness_ms: 3.0,
            hits_ms: 4.0,
            total_ms: 10.0,
            top_pagerank: Vec::new(),
            top_betweenness: Vec::new(),
            top_hubs: Vec::new(),
            top_authorities: Vec::new(),
            scores,
        }
    }

    fn centrality_score(
        memory_id: &str,
        pagerank: f64,
        betweenness: f64,
    ) -> super::MemoryCentralityScore {
        super::MemoryCentralityScore {
            memory_id: memory_id.to_owned(),
            pagerank,
            betweenness,
            hub: 0.0,
            authority: 0.0,
        }
    }

    fn raw_centrality_score(node: &str, score: f64) -> fnx_algorithms::CentralityScore {
        fnx_algorithms::CentralityScore {
            node: node.to_owned(),
            score,
        }
    }

    #[test]
    fn centrality_sort_uses_radix_memory_id_tie_break_after_metrics() {
        let first = numbered_memory_id(11);
        let second = numbered_memory_id(12);
        let lower_secondary = numbered_memory_id(13);
        let lower_primary = numbered_memory_id(14);
        let mut scores = vec![
            centrality_score(&lower_primary, 0.7, 0.9),
            centrality_score(&lower_secondary, 0.8, 0.1),
            centrality_score(&second, 0.8, 0.2),
            centrality_score(&first, 0.8, 0.2),
        ];

        super::sort_scores_by_metrics_desc_then_memory_id(
            &mut scores,
            |score| score.pagerank,
            |score| score.betweenness,
        );

        let ordered = scores
            .iter()
            .map(|score| score.memory_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ordered,
            vec![
                first.as_str(),
                second.as_str(),
                lower_secondary.as_str(),
                lower_primary.as_str(),
            ]
        );
    }

    #[test]
    fn merge_centrality_scores_uses_betweenness_lookup() -> TestResult {
        let pagerank_scores = vec![
            raw_centrality_score(MEMORY_A, 0.4),
            raw_centrality_score(MEMORY_B, 0.3),
            raw_centrality_score(MEMORY_C, 0.2),
        ];
        let betweenness_scores = vec![
            raw_centrality_score(MEMORY_C, 0.9),
            raw_centrality_score(MEMORY_A, 0.2),
            raw_centrality_score(MEMORY_A, 0.7),
        ];
        let hits = super::hits::HitsScores::default();

        let scores = super::merge_centrality_scores(&pagerank_scores, &betweenness_scores, &hits);
        let scores_by_id: std::collections::BTreeMap<&str, &super::MemoryCentralityScore> = scores
            .iter()
            .map(|score| (score.memory_id.as_str(), score))
            .collect();

        let a = scores_by_id
            .get(MEMORY_A)
            .copied()
            .ok_or_else(|| "MEMORY_A score missing".to_owned())?;
        let b = scores_by_id
            .get(MEMORY_B)
            .copied()
            .ok_or_else(|| "MEMORY_B score missing".to_owned())?;
        let c = scores_by_id
            .get(MEMORY_C)
            .copied()
            .ok_or_else(|| "MEMORY_C score missing".to_owned())?;

        assert_eq!(a.pagerank, 0.4);
        assert_eq!(a.betweenness, 0.2);
        assert_eq!(a.hub, 0.0);
        assert_eq!(a.authority, 0.0);
        assert_eq!(b.pagerank, 0.3);
        assert_eq!(b.betweenness, 0.0);
        assert_eq!(c.pagerank, 0.2);
        assert_eq!(c.betweenness, 0.9);
        Ok(())
    }

    fn stored_memory_link(id: &str, src: &str, dst: &str) -> crate::db::StoredMemoryLink {
        crate::db::StoredMemoryLink {
            id: id.to_owned(),
            src_memory_id: src.to_owned(),
            dst_memory_id: dst.to_owned(),
            relation: "relates_to".to_owned(),
            weight: 1.0,
            confidence: 1.0,
            directed: true,
            evidence_count: 1,
            last_reinforced_at: None,
            source: "test".to_owned(),
            created_at: "2026-01-01T00:00:00Z".to_owned(),
            created_by: None,
            metadata_json: None,
        }
    }

    // Measure the production serializers and stored topology independently
    // of algorithm runtime. The memory-link scores are deterministic inputs.
    pub(crate) fn snapshot_storage_fixture(
        workspace_id: &str,
        graph_type: GraphSnapshotType,
        version: u32,
    ) -> TestResult<CreateGraphSnapshotInput> {
        const N: usize = 5_000;
        let memory = |i: usize| format!("mem_{:026}", i % N);
        let topology = match graph_type {
            GraphSnapshotType::MemoryLinks => {
                let links = (0..3 * N)
                    .map(|i| {
                        stored_memory_link(
                            &format!("link_{i:026}"),
                            &memory(i),
                            &memory(i + 1 + i / N),
                        )
                    })
                    .collect::<Vec<_>>();
                let scores = (0..N)
                    .map(|i| centrality_score(&memory(i), 0.0002, 0.125))
                    .collect();
                let mut report =
                    centrality_report(super::CentralityRefreshStatus::Refreshed, scores);
                (report.node_count, report.edge_count) = super::memory_link_snapshot_shape(&links);
                let input = graph_result(super::graph_snapshot_persistence_input(
                    &report,
                    &links,
                    &super::CentralityRefreshOptions::default(),
                ))?;
                super::TypedGraphSnapshotTopology {
                    node_count: report.node_count,
                    edge_count: report.edge_count,
                    source_generation: input.source_generation,
                    metrics_json: input.metrics_json,
                }
            }
            GraphSnapshotType::CausalEvidence => {
                let rows = (0..2 * N)
                    .map(|i| super::CausalEvidenceGraphRow {
                        edge_id: format!("cause_{i:026}"),
                        failure_id: memory(i),
                        candidate_cause_id: memory(i + 1 + i / N),
                        contribution_score: 0.75,
                        evidence_count: 2,
                        computed_at: "2026-01-01T00:00:00Z".to_owned(),
                        method: "direct".to_owned(),
                    })
                    .collect::<Vec<_>>();
                let graph = graph_result(super::build_causal_evidence_graph_from_rows(&rows))?;
                graph_result(super::typed_directed_graph_snapshot_topology(
                    graph_type,
                    &graph,
                    rows.len(),
                ))?
            }
            GraphSnapshotType::RevisionDag => {
                let rows = (0..N)
                    .map(|i| super::RevisionDagMemoryRow {
                        memory_id: memory(i),
                        logical_id: memory(0),
                        valid_from: chrono::DateTime::UNIX_EPOCH,
                        created_at: chrono::DateTime::UNIX_EPOCH,
                    })
                    .collect::<Vec<_>>();
                let graph = graph_result(super::build_revision_dag_from_rows(&rows, &[]))?;
                graph_result(super::typed_directed_graph_snapshot_topology(
                    graph_type,
                    &graph,
                    rows.len(),
                ))?
            }
            GraphSnapshotType::RuleProvenance => {
                let rows = (0..2 * N)
                    .map(|i| super::RuleProvenanceRow {
                        rule_id: format!("rule_{:026}", (i + i / N) % 500),
                        memory_id: memory(i),
                        role: "support".to_owned(),
                    })
                    .collect::<Vec<_>>();
                let graph = graph_result(super::build_rule_provenance_bipartite_from_rows(&rows))?;
                graph_result(super::typed_undirected_graph_snapshot_topology(
                    graph_type,
                    &graph,
                    rows.len(),
                ))?
            }
            GraphSnapshotType::ContradictionSubgraph => {
                let rows = (0..N)
                    .map(|i| super::ContradictionSubgraphRow {
                        link_id: format!("link_{i:026}"),
                        src_memory_id: memory(i),
                        dst_memory_id: memory(i + 1),
                        relation: "contradicts".to_owned(),
                        weight: 1.0,
                        confidence: 0.75,
                        directed: true,
                        evidence_count: 1,
                        source: "manual".to_owned(),
                        typed_field: None,
                        typed_value_hash: None,
                        contribution_score: None,
                    })
                    .collect::<Vec<_>>();
                let graph = graph_result(super::build_contradiction_subgraph_from_rows(&rows))?;
                graph_result(super::typed_directed_graph_snapshot_topology(
                    graph_type,
                    &graph,
                    rows.len(),
                ))?
            }
            other => return Err(format!("no storage fixture for {other}")),
        };
        Ok(CreateGraphSnapshotInput {
            workspace_id: workspace_id.to_owned(),
            snapshot_version: version,
            schema_version: super::GRAPH_EXPORT_SCHEMA_V1.to_owned(),
            graph_type,
            node_count: u32::try_from(topology.node_count).map_err(|error| error.to_string())?,
            edge_count: u32::try_from(topology.edge_count).map_err(|error| error.to_string())?,
            content_hash: super::graph_snapshot_content_hash(graph_type, &topology.metrics_json),
            source_generation: topology.source_generation,
            metrics_json: topology.metrics_json,
            expires_at: None,
        })
    }

    #[test]
    fn memory_link_snapshot_shape_counts_unique_nodes_and_directed_edges() {
        let directed = stored_memory_link("link_directed", MEMORY_A, MEMORY_B);
        let mut undirected = stored_memory_link("link_undirected", MEMORY_B, MEMORY_C);
        undirected.directed = false;

        let (node_count, edge_count) = super::memory_link_snapshot_shape(&[directed, undirected]);

        assert_eq!(node_count, 3);
        assert_eq!(edge_count, 3);
    }

    #[test]
    fn graph_snapshot_metrics_reports_cached_remote_origin_summary() -> TestResult {
        let mut remote = stored_memory_link("link_remote_cached", MEMORY_A, MEMORY_B);
        remote.metadata_json = Some(mesh_link_metadata_with_stale_cache(
            "allow",
            "graphSignal",
            true,
        ));
        let centrality = super::CentralityRefreshReport {
            version: env!("CARGO_PKG_VERSION"),
            status: super::CentralityRefreshStatus::Refreshed,
            pagerank_status: super::CentralityAlgorithmStatus::Computed,
            betweenness_status: super::CentralityAlgorithmStatus::Computed,
            hits_status: super::CentralityAlgorithmStatus::Computed,
            dry_run: false,
            node_count: 2,
            edge_count: 1,
            projection_ms: 0.0,
            pagerank_ms: 0.0,
            betweenness_ms: 0.0,
            hits_ms: 0.0,
            total_ms: 0.0,
            scores: vec![
                super::MemoryCentralityScore {
                    memory_id: MEMORY_A.to_owned(),
                    pagerank: 0.5,
                    betweenness: 0.0,
                    hub: 0.0,
                    authority: 0.0,
                },
                super::MemoryCentralityScore {
                    memory_id: MEMORY_B.to_owned(),
                    pagerank: 0.5,
                    betweenness: 0.0,
                    hub: 0.0,
                    authority: 0.0,
                },
            ],
            top_pagerank: Vec::new(),
            top_betweenness: Vec::new(),
            top_hubs: Vec::new(),
            top_authorities: Vec::new(),
        };

        let first = graph_result(super::graph_snapshot_metrics_json(
            GraphSnapshotType::MemoryLinks,
            &centrality,
            &[remote.clone()],
            &super::ProjectionOptions::default(),
        ))?;
        let second = graph_result(super::graph_snapshot_metrics_json(
            GraphSnapshotType::MemoryLinks,
            &centrality,
            &[remote],
            &super::ProjectionOptions::default(),
        ))?;
        assert_eq!(first, second);
        let value: serde_json::Value =
            serde_json::from_str(&first).map_err(|error| error.to_string())?;

        assert_eq!(value["remoteGraph"]["status"], "stale");
        assert_eq!(value["remoteGraph"]["cachedEdgeCount"], 1);
        assert_eq!(value["remoteGraph"]["staleEdgeCount"], 1);
        assert_eq!(
            value["remoteGraph"]["degradedCodes"][0],
            super::GRAPH_REMOTE_PROJECTION_STALE_CODE
        );
        assert_eq!(value["edges"][0]["origin"]["originKind"], "remote_cached");
        assert_eq!(
            value["edges"][0]["origin"]["originNode"],
            "peer_builder_one"
        );
        assert_eq!(
            value["edges"][0]["origin"]["provenance"],
            "mesh://peer_builder_one/mesh_link_123"
        );
        Ok(())
    }

    #[test]
    fn graph_snapshot_metrics_round_trip_algorithm_statuses() -> TestResult {
        let link = stored_memory_link("link_algorithm_status", MEMORY_A, MEMORY_B);
        let centrality = super::CentralityRefreshReport {
            version: env!("CARGO_PKG_VERSION"),
            status: super::CentralityRefreshStatus::Refreshed,
            pagerank_status: super::CentralityAlgorithmStatus::Computed,
            betweenness_status: super::CentralityAlgorithmStatus::Computed,
            hits_status: super::CentralityAlgorithmStatus::TimedOut,
            dry_run: false,
            node_count: 2,
            edge_count: 1,
            projection_ms: 0.0,
            pagerank_ms: 0.0,
            betweenness_ms: 0.0,
            hits_ms: 1.0,
            total_ms: 1.0,
            scores: vec![
                super::MemoryCentralityScore {
                    memory_id: MEMORY_A.to_owned(),
                    pagerank: 0.6,
                    betweenness: 0.4,
                    hub: 0.0,
                    authority: 0.0,
                },
                super::MemoryCentralityScore {
                    memory_id: MEMORY_B.to_owned(),
                    pagerank: 0.4,
                    betweenness: 0.6,
                    hub: 0.0,
                    authority: 0.0,
                },
            ],
            top_pagerank: Vec::new(),
            top_betweenness: Vec::new(),
            top_hubs: Vec::new(),
            top_authorities: Vec::new(),
        };

        let metrics_json = graph_result(super::graph_snapshot_metrics_json(
            GraphSnapshotType::MemoryLinks,
            &centrality,
            &[link],
            &super::ProjectionOptions::default(),
        ))?;
        let value: serde_json::Value =
            serde_json::from_str(&metrics_json).map_err(|error| error.to_string())?;
        assert_eq!(
            value["centrality"]["algorithmStatus"]["pagerank"],
            "computed"
        );
        assert_eq!(
            value["centrality"]["algorithmStatus"]["betweenness"],
            "computed"
        );
        assert_eq!(value["centrality"]["algorithmStatus"]["hits"], "timed_out");
        assert_eq!(value["nodes"][0]["metricStatus"]["hub"], "timed_out");
        assert_eq!(value["nodes"][0]["metricStatus"]["authority"], "timed_out");

        let snapshot = StoredGraphSnapshot {
            id: "gsnap_0000000000000000000000888".to_owned(),
            workspace_id: WORKSPACE_ID.to_owned(),
            snapshot_version: 1,
            schema_version: "ee.graph.snapshot.v1".to_owned(),
            graph_type: GraphSnapshotType::MemoryLinks,
            node_count: 2,
            edge_count: 1,
            metrics_json,
            content_hash: "blake3:algorithm-status".to_owned(),
            source_generation: 1,
            created_at: "2026-05-22T00:00:00Z".to_owned(),
            expires_at: None,
            status: GraphSnapshotStatus::Valid,
        };
        let report = graph_result(super::graph_snapshot_centrality_report(&snapshot))?;
        assert_eq!(
            report.hits_status,
            super::CentralityAlgorithmStatus::TimedOut
        );
        assert!(report.top_hubs.is_empty());
        assert!(report.top_authorities.is_empty());
        Ok(())
    }

    #[test]
    fn graph_snapshot_centrality_report_computes_legacy_missing_hits_from_topology() -> TestResult {
        let snapshot = StoredGraphSnapshot {
            id: "gsnap_0000000000000000000000889".to_owned(),
            workspace_id: WORKSPACE_ID.to_owned(),
            snapshot_version: 1,
            schema_version: "ee.graph.snapshot.v1".to_owned(),
            graph_type: GraphSnapshotType::MemoryLinks,
            node_count: 2,
            edge_count: 1,
            metrics_json: serde_json::json!({
                "nodes": [
                    {
                        "id": MEMORY_A,
                        "memoryId": MEMORY_A,
                        "pagerank": 0.7,
                        "betweenness": 0.2,
                    },
                    {
                        "id": MEMORY_B,
                        "memoryId": MEMORY_B,
                        "pagerank": 0.3,
                        "betweenness": 0.8,
                    },
                ],
                "edges": [
                    {"source": MEMORY_A, "target": MEMORY_B},
                ],
            })
            .to_string(),
            content_hash: "blake3:legacy-missing-hits".to_owned(),
            source_generation: 1,
            created_at: "2026-05-22T00:00:00Z".to_owned(),
            expires_at: None,
            status: GraphSnapshotStatus::Valid,
        };

        let report = graph_result(super::graph_snapshot_centrality_report(&snapshot))?;

        assert_eq!(
            report.pagerank_status,
            super::CentralityAlgorithmStatus::Computed
        );
        assert_eq!(
            report.betweenness_status,
            super::CentralityAlgorithmStatus::Computed
        );
        assert_eq!(
            report.hits_status,
            super::CentralityAlgorithmStatus::Computed
        );
        let scores_by_id: std::collections::BTreeMap<_, _> = report
            .scores
            .iter()
            .map(|score| (score.memory_id.as_str(), score))
            .collect();
        assert_eq!(scores_by_id[MEMORY_A].pagerank, 0.7);
        assert_eq!(scores_by_id[MEMORY_A].betweenness, 0.2);
        assert_eq!(scores_by_id[MEMORY_B].pagerank, 0.3);
        assert_eq!(scores_by_id[MEMORY_B].betweenness, 0.8);
        assert!(!report.top_hubs.is_empty());
        assert!(!report.top_authorities.is_empty());
        assert!(report.scores.iter().any(|score| score.hub > 0.0));
        assert!(report.scores.iter().any(|score| score.authority > 0.0));
        Ok(())
    }

    #[test]
    fn graph_snapshot_centrality_report_computes_topology_only_snapshot() -> TestResult {
        let snapshot = StoredGraphSnapshot {
            id: "gsnap_0000000000000000000000891".to_owned(),
            workspace_id: WORKSPACE_ID.to_owned(),
            snapshot_version: 1,
            schema_version: "ee.graph.snapshot.v1".to_owned(),
            graph_type: GraphSnapshotType::MemoryLinks,
            node_count: 3,
            edge_count: 2,
            metrics_json: serde_json::json!({
                "nodes": [
                    {
                        "id": MEMORY_A,
                        "memoryId": MEMORY_A,
                    },
                    {
                        "id": MEMORY_B,
                        "memoryId": MEMORY_B,
                    },
                    {
                        "id": MEMORY_C,
                        "memoryId": MEMORY_C,
                    },
                ],
                "edges": [
                    {"source": MEMORY_A, "target": MEMORY_B},
                    {"source": MEMORY_B, "target": MEMORY_C},
                ],
            })
            .to_string(),
            content_hash: "blake3:topology-only-centrality".to_owned(),
            source_generation: 1,
            created_at: "2026-05-22T00:00:00Z".to_owned(),
            expires_at: None,
            status: GraphSnapshotStatus::Valid,
        };

        let report = graph_result(super::graph_snapshot_centrality_report(&snapshot))?;

        assert_eq!(report.status, super::CentralityRefreshStatus::Refreshed);
        assert_eq!(
            report.pagerank_status,
            super::CentralityAlgorithmStatus::Computed
        );
        assert_eq!(
            report.betweenness_status,
            super::CentralityAlgorithmStatus::Computed
        );
        assert_eq!(
            report.hits_status,
            super::CentralityAlgorithmStatus::Computed
        );
        assert_eq!(report.node_count, 3);
        assert_eq!(report.edge_count, 2);
        assert_eq!(report.scores.len(), 3);
        assert!(!report.top_pagerank.is_empty());
        assert!(!report.top_betweenness.is_empty());
        assert!(!report.top_hubs.is_empty());
        assert!(!report.top_authorities.is_empty());
        assert!(report.scores.iter().any(|score| score.pagerank > 0.0));
        assert!(report.scores.iter().any(|score| score.betweenness > 0.0));
        assert!(report.scores.iter().any(|score| score.hub > 0.0));
        assert!(report.scores.iter().any(|score| score.authority > 0.0));
        Ok(())
    }

    #[test]
    fn graph_snapshot_centrality_report_rejects_missing_computed_metric() -> TestResult {
        let snapshot = StoredGraphSnapshot {
            id: "gsnap_0000000000000000000000890".to_owned(),
            workspace_id: WORKSPACE_ID.to_owned(),
            snapshot_version: 1,
            schema_version: "ee.graph.snapshot.v1".to_owned(),
            graph_type: GraphSnapshotType::MemoryLinks,
            node_count: 1,
            edge_count: 0,
            metrics_json: serde_json::json!({
                "nodes": [
                    {
                        "id": MEMORY_A,
                        "memoryId": MEMORY_A,
                        "betweenness": 0.2,
                    },
                ],
                "edges": [],
                "centrality": {
                    "algorithmStatus": {
                        "pagerank": "computed",
                        "betweenness": "computed",
                        "hits": "skipped",
                    }
                },
            })
            .to_string(),
            content_hash: "blake3:missing-computed-pagerank".to_owned(),
            source_generation: 1,
            created_at: "2026-05-22T00:00:00Z".to_owned(),
            expires_at: None,
            status: GraphSnapshotStatus::Valid,
        };

        let error = super::graph_snapshot_centrality_report(&snapshot)
            .expect_err("computed pagerank without a score must fail closed");

        assert!(
            error
                .to_string()
                .contains("missing computed pagerank score"),
            "unexpected error: {error}"
        );
        Ok(())
    }

    #[test]
    fn graph_snapshot_budget_preflight_refuses_dense_graph_before_build() {
        let preflight = super::graph_snapshot_budget_preflight(100_000, 3_000_000);

        assert_eq!(preflight.node_count, 100_000);
        assert_eq!(preflight.edge_count, 3_000_000);
        assert!(preflight.refused());
        let crate::core::graph_memory_budget::SnapshotAdmissionDecision::Refuse(refusal) =
            preflight.decision
        else {
            panic!("expected memory budget refusal");
        };
        assert_eq!(
            refusal.code,
            crate::core::graph_memory_budget::LARGE_GRAPH_UNCACHED_CODE
        );
    }

    #[test]
    fn graph_snapshot_budget_preflight_uses_configured_policy() {
        let policy = crate::core::graph_memory_budget::MemoryBudgetPolicy {
            snapshot_cap_bytes: 1,
            ..crate::core::graph_memory_budget::MemoryBudgetPolicy::defaults()
        };
        let preflight = super::graph_snapshot_budget_preflight_with_policy(1, 1, &policy);

        assert!(preflight.refused());
        let crate::core::graph_memory_budget::SnapshotAdmissionDecision::Refuse(refusal) =
            preflight.decision
        else {
            panic!("expected configured memory budget refusal");
        };
        assert_eq!(refusal.limit_bytes, 1);
    }

    #[test]
    fn centrality_refresh_json_includes_memory_budget_degraded_when_refused() {
        let report = centrality_report(
            super::CentralityRefreshStatus::MemoryBudgetRefused,
            Vec::new(),
        );

        let json = report.data_json();
        let degraded = json["degraded"]
            .as_array()
            .expect("memory-budget refusal should emit degraded array");

        assert_eq!(json["status"], "memory_budget_refused");
        assert_eq!(degraded.len(), 1);
        assert_eq!(
            degraded[0]["code"],
            crate::core::graph_memory_budget::LARGE_GRAPH_UNCACHED_CODE
        );
        assert_eq!(degraded[0]["severity"], "high");
    }

    #[test]
    fn refresh_centrality_from_links_emits_hits_scores_and_top_hubs_authorities() -> TestResult {
        let links = vec![
            stored_memory_link("link_aaaaaaaaaaaaaaaaaaaaaaaaaaaa01", MEMORY_A, MEMORY_B),
            stored_memory_link("link_aaaaaaaaaaaaaaaaaaaaaaaaaaaa02", MEMORY_A, MEMORY_C),
            stored_memory_link("link_aaaaaaaaaaaaaaaaaaaaaaaaaaaa03", MEMORY_B, MEMORY_C),
        ];

        let report = graph_result(super::refresh_centrality_from_links(
            &links,
            false,
            &crate::core::graph_memory_budget::MemoryBudgetPolicy::defaults(),
            false,
        ))?;

        assert_eq!(report.status, super::CentralityRefreshStatus::Refreshed);
        if report.hits_ms < 0.0 {
            return Err(format!("hits_ms should be >= 0.0, got {}", report.hits_ms));
        }
        if report.top_hubs.is_empty() {
            return Err("top_hubs should be populated for a non-empty graph".to_owned());
        }
        if report.top_authorities.is_empty() {
            return Err("top_authorities should be populated for a non-empty graph".to_owned());
        }
        // Every score carries the new hub/authority columns.
        if report
            .scores
            .iter()
            .any(|s| s.hub.is_nan() || s.authority.is_nan())
        {
            return Err("hub/authority must be finite".to_owned());
        }
        // top_hubs is descending by hub.
        let hubs_descending = report
            .top_hubs
            .windows(2)
            .all(|w| w[0].hub >= w[1].hub - f64::EPSILON);
        if !hubs_descending {
            return Err(format!(
                "top_hubs not descending by hub: {:?}",
                report
                    .top_hubs
                    .iter()
                    .map(|s| (s.memory_id.clone(), s.hub))
                    .collect::<Vec<_>>()
            ));
        }
        // A is the pure hub (out-degree 2, in-degree 0) so it must rank first by hub.
        let top_hub = &report.top_hubs[0];
        if top_hub.memory_id != MEMORY_A {
            return Err(format!(
                "expected MEMORY_A as top hub, got {}",
                top_hub.memory_id
            ));
        }
        // C is the pure authority (in-degree 2, out-degree 0) so it must rank
        // first by authority.
        let top_authority = &report.top_authorities[0];
        if top_authority.memory_id != MEMORY_C {
            return Err(format!(
                "expected MEMORY_C as top authority, got {}",
                top_authority.memory_id
            ));
        }
        Ok(())
    }

    #[test]
    fn refresh_centrality_from_links_dry_run_initializes_hits_fields_to_default() -> TestResult {
        let report = graph_result(super::refresh_centrality_from_links(
            &[],
            true,
            &crate::core::graph_memory_budget::MemoryBudgetPolicy::defaults(),
            false,
        ))?;
        assert_eq!(report.status, super::CentralityRefreshStatus::DryRun);
        assert_eq!(report.hits_ms, 0.0);
        assert!(report.top_hubs.is_empty());
        assert!(report.top_authorities.is_empty());
        Ok(())
    }

    #[test]
    fn merge_centrality_scores_carries_hub_and_authority_lookup() -> TestResult {
        let pagerank_scores = vec![
            raw_centrality_score(MEMORY_A, 0.4),
            raw_centrality_score(MEMORY_B, 0.3),
            raw_centrality_score(MEMORY_C, 0.2),
        ];
        let betweenness_scores = vec![raw_centrality_score(MEMORY_A, 0.1)];
        let mut hubs = std::collections::BTreeMap::new();
        hubs.insert(MEMORY_A.to_owned(), 0.7);
        hubs.insert(MEMORY_C.to_owned(), 0.1);
        let mut authorities = std::collections::BTreeMap::new();
        authorities.insert(MEMORY_B.to_owned(), 0.9);
        authorities.insert(MEMORY_C.to_owned(), 0.2);
        let hits = super::hits::HitsScores { hubs, authorities };

        let scores = super::merge_centrality_scores(&pagerank_scores, &betweenness_scores, &hits);
        let scores_by_id: std::collections::BTreeMap<&str, &super::MemoryCentralityScore> = scores
            .iter()
            .map(|score| (score.memory_id.as_str(), score))
            .collect();

        let a = scores_by_id
            .get(MEMORY_A)
            .copied()
            .ok_or_else(|| "MEMORY_A score missing".to_owned())?;
        let b = scores_by_id
            .get(MEMORY_B)
            .copied()
            .ok_or_else(|| "MEMORY_B score missing".to_owned())?;
        let c = scores_by_id
            .get(MEMORY_C)
            .copied()
            .ok_or_else(|| "MEMORY_C score missing".to_owned())?;

        assert_eq!(a.hub, 0.7);
        assert_eq!(a.authority, 0.0);
        assert_eq!(b.hub, 0.0);
        assert_eq!(b.authority, 0.9);
        assert_eq!(c.hub, 0.1);
        assert_eq!(c.authority, 0.2);
        Ok(())
    }

    fn karate_memory_id(node: u8) -> String {
        format!("mem_karate_{node:02}")
    }

    fn karate_degree(node: u8) -> usize {
        KARATE_EDGE_PAIRS
            .iter()
            .filter(|edge| edge.0 == node || edge.1 == node)
            .count()
    }

    fn karate_graph_snapshot_metrics_json() -> TestResult<String> {
        let nodes: Vec<_> = (1_u8..=34)
            .map(|node| {
                let memory_id = karate_memory_id(node);
                let degree = u32::try_from(karate_degree(node))
                    .map_err(|error| format!("karate degree should fit u32: {error}"))?;
                Ok(serde_json::json!({
                    "id": memory_id,
                    "memoryId": memory_id,
                    "label": format!("Karate {node:02}"),
                    "pagerank": f64::from(35_u8 - node) / 100.0,
                    "betweenness": f64::from(degree) / 100.0,
                }))
            })
            .collect::<Result<_, String>>()?;
        let edges: Vec<_> = KARATE_EDGE_PAIRS
            .iter()
            .enumerate()
            .map(|(index, (source, target))| {
                serde_json::json!({
                    "id": format!("edge_karate_{:03}", index + 1),
                    "source": karate_memory_id(*source),
                    "target": karate_memory_id(*target),
                    "sourceMemoryId": karate_memory_id(*source),
                    "targetMemoryId": karate_memory_id(*target),
                    "relation": "karate_tie",
                    "label": "club tie",
                    "directed": false,
                    "weight": 1.0,
                    "confidence": 1.0,
                    "evidenceCount": 1,
                    "sourceKind": "fixture",
                })
            })
            .collect();
        let top_pagerank = (1_u8..=10).map(karate_memory_id).collect::<Vec<_>>();
        let top_betweenness = [1_u8, 34, 33, 3, 2, 4, 32, 9, 14, 24]
            .into_iter()
            .map(karate_memory_id)
            .collect::<Vec<_>>();
        let metrics = serde_json::json!({
            "schema": "ee.graph.snapshot.metrics.v1",
            "graphType": GraphSnapshotType::MemoryLinks.as_str(),
            "graph": {
                "nodes": nodes.clone(),
                "edges": edges.clone(),
            },
            "nodes": nodes,
            "edges": edges,
            "centrality": {
                "status": super::CentralityRefreshStatus::Refreshed.as_str(),
                "topPagerank": top_pagerank,
                "topBetweenness": top_betweenness,
            },
        });

        serde_json::to_string(&metrics)
            .map_err(|error| format!("karate fixture metrics should serialize: {error}"))
    }

    #[test]
    fn graph_feature_enrichment_schema_is_versioned() {
        assert_eq!(
            super::GRAPH_FEATURE_ENRICHMENT_SCHEMA_V1,
            "ee.graph.feature_enrichment.v1"
        );
        assert_eq!(
            super::GraphFeatureEnrichmentStatus::Enriched.as_str(),
            "enriched"
        );
        assert_eq!(
            super::GraphFeatureEnrichmentStatus::ScoresUnavailable.as_str(),
            "scores_unavailable"
        );
    }

    #[test]
    fn graph_feature_enrichment_orders_and_caps_boosts() -> TestResult {
        let centrality = centrality_report(
            super::CentralityRefreshStatus::Refreshed,
            vec![
                centrality_score(MEMORY_C, 0.2, 0.9),
                centrality_score(MEMORY_A, 0.9, 0.1),
                centrality_score(MEMORY_B, 0.5, 0.5),
            ],
        );

        let report = super::enrich_graph_features(
            &centrality,
            &super::GraphFeatureEnrichmentOptions {
                max_features: 2,
                min_combined_score: 0.01,
                max_selection_boost: 0.12,
            },
        );

        assert_eq!(report.status, super::GraphFeatureEnrichmentStatus::Enriched);
        assert!(report.limited);
        assert_eq!(report.features.len(), 2);
        assert_eq!(report.features[0].memory_id, MEMORY_A);
        assert_eq!(report.features[1].memory_id, MEMORY_B);
        assert!(report.features[0].selection_boost <= 0.12);
        assert!(report.features[0].labels.contains(&"hub".to_owned()));
        assert!(report.features[1].labels.contains(&"bridge".to_owned()));
        assert_eq!(
            report.features[0].combined_score_formula,
            super::GRAPH_COMBINED_SCORE_FORMULA
        );
        assert_eq!(
            report.features[0].selection_boost_formula,
            super::GRAPH_SELECTION_BOOST_FORMULA
        );
        assert_eq!(report.features[0].metric_components.len(), 2);
        assert_eq!(report.features[0].metric_components[0].name, "pagerank");
        assert_eq!(
            report.features[0].metric_components[0].source_field,
            "scores[].pagerank"
        );
        assert_eq!(report.features[0].metric_components[0].rank, Some(1));
        assert!((report.features[0].metric_components[0].weight - 0.6).abs() < f64::EPSILON);
        assert_eq!(
            report.features[0].metric_components[0].formula,
            "pagerank_contribution = pagerank.normalized * 0.6"
        );
        assert_eq!(report.features[0].metric_components[1].name, "betweenness");

        let json = report.data_json();
        assert_eq!(json["schema"], "ee.graph.feature_enrichment.v1");
        assert_eq!(json["summary"]["featureCount"], 2);
        assert_eq!(json["features"][0]["memoryId"], MEMORY_A);
        assert_eq!(
            json["features"][0]["combinedScoreFormula"],
            super::GRAPH_COMBINED_SCORE_FORMULA
        );
        assert_eq!(
            json["features"][0]["selectionBoostFormula"],
            super::GRAPH_SELECTION_BOOST_FORMULA
        );
        assert_eq!(
            json["features"][0]["metricComponents"][0]["sourceField"],
            "scores[].pagerank"
        );
        assert_eq!(
            json["features"][0]["metricComponents"][0]["formula"],
            "pagerank_contribution = pagerank.normalized * 0.6"
        );
        assert_eq!(
            json["features"][0]["metricComponents"][1]["sourceField"],
            "scores[].betweenness"
        );
        Ok(())
    }

    #[test]
    fn graph_feature_enrichment_reports_unavailable_scores() {
        let centrality = centrality_report(super::CentralityRefreshStatus::DryRun, Vec::new());

        let report = super::enrich_graph_features(
            &centrality,
            &super::GraphFeatureEnrichmentOptions::default(),
        );

        assert_eq!(
            report.status,
            super::GraphFeatureEnrichmentStatus::ScoresUnavailable
        );
        assert_eq!(report.degraded.len(), 1);
        assert_eq!(report.degraded[0].code, "centrality_dry_run");
        assert!(report.features.is_empty());
    }

    #[test]
    fn graph_feature_enrichment_disabled_matches_failure_mode_contract() {
        let centrality = centrality_report(
            super::CentralityRefreshStatus::GraphFeatureDisabled,
            Vec::new(),
        );

        let report = super::enrich_graph_features(
            &centrality,
            &super::GraphFeatureEnrichmentOptions::default(),
        );

        assert_eq!(
            report.status,
            super::GraphFeatureEnrichmentStatus::ScoresUnavailable
        );
        assert_eq!(
            report.source_status,
            super::CentralityRefreshStatus::GraphFeatureDisabled
        );
        assert_eq!(report.degraded.len(), 1);
        assert_eq!(report.degraded[0].code, "graph_feature_disabled");
        assert_eq!(report.degraded[0].severity, "medium");
        assert!(report.degraded[0].repair.contains("--features graph"));
        assert!(report.features.is_empty());
    }

    #[test]
    fn graph_feature_data_json_aggregates_degraded_entries() {
        let report = super::GraphFeatureEnrichmentReport {
            schema: super::GRAPH_FEATURE_ENRICHMENT_SCHEMA_V1,
            version: env!("CARGO_PKG_VERSION"),
            status: super::GraphFeatureEnrichmentStatus::ScoresUnavailable,
            source_status: super::CentralityRefreshStatus::GraphFeatureDisabled,
            source: super::GraphFeatureEnrichmentSource {
                kind: "live_centrality",
                workspace_id: None,
                graph_type: None,
                snapshot: None,
            },
            limited: false,
            max_features: 0,
            max_selection_boost: 0.0,
            features: Vec::new(),
            degraded: vec![
                super::GraphFeatureEnrichmentDegradation {
                    code: "graph_feature_disabled",
                    severity: "medium",
                    message: "graph feature support is disabled".to_owned(),
                    repair: "enable the graph feature".to_owned(),
                },
                super::GraphFeatureEnrichmentDegradation {
                    code: "graph_feature_disabled",
                    severity: "medium",
                    message: "graph feature support is still disabled".to_owned(),
                    repair: "enable the graph feature".to_owned(),
                },
            ],
        };

        let json = report.data_json();
        let degraded = json["degraded"]
            .as_array()
            .expect("degraded entries should serialize as an array");

        assert_eq!(degraded.len(), 1);
        assert_eq!(json["summary"]["degradedCount"], 1);
        assert_eq!(degraded[0]["code"], "graph_feature_disabled");
        assert_eq!(degraded[0]["severity"], "medium");
        assert_eq!(
            degraded[0]["sources"],
            serde_json::json!(["graph_feature_enrichment"])
        );
    }

    #[test]
    fn graph_feature_enrichment_uses_persisted_snapshot_scores() -> TestResult {
        let snapshot = StoredGraphSnapshot {
            id: "gsnap_0000000000000000000000999".to_owned(),
            workspace_id: WORKSPACE_ID.to_owned(),
            snapshot_version: 7,
            schema_version: "ee.graph.snapshot.v1".to_owned(),
            graph_type: GraphSnapshotType::MemoryLinks,
            node_count: 3,
            edge_count: 2,
            metrics_json: serde_json::json!({
                "nodes": [
                    {
                        "id": MEMORY_C,
                        "memoryId": MEMORY_C,
                        "pagerank": 0.2,
                        "betweenness": 0.9,
                    },
                    {
                        "id": MEMORY_A,
                        "memoryId": MEMORY_A,
                        "pagerank": 0.9,
                        "betweenness": 0.1,
                    },
                    {
                        "id": MEMORY_B,
                        "memoryId": MEMORY_B,
                        "pagerank": 0.5,
                        "betweenness": 0.5,
                    },
                ],
                "edges": [
                    {"source": MEMORY_A, "target": MEMORY_B},
                    {"source": MEMORY_B, "target": MEMORY_C},
                ],
            })
            .to_string(),
            content_hash: "blake3:snapshot-feature-source".to_owned(),
            source_generation: 42,
            created_at: "2026-05-05T00:00:00Z".to_owned(),
            expires_at: None,
            status: GraphSnapshotStatus::Valid,
        };

        let report = super::enrich_graph_features_from_graph_snapshot(
            Some(&snapshot),
            WORKSPACE_ID,
            GraphSnapshotType::MemoryLinks,
            &super::GraphFeatureEnrichmentOptions {
                max_features: 2,
                min_combined_score: 0.01,
                max_selection_boost: 0.12,
            },
        );

        assert_eq!(report.status, super::GraphFeatureEnrichmentStatus::Enriched);
        assert_eq!(report.source.kind, "graph_snapshot");
        assert_eq!(report.source.workspace_id.as_deref(), Some(WORKSPACE_ID));
        assert_eq!(report.source.graph_type.as_deref(), Some("memory_links"));
        let source_snapshot = report
            .source
            .snapshot
            .as_ref()
            .ok_or_else(|| "snapshot witness should be included".to_owned())?;
        assert_eq!(source_snapshot.id, snapshot.id);
        assert_eq!(source_snapshot.snapshot_version, 7);
        assert_eq!(source_snapshot.source_generation, 42);
        assert_eq!(source_snapshot.content_hash, snapshot.content_hash);
        assert_eq!(report.features.len(), 2);
        assert_eq!(report.features[0].memory_id, MEMORY_A);

        let json = report.data_json();
        assert_eq!(json["source"]["kind"], "graph_snapshot");
        assert_eq!(json["source"]["snapshot"]["id"], snapshot.id);
        assert_eq!(json["source"]["snapshot"]["sourceGeneration"], 42);
        Ok(())
    }

    #[test]
    fn graph_feature_enrichment_requires_snapshot_for_cli_source() {
        let report = super::enrich_graph_features_from_graph_snapshot(
            None,
            WORKSPACE_ID,
            GraphSnapshotType::MemoryLinks,
            &super::GraphFeatureEnrichmentOptions::default(),
        );

        assert_eq!(
            report.status,
            super::GraphFeatureEnrichmentStatus::ScoresUnavailable
        );
        assert_eq!(report.source.kind, "graph_snapshot");
        assert_eq!(report.degraded[0].code, "graph_snapshot_missing");
        assert!(report.features.is_empty());
    }

    #[test]
    fn graph_feature_enrichment_filters_non_finite_and_low_scores() {
        let centrality = centrality_report(
            super::CentralityRefreshStatus::Refreshed,
            vec![
                centrality_score(MEMORY_A, f64::NAN, f64::INFINITY),
                centrality_score(MEMORY_B, 0.0, 0.0),
                centrality_score(MEMORY_C, 0.1, 0.0),
            ],
        );

        let report = super::enrich_graph_features(
            &centrality,
            &super::GraphFeatureEnrichmentOptions {
                min_combined_score: 0.5,
                ..Default::default()
            },
        );

        assert_eq!(report.status, super::GraphFeatureEnrichmentStatus::Enriched);
        assert_eq!(report.features.len(), 1);
        assert_eq!(report.features[0].memory_id, MEMORY_C);
    }

    #[test]
    fn graph_neighborhood_schema_is_versioned() {
        assert_eq!(
            super::GRAPH_NEIGHBORHOOD_SCHEMA_V1,
            "ee.graph.neighborhood.v1"
        );
    }

    #[test]
    fn graph_neighborhood_status_strings_are_stable() {
        assert_eq!(super::GraphNeighborhoodStatus::Found.as_str(), "found");
        assert_eq!(super::GraphNeighborhoodStatus::Empty.as_str(), "empty");
        assert_eq!(
            super::GraphNeighborhoodDirection::Incoming.as_str(),
            "incoming"
        );
        assert_eq!(
            super::GraphNeighborhoodDirection::Outgoing.as_str(),
            "outgoing"
        );
        assert_eq!(super::GraphNeighborhoodDirection::Both.as_str(), "both");
        assert_eq!(
            super::RelativeNeighborhoodDirection::SelfLoop.as_str(),
            "self_loop"
        );
    }

    #[test]
    fn graph_neighborhood_reports_source_of_truth_edges() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000041",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.8,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000042",
            MEMORY_C,
            MEMORY_A,
            true,
            0.7,
            0.6,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000043",
            MEMORY_B,
            MEMORY_C,
            false,
            0.5,
            0.4,
        )?;

        let report = graph_result(super::graph_neighborhood(
            &connection,
            &super::GraphNeighborhoodOptions::new(MEMORY_A),
        ))?;

        assert_eq!(report.status, super::GraphNeighborhoodStatus::Found);
        assert_eq!(report.nodes.len(), 3);
        assert_eq!(
            report
                .nodes
                .iter()
                .map(|node| (node.memory_id.as_str(), node.role))
                .collect::<Vec<_>>(),
            vec![
                (MEMORY_A, "center"),
                (MEMORY_B, "neighbor"),
                (MEMORY_C, "neighbor")
            ]
        );
        assert_eq!(
            report
                .edges
                .iter()
                .map(|edge| (
                    edge.link_id.as_str(),
                    edge.neighbor_memory_id.as_str(),
                    edge.relative_direction.as_str()
                ))
                .collect::<Vec<_>>(),
            vec![
                ("link_00000000000000000000000042", MEMORY_C, "incoming"),
                ("link_00000000000000000000000041", MEMORY_B, "outgoing")
            ]
        );

        let json = report.data_json();
        assert_eq!(json["schema"], "ee.graph.neighborhood.v1");
        assert_eq!(json["graph"]["neighborCount"], 2);
        assert_eq!(json["edges"][0]["relativeDirection"], "incoming");
        assert_eq!(json["edges"][1]["weight"], serde_json::json!(0.9));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn graph_neighborhood_ignores_denied_mesh_links() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000044",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.8,
        )?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000045",
            MEMORY_A,
            MEMORY_C,
            true,
            0.7,
            0.6,
            Some(mesh_link_metadata("deny", "graphSignal", true)),
        )?;

        let report = graph_result(super::graph_neighborhood(
            &connection,
            &super::GraphNeighborhoodOptions::new(MEMORY_A),
        ))?;

        assert_eq!(report.status, super::GraphNeighborhoodStatus::Found);
        assert_eq!(report.edges.len(), 1);
        assert_eq!(report.edges[0].link_id, "link_00000000000000000000000044");
        assert_eq!(report.edges[0].neighbor_memory_id, MEMORY_B);
        assert_eq!(
            report
                .nodes
                .iter()
                .map(|node| node.memory_id.as_str())
                .collect::<Vec<_>>(),
            vec![MEMORY_A, MEMORY_B]
        );
        assert!(
            !report
                .edges
                .iter()
                .any(|edge| edge.neighbor_memory_id == MEMORY_C)
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn graph_neighborhood_reports_cached_remote_origin() -> TestResult {
        let connection = open_projection_db()?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000046",
            MEMORY_A,
            MEMORY_C,
            true,
            0.7,
            0.6,
            Some(mesh_link_metadata_with_stale_cache(
                "allow",
                "graphSignal",
                true,
            )),
        )?;

        let report = graph_result(super::graph_neighborhood(
            &connection,
            &super::GraphNeighborhoodOptions::new(MEMORY_A),
        ))?;

        assert_eq!(report.edges.len(), 1);
        assert_eq!(report.edges[0].origin.origin_kind, "remote_cached");
        assert_eq!(
            report.edges[0].origin.origin_node.as_deref(),
            Some("peer_builder_one")
        );
        assert!(report.edges[0].origin.remote_graph_stale);
        let json = report.data_json();
        assert_eq!(json["edges"][0]["origin"]["originKind"], "remote_cached");
        assert_eq!(json["edges"][0]["origin"]["trustLane"], "mesh_metadata");
        assert_eq!(json["edges"][0]["origin"]["remoteGraphStale"], true);

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn graph_neighborhood_filters_direction_relation_and_limit() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000051",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.8,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000052",
            MEMORY_C,
            MEMORY_A,
            true,
            0.7,
            0.6,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000053",
            MEMORY_A,
            MEMORY_C,
            false,
            0.5,
            0.4,
        )?;

        let mut options = super::GraphNeighborhoodOptions::new(MEMORY_A);
        options.direction = super::GraphNeighborhoodDirection::Outgoing;
        options.relation = Some(MemoryLinkRelation::Supports);
        options.limit = Some(1);

        let report = graph_result(super::graph_neighborhood(&connection, &options))?;

        assert_eq!(report.status, super::GraphNeighborhoodStatus::Found);
        assert!(report.limited);
        assert_eq!(report.edges.len(), 1);
        assert_eq!(report.edges[0].neighbor_memory_id, MEMORY_B);
        assert_eq!(
            report.edges[0].relative_direction,
            super::RelativeNeighborhoodDirection::Outgoing
        );
        assert_eq!(report.relation.as_deref(), Some("supports"));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn graph_neighborhood_reports_isolated_memory_without_mutation() -> TestResult {
        let connection = open_projection_db()?;

        let report = graph_result(super::graph_neighborhood(
            &connection,
            &super::GraphNeighborhoodOptions::new(MEMORY_A),
        ))?;

        assert_eq!(report.status, super::GraphNeighborhoodStatus::Empty);
        assert_eq!(report.nodes.len(), 1);
        assert_eq!(report.nodes[0].memory_id, MEMORY_A);
        assert_eq!(report.nodes[0].role, "center");
        assert!(report.edges.is_empty());
        assert!(!report.limited);

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn graph_export_schema_is_versioned() {
        assert_eq!(super::GRAPH_EXPORT_SCHEMA_V1, "ee.graph.export.v1");
    }

    #[test]
    fn graph_export_status_strings_are_stable() {
        assert_eq!(super::GraphExportStatus::Exported.as_str(), "exported");
        assert_eq!(super::GraphExportStatus::NoSnapshot.as_str(), "no_snapshot");
        assert_eq!(
            super::GraphExportStatus::UnusableSnapshot.as_str(),
            "unusable_snapshot"
        );
        assert_eq!(
            super::GraphExportStatus::UnsupportedSnapshot.as_str(),
            "unsupported_snapshot"
        );
    }

    #[test]
    fn graph_export_data_json_aggregates_degraded_entries() {
        let report = super::GraphExportReport {
            schema: super::GRAPH_EXPORT_SCHEMA_V1,
            version: env!("CARGO_PKG_VERSION"),
            status: super::GraphExportStatus::NoSnapshot,
            format: super::GraphExportFormat::Mermaid,
            workspace_id: WORKSPACE_ID.to_owned(),
            graph_type: GraphSnapshotType::MemoryLinks.as_str().to_owned(),
            snapshot: None,
            node_count: 0,
            edge_count: 0,
            diagram: "flowchart TD\n".to_owned(),
            degraded: vec![
                super::GraphExportDegradation {
                    code: "graph_snapshot_missing",
                    severity: "medium",
                    message: "no graph snapshot is available".to_owned(),
                    repair: "refresh graph snapshots".to_owned(),
                },
                super::GraphExportDegradation {
                    code: "graph_snapshot_missing",
                    severity: "medium",
                    message: "still no graph snapshot is available".to_owned(),
                    repair: "refresh graph snapshots".to_owned(),
                },
            ],
        };

        let json = report.data_json();
        let degraded = json["degraded"]
            .as_array()
            .expect("degraded entries should serialize as an array");

        assert_eq!(degraded.len(), 1);
        assert_eq!(degraded[0]["code"], "graph_snapshot_missing");
        assert_eq!(degraded[0]["severity"], "medium");
        assert_eq!(degraded[0]["sources"], serde_json::json!(["graph_export"]));
    }

    #[test]
    fn export_graph_snapshot_renders_deterministic_mermaid() -> TestResult {
        let connection = open_snapshot_db()?;
        insert_graph_snapshot(
            &connection,
            "gsnap_0000000000000000000000001",
            r#"{
                "nodes": [
                    {"id": "mem_b", "label": "Bridge \"Memory\""},
                    {"id": "mem_a", "label": "Source Memory"},
                    {"id": "mem_c", "label": "Target Memory"}
                ],
                "edges": [
                    {"source": "mem_b", "target": "mem_c", "relation": "contradicts", "directed": false},
                    {"source": "mem_a", "target": "mem_b", "relation": "supports", "directed": true}
                ]
            }"#,
        )?;

        let report = graph_result(super::export_graph_snapshot(
            &connection,
            &super::GraphExportOptions {
                workspace_id: WORKSPACE_ID.to_string(),
                ..Default::default()
            },
        ))?;

        assert_eq!(report.status, super::GraphExportStatus::Exported);
        assert_eq!(report.node_count, 3);
        assert_eq!(report.edge_count, 2);
        assert_eq!(
            report.diagram,
            "flowchart TD\n  n1[\"Source Memory\"]\n  n2[\"Bridge \\\"Memory\\\"\"]\n  n3[\"Target Memory\"]\n  n1 -->|supports| n2\n  n2 ---|contradicts| n3\n"
        );

        let json = report.data_json();
        assert_eq!(json["schema"], serde_json::Value::Null);
        assert_eq!(json["status"], "exported");
        assert_eq!(json["artifact"]["mediaType"], "text/vnd.mermaid");
        assert_eq!(json["graph"]["edgeCount"], 2);

        let other = graph_result(super::export_graph_snapshot(
            &connection,
            &super::GraphExportOptions {
                workspace_id: OTHER_WORKSPACE_ID.to_owned(),
                snapshot_id: Some("gsnap_0000000000000000000000001".to_owned()),
                ..Default::default()
            },
        ))?;
        assert_eq!(other.status, super::GraphExportStatus::NoSnapshot);
        assert!(other.snapshot.is_none());
        assert!(!other.diagram.contains("Source Memory"));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn export_graph_snapshot_reports_missing_snapshot_as_degraded() -> TestResult {
        let connection = open_snapshot_db()?;

        let report = graph_result(super::export_graph_snapshot(
            &connection,
            &super::GraphExportOptions {
                workspace_id: WORKSPACE_ID.to_string(),
                ..Default::default()
            },
        ))?;

        assert_eq!(report.status, super::GraphExportStatus::NoSnapshot);
        assert_eq!(report.degraded.len(), 1);
        assert_eq!(report.degraded[0].code, "graph_snapshot_missing");
        assert!(report.diagram.contains("graph snapshot not found"));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn karate_fixture_exports_stable_diagram_and_snapshot_witness() -> TestResult {
        let connection = open_snapshot_db()?;
        insert_graph_snapshot_with_hash(
            &connection,
            "gsnap_0000000000000000000000002",
            &karate_graph_snapshot_metrics_json()?,
            1,
            KARATE_SNAPSHOT_HASH,
        )?;

        let options = super::GraphExportOptions {
            workspace_id: WORKSPACE_ID.to_string(),
            ..Default::default()
        };
        let first = graph_result(super::export_graph_snapshot(&connection, &options))?;
        let second = graph_result(super::export_graph_snapshot(&connection, &options))?;

        assert_eq!(first.status, super::GraphExportStatus::Exported);
        assert_eq!(first.node_count, 34);
        assert_eq!(first.edge_count, 78);
        assert_eq!(first.diagram, second.diagram);
        assert_eq!(first.data_json(), second.data_json());
        assert!(first.diagram.contains("Karate 01"));
        assert!(first.diagram.contains("Karate 34"));
        assert!(first.diagram.contains("n1 ---|club tie| n2"));
        let snapshot = first
            .snapshot
            .as_ref()
            .ok_or_else(|| "karate export should include snapshot witness".to_owned())?;
        assert_eq!(snapshot.content_hash, KARATE_SNAPSHOT_HASH);

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn karate_fixture_witness_hash_is_byte_stable() -> TestResult {
        let first = karate_graph_snapshot_metrics_json()?;
        let second = karate_graph_snapshot_metrics_json()?;

        assert_eq!(first, second);
        assert!(first.contains("mem_karate_34"));
        assert_eq!(
            super::graph_snapshot_content_hash(GraphSnapshotType::MemoryLinks, &first),
            KARATE_SNAPSHOT_HASH
        );
        Ok(())
    }

    #[test]
    fn graph_snapshot_content_hash_includes_graph_type_tag() {
        let metrics_json = r#"{"nodes":[{"id":"mem_same"}],"edges":[]}"#;
        let memory_links =
            super::graph_snapshot_content_hash(GraphSnapshotType::MemoryLinks, metrics_json);
        let causal_evidence =
            super::graph_snapshot_content_hash(GraphSnapshotType::CausalEvidence, metrics_json);

        assert_ne!(memory_links, causal_evidence);
        assert_eq!(
            memory_links,
            super::graph_snapshot_content_hash(GraphSnapshotType::MemoryLinks, metrics_json)
        );
        assert!(memory_links.starts_with("blake3:"));
        assert!(causal_evidence.starts_with("blake3:"));
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_with_empty_graph_returns_empty_status() -> TestResult {
        let connection = open_projection_db()?;

        let report = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions::default(),
        ))?;

        assert_eq!(report.status, super::CentralityRefreshStatus::EmptyGraph);
        assert_eq!(report.node_count, 0);
        assert_eq!(report.edge_count, 0);
        assert!(report.scores.is_empty());

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_computes_scores_for_linked_memories() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000041",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000042",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions::default(),
        ))?;

        assert_eq!(report.status, super::CentralityRefreshStatus::Refreshed);
        assert_eq!(report.node_count, 3);
        assert_eq!(report.edge_count, 2);
        assert_eq!(report.scores.len(), 3);
        assert!(report.scores.iter().any(|s| s.memory_id == MEMORY_A));
        assert!(report.scores.iter().any(|s| s.memory_id == MEMORY_B));
        assert!(report.scores.iter().any(|s| s.memory_id == MEMORY_C));
        assert!(report.total_ms > 0.0);

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_dry_run_skips_computation() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000051",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions {
                dry_run: true,
                ..Default::default()
            },
        ))?;

        assert_eq!(report.status, super::CentralityRefreshStatus::DryRun);
        assert!(report.dry_run);
        assert_eq!(report.node_count, 2);
        assert_eq!(report.edge_count, 1);
        assert!(report.scores.is_empty());
        assert_eq!(report.pagerank_ms, 0.0);
        assert_eq!(report.betweenness_ms, 0.0);

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_top_lists_are_sorted() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000061",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000062",
            MEMORY_A,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000063",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions::default(),
        ))?;

        assert!(!report.top_pagerank.is_empty());
        assert!(!report.top_betweenness.is_empty());

        let pr_scores: Vec<f64> = report.top_pagerank.iter().map(|s| s.pagerank).collect();
        let bc_scores: Vec<f64> = report
            .top_betweenness
            .iter()
            .map(|s| s.betweenness)
            .collect();

        for window in pr_scores.windows(2) {
            assert!(
                window[0] >= window[1],
                "pagerank should be sorted descending"
            );
        }
        for window in bc_scores.windows(2) {
            assert!(
                window[0] >= window[1],
                "betweenness should be sorted descending"
            );
        }

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_report_human_summary_is_not_empty() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000071",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions::default(),
        ))?;

        let summary = report.human_summary();
        assert!(summary.contains("Centrality refresh completed"));
        assert!(summary.contains("Nodes: 2"));
        assert!(summary.contains("Edges: 1"));

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_report_toon_output_is_parseable() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000081",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions::default(),
        ))?;

        let toon = report.toon_output();
        assert!(toon.starts_with("CENTRALITY_REFRESH|refreshed|2|1|"));

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_report_json_has_required_fields() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000091",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions::default(),
        ))?;

        let json = report.data_json();
        assert_eq!(json["command"], "graph centrality refresh");
        assert_eq!(json["status"], "refreshed");
        assert_eq!(json["algorithmStatus"]["pagerank"], "computed");
        assert_eq!(json["algorithmStatus"]["betweenness"], "computed");
        assert_eq!(json["algorithmStatus"]["hits"], "computed");
        assert_eq!(json["graph"]["nodeCount"], 2);
        assert_eq!(json["graph"]["edgeCount"], 1);
        assert!(json["timing"]["totalMs"].as_f64().is_some());
        assert!(json["timing"]["hitsMs"].as_f64().is_some());
        assert!(json["scores"].as_array().is_some());
        let first_score = json["scores"]
            .as_array()
            .and_then(|scores| scores.first())
            .ok_or_else(|| "centrality score should be present".to_owned())?;
        assert!(first_score["hub"].as_f64().is_some());
        assert!(first_score["authority"].as_f64().is_some());
        assert_eq!(first_score["metricStatus"]["hub"], "computed");
        assert_eq!(first_score["metricStatus"]["authority"], "computed");
        assert!(json["topPagerank"].as_array().is_some());
        assert!(json["topBetweenness"].as_array().is_some());
        assert!(json["topHubs"].as_array().is_some());
        assert!(json["topAuthorities"].as_array().is_some());

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_handles_cyclic_link_graph() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000095",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000096",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000097",
            MEMORY_C,
            MEMORY_A,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions::default(),
        ))?;

        assert_eq!(report.status, super::CentralityRefreshStatus::Refreshed);
        assert_eq!(report.node_count, 3);
        assert_eq!(report.edge_count, 3);
        assert_eq!(report.scores.len(), 3);

        let pr_values: Vec<f64> = report.scores.iter().map(|s| s.pagerank).collect();
        for pr in &pr_values {
            assert!(pr.is_finite(), "pagerank should converge for cyclic graph");
            assert!(
                *pr > 0.0,
                "pagerank should be positive for all nodes in cycle"
            );
        }

        let bc_values: Vec<f64> = report.scores.iter().map(|s| s.betweenness).collect();
        for bc in &bc_values {
            assert!(
                bc.is_finite(),
                "betweenness should be finite for cyclic graph"
            );
        }

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_handles_disconnected_components_deterministically() -> TestResult {
        let connection = open_projection_db()?;
        let component_d = numbered_memory_id(201);
        let component_e = numbered_memory_id(202);
        insert_memory(&connection, &component_d, "Disconnected source memory")?;
        insert_memory(&connection, &component_e, "Disconnected target memory")?;
        insert_link(
            &connection,
            "link_00000000000000000000000131",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000132",
            &component_d,
            &component_e,
            true,
            0.9,
            0.9,
        )?;

        let first = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions::default(),
        ))?;
        let second = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions::default(),
        ))?;

        assert_eq!(first.status, super::CentralityRefreshStatus::Refreshed);
        assert_eq!(first.node_count, 4);
        assert_eq!(first.edge_count, 2);
        assert_eq!(first.scores.len(), 4);
        assert!(
            first
                .scores
                .iter()
                .all(|score| score.pagerank.is_finite() && score.betweenness.is_finite())
        );

        let score_signature = |report: &super::CentralityRefreshReport| {
            report
                .scores
                .iter()
                .map(|score| {
                    (
                        score.memory_id.clone(),
                        format!("{:.12}", score.pagerank),
                        format!("{:.12}", score.betweenness),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(score_signature(&first), score_signature(&second));

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_centrality_respects_link_limit_on_large_graph() -> TestResult {
        let connection = open_projection_db()?;
        let mut memory_ids = Vec::new();
        for index in 0..101 {
            let memory_id = numbered_memory_id(10_000 + index);
            insert_memory(
                &connection,
                &memory_id,
                &format!("Large graph memory {index}"),
            )?;
            memory_ids.push(memory_id);
        }
        for index in 0..100 {
            let link_id = numbered_link_id(10_000 + index);
            insert_link(
                &connection,
                &link_id,
                &memory_ids[index],
                &memory_ids[index + 1],
                true,
                0.9,
                0.9,
            )?;
        }

        let report = graph_result(super::refresh_centrality(
            &connection,
            &super::CentralityRefreshOptions {
                link_limit: Some(100),
                ..Default::default()
            },
        ))?;

        assert_eq!(report.status, super::CentralityRefreshStatus::Refreshed);
        assert_eq!(report.node_count, 101);
        assert_eq!(report.edge_count, 100);
        assert_eq!(report.scores.len(), 101);
        assert_eq!(report.top_pagerank.len(), 10);
        assert_eq!(report.top_betweenness.len(), 10);
        assert!(
            report
                .scores
                .iter()
                .all(|score| score.pagerank.is_finite() && score.betweenness.is_finite())
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_graph_snapshot_persists_exportable_snapshot() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000101",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000102",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &super::CentralityRefreshOptions::default(),
        ))?;

        assert_eq!(
            report.centrality.status,
            super::CentralityRefreshStatus::Refreshed
        );
        let snapshot = report
            .snapshot
            .as_ref()
            .ok_or_else(|| "refresh should persist a snapshot".to_owned())?;
        assert_eq!(snapshot.graph_type, GraphSnapshotType::MemoryLinks);
        assert_eq!(snapshot.snapshot_version, 1);
        assert_eq!(snapshot.source_generation, 2);
        assert!(snapshot.content_hash.starts_with("blake3:"));

        let stored = connection
            .get_latest_graph_snapshot(WORKSPACE_ID, GraphSnapshotType::MemoryLinks)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "stored graph snapshot should exist".to_owned())?;
        assert_eq!(stored.id, snapshot.id);
        assert_eq!(stored.node_count, 3);
        assert_eq!(stored.edge_count, 2);
        assert_eq!(stored.status, crate::db::GraphSnapshotStatus::Valid);
        assert!(stored.metrics_json.contains("\"nodes\""));
        assert!(stored.metrics_json.contains("\"edges\""));
        let metrics: serde_json::Value = serde_json::from_str(&stored.metrics_json)
            .map_err(|error| format!("stored metrics JSON should parse: {error}"))?;
        let metric_edges = metrics
            .get("edges")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "stored metrics should include top-level edges".to_owned())?;
        let metric_nodes = metrics
            .get("nodes")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "stored metrics should include top-level nodes".to_owned())?;
        assert_eq!(
            metric_edges.len(),
            usize::try_from(stored.source_generation).map_err(|error| error.to_string())?
        );
        assert_eq!(metric_edges.len(), 2);
        assert_eq!(
            metric_nodes.len(),
            usize::try_from(stored.node_count).map_err(|error| error.to_string())?
        );

        let export = graph_result(super::export_graph_snapshot(
            &connection,
            &super::GraphExportOptions {
                workspace_id: WORKSPACE_ID.to_owned(),
                ..Default::default()
            },
        ))?;
        assert_eq!(export.status, super::GraphExportStatus::Exported);

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_graph_snapshot_emits_snapshot_refresh_telemetry() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000131",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000132",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;

        let (refresh, events) = capture_graph_events(|| {
            graph_result(super::refresh_graph_snapshot(
                &connection,
                WORKSPACE_ID,
                &super::CentralityRefreshOptions::default(),
            ))
        });
        let report = refresh?;
        let snapshot = report
            .snapshot
            .as_ref()
            .ok_or_else(|| "refresh should persist a snapshot".to_owned())?;

        let event = events
            .iter()
            .find(|event| event.target == crate::core::graph_telemetry::SNAPSHOT_REFRESH_EVENT)
            .ok_or_else(|| "snapshot refresh telemetry should be emitted".to_owned())?;
        assert_eq!(
            event.fields.get("graph_type").map(String::as_str),
            Some(GraphSnapshotType::MemoryLinks.as_str())
        );
        let snapshot_version = snapshot.snapshot_version.to_string();
        assert_eq!(
            event.fields.get("snapshot_version").map(String::as_str),
            Some(snapshot_version.as_str())
        );
        assert_eq!(
            event.fields.get("node_count").map(String::as_str),
            Some("3")
        );
        assert_eq!(
            event.fields.get("edge_count").map(String::as_str),
            Some("2")
        );
        assert!(
            event
                .fields
                .get("build_ms")
                .and_then(|value| value.parse::<u64>().ok())
                .is_some(),
            "snapshot refresh telemetry should include numeric build_ms: {:?}",
            event.fields
        );
        assert_eq!(
            event.fields.get("lock_wait_ms").map(String::as_str),
            Some("0")
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn refresh_graph_snapshot_computes_and_persists_centrality_in_default_build() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000141",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000142",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &super::CentralityRefreshOptions::default(),
        ))?;

        assert_eq!(
            report.centrality.status,
            super::CentralityRefreshStatus::Refreshed
        );
        assert_eq!(report.centrality.node_count, 3);
        assert_eq!(report.centrality.edge_count, 2);
        assert_eq!(report.centrality.scores.len(), 3);
        assert!(
            report
                .centrality
                .scores
                .iter()
                .any(|score| score.pagerank.is_finite() && score.pagerank > 0.0)
        );
        assert!(
            report
                .centrality
                .scores
                .iter()
                .all(|score| score.betweenness.is_finite())
        );

        let snapshot = report
            .snapshot
            .as_ref()
            .ok_or_else(|| "centrality refresh should persist a graph snapshot".to_owned())?;
        assert_eq!(snapshot.status, GraphSnapshotStatus::Valid);

        let stored = connection
            .get_latest_graph_snapshot(WORKSPACE_ID, GraphSnapshotType::MemoryLinks)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "latest graph snapshot should be persisted".to_owned())?;
        assert_eq!(stored.id, snapshot.id);
        assert_eq!(stored.node_count, 3);
        assert_eq!(stored.edge_count, 2);

        let metrics: serde_json::Value = serde_json::from_str(&stored.metrics_json)
            .map_err(|error| format!("stored metrics JSON should parse: {error}"))?;
        assert_eq!(metrics["centrality"]["status"], "refreshed");
        let nodes = metrics["nodes"]
            .as_array()
            .ok_or_else(|| "stored metrics should include node scores".to_owned())?;
        assert_eq!(nodes.len(), 3);
        assert!(nodes.iter().any(|node| {
            node["memoryId"] == MEMORY_B
                && node["pagerank"].as_f64().is_some()
                && node["betweenness"].as_f64().is_some()
        }));

        let witnesses = connection
            .list_graph_algorithm_witnesses(WORKSPACE_ID, &snapshot.id, Some("pagerank"))
            .map_err(|error| error.to_string())?;
        assert_eq!(witnesses.len(), 1);
        let witness: serde_json::Value = serde_json::from_str(&witnesses[0].witness_json)
            .map_err(|error| format!("PageRank witness JSON should parse: {error}"))?;
        assert_eq!(witness["schema"], super::GRAPH_ALGORITHM_WITNESS_SCHEMA_V1);
        assert_eq!(witness["algorithm"], "pagerank");
        assert_eq!(witness["snapshot_version"], 1);
        assert_eq!(witness["sampling_choice"], "exact");
        assert!(
            witness["decision_path_hash"]
                .as_str()
                .is_some_and(|hash| hash.starts_with("blake3:"))
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_graph_snapshot_acquires_write_lock_before_source_read() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection
            .ensure_advisory_locks_table()
            .map_err(|error| error.to_string())?;
        connection
            .acquire_advisory_lock(
                &super::graph_snapshot_write_lock_id(WORKSPACE_ID, GraphSnapshotType::MemoryLinks),
                "test-holder",
                Some(super::GRAPH_SNAPSHOT_WRITE_LOCK_TTL_SECS),
                Some("test graph snapshot lock"),
            )
            .map_err(|error| error.to_string())?;

        let error = match super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &super::CentralityRefreshOptions::default(),
        ) {
            Ok(_) => return Err("refresh should stop before reading source links".to_string()),
            Err(error) => error,
        };

        match error {
            super::GraphError::SnapshotLockHeld {
                holder_id,
                acquired_at,
                ..
            } => {
                assert_eq!(holder_id, "test-holder");
                assert!(!acquired_at.is_empty());
            }
            other => {
                return Err(format!(
                    "expected graph snapshot lock acquisition before source read, got {other}"
                ));
            }
        }

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn typed_graph_snapshot_refresh_acquires_write_lock_before_source_read() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection
            .ensure_advisory_locks_table()
            .map_err(|error| error.to_string())?;
        connection
            .acquire_advisory_lock(
                &super::graph_snapshot_write_lock_id(
                    WORKSPACE_ID,
                    GraphSnapshotType::CausalEvidence,
                ),
                "typed-test-holder",
                Some(super::GRAPH_SNAPSHOT_WRITE_LOCK_TTL_SECS),
                Some("test typed graph snapshot lock"),
            )
            .map_err(|error| error.to_string())?;

        let error = match super::refresh_graph_snapshot_by_type(
            &connection,
            WORKSPACE_ID,
            GraphSnapshotType::CausalEvidence,
            &super::CentralityRefreshOptions::default(),
        ) {
            Ok(_) => return Err("typed refresh should stop before reading source rows".to_string()),
            Err(error) => error,
        };

        match error {
            super::GraphError::SnapshotLockHeld {
                holder_id,
                acquired_at,
                ..
            } => {
                assert_eq!(holder_id, "typed-test-holder");
                assert!(!acquired_at.is_empty());
            }
            other => {
                return Err(format!(
                    "expected typed graph snapshot lock acquisition before source read, got {other}"
                ));
            }
        }

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn typed_graph_snapshot_initial_empty_sources_are_report_only() -> TestResult {
        let connection = open_empty_projection_db()?;
        for graph_type in [
            GraphSnapshotType::CausalEvidence,
            GraphSnapshotType::RevisionDag,
            GraphSnapshotType::RuleProvenance,
            GraphSnapshotType::ContradictionSubgraph,
        ] {
            let report = graph_result(super::refresh_graph_snapshot_by_type(
                &connection,
                WORKSPACE_ID,
                graph_type,
                &super::CentralityRefreshOptions::default(),
            ))?;
            assert_eq!(
                report.centrality.status,
                super::CentralityRefreshStatus::EmptyGraph
            );
            assert!(report.snapshot.is_none(), "{graph_type}");
            assert!(
                connection
                    .get_latest_graph_snapshot(WORKSPACE_ID, graph_type)
                    .map_err(|error| error.to_string())?
                    .is_none(),
                "{graph_type} must not create an initial empty snapshot"
            );
        }
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn typed_graph_snapshot_replaces_removed_sources_and_evicts_old_results() -> TestResult {
        for (graph_type, remove_sources) in [
            (
                GraphSnapshotType::CausalEvidence,
                "DELETE FROM causal_evidence",
            ),
            (
                GraphSnapshotType::RevisionDag,
                "UPDATE memories SET tombstoned_at = '2026-05-15T00:00:00Z'",
            ),
            (
                GraphSnapshotType::RuleProvenance,
                "UPDATE procedural_rules SET tombstoned_at = '2026-05-15T00:00:00Z'",
            ),
            (
                GraphSnapshotType::ContradictionSubgraph,
                "UPDATE memories SET tombstoned_at = '2026-05-15T00:00:00Z'",
            ),
        ] {
            let (connection, _, _) = seed_typed_graph_snapshot_db(graph_type)?;
            let options = super::CentralityRefreshOptions::default();
            let populated = graph_result(super::refresh_graph_snapshot_by_type(
                &connection,
                WORKSPACE_ID,
                graph_type,
                &options,
            ))?;
            let previous = populated
                .snapshot
                .ok_or_else(|| format!("{graph_type} populated snapshot missing"))?;
            let refused = graph_result(super::refresh_graph_snapshot_by_type(
                &connection,
                WORKSPACE_ID,
                graph_type,
                &super::CentralityRefreshOptions {
                    memory_budget_policy: crate::core::graph_memory_budget::MemoryBudgetPolicy {
                        snapshot_cap_bytes: 1,
                        ..crate::core::graph_memory_budget::MemoryBudgetPolicy::defaults()
                    },
                    ..Default::default()
                },
            ))?;
            assert_eq!(
                refused.centrality.status,
                super::CentralityRefreshStatus::MemoryBudgetRefused
            );
            assert!(refused.snapshot.is_none());

            let unrelated_id = "gsnap_0000000000000000000000341";
            insert_graph_snapshot_with_version(
                &connection,
                unrelated_id,
                r#"{"nodes":[{"id":"a"},{"id":"b"},{"id":"c"}],
                    "edges":[{"source":"a","target":"b"},{"source":"b","target":"c"}]}"#,
                1,
            )?;
            connection
                .upsert_graph_algorithm_result(&CreateGraphAlgorithmResultInput {
                    workspace_id: WORKSPACE_ID.to_owned(),
                    snapshot_id: previous.id.clone(),
                    algorithm: "pagerank".to_owned(),
                    params_hash: "blake3:typed-empty-replacement".to_owned(),
                    result_json: r#"{"scores":[["mem_a",0.9]]}"#.to_owned(),
                    ttl_seconds: 300,
                })
                .map_err(|error| error.to_string())?;
            connection
                .execute_raw(remove_sources)
                .map_err(|error| error.to_string())?;

            let preview = graph_result(super::refresh_graph_snapshot_by_type(
                &connection,
                WORKSPACE_ID,
                graph_type,
                &super::CentralityRefreshOptions {
                    dry_run: true,
                    ..Default::default()
                },
            ))?;
            assert_eq!(
                preview.centrality.status,
                super::CentralityRefreshStatus::DryRun
            );
            assert!(preview.snapshot.is_none());
            assert_eq!(
                connection
                    .get_latest_graph_snapshot(WORKSPACE_ID, graph_type)
                    .map_err(|error| error.to_string())?
                    .map(|snapshot| (snapshot.id, snapshot.status)),
                Some((previous.id.clone(), GraphSnapshotStatus::Valid)),
                "refusal and preview must preserve the prior {graph_type} snapshot"
            );
            assert_eq!(
                connection
                    .list_graph_algorithm_results(WORKSPACE_ID, &previous.id, None)
                    .map_err(|error| error.to_string())?
                    .len(),
                1,
                "preview must not evict cached results"
            );

            let report = graph_result(super::refresh_graph_snapshot_by_type(
                &connection,
                WORKSPACE_ID,
                graph_type,
                &options,
            ))?;
            assert_eq!(
                report.centrality.status,
                super::CentralityRefreshStatus::EmptyGraph
            );
            let replacement = report
                .snapshot
                .ok_or_else(|| format!("{graph_type} empty replacement missing"))?;
            assert_eq!(replacement.snapshot_version, previous.snapshot_version + 1);
            let stored = connection
                .get_latest_graph_snapshot(WORKSPACE_ID, graph_type)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("{graph_type} latest snapshot missing"))?;
            assert_eq!(stored.id, replacement.id);
            assert_eq!(stored.status, GraphSnapshotStatus::Valid);
            assert_eq!(
                (
                    stored.node_count,
                    stored.edge_count,
                    stored.source_generation
                ),
                (0, 0, 0)
            );
            assert_eq!(
                connection
                    .get_graph_snapshot(&previous.id)
                    .map_err(|error| error.to_string())?
                    .map(|snapshot| snapshot.status),
                Some(GraphSnapshotStatus::Archived)
            );
            assert_eq!(
                connection
                    .get_graph_snapshot(unrelated_id)
                    .map_err(|error| error.to_string())?
                    .map(|snapshot| snapshot.status),
                Some(GraphSnapshotStatus::Valid),
                "refresh must archive only the selected family"
            );
            assert!(
                connection
                    .list_graph_algorithm_results(WORKSPACE_ID, &previous.id, None)
                    .map_err(|error| error.to_string())?
                    .is_empty(),
                "removed sources must not retain cached algorithm results"
            );
            let export = graph_result(super::export_graph_snapshot(
                &connection,
                &super::GraphExportOptions {
                    workspace_id: WORKSPACE_ID.to_owned(),
                    graph_type,
                    ..Default::default()
                },
            ))?;
            assert_eq!(export.status, super::GraphExportStatus::Exported);
            assert_eq!((export.node_count, export.edge_count), (0, 0));
            assert!(export.degraded.is_empty());
            connection.close().map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    #[test]
    fn typed_graph_snapshot_source_failure_preserves_previous_snapshot() -> TestResult {
        let graph_type = GraphSnapshotType::CausalEvidence;
        let (connection, _, _) = seed_typed_graph_snapshot_db(graph_type)?;
        let report = graph_result(super::refresh_graph_snapshot_by_type(
            &connection,
            WORKSPACE_ID,
            graph_type,
            &super::CentralityRefreshOptions::default(),
        ))?;
        let previous = report
            .snapshot
            .ok_or_else(|| "populated causal snapshot missing".to_owned())?;
        // Valid JSON passes storage constraints but is not the URI array the
        // real source decoder requires. A source failure is not an empty graph.
        connection
            .execute_raw("UPDATE causal_evidence SET evidence_uris_json = '{}'")
            .map_err(|error| error.to_string())?;
        let error = super::refresh_graph_snapshot_by_type(
            &connection,
            WORKSPACE_ID,
            graph_type,
            &super::CentralityRefreshOptions::default(),
        )
        .err()
        .ok_or_else(|| "malformed source must fail refresh".to_owned())?;
        assert!(error.to_string().contains("parse causal evidence URIs"));
        assert_eq!(
            connection
                .get_latest_graph_snapshot(WORKSPACE_ID, graph_type)
                .map_err(|error| error.to_string())?
                .map(|snapshot| (snapshot.id, snapshot.status)),
            Some((previous.id, GraphSnapshotStatus::Valid))
        );
        assert!(
            connection
                .is_lock_held(&super::graph_snapshot_write_lock_id(
                    WORKSPACE_ID,
                    graph_type
                ))
                .map_err(|error| error.to_string())?
                .is_none(),
            "source failure must release the refresh lock"
        );
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn empty_typed_snapshot_export_rejects_incomplete_or_unrecognized_payloads() -> TestResult {
        let empty = graph_result(super::typed_graph_snapshot_topology_from_parts(
            GraphSnapshotType::CausalEvidence,
            Vec::new(),
            Vec::new(),
            0,
        ))?;
        let valid: serde_json::Value =
            serde_json::from_str(&empty.metrics_json).map_err(|error| error.to_string())?;
        for graph_type in [
            "memory_links",
            "session_graph",
            "retrieval_affinity",
            "unknown_graph",
        ] {
            let mut invalid = valid.clone();
            invalid["graphType"] = serde_json::json!(graph_type);
            assert!(super::parse_graph_snapshot_metrics(&invalid.to_string()).is_err());
        }
        for path in ["/nodes", "/edges", "/graph/nodes", "/graph/edges"] {
            let mut invalid = valid.clone();
            *invalid
                .pointer_mut(path)
                .ok_or_else(|| format!("fixture field {path} missing"))? = serde_json::Value::Null;
            assert!(
                super::parse_graph_snapshot_metrics(&invalid.to_string()).is_err(),
                "{path}"
            );
        }
        for (field, value) in [
            ("schema", "ee.graph.snapshot.metrics.v2"),
            ("centrality", "empty_graph"),
        ] {
            let mut invalid = valid.clone();
            if field == "centrality" {
                invalid["centrality"]["status"] = serde_json::json!(value);
            } else {
                invalid[field] = serde_json::json!(value);
            }
            assert!(super::parse_graph_snapshot_metrics(&invalid.to_string()).is_err());
        }
        assert!(super::parse_graph_snapshot_metrics("{}").is_err());
        Ok(())
    }

    #[test]
    fn typed_graph_snapshot_refresh_persists_stable_hashes_across_refreshes() -> TestResult {
        for graph_type in [
            GraphSnapshotType::CausalEvidence,
            GraphSnapshotType::RevisionDag,
            GraphSnapshotType::RuleProvenance,
            GraphSnapshotType::ContradictionSubgraph,
        ] {
            let (connection, expected_nodes, expected_edges) =
                seed_typed_graph_snapshot_db(graph_type)?;
            let mut content_hashes = Vec::new();

            for expected_version in 1..=3 {
                let report = graph_result(super::refresh_graph_snapshot_by_type(
                    &connection,
                    WORKSPACE_ID,
                    graph_type,
                    &super::CentralityRefreshOptions::default(),
                ))?;
                assert_eq!(
                    report.centrality.status,
                    super::CentralityRefreshStatus::Refreshed
                );
                assert_eq!(report.centrality.node_count, expected_nodes);
                assert_eq!(report.centrality.edge_count, expected_edges);

                let snapshot = report
                    .snapshot
                    .ok_or_else(|| format!("{} refresh should persist a snapshot", graph_type))?;
                assert_eq!(snapshot.graph_type, graph_type);
                assert_eq!(snapshot.snapshot_version, expected_version);
                assert_eq!(snapshot.status, GraphSnapshotStatus::Valid);
                assert!(snapshot.content_hash.starts_with("blake3:"));
                content_hashes.push(snapshot.content_hash);
            }

            assert_eq!(
                content_hashes[0], content_hashes[1],
                "{graph_type} content hash changed on second unchanged refresh"
            );
            assert_eq!(
                content_hashes[1], content_hashes[2],
                "{graph_type} content hash changed on third unchanged refresh"
            );

            let latest = connection
                .get_latest_graph_snapshot(WORKSPACE_ID, graph_type)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("latest {graph_type} snapshot should exist"))?;
            assert_eq!(latest.snapshot_version, 3);
            assert_eq!(latest.status, GraphSnapshotStatus::Valid);
            assert_eq!(latest.content_hash, content_hashes[0]);
            assert_eq!(latest.node_count as usize, expected_nodes);
            assert_eq!(latest.edge_count as usize, expected_edges);

            connection.close().map_err(|error| error.to_string())?;
        }

        Ok(())
    }

    #[test]
    fn graph_snapshot_write_owner_uses_expiring_lock() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        let lock_id =
            super::graph_snapshot_write_lock_id(WORKSPACE_ID, GraphSnapshotType::MemoryLinks);

        let owner = graph_result(super::acquire_graph_snapshot_write_owner(
            &connection,
            WORKSPACE_ID,
            GraphSnapshotType::MemoryLinks,
        ))?;
        let held = connection
            .is_lock_held(&lock_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "graph snapshot lock should be held".to_owned())?;

        assert_eq!(held.holder_id, owner.holder_id);
        assert_eq!(owner.ttl_secs, super::GRAPH_SNAPSHOT_WRITE_LOCK_TTL_SECS);
        assert!(
            held.expires_at.is_some(),
            "graph snapshot locks must expire if Drop release fails"
        );

        drop(owner);

        assert!(
            connection
                .is_lock_held(&lock_id)
                .map_err(|error| error.to_string())?
                .is_none(),
            "graph snapshot lock should release normally on Drop"
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn graph_snapshot_write_owner_scopes_locks_by_graph_type() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        let memory_links_lock =
            super::graph_snapshot_write_lock_id(WORKSPACE_ID, GraphSnapshotType::MemoryLinks);
        let causal_evidence_lock =
            super::graph_snapshot_write_lock_id(WORKSPACE_ID, GraphSnapshotType::CausalEvidence);

        let memory_links_owner = graph_result(super::acquire_graph_snapshot_write_owner(
            &connection,
            WORKSPACE_ID,
            GraphSnapshotType::MemoryLinks,
        ))?;
        let causal_evidence_owner = graph_result(super::acquire_graph_snapshot_write_owner(
            &connection,
            WORKSPACE_ID,
            GraphSnapshotType::CausalEvidence,
        ))?;

        let memory_links_held = connection
            .is_lock_held(&memory_links_lock)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "memory_links graph snapshot lock should be held".to_owned())?;
        let causal_evidence_held = connection
            .is_lock_held(&causal_evidence_lock)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "causal_evidence graph snapshot lock should be held".to_owned())?;

        assert_eq!(memory_links_held.holder_id, memory_links_owner.holder_id);
        assert_eq!(
            causal_evidence_held.holder_id,
            causal_evidence_owner.holder_id
        );
        assert_ne!(
            memory_links_lock.canonical_key(),
            causal_evidence_lock.canonical_key()
        );

        match super::acquire_graph_snapshot_write_owner(
            &connection,
            WORKSPACE_ID,
            GraphSnapshotType::MemoryLinks,
        ) {
            Err(super::GraphError::SnapshotLockHeld { holder_id, .. }) => {
                assert_eq!(holder_id, memory_links_owner.holder_id);
            }
            Ok(_) => {
                return Err(
                    "same graph type should remain serialized while its lock is held".to_owned(),
                );
            }
            Err(error) => {
                return Err(format!("expected same-type lock conflict, got {error}"));
            }
        }

        drop(causal_evidence_owner);
        drop(memory_links_owner);

        assert!(
            connection
                .is_lock_held(&memory_links_lock)
                .map_err(|error| error.to_string())?
                .is_none(),
            "memory_links graph snapshot lock should release on Drop"
        );
        assert!(
            connection
                .is_lock_held(&causal_evidence_lock)
                .map_err(|error| error.to_string())?
                .is_none(),
            "causal_evidence graph snapshot lock should release on Drop"
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn persist_graph_snapshot_allocates_next_version_inside_write_transaction() -> TestResult {
        let connection = open_snapshot_db()?;
        insert_graph_snapshot(
            &connection,
            "gsnap_0000000000000000000000121",
            r#"{"nodes":[],"edges":[]}"#,
        )?;
        connection
            .upsert_graph_algorithm_result(&CreateGraphAlgorithmResultInput {
                workspace_id: WORKSPACE_ID.to_owned(),
                snapshot_id: "gsnap_0000000000000000000000121".to_owned(),
                algorithm: "pagerank".to_owned(),
                params_hash: "blake3:archived-snapshot-cache".to_owned(),
                result_json: r#"{"scores":[["mem_a",0.9]]}"#.to_owned(),
                ttl_seconds: 300,
            })
            .map_err(|error| error.to_string())?;

        let snapshot = graph_result(super::persist_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            super::GraphSnapshotPersistenceInput {
                graph_type: GraphSnapshotType::MemoryLinks,
                node_count: 2,
                edge_count: 1,
                metrics_json: serde_json::json!({
                    "nodes": [{"id": "mem_a"}, {"id": "mem_b"}],
                    "edges": [{"source": "mem_a", "target": "mem_b"}],
                })
                .to_string(),
                content_hash: "blake3:transactional-graph-snapshot".to_owned(),
                source_generation: 1,
                build_time_ms: 0,
            },
        ))?;

        assert_eq!(snapshot.snapshot_version, 2);
        assert_eq!(snapshot.graph_type, GraphSnapshotType::MemoryLinks);
        assert_eq!(snapshot.source_generation, 1);
        assert_eq!(snapshot.content_hash, "blake3:transactional-graph-snapshot");

        let latest = connection
            .get_latest_graph_snapshot(WORKSPACE_ID, GraphSnapshotType::MemoryLinks)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "latest snapshot should exist".to_owned())?;
        assert_eq!(latest.id, snapshot.id);
        assert_eq!(latest.snapshot_version, 2);
        assert_eq!(latest.node_count, 2);
        assert_eq!(latest.edge_count, 1);

        let snapshots = connection
            .list_graph_snapshots(WORKSPACE_ID, Some(GraphSnapshotType::MemoryLinks), 10)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            snapshots
                .iter()
                .map(|snapshot| snapshot.snapshot_version)
                .collect::<Vec<_>>(),
            vec![2, 1]
        );
        assert_eq!(snapshots[0].status, GraphSnapshotStatus::Valid);
        assert_eq!(snapshots[1].status, GraphSnapshotStatus::Archived);

        let archive_audits = connection
            .list_audit_by_target(
                SNAPSHOT_TARGET_TYPE,
                "gsnap_0000000000000000000000121",
                None,
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(archive_audits.len(), 1);
        let archive_audit = &archive_audits[0];
        assert_eq!(archive_audit.workspace_id.as_deref(), Some(WORKSPACE_ID));
        assert_eq!(archive_audit.actor.as_deref(), Some(super::SUBSYSTEM));
        assert_eq!(archive_audit.action.as_str(), SNAPSHOT_ARCHIVED_ACTION);
        assert_eq!(
            archive_audit.target_type.as_deref(),
            Some(SNAPSHOT_TARGET_TYPE)
        );
        assert_eq!(
            archive_audit.target_id.as_deref(),
            Some("gsnap_0000000000000000000000121")
        );
        let details: serde_json::Value = serde_json::from_str(
            archive_audit
                .details
                .as_deref()
                .ok_or_else(|| "archive audit details missing".to_owned())?,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            details.get("reason"),
            Some(&serde_json::json!(
                SnapshotArchivedReason::NewerSnapshot.as_str()
            ))
        );
        let archived_at = details
            .get("archived_at")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "archive audit archived_at missing".to_owned())?;
        chrono::DateTime::parse_from_rfc3339(archived_at).map_err(|error| error.to_string())?;

        let refreshed_audits = connection
            .list_audit_by_target(SNAPSHOT_TARGET_TYPE, &snapshot.id, None)
            .map_err(|error| error.to_string())?;
        let refreshed_audit = refreshed_audits
            .iter()
            .find(|entry| entry.action == SNAPSHOT_REFRESHED_ACTION)
            .ok_or_else(|| "snapshot refresh audit missing".to_owned())?;
        let refreshed_details: serde_json::Value = serde_json::from_str(
            refreshed_audit
                .details
                .as_deref()
                .ok_or_else(|| "refresh audit details missing".to_owned())?,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            refreshed_details.get("graph_type"),
            Some(&serde_json::json!(GraphSnapshotType::MemoryLinks.as_str()))
        );
        assert_eq!(
            refreshed_details.get("snapshot_version"),
            Some(&serde_json::json!(2_u64))
        );
        assert_eq!(
            refreshed_details.get("content_hash"),
            Some(&serde_json::json!("blake3:transactional-graph-snapshot"))
        );
        assert_eq!(
            refreshed_details.get("node_count"),
            Some(&serde_json::json!(2_u64))
        );
        assert_eq!(
            refreshed_details.get("edge_count"),
            Some(&serde_json::json!(1_u64))
        );

        let evicted_target = graph_algorithm_result_audit_target_id(
            "gsnap_0000000000000000000000121",
            "pagerank",
            "blake3:archived-snapshot-cache",
        );
        let eviction_audits = connection
            .list_audit_by_target(WITNESS_TARGET_TYPE, &evicted_target, None)
            .map_err(|error| error.to_string())?;
        assert_eq!(eviction_audits.len(), 1);
        assert_eq!(eviction_audits[0].action, RESULT_EVICTED_ACTION);
        let eviction_details: serde_json::Value = serde_json::from_str(
            eviction_audits[0]
                .details
                .as_deref()
                .ok_or_else(|| "eviction audit details missing".to_owned())?,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            eviction_details.get("reason"),
            Some(&serde_json::json!("snapshot_invalidated"))
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn persist_graph_snapshot_evicts_archived_algorithm_results_and_emits_telemetry() -> TestResult
    {
        let connection = open_snapshot_db()?;
        let old_snapshot_id = "gsnap_0000000000000000000000131";
        insert_graph_snapshot(&connection, old_snapshot_id, r#"{"nodes":[],"edges":[]}"#)?;
        connection
            .upsert_graph_algorithm_result(&CreateGraphAlgorithmResultInput {
                workspace_id: WORKSPACE_ID.to_owned(),
                snapshot_id: old_snapshot_id.to_owned(),
                algorithm: "pagerank".to_owned(),
                params_hash: "blake3:snapshot-archived-cache-result".to_owned(),
                result_json: r#"{"scores":[["mem_a",0.42]]}"#.to_owned(),
                ttl_seconds: 300,
            })
            .map_err(|error| error.to_string())?;

        let (snapshot, events) = capture_graph_events(|| {
            graph_result(super::persist_graph_snapshot(
                &connection,
                WORKSPACE_ID,
                super::GraphSnapshotPersistenceInput {
                    graph_type: GraphSnapshotType::MemoryLinks,
                    node_count: 2,
                    edge_count: 1,
                    metrics_json: serde_json::json!({
                        "nodes": [{"id": "mem_a"}, {"id": "mem_b"}],
                        "edges": [{"source": "mem_a", "target": "mem_b"}],
                    })
                    .to_string(),
                    content_hash: "blake3:snapshot-archived-cache-evict".to_owned(),
                    source_generation: 1,
                    build_time_ms: 0,
                },
            ))
        });
        let snapshot = snapshot?;
        assert_eq!(snapshot.snapshot_version, 2);
        assert!(
            connection
                .list_graph_algorithm_results(WORKSPACE_ID, old_snapshot_id, None)
                .map_err(|error| error.to_string())?
                .is_empty(),
            "archived snapshot cache rows should be evicted"
        );

        let event = events
            .iter()
            .find(|event| event.target == crate::core::graph_telemetry::CACHE_EVICT_EVENT)
            .ok_or_else(|| "cache eviction telemetry should be emitted".to_owned())?;
        assert_eq!(
            event.fields.get("reason").map(String::as_str),
            Some("snapshot_archived")
        );
        assert_eq!(event.fields.get("count").map(String::as_str), Some("1"));

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn next_graph_snapshot_version_rejects_u32_overflow() -> TestResult {
        let connection = open_snapshot_db()?;
        insert_graph_snapshot_with_version(
            &connection,
            "gsnap_0000000000000000000000999",
            r#"{"nodes":[],"edges":[]}"#,
            u32::MAX,
        )?;

        match super::next_graph_snapshot_version(
            &connection,
            WORKSPACE_ID,
            GraphSnapshotType::MemoryLinks,
        ) {
            Err(super::GraphError::SnapshotVersionOverflow) => {}
            Ok(version) => {
                return Err(format!(
                    "expected snapshot version overflow, got version {version}"
                ));
            }
            Err(error) => {
                return Err(format!("expected snapshot version overflow, got {error}"));
            }
        }

        connection.close().map_err(|error| error.to_string())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(8))]

        #[test]
        fn graph_snapshot_writes_are_linearizable_under_concurrency(writer_count in 2usize..9) {
            if let Err(error) = run_concurrent_graph_snapshot_writers(writer_count) {
                return Err(TestCaseError::fail(error));
            }
        }
    }

    fn run_concurrent_graph_snapshot_writers(writer_count: usize) -> TestResult {
        let temp = graph_snapshot_tempdir("ee-graph-snapshot-linearizability-")?;
        let database_path = temp.path().join("ee.db");
        create_snapshot_file_database(&database_path)?;

        let barrier = Arc::new(Barrier::new(writer_count));
        let mut handles = Vec::new();
        for index in 0..writer_count {
            let database_path = database_path.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(
                move || -> Result<super::GraphRefreshSnapshot, String> {
                    let connection = DbConnection::open_file(&database_path)
                        .map_err(|error| error.to_string())?;
                    barrier.wait();
                    let sequence = u32::try_from(index + 1).map_err(|error| error.to_string())?;
                    let snapshot = graph_result(super::persist_graph_snapshot(
                        &connection,
                        WORKSPACE_ID,
                        super::GraphSnapshotPersistenceInput {
                            graph_type: GraphSnapshotType::MemoryLinks,
                            node_count: 1,
                            edge_count: 0,
                            metrics_json: serde_json::json!({
                                "nodes": [{
                                    "id": format!("mem_linearizable_{index:02}"),
                                    "pagerank": 1.0,
                                    "betweenness": 0.0,
                                }],
                                "edges": [],
                            })
                            .to_string(),
                            content_hash: format!("blake3:linearizable-{index:02}"),
                            source_generation: sequence,
                            build_time_ms: 0,
                        },
                    ))?;
                    connection.close().map_err(|error| error.to_string())?;
                    Ok(snapshot)
                },
            ));
        }

        let mut snapshots = Vec::new();
        for handle in handles {
            let snapshot = handle
                .join()
                .map_err(|_| "graph snapshot writer thread panicked".to_owned())??;
            snapshots.push(snapshot);
        }

        snapshots.sort_by_key(|snapshot| snapshot.snapshot_version);
        let versions: Vec<_> = snapshots
            .iter()
            .map(|snapshot| snapshot.snapshot_version)
            .collect();
        let expected_versions: Result<Vec<_>, _> = (1..=writer_count).map(u32::try_from).collect();
        assert_eq!(
            versions,
            expected_versions.map_err(|error| error.to_string())?
        );

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let stored = connection
            .list_graph_snapshots(
                WORKSPACE_ID,
                Some(GraphSnapshotType::MemoryLinks),
                u32::try_from(writer_count).map_err(|error| error.to_string())?,
            )
            .map_err(|error| error.to_string())?;
        assert_eq!(stored.len(), writer_count);
        assert_eq!(
            stored.first().map(|snapshot| snapshot.snapshot_version),
            versions.last().copied()
        );

        let mut source_generations: Vec<_> = stored
            .iter()
            .map(|snapshot| snapshot.source_generation)
            .collect();
        source_generations.sort_unstable();
        let expected_generations: Result<Vec<_>, _> =
            (1..=writer_count).map(u32::try_from).collect();
        assert_eq!(
            source_generations,
            expected_generations.map_err(|error| error.to_string())?
        );

        let workspace_lock =
            super::graph_snapshot_write_lock_id(WORKSPACE_ID, GraphSnapshotType::MemoryLinks);
        assert!(
            connection
                .is_lock_held(&workspace_lock)
                .map_err(|error| error.to_string())?
                .is_none(),
            "graph snapshot write lock should be released after all writers finish"
        );

        connection.close().map_err(|error| error.to_string())
    }

    fn graph_snapshot_tempdir(prefix: &str) -> Result<tempfile::TempDir, String> {
        let mut builder = tempfile::Builder::new();
        builder.prefix(prefix);
        // The database rejects symlinked ancestors, including /tmp on macOS.
        std::env::temp_dir()
            .canonicalize()
            .and_then(|root| builder.tempdir_in(root))
            .or_else(|_| builder.tempdir_in(std::env::current_dir()?.canonicalize()?))
            .map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_graph_snapshot_dry_run_does_not_persist_snapshot() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000111",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;

        let report = graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &super::CentralityRefreshOptions {
                dry_run: true,
                ..Default::default()
            },
        ))?;

        assert_eq!(
            report.centrality.status,
            super::CentralityRefreshStatus::DryRun
        );
        assert!(report.snapshot.is_none());
        let stored = connection
            .get_latest_graph_snapshot(WORKSPACE_ID, GraphSnapshotType::MemoryLinks)
            .map_err(|error| error.to_string())?;
        assert!(stored.is_none());

        connection.close().map_err(|error| error.to_string())
    }

    // -------------------------------------------------------------------------
    // Snapshot Validation Tests (EE-268)
    // -------------------------------------------------------------------------

    #[test]
    fn snapshot_validation_result_strings_are_stable() {
        use super::SnapshotValidationResult;
        assert_eq!(SnapshotValidationResult::Valid.as_str(), "valid");
        assert_eq!(SnapshotValidationResult::Stale.as_str(), "stale");
        assert_eq!(
            SnapshotValidationResult::HashMismatch.as_str(),
            "hash_mismatch"
        );
        assert_eq!(
            SnapshotValidationResult::SchemaIncompatible.as_str(),
            "schema_incompatible"
        );
        assert_eq!(SnapshotValidationResult::NotFound.as_str(), "not_found");
        assert_eq!(
            SnapshotValidationResult::Invalidated.as_str(),
            "invalidated"
        );
    }

    #[test]
    fn snapshot_validation_result_usability() {
        use super::SnapshotValidationResult;
        assert!(SnapshotValidationResult::Valid.is_usable());
        assert!(!SnapshotValidationResult::Stale.is_usable());
        assert!(!SnapshotValidationResult::HashMismatch.is_usable());
        assert!(!SnapshotValidationResult::NotFound.is_usable());
    }

    #[test]
    fn snapshot_validation_result_requires_refresh() {
        use super::SnapshotValidationResult;
        assert!(!SnapshotValidationResult::Valid.requires_refresh());
        assert!(SnapshotValidationResult::Stale.requires_refresh());
        assert!(SnapshotValidationResult::HashMismatch.requires_refresh());
        assert!(SnapshotValidationResult::NotFound.requires_refresh());
        assert!(!SnapshotValidationResult::SchemaIncompatible.requires_refresh());
        assert!(!SnapshotValidationResult::Invalidated.requires_refresh());
    }

    #[test]
    fn snapshot_validation_schema_is_versioned() {
        assert_eq!(
            super::SNAPSHOT_VALIDATION_SCHEMA_V1,
            "ee.graph.snapshot_validation.v1"
        );
    }

    #[test]
    fn snapshot_validation_not_found_report_has_repair_hint() {
        use crate::db::GraphSnapshotType;
        let options = super::SnapshotValidationOptions {
            workspace_id: "wsp_test".to_string(),
            graph_type: GraphSnapshotType::MemoryLinks,
            current_generation: 5,
            ..Default::default()
        };

        let report = super::SnapshotValidationReport::not_found(&options);

        assert_eq!(report.result, super::SnapshotValidationResult::NotFound);
        assert!(report.repair_hint.is_some());
        assert!(
            report
                .repair_hint
                .as_deref()
                .is_some_and(|hint| hint.contains("centrality-refresh"))
        );
    }

    #[test]
    fn validate_snapshot_reads_persisted_snapshot_in_default_build() -> TestResult {
        use crate::db::GraphSnapshotType;
        let connection = open_snapshot_db()?;
        let metrics_json = r#"{"nodes":[],"edges":[]}"#;
        let content_hash =
            super::graph_snapshot_content_hash(GraphSnapshotType::MemoryLinks, metrics_json);
        insert_graph_snapshot_with_hash(
            &connection,
            "gsnap_0000000000000000000000230",
            metrics_json,
            2,
            &content_hash,
        )?;

        let report = graph_result(super::validate_snapshot(
            &connection,
            &super::SnapshotValidationOptions {
                workspace_id: WORKSPACE_ID.to_string(),
                graph_type: GraphSnapshotType::MemoryLinks,
                current_generation: 7,
                expected_schema_version: super::GRAPH_EXPORT_SCHEMA_V1.to_string(),
                verify_hash: true,
            },
        ))?;

        assert_eq!(report.result, super::SnapshotValidationResult::Valid);
        assert_eq!(
            report.snapshot_id.as_deref(),
            Some("gsnap_0000000000000000000000230")
        );
        assert_eq!(report.snapshot_version, Some(2));
        assert_eq!(report.snapshot_generation, Some(7));
        assert_eq!(report.hash_verified, Some(true));
        assert!(report.is_usable());

        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn validate_snapshot_detects_deletions_and_explicit_staleness() -> TestResult {
        let connection = open_snapshot_db()?;
        let metrics = r#"{"nodes":[],"edges":[]}"#;
        let hash = super::graph_snapshot_content_hash(GraphSnapshotType::MemoryLinks, metrics);
        let snapshot_id = "gsnap_0000000000000000000000231";
        insert_graph_snapshot_with_hash(&connection, snapshot_id, metrics, 1, &hash)?;
        let mut options = super::SnapshotValidationOptions {
            workspace_id: WORKSPACE_ID.to_owned(),
            current_generation: 6,
            ..Default::default()
        };
        let deleted = graph_result(super::validate_snapshot(&connection, &options))?;
        assert_eq!(deleted.result, super::SnapshotValidationResult::Stale);
        assert_eq!(deleted.generation_delta, Some(-1));
        assert!(!deleted.is_usable());

        options.current_generation = 7;
        assert!(graph_result(super::validate_snapshot(&connection, &options))?.is_usable());
        connection
            .update_graph_snapshot_status(snapshot_id, GraphSnapshotStatus::Stale)
            .map_err(|error| error.to_string())?;
        let marked = graph_result(super::validate_snapshot(&connection, &options))?;
        assert_eq!(marked.result, super::SnapshotValidationResult::Stale);
        assert_eq!(marked.generation_delta, Some(0));
        assert!(!marked.is_usable());
        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn memory_link_snapshot_inspection_detects_same_count_source_changes() -> TestResult {
        let connection = open_projection_db()?;
        let empty = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(
            empty.validation.result,
            super::SnapshotValidationResult::NotFound
        );
        assert_eq!(empty.validation.current_generation, 0);
        insert_link(
            &connection,
            "link_00000000000000000000000151",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        let missing = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(
            missing.validation.result,
            super::SnapshotValidationResult::NotFound
        );
        assert_eq!(missing.validation.current_generation, 1);
        let options = super::CentralityRefreshOptions::default();
        graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &options,
        ))?;
        let original = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert!(original.source_selection_known);
        assert!(original.validation.is_usable());

        for sql in [
            "UPDATE memory_links SET weight = 0.4",
            "UPDATE memory_links SET confidence = 0.6",
            "UPDATE memory_links SET evidence_count = 8",
        ] {
            connection
                .execute_raw(sql)
                .map_err(|error| error.to_string())?;
            let changed = graph_result(super::inspect_memory_link_snapshot(
                &connection,
                WORKSPACE_ID,
            ))?;
            assert_eq!(
                changed.validation.result,
                super::SnapshotValidationResult::Stale,
                "{sql}"
            );
            assert_eq!(changed.validation.generation_delta, Some(0));
            graph_result(super::refresh_graph_snapshot(
                &connection,
                WORKSPACE_ID,
                &options,
            ))?;
            assert!(
                graph_result(super::inspect_memory_link_snapshot(
                    &connection,
                    WORKSPACE_ID
                ))?
                .validation
                .is_usable()
            );
        }
        connection
            .execute_raw(&format!(
                "UPDATE memory_links SET dst_memory_id = '{MEMORY_C}'"
            ))
            .map_err(|error| error.to_string())?;
        let moved = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(
            moved.validation.result,
            super::SnapshotValidationResult::Stale
        );
        assert_eq!(moved.validation.generation_delta, Some(0));
        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn memory_link_snapshots_apply_workspace_ownership_before_link_limit() -> TestResult {
        let connection = open_projection_db()?;
        connection
            .insert_workspace(
                OTHER_WORKSPACE_ID,
                &CreateWorkspaceInput {
                    path: "/tmp/ee-other-graph".to_owned(),
                    name: None,
                },
            )
            .map_err(|error| error.to_string())?;
        for id in [MEMORY_D, MEMORY_E] {
            insert_memory_in_workspace_with_kind(
                &connection,
                OTHER_WORKSPACE_ID,
                id,
                "fact",
                "Other graph",
            )?;
        }
        // A-B sorts first in the store. It must neither consume the other
        // workspace's one-link budget nor appear in its persisted topology.
        insert_link(
            &connection,
            "link_00000000000000000000000158",
            MEMORY_A,
            MEMORY_B,
            true,
            1.0,
            1.0,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000159",
            MEMORY_D,
            MEMORY_E,
            true,
            1.0,
            1.0,
        )?;
        let options = super::CentralityRefreshOptions {
            link_limit: Some(1),
            ..Default::default()
        };
        let refreshed = graph_result(super::refresh_graph_snapshot(
            &connection,
            OTHER_WORKSPACE_ID,
            &options,
        ))?;
        let scored: BTreeSet<_> = refreshed
            .centrality
            .scores
            .iter()
            .map(|score| score.memory_id.as_str())
            .collect();
        assert_eq!(scored, BTreeSet::from([MEMORY_D, MEMORY_E]));
        let stored = connection
            .get_latest_graph_snapshot(OTHER_WORKSPACE_ID, GraphSnapshotType::MemoryLinks)
            .map_err(|error| error.to_string())?
            .ok_or("missing workspace snapshot")?;
        assert!(!stored.metrics_json.contains(MEMORY_A));
        connection
            .execute_raw(&format!(
                "UPDATE memory_links SET weight = 0 WHERE src_memory_id = '{MEMORY_A}'"
            ))
            .map_err(|error| error.to_string())?;
        let inspected = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            OTHER_WORKSPACE_ID,
        ))?;
        assert!(inspected.validation.is_usable());
        assert_eq!(inspected.validation.current_generation, 1);
        Ok(())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn memory_link_snapshot_inspection_replays_filters_limit_and_mesh_visibility() -> TestResult {
        let connection = open_projection_db()?;
        insert_memory(&connection, MEMORY_D, "Outside the selected source limit")?;
        insert_link(
            &connection,
            "link_00000000000000000000000161",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000162",
            MEMORY_A,
            MEMORY_C,
            true,
            0.2,
            0.3,
        )?;
        insert_link_with_metadata(
            &connection,
            "link_00000000000000000000000163",
            MEMORY_B,
            MEMORY_C,
            true,
            0.9,
            0.9,
            Some(mesh_link_metadata_with_policy_action(
                "allow", "metadata", true, "deny",
            )),
        )?;
        let options = super::CentralityRefreshOptions {
            min_weight: Some(0.7),
            min_confidence: Some(0.6),
            link_limit: Some(3),
            ..Default::default()
        };
        let refreshed = graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &options,
        ))?;
        assert_eq!(
            refreshed
                .snapshot
                .as_ref()
                .map(|snapshot| snapshot.source_generation),
            Some(1)
        );
        insert_link(
            &connection,
            "link_00000000000000000000000164",
            MEMORY_C,
            MEMORY_D,
            true,
            0.9,
            0.9,
        )?;
        let unchanged = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert!(
            unchanged.validation.is_usable(),
            "filtered, denied, and out-of-limit links must not create false staleness"
        );
        assert_eq!(unchanged.validation.current_generation, 1);
        connection.execute_raw("UPDATE memory_links SET weight = 0.8, confidence = 0.8 WHERE id = 'link_00000000000000000000000162'")
            .map_err(|error| error.to_string())?;
        let selected = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(
            selected.validation.result,
            super::SnapshotValidationResult::Stale
        );
        assert_eq!(selected.validation.current_generation, 2);
        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn memory_link_snapshot_inspection_uses_edge_identity_not_array_order() -> TestResult {
        let connection = open_projection_db()?;
        insert_link(
            &connection,
            "link_00000000000000000000000165",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        insert_link(
            &connection,
            "link_00000000000000000000000166",
            MEMORY_B,
            MEMORY_C,
            true,
            0.8,
            0.9,
        )?;
        let refreshed = graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &super::CentralityRefreshOptions::default(),
        ))?;
        let id = refreshed
            .snapshot
            .ok_or_else(|| "snapshot required".to_owned())?
            .id;
        let stored = connection
            .get_graph_snapshot(&id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "stored snapshot required".to_owned())?;
        let mut metrics: serde_json::Value =
            serde_json::from_str(&stored.metrics_json).map_err(|error| error.to_string())?;
        for path in ["/edges", "/graph/edges"] {
            metrics
                .pointer_mut(path)
                .and_then(serde_json::Value::as_array_mut)
                .ok_or_else(|| format!("missing {path}"))?
                .reverse();
        }
        let bytes = metrics.to_string();
        let hash = super::graph_snapshot_content_hash(GraphSnapshotType::MemoryLinks, &bytes);
        connection.execute_raw(&format!("UPDATE graph_snapshots SET metrics_json = '{}', content_hash = '{hash}' WHERE id = '{id}'",
            bytes.replace('\'', "''"))).map_err(|error| error.to_string())?;
        assert!(
            graph_result(super::inspect_memory_link_snapshot(
                &connection,
                WORKSPACE_ID
            ))?
            .validation
            .is_usable()
        );

        // Both copies must agree with the source: a matching top-level array
        // cannot conceal a stale nested projection used by another consumer.
        metrics["graph"]["edges"][0]["weight"] = serde_json::json!(0.1);
        let bytes = metrics.to_string();
        let hash = super::graph_snapshot_content_hash(GraphSnapshotType::MemoryLinks, &bytes);
        connection.execute_raw(&format!("UPDATE graph_snapshots SET metrics_json = '{}', content_hash = '{hash}' WHERE id = '{id}'",
            bytes.replace('\'', "''"))).map_err(|error| error.to_string())?;
        assert_eq!(
            graph_result(super::inspect_memory_link_snapshot(
                &connection,
                WORKSPACE_ID
            ))?
            .validation
            .result,
            super::SnapshotValidationResult::Stale
        );
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn legacy_snapshot_source_selection_is_unverified() -> TestResult {
        let connection = open_snapshot_db()?;
        let metrics = r#"{"schema":"ee.graph.snapshot.metrics.v1","nodes":[],"edges":[]}"#;
        let hash = super::graph_snapshot_content_hash(GraphSnapshotType::MemoryLinks, metrics);
        insert_graph_snapshot_with_hash(
            &connection,
            "gsnap_0000000000000000000000232",
            metrics,
            1,
            &hash,
        )?;
        let inspected = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert!(!inspected.source_selection_known);
        assert_eq!(inspected.validation.generation_delta, None);
        assert_eq!(inspected.validation.hash_verified, Some(true));
        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn refresh_graph_snapshot_clears_deleted_last_link_and_cached_scores() -> TestResult {
        let connection = open_projection_db()?;
        let options = super::CentralityRefreshOptions::default();
        let initially_empty = graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &options,
        ))?;
        assert!(initially_empty.snapshot.is_none());
        insert_link(
            &connection,
            "link_00000000000000000000000171",
            MEMORY_A,
            MEMORY_B,
            true,
            0.9,
            0.9,
        )?;
        let populated = graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &options,
        ))?;
        let previous = populated
            .snapshot
            .ok_or_else(|| "expected populated snapshot".to_owned())?;
        connection
            .upsert_graph_algorithm_result(&CreateGraphAlgorithmResultInput {
                workspace_id: WORKSPACE_ID.to_owned(),
                snapshot_id: previous.id.clone(),
                algorithm: "pagerank".to_owned(),
                params_hash: "blake3:empty-replacement-cache".to_owned(),
                result_json: r#"{"scores":[["mem_a",0.9]]}"#.to_owned(),
                ttl_seconds: 300,
            })
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw("DELETE FROM memory_links")
            .map_err(|error| error.to_string())?;
        let deleted = graph_result(super::inspect_memory_link_snapshot(
            &connection,
            WORKSPACE_ID,
        ))?;
        assert_eq!(
            deleted.validation.result,
            super::SnapshotValidationResult::Stale
        );
        let dry_run = graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &super::CentralityRefreshOptions {
                dry_run: true,
                ..Default::default()
            },
        ))?;
        assert!(dry_run.snapshot.is_none());
        let replaced = graph_result(super::refresh_graph_snapshot(
            &connection,
            WORKSPACE_ID,
            &options,
        ))?;
        assert_eq!(
            replaced.centrality.status,
            super::CentralityRefreshStatus::EmptyGraph
        );
        let replacement = replaced
            .snapshot
            .ok_or_else(|| "empty replacement must be persisted".to_owned())?;
        assert_eq!(replacement.snapshot_version, previous.snapshot_version + 1);
        let stored = connection
            .get_graph_snapshot(&replacement.id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "empty replacement must exist".to_owned())?;
        assert_eq!(
            (
                stored.node_count,
                stored.edge_count,
                stored.source_generation
            ),
            (0, 0, 0)
        );
        let scores = graph_result(super::graph_snapshot_centrality_report(&stored))?;
        assert_eq!(scores.status, super::CentralityRefreshStatus::EmptyGraph);
        assert!(scores.scores.is_empty());
        assert!(
            graph_result(super::inspect_memory_link_snapshot(
                &connection,
                WORKSPACE_ID
            ))?
            .validation
            .is_usable()
        );
        assert_eq!(
            connection
                .get_graph_snapshot(&previous.id)
                .map_err(|error| error.to_string())?
                .map(|snapshot| snapshot.status),
            Some(GraphSnapshotStatus::Archived)
        );
        assert!(
            connection
                .list_graph_algorithm_results(WORKSPACE_ID, &previous.id, None)
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        assert!(
            connection
                .list_audit_by_target(SNAPSHOT_TARGET_TYPE, &previous.id, None)
                .map_err(|error| error.to_string())?
                .iter()
                .any(|audit| audit.action == SNAPSHOT_ARCHIVED_ACTION)
        );
        let export = graph_result(super::export_graph_snapshot(
            &connection,
            &super::GraphExportOptions {
                workspace_id: WORKSPACE_ID.to_owned(),
                ..Default::default()
            },
        ))?;
        assert_eq!(export.status, super::GraphExportStatus::Exported);
        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn validate_snapshot_returns_not_found_for_missing_workspace() -> TestResult {
        use crate::db::GraphSnapshotType;
        let connection = open_projection_db()?;

        let options = super::SnapshotValidationOptions {
            workspace_id: "wsp_nonexistent00000000000".to_string(),
            graph_type: GraphSnapshotType::MemoryLinks,
            current_generation: 1,
            ..Default::default()
        };

        let report = graph_result(super::validate_snapshot(&connection, &options))?;

        assert_eq!(report.result, super::SnapshotValidationResult::NotFound);
        assert!(!report.is_usable());

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn validate_snapshot_verifies_matching_content_hash() -> TestResult {
        use crate::db::GraphSnapshotType;
        let connection = open_snapshot_db()?;
        let metrics_json = r#"{"nodes":[],"edges":[]}"#;
        let content_hash =
            super::graph_snapshot_content_hash(GraphSnapshotType::MemoryLinks, metrics_json);
        insert_graph_snapshot_with_hash(
            &connection,
            "gsnap_0000000000000000000000221",
            metrics_json,
            1,
            &content_hash,
        )?;

        let report = graph_result(super::validate_snapshot(
            &connection,
            &super::SnapshotValidationOptions {
                workspace_id: WORKSPACE_ID.to_string(),
                graph_type: GraphSnapshotType::MemoryLinks,
                current_generation: 7,
                expected_schema_version: super::GRAPH_EXPORT_SCHEMA_V1.to_string(),
                verify_hash: true,
            },
        ))?;

        assert_eq!(report.result, super::SnapshotValidationResult::Valid);
        assert_eq!(report.hash_verified, Some(true));
        assert!(report.repair_hint.is_none());

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn validate_snapshot_rejects_content_hash_mismatch() -> TestResult {
        use crate::db::GraphSnapshotType;
        let connection = open_snapshot_db()?;
        insert_graph_snapshot_with_hash(
            &connection,
            "gsnap_0000000000000000000000222",
            r#"{"nodes":[],"edges":[]}"#,
            1,
            "blake3:wrong",
        )?;

        let report = graph_result(super::validate_snapshot(
            &connection,
            &super::SnapshotValidationOptions {
                workspace_id: WORKSPACE_ID.to_string(),
                graph_type: GraphSnapshotType::MemoryLinks,
                current_generation: 7,
                expected_schema_version: super::GRAPH_EXPORT_SCHEMA_V1.to_string(),
                verify_hash: true,
            },
        ))?;

        assert_eq!(report.result, super::SnapshotValidationResult::HashMismatch);
        assert_eq!(report.hash_verified, Some(false));
        assert!(!report.is_usable());
        assert!(
            report
                .repair_hint
                .as_deref()
                .is_some_and(|hint| hint.contains("centrality-refresh"))
        );

        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(feature = "graph")]
    #[test]
    fn validate_snapshot_skips_hash_check_when_disabled() -> TestResult {
        use crate::db::GraphSnapshotType;
        let connection = open_snapshot_db()?;
        insert_graph_snapshot_with_hash(
            &connection,
            "gsnap_0000000000000000000000223",
            r#"{"nodes":[],"edges":[]}"#,
            1,
            "blake3:wrong",
        )?;

        let report = graph_result(super::validate_snapshot(
            &connection,
            &super::SnapshotValidationOptions {
                workspace_id: WORKSPACE_ID.to_string(),
                graph_type: GraphSnapshotType::MemoryLinks,
                current_generation: 7,
                expected_schema_version: super::GRAPH_EXPORT_SCHEMA_V1.to_string(),
                verify_hash: false,
            },
        ))?;

        assert_eq!(report.result, super::SnapshotValidationResult::Valid);
        assert_eq!(report.hash_verified, None);

        connection.close().map_err(|error| error.to_string())
    }
}
