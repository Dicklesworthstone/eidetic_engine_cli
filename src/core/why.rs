//! Memory selection explanation (EE-150).
//!
//! Provides the `ee why <memory-id>` command which explains:
//! - How a memory was stored (provenance, trust class)
//! - How it would be retrieved (scoring factors)
//! - How it would be selected for packs (relevance, utility, importance)
//! - Related memory links (supports, contradicts, derived_from, etc.)
//!
//! This makes the system explainable and auditable.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    str::FromStr,
    time::Instant,
};

use crate::config::GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY;
use crate::core::conformal::{
    WhyConformalCandidate, WhyConformalConfidenceIntervals, why_conformal_confidence_intervals,
};
use crate::core::degraded_aggregation::{DegradationAggregationInput, aggregate_degraded_entries};
use crate::core::explanation_latency_budget::{
    ExplanationComponent, ExplanationReplayCommand, ExplanationWorkBudget,
};
use crate::core::influence::{
    WhyCounterfactualInfluence, WhyInfluenceCandidate, WhyInfluenceDirection,
    why_counterfactual_influence,
};
use crate::core::memory::{
    EvidenceFreshness, EvidenceFreshnessStatus, assess_memory_evidence_freshness, memory_validity,
};
use crate::core::provenance_health::{
    MemoryProvenanceHealth, ProvenancePointerStatus, assess_memory_provenance_health,
};
use crate::db::{
    DatabaseConfig, DbConnection,
    read_pool::{PoolConfig, registered_process_read_pool},
};
use crate::models::{
    AGENT_CONTEXT_PROFILE_SCHEMA_V1, AGENT_PROFILE_BIAS_CAP, AGENT_PROFILE_COLD_START_OUTCOMES,
    AgentContextProfileCounts, DomainError, EvidenceCoverageState, MemoryId, OutcomeRunIdentity,
    RationaleTrace, RationaleTraceVisibility, RuleId, RuleMaturity, SourceValidityState,
    TrustClass, TypedEvidenceOutcome, TypedOutcomeStatus, VerificationEvidenceRecord,
    VerificationStatus,
};
use crate::pack::redact_pack_provenance_text;
use crate::runtime::determinism::{Deterministic, Seed};
use serde_json::Value as JsonValue;
use sqlmodel_core::{Row, Value};

/// Why a memory was stored with certain characteristics.
#[derive(Clone, Debug, PartialEq)]
pub struct StorageExplanation {
    /// How the memory was created (import, remember, curate).
    pub origin: String,
    /// Trust class assigned at creation.
    pub trust_class: String,
    /// Trust subclass if applicable.
    pub trust_subclass: Option<String>,
    /// Original provenance URI.
    pub provenance_uri: Option<String>,
    /// Optional workflow lifecycle group.
    pub workflow_id: Option<String>,
    /// When the memory was created.
    pub created_at: String,
    /// RFC3339 timestamp when this memory becomes applicable.
    pub valid_from: Option<String>,
    /// RFC3339 timestamp when this memory stops being applicable.
    pub valid_to: Option<String>,
    /// Current validity status computed from the stored validity window.
    pub validity_status: String,
    /// Stable shape of the validity window.
    pub validity_window_kind: String,
}

/// Why a memory would be retrieved by search.
#[derive(Clone, Debug, PartialEq)]
pub struct RetrievalExplanation {
    /// Base confidence score (0.0-1.0).
    pub confidence: f32,
    /// Utility score for retrieval ranking.
    pub utility: f32,
    /// Importance score for priority.
    pub importance: f32,
    /// Tags that improve retrieval.
    pub tags: Vec<String>,
    /// Memory level (procedural, episodic, semantic).
    pub level: String,
    /// Memory kind (rule, decision, failure, etc.).
    pub kind: String,
}

/// Graph-derived retrieval features used to explain why a memory may be ranked.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphRetrievalExplanation {
    /// Availability status for graph-derived features.
    pub status: String,
    /// Pinned source for the graph feature state.
    pub source: GraphRetrievalSourceExplanation,
    /// Combined graph centrality score used as the retrieval feature.
    pub centrality_score: f64,
    /// Authority score used by profile-aware graph ranking.
    pub authority_score: f64,
    /// Hub score used by profile-aware graph ranking.
    pub hub_score: f64,
    /// HITS-specific hub and authority evidence when present in the snapshot.
    pub hits: Option<GraphHitsExplanation>,
    /// Optional graph community identifier when community detection is available.
    pub community_id: Option<String>,
    /// Distance from this memory to the query seed, when query-seed expansion is available.
    pub distance_to_query_seed: Option<u32>,
    /// Whether this memory is in the same cluster as the top result.
    pub same_cluster_as_top_result: Option<bool>,
    /// Count of supporting evidence edges incident to this memory.
    pub evidence_support_count: u32,
    /// Count of contradiction edges or feedback events incident to this memory.
    pub contradiction_count: u32,
    /// Penalty applied when a memory is graph-isolated.
    pub orphan_penalty: f64,
    /// Penalty applied when an expired memory is a bridge in the graph.
    pub stale_bridge_penalty: f64,
    /// Raw PageRank score from the graph snapshot.
    pub pagerank: GraphMetricExplanation,
    /// Raw betweenness score from the graph snapshot.
    pub betweenness: GraphMetricExplanation,
    /// Human-readable graph labels.
    pub labels: Vec<String>,
    /// Human-readable graph reasons.
    pub reasons: Vec<String>,
    /// Stable formula for centrality_score.
    pub centrality_formula: String,
    /// Stable formula for orphan_penalty.
    pub orphan_penalty_formula: String,
    /// Stable formula for stale_bridge_penalty.
    pub stale_bridge_penalty_formula: String,
    /// Graph-specific degradations. These do not make `ee why` fail.
    pub degraded: Vec<WhyDegradation>,
}

/// Source metadata for graph retrieval features.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphRetrievalSourceExplanation {
    /// Source kind: graph_snapshot, live_centrality, or unavailable.
    pub kind: String,
    /// Workspace used for graph feature lookup.
    pub workspace_id: Option<String>,
    /// Graph type used for the feature lookup.
    pub graph_type: Option<String>,
    /// Snapshot witness when graph features came from persisted graph state.
    pub snapshot: Option<GraphRetrievalSnapshotExplanation>,
}

/// Snapshot witness for graph retrieval features.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GraphRetrievalSnapshotExplanation {
    /// Snapshot ID.
    pub id: String,
    /// Snapshot schema version.
    pub schema_version: String,
    /// Monotonic snapshot version.
    pub snapshot_version: u32,
    /// Source generation captured by the snapshot.
    pub source_generation: u32,
    /// Snapshot status.
    pub status: String,
    /// Snapshot content hash.
    pub content_hash: String,
    /// Snapshot creation timestamp.
    pub created_at: String,
}

/// One graph metric used by retrieval explanation.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphMetricExplanation {
    /// Raw metric value.
    pub raw: f64,
    /// Normalized metric value.
    pub normalized: f64,
    /// One-based rank when available.
    pub rank: Option<usize>,
    /// Metric weight in the centrality formula.
    pub weight: f64,
    /// Weighted contribution.
    pub contribution: f64,
    /// Stable formula for this contribution.
    pub formula: String,
}

/// HITS role evidence for `ee why` graph output.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphHitsExplanation {
    /// Schema for the HITS score source.
    pub schema: &'static str,
    /// Authority score, rank, and percentile.
    pub authority: GraphHitsScoreExplanation,
    /// Hub score, rank, and percentile.
    pub hub: GraphHitsScoreExplanation,
    /// Stable role label derived from normalized authority/hub balance.
    pub role_label: &'static str,
    /// Human-readable role rationale.
    pub role_rationale: String,
}

/// One HITS score axis for a memory.
#[derive(Clone, Debug, PartialEq)]
pub struct GraphHitsScoreExplanation {
    /// Raw score from the graph snapshot.
    pub raw: f64,
    /// Score normalized against the maximum finite score on the same axis.
    pub normalized: f64,
    /// One-based rank on the same axis.
    pub rank: Option<usize>,
    /// Rank percentile where 1.0 is top-ranked and 0.0 is last-ranked.
    pub percentile: Option<f64>,
}

/// Why a memory would be selected for a context pack.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectionExplanation {
    /// Combined selection score.
    pub selection_score: f32,
    /// Whether this memory would pass the confidence threshold.
    pub above_confidence_threshold: bool,
    /// Whether the memory is active (not tombstoned).
    pub is_active: bool,
    /// Explanation of how scores combine.
    pub score_breakdown: String,
    /// Most recent persisted context-pack selection for this memory, if any.
    pub latest_pack_selection: Option<PackSelectionExplanation>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentProfileSelectionExplanation {
    pub schema: &'static str,
    pub agent_name: String,
    pub agent_name_hash: String,
    pub helpful_count: u32,
    pub harmful_count: u32,
    pub ignored_count: u32,
    pub observed_outcomes: u32,
    pub bias: f64,
    pub max_bias_magnitude: f64,
    pub cold_start: bool,
    pub cold_start_threshold: u32,
    pub last_seen_at: String,
}

/// Memory lifecycle state surfaced by `ee why`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LifecycleExplanation {
    /// Stable lifecycle status.
    pub status: &'static str,
    /// Tombstone timestamp when the memory was hard-tombstoned.
    pub tombstoned_at: Option<String>,
    /// Operator-supplied tombstone reason when present in audit history.
    pub tombstoned_reason: Option<String>,
}

/// A persisted context-pack selection involving the memory.
#[derive(Clone, Debug, PartialEq)]
pub struct PackSelectionExplanation {
    /// Pack record ID.
    pub pack_id: String,
    /// Query that produced the pack.
    pub query: String,
    /// Pack profile.
    pub profile: String,
    /// One-based rank inside the pack.
    pub rank: u32,
    /// Context pack section.
    pub section: String,
    /// Estimated token cost recorded for the item.
    pub estimated_tokens: u32,
    /// Relevance score recorded when the pack was assembled.
    pub relevance: f32,
    /// Utility score recorded when the pack was assembled.
    pub utility: f32,
    /// Redaction-safe multiplicity snapshot frozen into the selected ledger item.
    pub attempt_family_multiplicity: Option<JsonValue>,
    /// Pack item's persisted why text.
    pub why: String,
    /// Persisted pack hash.
    pub pack_hash: String,
    /// Persisted selection-ledger hash when available.
    pub ledger_hash: Option<String>,
    /// Selection-ledger replay status for the pack row.
    pub ledger_status: String,
    /// Redaction-safe storage posture for the persisted selection ledger.
    pub ledger_storage: JsonValue,
    /// Pack creation timestamp.
    pub selected_at: String,
}

/// Contradiction feedback recorded against this memory (EE-263).
#[derive(Clone, Debug, PartialEq)]
pub struct ContradictionMetadata {
    /// Feedback event ID.
    pub event_id: String,
    /// Weight of the contradiction signal.
    pub weight: f32,
    /// Source type (agent_inference, human_request, etc.).
    pub source_type: String,
    /// Reason for the contradiction.
    pub reason: Option<String>,
    /// When the contradiction was recorded.
    pub created_at: String,
    /// Whether the contradiction has been applied to scores.
    pub applied: bool,
}

/// Summary of a memory link for why output (EE-LINK-USAGE-001).
#[derive(Clone, Debug, PartialEq)]
pub struct MemoryLinkSummary {
    /// Link ID.
    pub link_id: String,
    /// The related memory ID (the "other" side of the link).
    pub linked_memory_id: String,
    /// Relation type (supports, contradicts, derived_from, etc.).
    pub relation: String,
    /// Direction relative to the queried memory: "outgoing" (this memory -> linked),
    /// "incoming" (linked -> this memory), or "undirected".
    pub direction: String,
    /// Confidence score for this link (0.0-1.0).
    pub confidence: f32,
    /// Weight of the link edge.
    pub weight: f32,
    /// Number of evidence instances supporting this link.
    pub evidence_count: u32,
    /// Source that created the link (agent, auto, import, human).
    pub source: String,
    /// When the link was created.
    pub created_at: String,
}

/// A single audit timeline entry included in why output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryHistorySummaryEntry {
    /// Audit entry ID.
    pub audit_id: String,
    /// Timestamp of the event.
    pub timestamp: String,
    /// Actor who performed the action, if known.
    pub actor: Option<String>,
    /// Action recorded in the audit log.
    pub action: String,
    /// Audit details payload, usually JSON.
    pub details: Option<String>,
}

/// Memory history projection bundled into why output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemoryHistorySummary {
    /// History entries ordered newest first.
    pub entries: Vec<MemoryHistorySummaryEntry>,
    /// Total number of audit entries for this memory before truncation.
    pub total_count: u32,
    /// Whether entries were truncated by the why history limit.
    pub truncated: bool,
}

/// Visible rationale trace evidence linked to a why report.
#[derive(Clone, Debug, PartialEq)]
pub struct RationaleTraceSummary {
    /// Rationale trace schema.
    pub schema: &'static str,
    /// Stable rationale trace ID.
    pub trace_id: String,
    /// Visible rationale kind: hypothesis, decision, question, etc.
    pub kind: String,
    /// Evidence posture: asserted, supported, contradicted, or unresolved.
    pub posture: String,
    /// Visibility/redaction class.
    pub visibility: String,
    /// Author or source label for the visible rationale summary.
    pub author: String,
    /// Concise user/agent-visible rationale summary.
    pub summary: String,
    /// Confidence in basis points, 0..=10000.
    pub confidence_basis_points: u16,
    /// Evidence URIs supporting the rationale.
    pub evidence_uris: Vec<String>,
    /// Memory IDs linked to the rationale.
    pub linked_memory_ids: Vec<String>,
    /// Context pack IDs linked to the rationale.
    pub linked_context_pack_ids: Vec<String>,
    /// Recorder run IDs linked to the rationale.
    pub linked_recorder_run_ids: Vec<String>,
    /// Recorder event IDs linked to the rationale.
    pub linked_recorder_event_ids: Vec<String>,
    /// Causal trace IDs that reuse this rationale.
    pub linked_causal_trace_ids: Vec<String>,
    /// Prior rationale trace IDs superseded by this trace.
    pub supersedes_trace_ids: Vec<String>,
    /// Rationale trace IDs that contradict this trace.
    pub contradicted_by_trace_ids: Vec<String>,
    /// Creation timestamp.
    pub created_at: String,
}

impl RationaleTraceSummary {
    /// Build a why-safe summary from a persisted rationale trace.
    #[must_use]
    pub fn from_trace(trace: &RationaleTrace) -> Option<Self> {
        if trace.schema != crate::models::RATIONALE_TRACE_SCHEMA_V1
            || !trace.visibility.is_storable()
        {
            return None;
        }

        Some(Self {
            schema: crate::models::RATIONALE_TRACE_SCHEMA_V1,
            trace_id: trace.trace_id.clone(),
            kind: trace.kind.as_str().to_string(),
            posture: trace.posture.as_str().to_string(),
            visibility: trace.visibility.as_str().to_string(),
            author: trace.author.clone(),
            summary: trace.summary.clone(),
            confidence_basis_points: trace.confidence_basis_points,
            evidence_uris: trace.evidence_uris.clone(),
            linked_memory_ids: trace.linked_memory_ids.clone(),
            linked_context_pack_ids: trace.linked_context_pack_ids.clone(),
            linked_recorder_run_ids: trace.linked_recorder_run_ids.clone(),
            linked_recorder_event_ids: trace.linked_recorder_event_ids.clone(),
            linked_causal_trace_ids: trace.linked_causal_trace_ids.clone(),
            supersedes_trace_ids: trace.supersedes_trace_ids.clone(),
            contradicted_by_trace_ids: trace.contradicted_by_trace_ids.clone(),
            created_at: trace.created_at.clone(),
        })
    }

    fn is_visible_for_report(&self) -> bool {
        let Ok(visibility) = self.visibility.parse::<RationaleTraceVisibility>() else {
            return false;
        };

        visibility.is_storable()
            && !self.trace_id.trim().is_empty()
            && !self.summary.trim().is_empty()
    }
}

/// Redaction-safe coordination fallback evidence linked to a why report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CoordinationFallbackEvidenceSummary {
    /// Source ledger schema for the summarized record.
    pub source_schema: &'static str,
    /// Stable evidence identifier from the fallback record.
    pub evidence_id: String,
    /// Coordination substrate status: available, unavailable, stale, blocked, or unknown.
    pub status: String,
    /// Source substrate kind such as agent_mail, beads, file_reservation, rch, bv, git, or other.
    pub source_kind: String,
    /// Stable machine-readable reason code.
    pub reason_code: String,
    /// Capture timestamp from the evidence record.
    pub captured_at: String,
    /// Ledger content hash for the canonical redacted evidence record.
    pub content_hash: String,
    /// Bead ids linked by the fallback evidence.
    pub linked_bead_ids: Vec<String>,
    /// Verification ids linked by the fallback evidence.
    pub linked_verification_ids: Vec<String>,
    /// Support bundle ids linked by the fallback evidence.
    pub linked_support_bundle_ids: Vec<String>,
}

/// Non-fatal limitations in the why explanation.
/// Bayesian (alpha, beta) posterior summary for `ee why <memory-id>`
/// output (N7.1 / ADR 0032).
///
/// Mirrors the runtime [`crate::core::bayes::BetaPosterior`] state plus
/// derived fields (mean, credible intervals, effective sample size).
/// Renderers project this struct into JSON / markdown / TOON without
/// re-computing the math — the renderer is a thin formatting layer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BayesPosteriorSummary {
    /// Alpha (helpful-side pseudo-count).
    pub alpha: f64,
    /// Beta (harmful-side pseudo-count).
    pub beta: f64,
    /// Posterior mean = alpha / (alpha + beta). Equals the legacy
    /// `confidence` field's derived view for backward compatibility.
    pub mean: f64,
    /// Effective sample size (alpha + beta). Trust-class transitions
    /// gate on this per ADR 0032.
    pub effective_sample_size: f64,
    /// 90% equal-tailed credible interval `(lo, hi)`. `None` if the
    /// inverse-CDF iteration failed to converge.
    pub credible_interval_90: Option<(f64, f64)>,
    /// 50% equal-tailed credible interval `(lo, hi)`. Useful for
    /// compact-format rendering that drops the wider 90% interval.
    pub credible_interval_50: Option<(f64, f64)>,
}

impl BayesPosteriorSummary {
    /// Compute a summary from a runtime [`BetaPosterior`].
    #[must_use]
    pub fn from_posterior(posterior: &crate::core::bayes::BetaPosterior) -> Self {
        Self {
            alpha: posterior.alpha(),
            beta: posterior.beta(),
            mean: posterior.mean(),
            effective_sample_size: posterior.effective_sample_size(),
            credible_interval_90: posterior.credible_interval(0.90),
            credible_interval_50: posterior.credible_interval(0.50),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WhyDegradation {
    /// Stable degradation code.
    pub code: &'static str,
    /// Stable severity.
    pub severity: &'static str,
    /// Human-readable message.
    pub message: String,
    /// Suggested repair command when available.
    pub repair: Option<String>,
}

/// Rule-provenance bipartite explanation attached to `ee why`.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadBearingWhyExplanation {
    /// Whether this memory appears in the ranked load-bearing authority set.
    pub is_load_bearing: bool,
    /// Bipartite authority score when available.
    pub load_bearing_score: Option<f64>,
    /// One-based authority rank when available.
    pub authority_rank: Option<usize>,
    /// Number of procedural rules that cite this memory as source evidence.
    pub citing_rule_count: usize,
    /// Redaction-safe rule references. Rule content is intentionally omitted.
    pub citing_rules: Vec<LoadBearingRuleReference>,
    /// Stable interpretation label.
    pub interpretation: &'static str,
    /// Algorithm and projection witness.
    pub evidence: LoadBearingEvidence,
    /// Human-readable rationale for the flag.
    pub rationale: String,
}

/// Redaction-safe reference to a procedural rule that cites the memory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoadBearingRuleReference {
    pub rule_id: String,
    pub relation: &'static str,
}

/// Algorithm witness for load-bearing `ee why` output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoadBearingEvidence {
    pub schema: &'static str,
    pub algorithm: &'static str,
    pub projection: &'static str,
    pub snapshot_version: u64,
}

/// Complete why report for a memory.
#[derive(Clone, Debug)]
pub struct WhyReport {
    /// Package version for stable output.
    pub version: &'static str,
    /// Memory ID that was queried.
    pub memory_id: String,
    /// Canonical typed identity for non-memory explanation targets.
    ///
    /// Memory reports retain the legacy `memory_id` surface. Typed entities
    /// use this block so callers never have to reinterpret an evidence id as
    /// a synthetic memory id.
    pub entity: Option<WhyEntityExplanation>,
    /// Whether the memory was found.
    pub found: bool,
    /// Full admitted memory body text, or the public placeholder while its
    /// seal is closed. `None` when the memory is not found or a required lookup
    /// failed. Admitted bodies are never truncated, so an agent does
    /// not need to chain a separate `ee show` call to read them.
    pub content: Option<String>,
    /// Storage explanation.
    pub storage: Option<StorageExplanation>,
    /// Structured freshness status for cited provenance pointers.
    pub provenance_health: Option<MemoryProvenanceHealth>,
    /// Retrieval explanation.
    pub retrieval: Option<RetrievalExplanation>,
    /// Graph-derived retrieval features and gaps.
    pub graph_retrieval: Option<GraphRetrievalExplanation>,
    /// Selection explanation.
    pub selection: Option<SelectionExplanation>,
    /// Per-agent outcome counts and capped selection bias for this memory.
    pub agent_profile: Option<AgentProfileSelectionExplanation>,
    /// Lifecycle explanation.
    pub lifecycle: Option<LifecycleExplanation>,
    /// Bayesian (alpha, beta) posterior over the memory's latent
    /// helpful-rate (N7.1 / ADR 0032). `None` when the memory does
    /// not exist OR when the schema migration has not been applied
    /// against an older workspace database.
    pub bayes_posterior: Option<BayesPosteriorSummary>,
    /// Split-conformal prediction-set view for this explanation.
    pub confidence_intervals: Option<WhyConformalConfidenceIntervals>,
    /// Leave-one-out influence attribution over related pack-mate candidates.
    pub counterfactual_influence: Option<WhyCounterfactualInfluence>,
    /// Optional causal explanation block requested by `ee why --causal-explain`.
    pub causal_explanation: Option<serde_json::Value>,
    /// Optional revision lineage block derived from the revision DAG.
    pub revision_lineage: Option<serde_json::Value>,
    /// Optional rule-provenance bipartite load-bearing explanation.
    pub load_bearing: Option<LoadBearingWhyExplanation>,
    /// Contradiction feedback recorded against this memory (EE-263).
    pub contradictions: Vec<ContradictionMetadata>,
    /// Memory links: supports, contradicts, derived_from, etc. (EE-LINK-USAGE-001).
    pub links: Vec<MemoryLinkSummary>,
    /// Audit history timeline for the memory.
    pub history: Option<MemoryHistorySummary>,
    /// Safe visible rationale traces linked to this memory or latest pack.
    pub rationale_traces: Vec<RationaleTraceSummary>,
    /// Verification evidence linked by the caller or future ledger lookup.
    pub verification_evidence: Vec<VerificationEvidenceRecord>,
    /// Redaction-safe coordination fallback evidence linked to this memory.
    pub coordination_fallback_evidence: Vec<CoordinationFallbackEvidenceSummary>,
    /// Redaction-safe projection of the canonical AttestationBundle for this memory.
    pub attestation_manifest: Option<JsonValue>,
    /// Non-fatal degradation notices.
    pub degraded: Vec<WhyDegradation>,
    /// Error message if query failed.
    pub error: Option<String>,
    /// Embedding-dedup link evidence when this memory reused another
    /// memory's embedding. `None` when no dedup link was recorded.
    pub dedup_link: Option<DedupLinkEvidence>,
    /// Seal state when this memory was written with `ee remember --seal`
    /// (bd-sealed-preregistration-memory-b67be): contentCommitment,
    /// sealedAt, revealedAt, revealVerified. `None` for unsealed memories.
    pub seal: Option<JsonValue>,
    /// Receiver-derived teammate attribution when this row is a team-synced
    /// `peer_human_attested` memory. Same block search and pack emit.
    pub team_provenance: Option<crate::core::memory_scope::TeamProvenance>,
    /// Why this inbound row was elevated to `peer_human_attested`. Present
    /// only for team-synced memories. `producedAt` is member-attested
    /// provenance, never ranking or authorization authority.
    pub elevation: Option<TeamElevationExplanation>,
}

/// Typed identity and source-specific details for an `ee why` target.
#[derive(Clone, Debug, PartialEq)]
pub struct WhyEntityExplanation {
    pub kind: String,
    pub id: String,
    pub revision: Option<String>,
    pub details: JsonValue,
}

/// Structured elevation decision for a team-synced inbound memory.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TeamElevationExplanation {
    /// Stable schema marker.
    pub schema: &'static str,
    /// Trust class the origin declared for the source row.
    pub from_trust_class: &'static str,
    /// Local trust class after receiver elevation.
    pub to_trust_class: &'static str,
    /// Why the receiver elevated the row.
    pub reason: String,
    /// Active member display name when attribution is available.
    pub member_display_name: Option<String>,
    /// Origin event id when the inbound row recorded one as provenance.
    pub origin_event_id: Option<String>,
    /// Member-attested origin time, when present.
    pub produced_at: Option<String>,
    /// Assurance label for `produced_at`.
    pub origin_time_assurance: &'static str,
}

pub const TEAM_ELEVATION_SCHEMA_V1: &str = "ee.team.elevation.v1";

impl TeamElevationExplanation {
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        serde_json::json!({
            "schema": self.schema,
            "fromTrustClass": self.from_trust_class,
            "toTrustClass": self.to_trust_class,
            "reason": self.reason,
            "memberDisplayName": self.member_display_name,
            "originEventId": self.origin_event_id,
            "producedAt": self.produced_at,
            "originTimeAssurance": self.origin_time_assurance,
        })
    }
}

/// Schema id for the `dedupLink` evidence block surfaced by `ee why`,
/// `ee search`, and audit history when a memory reused an embedding.
///
/// MUST stay in sync with the private `REMEMBER_EMBED_DEDUP_LINK_SCHEMA_V1`
/// in [`crate::core::memory`]; the why surface looks for this exact schema
/// value in the persisted `memory_links.metadata_json` to recognize an
/// embedding-reuse link without depending on the relation enum.
pub const WHY_DEDUP_LINK_SCHEMA_REF: &str = "ee.embed_dedup.link.v1";

/// Evidence block describing why a memory reused an embedding from another
/// row. Surfaced in `WhyReport.dedup_link` so an agent can distinguish a
/// dedup-linked memory from a normal fresh memory write without chaining a
/// separate `ee memory show` for the linked row.
///
/// The block intentionally excludes raw embedding vectors and any content
/// excerpts to keep it redaction-safe across `ee why`, `ee search`
/// provenance, and audit history surfaces.
#[derive(Clone, Debug, PartialEq)]
pub struct DedupLinkEvidence {
    /// Schema id for forward-compatible contract tests.
    pub schema: &'static str,
    /// memory_links row id that recorded the dedup link.
    pub link_id: String,
    /// Source memory whose embedding was reused.
    pub target_memory_id: String,
    /// Decision string carried verbatim from the dedup decision
    /// (e.g. `"reuse"` or `"new_embed"`).
    pub decision: String,
    /// Reason code carried verbatim from the dedup decision.
    pub reason: String,
    /// Relationship marker stored in the link metadata (typically
    /// `"embedding_reuse"`).
    pub relationship: String,
    /// SimHash Hamming distance between the new memory and the linked
    /// candidate, when recorded in the link metadata.
    pub hamming_distance: Option<u32>,
    /// Cosine similarity between the new memory's embedding and the
    /// linked candidate's embedding, when recorded.
    pub cosine_similarity: Option<f32>,
    /// Cosine floor (configured admission threshold) when recorded.
    pub cosine_floor: Option<f32>,
    /// Stored link source (`auto`, `agent`, `human`, etc.).
    pub link_source: String,
    /// Stored link weight.
    pub link_weight: f32,
    /// Stored link confidence.
    pub link_confidence: f32,
    /// `memory_links.created_at` timestamp.
    pub created_at: String,
}

impl WhyReport {
    /// Create a report for a found memory.
    #[must_use]
    pub fn found(
        memory_id: String,
        storage: StorageExplanation,
        retrieval: RetrievalExplanation,
        selection: SelectionExplanation,
    ) -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            memory_id,
            entity: None,
            found: true,
            content: None,
            storage: Some(storage),
            provenance_health: None,
            retrieval: Some(retrieval),
            graph_retrieval: None,
            selection: Some(selection),
            agent_profile: None,
            lifecycle: None,
            bayes_posterior: None,
            confidence_intervals: None,
            counterfactual_influence: None,
            causal_explanation: None,
            revision_lineage: None,
            load_bearing: None,
            contradictions: Vec::new(),
            links: Vec::new(),
            history: None,
            rationale_traces: Vec::new(),
            verification_evidence: Vec::new(),
            coordination_fallback_evidence: Vec::new(),
            attestation_manifest: None,
            degraded: Vec::new(),
            error: None,
            dedup_link: None,
            seal: None,
            team_provenance: None,
            elevation: None,
        }
    }

    /// Attach a dedup-link evidence block to the report. Returns `self` so
    /// the assembler can chain after other `with_*` builders.
    #[must_use]
    pub fn with_dedup_link(mut self, dedup_link: DedupLinkEvidence) -> Self {
        self.dedup_link = Some(dedup_link);
        self
    }

    /// Optionally attach a dedup-link evidence block. `None` is a no-op so
    /// the assembler can thread the optional query result without an
    /// `if let` in the builder chain.
    #[must_use]
    pub fn with_optional_dedup_link(mut self, dedup_link: Option<DedupLinkEvidence>) -> Self {
        self.dedup_link = dedup_link;
        self
    }

    /// Optionally attach the seal-state block for a sealed memory.
    #[must_use]
    pub fn with_optional_seal(mut self, seal: Option<JsonValue>) -> Self {
        self.seal = seal;
        self
    }

    /// Optionally attach receiver-derived teammate attribution.
    #[must_use]
    pub fn with_optional_team_provenance(
        mut self,
        team_provenance: Option<crate::core::memory_scope::TeamProvenance>,
    ) -> Self {
        self.team_provenance = team_provenance;
        self
    }

    /// Optionally attach the team elevation decision.
    #[must_use]
    pub fn with_optional_elevation(mut self, elevation: Option<TeamElevationExplanation>) -> Self {
        self.elevation = elevation;
        self
    }

    /// Attach the full memory body to the report. Returns `self` to allow
    /// builder-style chaining at the construction site.
    #[must_use]
    pub fn with_content(mut self, content: String) -> Self {
        self.content = Some(content);
        self
    }

    /// Attach the canonical identity for a non-memory explanation target.
    #[must_use]
    pub fn with_entity(mut self, entity: WhyEntityExplanation) -> Self {
        self.entity = Some(entity);
        self
    }

    /// Create a report for a not-found memory.
    #[must_use]
    pub fn not_found(memory_id: String) -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            memory_id,
            entity: None,
            found: false,
            content: None,
            storage: None,
            provenance_health: None,
            retrieval: None,
            graph_retrieval: None,
            selection: None,
            agent_profile: None,
            lifecycle: None,
            bayes_posterior: None,
            confidence_intervals: None,
            counterfactual_influence: None,
            causal_explanation: None,
            revision_lineage: None,
            load_bearing: None,
            contradictions: Vec::new(),
            links: Vec::new(),
            history: None,
            rationale_traces: Vec::new(),
            verification_evidence: Vec::new(),
            coordination_fallback_evidence: Vec::new(),
            attestation_manifest: None,
            degraded: Vec::new(),
            error: None,
            dedup_link: None,
            seal: None,
            team_provenance: None,
            elevation: None,
        }
    }

    /// Create a report for an error condition.
    #[must_use]
    pub fn error(memory_id: String, message: String) -> Self {
        Self {
            version: env!("CARGO_PKG_VERSION"),
            memory_id,
            entity: None,
            found: false,
            content: None,
            storage: None,
            provenance_health: None,
            retrieval: None,
            graph_retrieval: None,
            selection: None,
            agent_profile: None,
            lifecycle: None,
            bayes_posterior: None,
            confidence_intervals: None,
            counterfactual_influence: None,
            causal_explanation: None,
            revision_lineage: None,
            load_bearing: None,
            contradictions: Vec::new(),
            links: Vec::new(),
            history: None,
            rationale_traces: Vec::new(),
            verification_evidence: Vec::new(),
            coordination_fallback_evidence: Vec::new(),
            attestation_manifest: None,
            degraded: Vec::new(),
            error: Some(message),
            dedup_link: None,
            seal: None,
            team_provenance: None,
            elevation: None,
        }
    }

    /// Create a successful report for a search result target that is not a memory.
    ///
    /// The CLI currently treats `found=false` reports as memory not-found errors, so
    /// unsupported non-memory result targets remain renderable and carry a stable
    /// degradation explaining why full memory provenance is unavailable.
    #[must_use]
    fn unsupported_result_target(
        document_id: String,
        source: WhyResultDocumentSource,
        conn: &DbConnection,
    ) -> Self {
        let storage = unsupported_result_target_storage(&document_id, source, conn);
        let retrieval = unsupported_result_target_retrieval(source);
        let selection = SelectionExplanation {
            selection_score: 0.0,
            above_confidence_threshold: false,
            is_active: false,
            score_breakdown:
                "non-memory search result targets are not eligible for memory pack selection"
                    .to_owned(),
            latest_pack_selection: None,
        };

        Self::found(document_id.clone(), storage, retrieval, selection).with_degradation(
            WhyDegradation {
                code: "why_result_target_unsupported_source",
                severity: "medium",
                message: format!(
                    "`result:{document_id}` targets a {} document, not a memory. `ee why` currently explains memory result targets and returns this source-level explanation instead of a memory not_found error.",
                    source.human_label()
                ),
                repair: Some(source.repair().to_owned()),
            },
        )
    }

    /// Add a non-fatal degradation notice to the report.
    #[must_use]
    pub fn with_degradation(mut self, degraded: WhyDegradation) -> Self {
        self.degraded.push(degraded);
        self
    }

    /// Add multiple non-fatal degradation notices to the report.
    #[must_use]
    pub fn with_degradations(mut self, degraded: Vec<WhyDegradation>) -> Self {
        self.degraded.extend(degraded);
        self
    }

    /// Add memory lifecycle metadata to the report.
    #[must_use]
    pub fn with_lifecycle(mut self, lifecycle: LifecycleExplanation) -> Self {
        self.lifecycle = Some(lifecycle);
        self
    }

    /// Add contradiction metadata to the report (EE-263).
    #[must_use]
    pub fn with_contradictions(mut self, contradictions: Vec<ContradictionMetadata>) -> Self {
        self.contradictions = contradictions;
        self
    }

    /// Derive the exit-code-independent typed outcome for this explanation report.
    ///
    /// Preserves missing/stale provenance anchors (`SourceValidityState::MissingAnchor` /
    /// `Stale`), incomplete explanation coverage (`TypedOutcomeStatus::Unknown`), and
    /// distinguishes observed memory assertions from independently verified proofs.
    #[must_use]
    pub fn typed_outcome(&self, workspace_id: Option<&str>) -> TypedEvidenceOutcome {
        let mut reason_codes = Vec::new();
        let mut incomplete = Vec::new();

        for notice in &self.degraded {
            reason_codes.push(notice.code.to_owned());
            if notice.code.starts_with("explanation_")
                || notice.code.contains("unavailable")
                || notice.code.contains("truncated")
                || notice.code.contains("partial")
                || notice.code.contains("unsupported_source")
            {
                incomplete.push(notice.code.to_owned());
            }
        }
        if let Some(graph) = &self.graph_retrieval {
            for notice in &graph.degraded {
                reason_codes.push(notice.code.to_owned());
                if notice.code.contains("unavailable") || notice.code.contains("truncated") {
                    incomplete.push(notice.code.to_owned());
                }
            }
        }
        if self.error.is_some() {
            reason_codes.push("why_explanation_error".to_owned());
            incomplete.push("why_explanation_error".to_owned());
        }

        let source_validity = match self.provenance_health.as_ref().map(|h| h.health) {
            Some(ProvenancePointerStatus::Missing) => {
                reason_codes.push("memory_drift_source_missing".to_owned());
                SourceValidityState::MissingAnchor
            }
            Some(ProvenancePointerStatus::Moved) => {
                reason_codes.push("memory_drift_source_changed".to_owned());
                SourceValidityState::Stale
            }
            Some(ProvenancePointerStatus::Unverifiable) => {
                reason_codes.push("memory_drift_source_unverifiable".to_owned());
                incomplete.push("provenance_unverifiable".to_owned());
                SourceValidityState::Unknown
            }
            Some(ProvenancePointerStatus::Present) => SourceValidityState::Valid,
            None => SourceValidityState::NotApplicable,
        };

        let mut has_failed_verification = false;
        let mut has_unknown_verification = false;
        for record in &self.verification_evidence {
            reason_codes.push(format!("verification:{}", record.status.as_str()));
            if record.offload.fallback_detected
                || matches!(
                    record.status,
                    VerificationStatus::Failed
                        | VerificationStatus::Blocked
                        | VerificationStatus::Interrupted
                        | VerificationStatus::FallbackDetected
                )
            {
                has_failed_verification = true;
            } else if record.status == VerificationStatus::Unknown {
                has_unknown_verification = true;
                incomplete.push("verification_status_unknown".to_owned());
            }
        }
        let all_verifications_passed = !self.verification_evidence.is_empty()
            && !has_failed_verification
            && !has_unknown_verification
            && self.verification_evidence.iter().all(|record| {
                record.status == VerificationStatus::Passed && !record.offload.fallback_detected
            });

        let coverage = if incomplete.is_empty() {
            EvidenceCoverageState::Complete
        } else {
            EvidenceCoverageState::Incomplete
        };
        let status = if self.error.is_some() {
            TypedOutcomeStatus::Unknown
        } else if !self.found {
            TypedOutcomeStatus::NotFound
        } else if matches!(
            source_validity,
            SourceValidityState::MissingAnchor | SourceValidityState::Stale
        ) {
            TypedOutcomeStatus::StaleSource
        } else if has_failed_verification {
            TypedOutcomeStatus::Failed
        } else if coverage != EvidenceCoverageState::Complete {
            TypedOutcomeStatus::Unknown
        } else if all_verifications_passed && source_validity == SourceValidityState::Valid {
            TypedOutcomeStatus::Verified
        } else {
            TypedOutcomeStatus::Observed
        };

        let run_id = self
            .selection
            .as_ref()
            .and_then(|sel| sel.latest_pack_selection.as_ref())
            .map(|pack| pack.pack_id.clone())
            .or_else(|| {
                self.verification_evidence
                    .first()
                    .map(|record| record.verification_id.clone())
            });
        let run_identity = OutcomeRunIdentity {
            run_id,
            workspace_id: workspace_id.map(str::to_owned),
            entity_id: Some(self.memory_id.clone()),
            ..OutcomeRunIdentity::default()
        };

        TypedEvidenceOutcome::new("why", status, coverage, source_validity, true)
            .with_run_identity(run_identity)
            .with_reason_codes(reason_codes)
            .with_incomplete_coverage_reasons(incomplete)
    }

    /// Add memory link summaries to the report (EE-LINK-USAGE-001).
    #[must_use]
    pub fn with_links(mut self, links: Vec<MemoryLinkSummary>) -> Self {
        self.links = links;
        self
    }

    /// Add memory audit history to the report.
    #[must_use]
    pub fn with_history(mut self, history: MemoryHistorySummary) -> Self {
        self.history = Some(history);
        self
    }

    /// Add optional memory audit history to the report.
    #[must_use]
    pub fn with_optional_history(mut self, history: Option<MemoryHistorySummary>) -> Self {
        self.history = history;
        self
    }

    /// Attach a Bayesian (alpha, beta) posterior summary to the
    /// report (N7.1 / ADR 0032). `None` is the no-op variant (memory
    /// not found, schema migration not applied, or pre-V041 row).
    #[must_use]
    pub fn with_bayes_posterior(mut self, summary: Option<BayesPosteriorSummary>) -> Self {
        self.bayes_posterior = summary;
        self
    }

    /// Attach the split-conformal prediction-set summary for this why report.
    #[must_use]
    pub fn with_confidence_intervals(
        mut self,
        confidence_intervals: WhyConformalConfidenceIntervals,
    ) -> Self {
        self.confidence_intervals = Some(confidence_intervals);
        self
    }

    /// Attach deterministic counterfactual influence attribution for this report.
    #[must_use]
    pub fn with_counterfactual_influence(
        mut self,
        counterfactual_influence: WhyCounterfactualInfluence,
    ) -> Self {
        self.counterfactual_influence = Some(counterfactual_influence);
        self
    }

    /// Attach an `ee.why.causal.v1` causal explanation block to the report.
    #[must_use]
    pub fn with_causal_explanation(mut self, causal_explanation: serde_json::Value) -> Self {
        self.causal_explanation = Some(causal_explanation);
        self
    }

    /// Attach a graph-derived revision lineage block.
    #[must_use]
    pub fn with_revision_lineage(mut self, revision_lineage: serde_json::Value) -> Self {
        self.revision_lineage = Some(revision_lineage);
        self
    }

    /// Attach a rule-provenance load-bearing explanation.
    #[must_use]
    pub fn with_optional_load_bearing(
        mut self,
        load_bearing: Option<LoadBearingWhyExplanation>,
    ) -> Self {
        self.load_bearing = load_bearing;
        self
    }

    /// Add graph-derived retrieval feature explanation to the report.
    #[must_use]
    pub fn with_graph_retrieval(mut self, graph_retrieval: GraphRetrievalExplanation) -> Self {
        self.graph_retrieval = Some(graph_retrieval);
        self
    }

    /// Add per-agent profile counts and bias explanation to the report.
    #[must_use]
    pub fn with_agent_profile(
        mut self,
        agent_profile: Option<AgentProfileSelectionExplanation>,
    ) -> Self {
        self.agent_profile = agent_profile;
        self
    }

    /// Add safe visible rationale traces to the report.
    #[must_use]
    pub fn with_rationale_traces(
        mut self,
        mut rationale_traces: Vec<RationaleTraceSummary>,
    ) -> Self {
        rationale_traces.retain(RationaleTraceSummary::is_visible_for_report);
        rationale_traces.sort_by(|left, right| left.trace_id.cmp(&right.trace_id));
        rationale_traces.dedup_by(|left, right| left.trace_id == right.trace_id);
        self.rationale_traces = rationale_traces;
        self
    }

    /// Add verification evidence already linked by the caller.
    #[must_use]
    pub fn with_verification_evidence(
        mut self,
        mut verification_evidence: Vec<VerificationEvidenceRecord>,
    ) -> Self {
        verification_evidence
            .sort_by(|left, right| left.verification_id.cmp(&right.verification_id));
        verification_evidence.dedup_by(|left, right| left.verification_id == right.verification_id);
        self.verification_evidence = verification_evidence;
        self
    }

    /// Add redaction-safe coordination fallback evidence linked to this memory.
    #[must_use]
    pub fn with_coordination_fallback_evidence(
        mut self,
        mut evidence: Vec<CoordinationFallbackEvidenceSummary>,
    ) -> Self {
        evidence.sort_by(|left, right| {
            left.evidence_id
                .cmp(&right.evidence_id)
                .then_with(|| left.content_hash.cmp(&right.content_hash))
        });
        evidence.dedup_by(|left, right| {
            left.evidence_id == right.evidence_id && left.content_hash == right.content_hash
        });
        self.coordination_fallback_evidence = evidence;
        self
    }

    /// Attach the redaction-safe canonical attestation manifest projection.
    #[must_use]
    pub fn with_attestation_manifest(mut self, attestation_manifest: Option<JsonValue>) -> Self {
        self.attestation_manifest = attestation_manifest;
        self
    }

    /// Attach structured provenance-freshness status.
    #[must_use]
    pub fn with_provenance_health(mut self, provenance_health: MemoryProvenanceHealth) -> Self {
        self.provenance_health = Some(provenance_health);
        self
    }
}

/// Options for the why query.
#[derive(Clone, Debug)]
pub struct WhyOptions<'a> {
    /// Database path.
    pub database_path: &'a Path,
    /// Memory, rule, evidence, or `result:<doc-id>` search result target to explain.
    pub memory_id: &'a str,
    /// Confidence threshold for selection (default 0.5).
    pub confidence_threshold: f32,
}

impl<'a> WhyOptions<'a> {
    /// Default confidence threshold for pack selection.
    pub const DEFAULT_CONFIDENCE_THRESHOLD: f32 = 0.5;
}

fn why_trace_elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn trace_why_math_checkpoint(
    workspace_id: &str,
    memory_id: &str,
    bead_id: &'static str,
    surface: &'static str,
    phase: &'static str,
    started: Instant,
    degraded_codes: &[&str],
) {
    tracing::info!(
        workspace_id = %workspace_id,
        request_id = %memory_id,
        bead_id,
        surface,
        phase,
        elapsed_ms = why_trace_elapsed_ms(started),
        degraded_codes = ?degraded_codes,
        "why math surface checkpoint"
    );
}

fn trace_why_math_surfaces(
    workspace_id: &str,
    memory_id: &str,
    phase: &'static str,
    started: Instant,
    degraded_codes: &[&str],
) {
    trace_why_math_checkpoint(
        workspace_id,
        memory_id,
        "bd-3usjw.44",
        "conformal_prediction_sets",
        phase,
        started,
        degraded_codes,
    );
    trace_why_math_checkpoint(
        workspace_id,
        memory_id,
        "bd-3usjw.48",
        "influence_function_why",
        phase,
        started,
        degraded_codes,
    );
}

fn infer_workspace_path_from_why_database(database_path: &Path) -> PathBuf {
    if let Some(parent) = database_path.parent() {
        if parent.file_name().and_then(|name| name.to_str()) == Some(".ee")
            && let Some(workspace_root) = parent.parent()
        {
            return workspace_root.to_path_buf();
        }
        return parent.to_path_buf();
    }
    database_path.to_path_buf()
}

fn begin_why_perf_live_span(
    workspace_path: &Path,
) -> crate::core::perf_live_metrics::PerfLiveSpanGuard<'static> {
    crate::core::perf_live_metrics::begin_sync_global_span(
        workspace_path,
        crate::core::perf_live_metrics::PerfLiveSurface::Why,
        crate::core::perf_live_metrics::PerfLiveQosClass::ForegroundRead,
        true,
    )
}

fn finish_why_perf_live_span(
    guard: crate::core::perf_live_metrics::PerfLiveSpanGuard<'static>,
    report: &WhyReport,
) {
    if report.error.is_some() || !report.found {
        guard.finish_failed();
    } else {
        guard.finish_ok();
    }
}

/// Get a why explanation for a memory.
///
/// Explains why a memory was stored, how it would be retrieved,
/// and how it would be selected for context packs.
pub fn explain_memory(options: &WhyOptions<'_>) -> WhyReport {
    let inferred_workspace = infer_workspace_path_from_why_database(options.database_path);
    let perf_live_guard = begin_why_perf_live_span(&inferred_workspace);
    let report = explain_memory_inner(options);
    finish_why_perf_live_span(perf_live_guard, &report);
    report
}

fn explain_memory_inner(options: &WhyOptions<'_>) -> WhyReport {
    let target = resolve_why_target(options.memory_id);
    let memory_id = target.document_id;
    if !options.database_path.exists() {
        return WhyReport::error(
            memory_id.to_string(),
            format!("Database not found at {}", options.database_path.display()),
        );
    }
    let migration_connection = match DbConnection::open_file(options.database_path) {
        Ok(connection) => connection,
        Err(error) => {
            return WhyReport::error(
                memory_id.to_string(),
                format!("Failed to open database before why migration: {error}"),
            );
        }
    };
    if let Err(error) = migration_connection.migrate() {
        return WhyReport::error(
            memory_id.to_string(),
            format!("Failed to migrate database before why query: {error}"),
        );
    }
    if let Err(error) = migration_connection.close() {
        return WhyReport::error(
            memory_id.to_string(),
            format!("Failed to close migration connection before why query: {error}"),
        );
    }
    let read_pool = registered_process_read_pool(
        DatabaseConfig::file(options.database_path.to_path_buf()),
        PoolConfig::default_single(),
    );
    let read_snapshot = match read_pool.pin_snapshot() {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return WhyReport::error(
                memory_id.to_string(),
                format!("Failed to acquire why read snapshot: {error}"),
            );
        }
    };
    let report = {
        let conn = match read_snapshot.checked_connection() {
            Ok(connection) => connection,
            Err(error) => {
                return WhyReport::error(
                    memory_id.to_string(),
                    format!("Why read snapshot became unavailable: {error}"),
                );
            }
        };
        match conn.needs_migration() {
            Ok(false) => explain_memory_with_connection(options, conn),
            Ok(true) => WhyReport::error(
                memory_id.to_string(),
                "Database migration is required before read-only why; run `ee migrate run --workspace .`."
                    .to_owned(),
            ),
            Err(error) => WhyReport::error(
                memory_id.to_string(),
                format!("Failed to inspect database migration state before why: {error}"),
            ),
        }
    };
    if let Err(error) = read_snapshot.commit() {
        return WhyReport::error(
            memory_id.to_string(),
            format!("Failed to release why read snapshot: {error}"),
        );
    }
    report
}

pub fn explain_memory_seeded(
    options: &WhyOptions<'_>,
    _determinism: &mut Deterministic<Seed>,
) -> WhyReport {
    explain_memory(options)
}

fn explain_rule_with_connection(
    options: &WhyOptions<'_>,
    conn: &DbConnection,
    rule_id: &str,
    workspace_path: Option<&Path>,
) -> WhyReport {
    // Parsing alone accepts normalized aliases. Native lookup and provenance
    // must both name the exact canonical identifier stored in the source row.
    if RuleId::from_str(rule_id)
        .ok()
        .is_none_or(|id| id.to_string() != rule_id)
    {
        return WhyReport::not_found(rule_id.to_owned());
    }
    match load_rule_why_report(options, conn, rule_id, workspace_path) {
        Ok(Some(report)) => report,
        Ok(None) => WhyReport::not_found(rule_id.to_owned()),
        Err(message) => WhyReport::error(rule_id.to_owned(), redact_rule_why_text(&message)),
    }
}

fn load_rule_why_report(
    options: &WhyOptions<'_>,
    conn: &DbConnection,
    rule_id: &str,
    workspace_path: Option<&Path>,
) -> Result<Option<WhyReport>, String> {
    let Some(rule) = conn
        .get_procedural_rule(rule_id)
        .map_err(|error| format!("Failed to query native rule: {error}"))?
    else {
        return Ok(None);
    };
    // Match rule show: ordinary inspection cannot resurrect a deleted body.
    if rule.id != rule_id || rule.tombstoned_at.is_some() {
        return Ok(None);
    }
    let Some(workspace) = (match workspace_path {
        Some(path) => {
            crate::core::workspace::addressed_workspace_row(conn, path, options.database_path)
                .map_err(|error| error.to_string())?
        }
        None => conn
            .get_workspace(&rule.workspace_id)
            .map_err(|error| format!("Failed to query rule workspace: {error}"))?,
    }) else {
        return Ok(None);
    };
    if rule.workspace_id != workspace.id {
        return Ok(None);
    }
    let Ok(maturity) = RuleMaturity::from_str(&rule.maturity) else {
        return Ok(None);
    };
    let tags = conn
        .get_rule_tags(rule_id)
        .map_err(|error| format!("Failed to query native rule tags: {error}"))?;
    let source_ids = conn
        .get_rule_source_memory_ids(rule_id)
        .map_err(|error| format!("Failed to query native rule provenance: {error}"))?;
    let projection =
        crate::search::RuleIndexProjection::new(rule, &workspace.path, tags, source_ids);
    let rule = projection.rule();
    let mut source_memories = Vec::new();
    let mut bodies = crate::mesh::team::TeamBodyVisibility::default();
    let mut lineage_valid = true;
    for id in projection.source_memory_ids() {
        if MemoryId::from_str(id)
            .ok()
            .is_none_or(|parsed| parsed.to_string() != *id)
        {
            lineage_valid = false;
            continue;
        }
        let source = conn
            .get_memory(id)
            .map_err(|error| format!("Failed to query rule source memory: {error}"))?;
        let Some(source) = source.filter(|source| source.workspace_id == workspace.id) else {
            // A stale or foreign reference is not an authorized provenance URI.
            // Keep only aggregate availability, never its content/path/identity.
            lineage_valid = false;
            continue;
        };
        if source.tombstoned_at.is_some()
            || !bodies.allows(conn, &source)
            || conn
                .get_memory_superseded_at(id)
                .map_err(|error| format!("Failed to query source revision: {error}"))?
                .is_some()
            || !matches!(
                memory_validity(&source.valid_from, &source.valid_to)
                    .status
                    .as_str(),
                "current" | "unknown"
            )
        {
            continue;
        }
        source_memories.push(serde_json::json!({
            "id": id,
            "uri": format!("ee://memory/{id}"),
        }));
    }
    let declared_source_count = projection.source_memory_ids().len();
    let admitted_source_count = source_memories.len();
    let source_status = match (declared_source_count, admitted_source_count) {
        (0, _) => "unlinked",
        (_, 0) => "unavailable",
        (declared, admitted) if declared == admitted => "available",
        _ => "partial",
    };
    let replacement = match rule.superseded_by.as_deref() {
        Some(id)
            if RuleId::from_str(id)
                .ok()
                .is_some_and(|parsed| parsed.to_string() == id) =>
        {
            conn.get_procedural_rule(id)
                .map_err(|error| format!("Failed to query rule replacement: {error}"))?
                .filter(|replacement| {
                    replacement.workspace_id == workspace.id && replacement.tombstoned_at.is_none()
                })
                .map(|replacement| replacement.id)
        }
        _ => None,
    };
    let (latest_selection, selection_degradation) =
        match latest_pack_selection(conn, &workspace.id, "rule", rule_id) {
            Ok(selection) => (selection, None),
            Err(message) => (
                None,
                Some(WhyDegradation {
                    code: "why_pack_selection_unavailable",
                    severity: "low",
                    message: redact_rule_why_text(&message),
                    repair: Some("ee doctor --json".to_owned()),
                }),
            ),
        };
    let egress = crate::policy::redact_public_replay_body(&rule.content);
    let content = redact_why_absolute_path_like_segments(&egress.content);
    let paths_redacted = content != egress.content;
    let trust_valid = TrustClass::from_str(&rule.trust_class).is_ok();
    let rule_eligible = projection.is_pack_admissible() && trust_valid && lineage_valid;
    let selection_score = latest_selection.as_ref().map_or(0.0, |item| item.relevance);
    let entity = WhyEntityExplanation {
        kind: "rule".to_owned(),
        id: rule_id.to_owned(),
        revision: Some(projection.entity_revision().to_owned()),
        details: serde_json::json!({
            "workspaceId": &workspace.id,
            "maturity": maturity.as_str(),
            "protected": rule.protected,
            "scope": {
                "kind": redact_rule_why_text(&rule.scope),
                "pattern": projection.normalized_scope_pattern().map(redact_rule_why_text),
                "patternPosture": projection.scope_pattern_posture(),
            },
            "provenance": {
                "uri": format!("ee://rule/{rule_id}"),
                "sourceMemories": source_memories,
                "declaredSourceCount": declared_source_count,
                "admittedSourceCount": admitted_source_count,
                "unavailableSourceCount": declared_source_count - admitted_source_count,
                "status": source_status,
            },
            "feedback": {
                "target": { "kind": "rule", "id": rule_id },
                "positiveCount": rule.positive_feedback_count,
                "negativeCount": rule.negative_feedback_count,
                "validationPasses": rule.validation_passes,
                "validationContradictions": rule.validation_contradictions,
                "lastAppliedAt": rule.last_applied_at.as_deref().map(redact_rule_why_text),
                "lastValidatedAt": rule.last_validated_at.as_deref().map(redact_rule_why_text),
            },
            "lifecycle": {
                "updatedAt": redact_rule_why_text(&rule.updated_at),
                "superseded": rule.superseded_by.is_some() || maturity == RuleMaturity::Superseded,
                "supersededBy": replacement,
            },
            "admission": {
                "search": projection.is_search_indexable() && lineage_valid,
                "ruleEligible": rule_eligible,
                "trustValid": trust_valid,
                "lineageValid": lineage_valid,
                "taskScopeEvaluation": "not_requested",
                "nativePackSelectionRecorded": latest_selection.is_some(),
            },
            "redaction": {
                "egressRedacted": egress.redacted || paths_redacted,
                "egressReasons": egress.redacted_reasons,
                "pathsRedacted": paths_redacted,
            },
        }),
    };
    let mut report = WhyReport::found(
        rule_id.to_owned(),
        StorageExplanation {
            origin: "Native procedural rule".to_owned(),
            trust_class: redact_rule_why_text(&rule.trust_class),
            trust_subclass: None,
            provenance_uri: Some(format!("ee://rule/{rule_id}")),
            workflow_id: None,
            created_at: redact_rule_why_text(&rule.created_at),
            valid_from: None,
            valid_to: None,
            validity_status: "not_applicable".to_owned(),
            validity_window_kind: "rule_lifecycle".to_owned(),
        },
        RetrievalExplanation {
            confidence: rule.confidence,
            utility: rule.utility,
            importance: rule.importance,
            tags: projection.tags().iter().map(|tag| redact_rule_why_text(tag)).collect(),
            level: "procedural".to_owned(),
            kind: "rule".to_owned(),
        },
        SelectionExplanation {
            selection_score,
            above_confidence_threshold: rule.confidence >= options.confidence_threshold,
            is_active: rule_eligible,
            score_breakdown: "Native rule scores and lifecycle come from the rule row. Rule eligibility checks lifecycle, scope validity, trust, and lineage; task-path matching is evaluated during pack hydration. selectionScore is the latest integrity-verified selection recorded under this RuleId, when available; source-memory selections do not apply.".to_owned(),
            latest_pack_selection: latest_selection,
        },
    )
    .with_content(content)
    .with_entity(entity)
    .with_lifecycle(LifecycleExplanation {
        status: if rule.superseded_by.is_some() { "superseded" } else { maturity.as_str() },
        tombstoned_at: None,
        tombstoned_reason: None,
    });
    if let Some(degradation) = selection_degradation {
        report = report.with_degradation(degradation);
    }
    Ok(Some(report))
}

fn redact_rule_why_text(text: &str) -> String {
    redact_why_absolute_path_like_segments(&crate::policy::redact_public_replay_text(text).content)
}

fn explain_evidence_with_connection(
    options: &WhyOptions<'_>,
    conn: &DbConnection,
    evidence_id: &str,
    workspace_path: Option<&Path>,
) -> WhyReport {
    let workspace_id = match workspace_path {
        Some(path) => {
            match crate::core::workspace::addressed_workspace_row(conn, path, options.database_path)
            {
                Ok(Some(workspace)) => Some(workspace.id),
                Ok(None) => return WhyReport::not_found(evidence_id.to_owned()),
                Err(error) => {
                    return WhyReport::error(
                        evidence_id.to_owned(),
                        redact_rule_why_text(&format!(
                            "Failed to query evidence workspace: {error}"
                        )),
                    );
                }
            }
        }
        None => None,
    };
    let hydrated = match conn.get_evidence_span_with_session(evidence_id, workspace_id.as_deref()) {
        Ok(Some(row)) => row,
        Ok(None) => return WhyReport::not_found(evidence_id.to_owned()),
        Err(error) => {
            return WhyReport::error(
                evidence_id.to_owned(),
                redact_rule_why_text(&format!("Failed to query evidence provenance: {error}")),
            );
        }
    };
    let expected_workspace_id = workspace_id
        .as_deref()
        .unwrap_or(hydrated.span.workspace_id.as_str());
    let search_admitted = hydrated.is_search_admitted(expected_workspace_id);
    if !search_admitted || hydrated.span.pack_eligibility != "admitted" {
        return WhyReport::not_found(evidence_id.to_owned());
    }
    let Some(session) = hydrated.session else {
        return WhyReport::not_found(evidence_id.to_owned());
    };
    let span = hydrated.span;
    // A derived incident card names the transcript spans it summarizes
    // (ADR 0091). Missing links leave the card explainable as evidence.
    let derivation = if span.is_derived_incident_card() {
        conn.incident_card_derivation(&span.workspace_id, &span.id)
            .ok()
            .flatten()
    } else {
        None
    };

    // Explain with the projected message body the pack and search show, not
    // the transcript envelope: every Claude Code record's absolute `cwd` made
    // the envelope screen withhold the whole explanation. A plain excerpt
    // projects to itself and is screened exactly as before.
    let egress = crate::policy::redact_public_replay_body(&span.reader_text());
    let latest_pack_selection =
        match latest_pack_selection(conn, &span.workspace_id, "evidence_span", evidence_id) {
            Ok(selection) => selection,
            Err(message) => {
                return evidence_why_report(
                    options,
                    &span,
                    &session,
                    search_admitted,
                    egress,
                    None,
                    derivation.as_ref(),
                )
                .with_degradation(WhyDegradation {
                    code: "why_pack_selection_unavailable",
                    severity: "low",
                    message,
                    repair: Some("ee doctor --json".to_owned()),
                });
            }
        };
    evidence_why_report(
        options,
        &span,
        &session,
        search_admitted,
        egress,
        latest_pack_selection,
        derivation.as_ref(),
    )
}

fn evidence_why_report(
    options: &WhyOptions<'_>,
    span: &crate::db::StoredEvidenceSpan,
    session: &crate::db::StoredSession,
    search_admitted: bool,
    egress: crate::policy::PublicReplayTextRedactionReport,
    latest_pack_selection: Option<PackSelectionExplanation>,
    derivation: Option<&crate::db::IncidentCardDerivation>,
) -> WhyReport {
    let incident_card = span.is_derived_incident_card();
    // Admission was decided once against the caller's pinned source view.
    // Rendering must not re-screen the same stored excerpt twice more.
    let pack_admitted = search_admitted && span.pack_eligibility == "admitted";
    let redaction_classes =
        serde_json::from_str::<Vec<String>>(&span.redaction_classes_json).unwrap_or_default();
    let selection_score = latest_pack_selection
        .as_ref()
        .map_or(0.0, |selection| selection.relevance);
    let egress_reasons = egress
        .redacted_reasons
        .iter()
        .map(|reason| (*reason).to_owned())
        .collect::<Vec<_>>();
    let mut entity = WhyEntityExplanation {
        kind: "evidence_span".to_owned(),
        id: span.id.clone(),
        revision: Some(span.pack_entity_revision()),
        details: serde_json::json!({
            "workspaceId": &span.workspace_id,
            "session": {
                "id": &session.id,
                "startLine": span.start_line,
                "endLine": span.end_line,
            },
            "producer": {
                "kind": &span.producer_kind,
                "spanKind": &span.span_kind,
                "role": &span.role,
            },
            "screening": {
                "version": span.screening_version,
                "instructionRisk": &span.instruction_risk,
                "securityPolicyEpoch": span.security_policy_epoch,
                "canonicalProvenanceRevision": span.canonical_provenance_revision,
                "excerptHashVerified": true,
            },
            "redaction": {
                "status": &span.secret_redaction_status,
                "classes": redaction_classes,
                "egressRedacted": egress.redacted,
                "egressReasons": egress_reasons,
            },
            "admission": {
                "posture": if pack_admitted { "admitted" } else { "denied" },
                "search": search_admitted,
                "pack": pack_admitted,
            },
        }),
    };
    if incident_card && let Some(details) = entity.details.as_object_mut() {
        details.insert(
            "incidentCard".to_owned(),
            derivation.map_or_else(
                || {
                    serde_json::json!({
                        "derivation": crate::core::incident_card::INCIDENT_CARD_DERIVATION,
                        "sourcesAvailable": false,
                    })
                },
                |derivation| serde_json::json!(derivation),
            ),
        );
    }
    WhyReport::found(
        span.id.clone(),
        StorageExplanation {
            origin: if incident_card {
                "Derived incident card summarizing a failure->fix arc of an imported CASS session"
            } else {
                "Imported CASS evidence span"
            }
            .to_owned(),
            trust_class: "cass_evidence".to_owned(),
            trust_subclass: Some(
                if incident_card {
                    "derived_incident_card"
                } else {
                    "imported_transcript_excerpt"
                }
                .to_owned(),
            ),
            provenance_uri: Some(span.canonical_provenance_uri()),
            workflow_id: None,
            created_at: span.created_at.clone(),
            valid_from: session.started_at.clone(),
            valid_to: session.ended_at.clone(),
            validity_status: "not_applicable".to_owned(),
            validity_window_kind: "session_line_range".to_owned(),
        },
        RetrievalExplanation {
            confidence: 0.0,
            utility: 0.5,
            importance: 0.0,
            tags: vec![
                "typed_entity:evidence_span".to_owned(),
                format!("producer:{}", span.producer_kind),
                "search_admitted".to_owned(),
                "pack_admitted".to_owned(),
            ],
            level: "evidence".to_owned(),
            kind: "evidence_span".to_owned(),
        },
        SelectionExplanation {
            selection_score,
            above_confidence_threshold: latest_pack_selection
                .as_ref()
                .is_some_and(|selection| selection.relevance >= options.confidence_threshold),
            is_active: pack_admitted,
            score_breakdown: "typed evidence has no memory confidence posterior; selectionScore is the latest integrity-verified pack relevance when available"
                .to_owned(),
            latest_pack_selection,
        },
    )
    .with_content(egress.content)
    .with_entity(entity)
    .with_lifecycle(LifecycleExplanation {
        status: "admitted",
        tombstoned_at: None,
        tombstoned_reason: None,
    })
}

/// Explain a target from a caller-owned source snapshot, binding native entities to
/// the explicitly addressed workspace. The legacy entrypoint remains store scoped.
pub fn explain_memory_for_workspace_with_connection(
    options: &WhyOptions<'_>,
    conn: &DbConnection,
    workspace_path: &Path,
) -> WhyReport {
    explain_memory_in_scope(options, conn, Some(workspace_path))
}

pub fn explain_memory_with_connection(options: &WhyOptions<'_>, conn: &DbConnection) -> WhyReport {
    explain_memory_in_scope(options, conn, None)
}

fn explain_memory_in_scope(
    options: &WhyOptions<'_>,
    conn: &DbConnection,
    workspace_path: Option<&Path>,
) -> WhyReport {
    let inferred_workspace = workspace_root_from_database_path(options.database_path);
    let workspace = workspace_path.or(inferred_workspace.as_deref());
    let mut budget = ExplanationWorkBudget::for_workspace(workspace);
    let mut report =
        explain_memory_in_scope_with_budget(options, conn, workspace_path, &mut budget);
    append_explanation_budget_notices(&mut report, &mut budget, options, workspace);
    report
}

/// Share the optional-work clock with CLI-only enrichment such as causal paths.
/// The caller appends notices after its final optional component.
pub fn explain_memory_for_workspace_with_connection_and_budget(
    options: &WhyOptions<'_>,
    conn: &DbConnection,
    workspace_path: &Path,
    budget: &mut ExplanationWorkBudget,
) -> WhyReport {
    explain_memory_in_scope_with_budget(options, conn, Some(workspace_path), budget)
}

/// Combined passive library result for `why` carrying both report and typed outcome.
#[derive(Clone, Debug)]
pub struct WhyWorkspaceOutcome {
    pub report: WhyReport,
    pub outcome: TypedEvidenceOutcome,
}

/// Explain a memory passively with strict missing-store (`WorkspaceStoreMissing`)
/// and migration checks matching CLI `ee why`, returning a typed outcome
/// independent of process exit code.
pub fn explain_memory_outcome(
    options: &WhyOptions<'_>,
    workspace_path: &Path,
) -> Result<WhyWorkspaceOutcome, DomainError> {
    if !options.database_path.exists() {
        return Err(crate::core::storeless_workspace_error(
            options.database_path,
        ));
    }
    let conn = DbConnection::open_file_read_only(options.database_path).map_err(|error| {
        DomainError::Storage {
            message: format!("Failed to open database for why: {error}"),
            repair: Some("ee status --workspace . --json".to_owned()),
        }
    })?;
    if conn
        .needs_migration()
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to inspect migration state before why: {error}"),
            repair: Some("ee migrate status --workspace . --json".to_owned()),
        })?
    {
        return Err(DomainError::MigrationRequired {
            message: "Database migration is required before read-only why.".to_owned(),
            repair: Some("ee migrate run --workspace . --json".to_owned()),
        });
    }
    let mut budget = ExplanationWorkBudget::for_workspace(Some(workspace_path));
    let mut report = explain_memory_for_workspace_with_connection_and_budget(
        options,
        &conn,
        workspace_path,
        &mut budget,
    );
    append_explanation_budget_notices(&mut report, &mut budget, options, Some(workspace_path));
    if let Some(error) = &report.error {
        return Err(DomainError::Storage {
            message: error.clone(),
            repair: Some("ee init --workspace . --repair-plan".to_owned()),
        });
    }
    if !report.found {
        return Err(DomainError::NotFound {
            resource: if options
                .memory_id
                .strip_prefix("result:")
                .unwrap_or(options.memory_id)
                .starts_with("rule_")
            {
                "rule"
            } else {
                "memory"
            }
            .to_owned(),
            id: options.memory_id.to_owned(),
            repair: Some("ee memory list".to_owned()),
        });
    }
    let outcome = report.typed_outcome(None);
    Ok(WhyWorkspaceOutcome { report, outcome })
}

pub fn explanation_replay_command(
    options: &WhyOptions<'_>,
    workspace: Option<&Path>,
) -> ExplanationReplayCommand {
    let mut replay =
        ExplanationReplayCommand::new("why", options.memory_id, workspace, options.database_path);
    replay.option(
        "confidence-threshold",
        &options.confidence_threshold.to_string(),
    );
    replay
}

pub fn append_explanation_budget_notices(
    report: &mut WhyReport,
    budget: &mut ExplanationWorkBudget,
    options: &WhyOptions<'_>,
    workspace: Option<&Path>,
) {
    let repair = explanation_replay_command(options, workspace).finish();
    report.degraded.extend(
        budget
            .take_notices(&repair)
            .into_iter()
            .map(|notice| WhyDegradation {
                code: notice.code,
                severity: "low",
                message: notice.message,
                repair: Some(notice.repair),
            }),
    );
}

fn explain_memory_in_scope_with_budget(
    options: &WhyOptions<'_>,
    conn: &DbConnection,
    workspace_path: Option<&Path>,
    budget: &mut ExplanationWorkBudget,
) -> WhyReport {
    let fallback_workspace;
    let scope_workspace = match workspace_path {
        Some(path) => path,
        None => {
            fallback_workspace = infer_workspace_path_from_why_database(options.database_path);
            &fallback_workspace
        }
    };
    let perf_live_guard = begin_why_perf_live_span(scope_workspace);
    let report = explain_memory_in_scope_with_budget_inner(options, conn, workspace_path, budget);
    finish_why_perf_live_span(perf_live_guard, &report);
    report
}

fn explain_memory_in_scope_with_budget_inner(
    options: &WhyOptions<'_>,
    conn: &DbConnection,
    workspace_path: Option<&Path>,
    budget: &mut ExplanationWorkBudget,
) -> WhyReport {
    let started = Instant::now();
    let target = resolve_why_target(options.memory_id);
    let memory_id = target.document_id;

    if target.result_source == Some(WhyResultDocumentSource::Rule) {
        return explain_rule_with_connection(options, conn, memory_id, workspace_path);
    }

    if target.result_source == Some(WhyResultDocumentSource::Evidence) {
        return explain_evidence_with_connection(options, conn, memory_id, workspace_path);
    }

    if let Some(source) = target.unsupported_result_source() {
        return WhyReport::unsupported_result_target(memory_id.to_string(), source, conn);
    }

    let mut memory = match conn.get_memory(memory_id) {
        Ok(Some(m)) => m,
        Ok(None) => return WhyReport::not_found(memory_id.to_string()),
        Err(e) => {
            return WhyReport::error(
                memory_id.to_string(),
                format!("Failed to query memory: {e}"),
            );
        }
    };

    // A cached projection can outlive its authorization. Exclude it before
    // building either a full or a degraded explanation, including result IDs.
    if !crate::mesh::team::TeamBodyVisibility::default().allows(conn, &memory) {
        return WhyReport::not_found(memory_id.to_owned());
    }

    // Seal authority is required even when damaged or legacy storage contains
    // a populated body. Resolve it once in the caller's source snapshot and
    // withhold bytes before any body-dependent explanation enrichment.
    let seal = match conn.get_effective_memory_seal(&memory.id) {
        Ok(seal) => seal,
        Err(_) => {
            return WhyReport::error(
                memory_id.to_owned(),
                "Could not verify memory seal; content was withheld".to_owned(),
            );
        }
    };
    if seal
        .as_ref()
        .is_some_and(crate::models::MemorySeal::is_sealed)
    {
        memory.content = crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT.to_owned();
    }
    let seal = seal.map(seal_explanation);

    trace_why_math_surfaces(&memory.workspace_id, memory_id, "input", started, &[]);

    let tags = match conn.get_memory_tags(memory_id) {
        Ok(t) => t,
        Err(e) => {
            return WhyReport::error(memory_id.to_string(), format!("Failed to query tags: {e}"));
        }
    };

    // Fetch contradiction feedback events (EE-263)
    let contradiction_fetch = fetch_contradictions(&conn, memory_id);

    // Fetch memory links (EE-LINK-USAGE-001)
    let link_fetch = fetch_links(&conn, memory_id);

    // Fetch memory audit history for the triad `ee why` surface.
    let history_fetch = fetch_history(&conn, memory_id);

    // Fetch rationale traces (EE-RATIONALE-TRACE-001)
    let rationale_trace_fetch = budget
        .run(ExplanationComponent::RationaleTraces, || {
            fetch_rationale_traces(&conn, &memory.workspace_id, memory_id)
        })
        .unwrap_or_else(|| WhyEvidenceFetch::available(Vec::new()));
    // Verification-sensitive findings are required, including missing evidence.
    let verification_required = tags.iter().any(|tag| {
        tag == "verification" || tag == "verification-required" || tag == "bead-closure"
    });
    let verification_fetch = if verification_required {
        fetch_verification_evidence(&conn, "memory", memory_id)
    } else {
        budget
            .run(ExplanationComponent::VerificationEvidence, || {
                fetch_verification_evidence(&conn, "memory", memory_id)
            })
            .unwrap_or_else(|| WhyEvidenceFetch::available(Vec::new()))
    };
    let coordination_fallback_fetch = budget
        .run(ExplanationComponent::CoordinationFallbackEvidence, || {
            fetch_coordination_fallback_evidence(
                options.database_path,
                &memory,
                &tags,
                &verification_fetch.items,
            )
        })
        .unwrap_or_else(|| WhyEvidenceFetch::available(Vec::new()));
    let mut evidence_degradations = Vec::new();
    if let Some(degradation) = contradiction_fetch.degradation {
        evidence_degradations.push(degradation);
    }
    if let Some(degradation) = link_fetch.degradation {
        evidence_degradations.push(degradation);
    }
    if let Some(degradation) = history_fetch.degradation {
        evidence_degradations.push(degradation);
    }
    if let Some(degradation) = rationale_trace_fetch.degradation {
        evidence_degradations.push(degradation);
    }
    if let Some(degradation) = verification_fetch.degradation {
        evidence_degradations.push(degradation);
    }
    if let Some(degradation) = coordination_fallback_fetch.degradation {
        evidence_degradations.push(degradation);
    }
    let attestation_manifest = match budget
        .run(ExplanationComponent::ProvenanceEnrichment, || {
            crate::core::attest::build_memory_attestation(&conn, memory_id)
        })
        .unwrap_or(Ok(None))
    {
        Ok(Some(bundle)) => Some(crate::core::attest::attestation_surface_manifest(&bundle)),
        Ok(None) => None,
        Err(error) => {
            evidence_degradations.push(WhyDegradation {
                code: "why_attestation_unavailable",
                severity: "low",
                message: format!("Memory attestation bundle could not be built: {error}"),
                repair: Some("ee attest memory <memory-id> --workspace . --json".to_owned()),
            });
            None
        }
    };
    if verification_fetch.items.is_empty() && verification_required {
        evidence_degradations.push(WhyDegradation {
            code: "verification_evidence_not_found",
            severity: "low",
            message: "No verification evidence ledger row is linked to this memory; verification-sensitive claims are reported as unverified rather than silently absent."
                .to_owned(),
            // bd-11pjb slice: drop the <verification-evidence.json> /
            // <memory-id> metavariable template so classify_repair_command
            // reports `Actionable`. The agent learns the available flags via
            // `--help`; the actual memory id is still available on the
            // owning WhyReport for any harness that wants to pre-fill the
            // --target-id flag.
            repair: Some("ee verification ingest --help".to_owned()),
        });
    }
    let workspace_path = workspace_path_for_memory(&conn, &memory.workspace_id);
    let freshness = assess_memory_evidence_freshness(&memory, workspace_path.as_deref());
    if let Some(degradation) = why_evidence_freshness_degradation(memory_id, &freshness) {
        evidence_degradations.push(degradation);
    }
    let provenance_health = assess_memory_provenance_health(&memory, workspace_path.as_deref());
    if let Some(degradation) = why_provenance_health_degradation(&provenance_health) {
        evidence_degradations.push(degradation);
    }
    let contradictions = contradiction_fetch.items;
    let links = link_fetch.items;
    let history = history_fetch.items.into_iter().next();
    let lifecycle = lifecycle_for_memory(&memory, history.as_ref());
    let rationale_traces = rationale_trace_fetch.items;
    let verification_evidence = verification_fetch.items;
    let coordination_fallback_evidence = coordination_fallback_fetch.items;

    let validity = memory_validity(&memory.valid_from, &memory.valid_to);
    let graph_retrieval = budget.run(ExplanationComponent::GraphRetrieval, || {
        build_graph_retrieval_explanation(
            &conn,
            &memory.workspace_id,
            memory_id,
            &links,
            &contradictions,
            &validity.status,
        )
    });
    let load_bearing = budget
        .run(ExplanationComponent::BipartiteLoadBearing, || {
            build_load_bearing_why_explanation(&conn, &memory.workspace_id, memory_id)
        })
        .flatten();
    let storage = StorageExplanation {
        origin: determine_origin(&memory.trust_class),
        trust_class: memory.trust_class.clone(),
        trust_subclass: memory.trust_subclass.clone(),
        provenance_uri: memory
            .provenance_uri
            .clone()
            .map(redact_why_search_result_provenance_uri),
        workflow_id: memory.workflow_id.clone(),
        created_at: memory.created_at.clone(),
        valid_from: validity.valid_from,
        valid_to: validity.valid_to,
        validity_status: validity.status,
        validity_window_kind: validity.window_kind,
    };

    let retrieval = RetrievalExplanation {
        confidence: memory.confidence,
        utility: memory.utility,
        importance: memory.importance,
        tags,
        level: memory.level.clone(),
        kind: memory.kind.clone(),
    };

    let is_active = memory.tombstoned_at.is_none();
    let selection_score =
        compute_selection_score(memory.confidence, memory.utility, memory.importance);
    let above_threshold = memory.confidence >= options.confidence_threshold;
    let agent_profile =
        fetch_agent_profile_selection_explanation(&conn, &memory.workspace_id, memory_id);
    let conformal_candidates = why_conformal_candidates(memory_id, selection_score, &links);
    let counterfactual_influence =
        why_counterfactual_influence(memory_id, selection_score, why_influence_candidates(&links));

    let latest_pack_selection =
        match latest_pack_selection(&conn, &memory.workspace_id, "memory", memory_id) {
            Ok(selection) => selection,
            Err(message) => {
                let report = build_report(
                    memory_id,
                    storage,
                    retrieval,
                    ReportSelectionInputs {
                        is_active,
                        selection_score,
                        above_threshold,
                        latest_pack_selection: None,
                        lifecycle,
                        contradictions,
                        links,
                        history,
                        rationale_traces,
                        verification_evidence: Vec::new(),
                        coordination_fallback_evidence,
                        attestation_manifest,
                        graph_retrieval,
                        load_bearing,
                        degraded: evidence_degradations,
                        agent_profile,
                        dedup_link: find_embed_dedup_link(&conn, memory_id),
                        seal,
                    },
                )
                .with_content(memory.content.clone())
                .with_provenance_health(provenance_health.clone())
                .with_optional_team_provenance(
                    crate::core::memory_scope::team_provenance_from_memory(&memory),
                )
                .with_optional_elevation(team_elevation_from_memory(&memory))
                .with_counterfactual_influence(counterfactual_influence);
                trace_why_math_surfaces(
                    &memory.workspace_id,
                    memory_id,
                    "response",
                    started,
                    &["why_pack_selection_unavailable"],
                );
                return report.with_degradation(WhyDegradation {
                    code: "why_pack_selection_unavailable",
                    severity: "low",
                    message,
                    repair: Some("ee doctor --json".to_string()),
                });
            }
        };

    let report = build_report(
        memory_id,
        storage,
        retrieval,
        ReportSelectionInputs {
            is_active,
            selection_score,
            above_threshold,
            latest_pack_selection,
            lifecycle,
            contradictions,
            links,
            history,
            rationale_traces,
            verification_evidence,
            coordination_fallback_evidence,
            attestation_manifest,
            graph_retrieval,
            load_bearing,
            degraded: evidence_degradations,
            agent_profile,
            dedup_link: find_embed_dedup_link(&conn, memory_id),
            seal,
        },
    )
    .with_content(memory.content.clone())
    .with_provenance_health(provenance_health)
    .with_optional_team_provenance(crate::core::memory_scope::team_provenance_from_memory(
        &memory,
    ))
    .with_optional_elevation(team_elevation_from_memory(&memory));
    let report = report.with_confidence_intervals(why_conformal_confidence_intervals(
        workspace_path.as_deref(),
        memory_id,
        selection_score,
        conformal_candidates,
    ));
    let report = report.with_counterfactual_influence(counterfactual_influence);

    // N7.1 (bd-17c65.14.7.2 / ADR 0032): attach the Bayesian
    // (alpha, beta) posterior summary so an agent reading `ee why`
    // can see the credible interval and effective sample size rather
    // than just the legacy scalar `confidence` field. Failures here
    // are best-effort: a missing posterior (e.g. pre-V041 schema, or
    // a transient query error) leaves the field None rather than
    // failing the entire `ee why` response. The runtime
    // `update_memory_bayes_posterior` path is the source of truth;
    // `ee why` is a read-only consumer.
    let report = match budget
        .run(ExplanationComponent::BayesPosterior, || {
            conn.get_memory_bayes_posterior(memory_id)
        })
        .unwrap_or(Ok(None))
    {
        Ok(Some((alpha, beta))) => {
            let summary = crate::core::bayes::BetaPosterior::new(alpha, beta)
                .map(|posterior| BayesPosteriorSummary::from_posterior(&posterior));
            report.with_bayes_posterior(summary)
        }
        Ok(None) | Err(_) => report,
    };
    let report = if revision_dominance_feature_enabled(options.database_path) {
        match budget
            .run(ExplanationComponent::RevisionLineage, || {
                revision_lineage_for_why(&conn, &memory.workspace_id, memory_id)
            })
            .flatten()
        {
            Some(revision_lineage) => report.with_revision_lineage(revision_lineage),
            None => report,
        }
    } else {
        report.with_revision_lineage(revision_lineage_feature_disabled(memory_id))
    };

    trace_why_math_surfaces(&memory.workspace_id, memory_id, "response", started, &[]);

    report
}

fn revision_dominance_feature_enabled(database_path: &Path) -> bool {
    let Some(workspace_root) = workspace_root_from_database_path(database_path) else {
        return false;
    };
    let options = crate::core::config_surface::ConfigSurfaceOptions {
        workspace_root,
        config_path: None,
    };
    crate::core::config_surface::get_config(&options, GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY)
        .map(|report| report.value == "true")
        .unwrap_or(false)
}

fn workspace_root_from_database_path(database_path: &Path) -> Option<PathBuf> {
    if database_path.file_name()?.to_str()? != "ee.db" {
        return None;
    }
    let ee_dir = database_path.parent()?;
    if ee_dir.file_name()?.to_str()? != ".ee" {
        return None;
    }
    ee_dir.parent().map(Path::to_path_buf)
}

fn revision_lineage_feature_disabled(memory_id: &str) -> serde_json::Value {
    let degraded = aggregate_why_revision_lineage_degraded([DegradationAggregationInput::new(
        "why_revision_lineage",
        "graph_feature_disabled",
        "medium",
        format!(
            "Revision dominance is disabled by {GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY}."
        ),
        format!("ee config set {GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY} true"),
    )]);

    serde_json::json!({
        "sourceSchema": crate::graph::dominance::MEMORY_IMPACT_ANALYSIS_SCHEMA_V1,
        "memoryId": memory_id,
        "snapshotVersion": 0,
        "rootMemoryId": serde_json::Value::Null,
        "immediateDominator": serde_json::Value::Null,
        "dominanceFrontier": [],
        "ancestorsAtDepth": {},
        "validationStatus": "disabled",
        "degraded": degraded,
    })
}

fn aggregate_why_revision_lineage_degraded<I>(entries: I) -> Vec<serde_json::Value>
where
    I: IntoIterator<Item = DegradationAggregationInput>,
{
    aggregate_degraded_entries(entries)
        .into_iter()
        .map(|entry| {
            serde_json::json!({
                "code": entry.code,
                "severity": entry.severity,
                "message": entry.message,
                "repair": entry.repair,
                "sources": entry.sources,
            })
        })
        .collect()
}

fn aggregate_why_dominance_degraded(
    degraded: &[crate::graph::dominance::DominanceDegradation],
) -> Vec<serde_json::Value> {
    aggregate_why_revision_lineage_degraded(degraded.iter().map(|entry| {
        DegradationAggregationInput::new(
            "graph_dominance",
            entry.code.clone(),
            entry.severity.clone(),
            entry.message.clone(),
            entry
                .repair
                .clone()
                .unwrap_or_else(|| "Refresh graph dominance diagnostics.".to_owned()),
        )
    }))
}

fn revision_lineage_for_why(
    conn: &DbConnection,
    workspace_id: &str,
    memory_id: &str,
) -> Option<serde_json::Value> {
    let graph = crate::graph::build_revision_dag_from_logical_ids(conn, workspace_id).ok()?;
    let snapshot_version = conn
        .get_latest_graph_snapshot(workspace_id, crate::db::GraphSnapshotType::RevisionDag)
        .ok()
        .flatten()
        .map_or(0, |snapshot| u64::from(snapshot.snapshot_version));
    let impact = crate::graph::dominance::compute_memory_impact_analysis(
        &graph,
        memory_id,
        snapshot_version,
    )
    .ok()?;
    let ancestors_at_depth = revision_ancestors_at_depth(&graph, memory_id);
    let has_revision_context = ancestors_at_depth
        .values()
        .map(BTreeSet::len)
        .sum::<usize>()
        > 1
        || !graph.successors(memory_id).unwrap_or_default().is_empty();
    let root_memory_id = ancestors_at_depth
        .iter()
        .next_back()
        .and_then(|(_, ids)| ids.iter().next().cloned())
        .unwrap_or_else(|| memory_id.to_owned());
    let (immediate_dominator, dominance_frontier) = if has_revision_context {
        let idoms = crate::graph::dominance::compute_immediate_dominators(&graph, &root_memory_id)
            .ok()
            .unwrap_or_default();
        let frontiers =
            crate::graph::dominance::compute_dominance_frontiers(&graph, &root_memory_id)
                .ok()
                .unwrap_or_default();
        (
            idoms
                .get(memory_id)
                .filter(|dominator| dominator.as_str() != memory_id)
                .cloned(),
            frontiers.get(memory_id).cloned().unwrap_or_default(),
        )
    } else {
        (
            impact.impact_analysis.immediate_dominator.clone(),
            impact.impact_analysis.dominance_frontier.clone(),
        )
    };
    let mut ancestors = serde_json::Map::new();
    for (depth, ids) in ancestors_at_depth {
        ancestors.insert(
            depth.to_string(),
            serde_json::Value::Array(ids.into_iter().map(serde_json::Value::String).collect()),
        );
    }
    let degraded = aggregate_why_dominance_degraded(&impact.degraded);

    Some(serde_json::json!({
        "sourceSchema": impact.schema,
        "memoryId": memory_id,
        "snapshotVersion": snapshot_version,
        "rootMemoryId": root_memory_id,
        "immediateDominator": immediate_dominator,
        "dominanceFrontier": dominance_frontier,
        "ancestorsAtDepth": ancestors,
        "validationStatus": impact.impact_analysis.validation_status,
        "degraded": degraded,
    }))
}

fn build_load_bearing_why_explanation(
    conn: &DbConnection,
    workspace_id: &str,
    memory_id: &str,
) -> Option<LoadBearingWhyExplanation> {
    let graph =
        crate::graph::build_rule_provenance_bipartite_from_tables(conn, workspace_id).ok()?;
    if graph.node_count() == 0 {
        return None;
    }
    let hits = crate::graph::bipartite_provenance::compute_bipartite_hits(&graph).ok()?;
    let snapshot_version = conn
        .get_latest_graph_snapshot(workspace_id, crate::db::GraphSnapshotType::RuleProvenance)
        .ok()
        .flatten()
        .map_or(0, |snapshot| u64::from(snapshot.snapshot_version));
    let items = crate::graph::bipartite_provenance::load_bearing_memory_items(
        &graph,
        &hits,
        snapshot_version,
    );
    let citing_rules = load_bearing_citing_rules(conn, workspace_id, memory_id).ok()?;
    let ranked = items.iter().find(|item| item.memory_id == memory_id);
    let evidence = LoadBearingEvidence {
        schema: crate::graph::hits::HITS_REPORT_SCHEMA_V1,
        algorithm: "bipartite_hits",
        projection: "rule_provenance_bipartite",
        snapshot_version,
    };

    Some(match ranked {
        Some(item) => LoadBearingWhyExplanation {
            is_load_bearing: true,
            load_bearing_score: Some(item.load_bearing_score),
            authority_rank: Some(item.rank),
            citing_rule_count: item.citing_rule_count,
            citing_rules,
            interpretation: "load_bearing",
            evidence,
            rationale:
                "This memory is cited by procedural rules in the rule-provenance bipartite projection."
                    .to_owned(),
        },
        None => {
            let citing_rule_count = citing_rules.len();
            LoadBearingWhyExplanation {
                is_load_bearing: false,
                load_bearing_score: None,
                authority_rank: None,
                citing_rule_count,
                citing_rules,
                interpretation: "not_load_bearing",
                evidence,
                rationale:
                    "This memory is not ranked as load-bearing in the current rule-provenance bipartite projection."
                        .to_owned(),
            }
        }
    })
}

fn load_bearing_citing_rules(
    conn: &DbConnection,
    workspace_id: &str,
    memory_id: &str,
) -> Result<Vec<LoadBearingRuleReference>, String> {
    let rows = conn
        .query(
            "SELECT rsm.rule_id \
             FROM rule_source_memories rsm \
             JOIN procedural_rules rules ON rules.id = rsm.rule_id \
             WHERE rsm.memory_id = ?1 \
               AND rules.workspace_id = ?2 \
               AND rules.tombstoned_at IS NULL \
             ORDER BY rsm.rule_id ASC",
            &[
                Value::Text(memory_id.to_owned()),
                Value::Text(workspace_id.to_owned()),
            ],
        )
        .map_err(|error| format!("Failed to query load-bearing citing rules: {error}"))?;
    rows.iter()
        .map(|row| {
            Ok(LoadBearingRuleReference {
                rule_id: required_text(row, 0, "rule_source_memories.rule_id")?,
                relation: "cites",
            })
        })
        .collect()
}

fn revision_ancestors_at_depth(
    graph: &crate::graph::DiGraph,
    memory_id: &str,
) -> BTreeMap<usize, BTreeSet<String>> {
    let mut by_depth: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut frontier = BTreeSet::from([memory_id.to_owned()]);
    let mut depth = 0usize;

    while !frontier.is_empty() {
        let mut next = BTreeSet::new();
        for id in frontier {
            if !seen.insert(id.clone()) {
                continue;
            }
            by_depth.entry(depth).or_default().insert(id.clone());
            for predecessor in graph.predecessors(&id).unwrap_or_default() {
                if !seen.contains(predecessor) {
                    next.insert(predecessor.to_owned());
                }
            }
        }
        frontier = next;
        depth = depth.saturating_add(1);
    }

    by_depth
}

fn workspace_path_for_memory(conn: &DbConnection, workspace_id: &str) -> Option<PathBuf> {
    conn.get_workspace(workspace_id)
        .ok()
        .flatten()
        .map(|workspace| PathBuf::from(workspace.path))
}

fn why_evidence_freshness_degradation(
    memory_id: &str,
    freshness: &EvidenceFreshness,
) -> Option<WhyDegradation> {
    let code = match freshness.status {
        EvidenceFreshnessStatus::MissingSource => "why_evidence_freshness_missing_source",
        EvidenceFreshnessStatus::ChangedSource => "why_evidence_freshness_changed_source",
        EvidenceFreshnessStatus::UnreachableSource => "why_evidence_freshness_unreachable_source",
        EvidenceFreshnessStatus::UnsupportedSource => "why_evidence_freshness_unsupported_source",
        EvidenceFreshnessStatus::Fresh | EvidenceFreshnessStatus::Unknown => return None,
    };
    let detail = redact_pack_provenance_text(&freshness.detail);
    let repair = freshness.repair.as_deref().map(redact_pack_provenance_text);
    Some(WhyDegradation {
        code,
        severity: "low",
        message: format!(
            "Memory {memory_id} evidence freshness is {}: {}",
            freshness.status.as_str(),
            detail
        ),
        repair,
    })
}

fn why_provenance_health_degradation(
    provenance_health: &MemoryProvenanceHealth,
) -> Option<WhyDegradation> {
    let code = match provenance_health.health {
        ProvenancePointerStatus::Present => return None,
        ProvenancePointerStatus::Moved => "why_provenance_freshness_moved",
        ProvenancePointerStatus::Missing => "why_provenance_freshness_missing",
        ProvenancePointerStatus::Unverifiable => "why_provenance_freshness_unverifiable",
    };
    let detail = provenance_health
        .pointers
        .iter()
        .filter(|pointer| pointer.status.is_issue())
        .map(|pointer| redact_pack_provenance_text(&pointer.detail))
        .collect::<Vec<_>>()
        .join("; ");
    Some(WhyDegradation {
        code,
        severity: "low",
        message: format!(
            "Memory {} provenance health is {}: {}",
            provenance_health.memory_id,
            provenance_health.health.as_str(),
            detail
        ),
        repair: Some(
            "Run `ee diag provenance --json` and revise or re-remember affected memories."
                .to_string(),
        ),
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WhyResultDocumentSource {
    Memory,
    Rule,
    Evidence,
    Session,
    Artifact,
    CurationCandidate,
    Unknown,
}

impl WhyResultDocumentSource {
    fn from_document_id(document_id: &str) -> Self {
        if document_id.starts_with("mem_") {
            Self::Memory
        } else if document_id.starts_with("rule_") {
            Self::Rule
        } else if document_id.starts_with("ev_") {
            Self::Evidence
        } else if document_id.starts_with("sess_") {
            Self::Session
        } else if document_id.starts_with("art_") {
            Self::Artifact
        } else if document_id.starts_with("curate_") {
            Self::CurationCandidate
        } else {
            Self::Unknown
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Rule => "rule",
            Self::Evidence => "evidence_span",
            Self::Session => "session",
            Self::Artifact => "artifact",
            Self::CurationCandidate => "curation_candidate",
            Self::Unknown => "unknown",
        }
    }

    const fn human_label(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Rule => "procedural rule",
            Self::Evidence => "CASS evidence span",
            Self::Session => "CASS session",
            Self::Artifact => "artifact",
            Self::CurationCandidate => "curation candidate",
            Self::Unknown => "non-memory search",
        }
    }

    // bd-38fob (slice of bd-11pjb): repair strings emitted from
    // `why_result_target_unsupported_source` are surfaced to agents that have
    // no way to substitute the underlying memory/artifact/candidate id without
    // an extra lookup. Drop the `<...>` metavariable templates in favor of
    // each command's `--help` form so `classify_repair_command` reports
    // `RepairCommandKind::Actionable` and an agent can run the hint verbatim
    // to discover required arguments. Every command named here must exist:
    // `ee import sessions` and `ee artifact show` never did.
    const fn repair(self) -> &'static str {
        match self {
            Self::Memory => "ee why --help",
            Self::Rule => "ee why --help",
            Self::Evidence => "ee why --help",
            Self::Session => "ee review session --help",
            Self::Artifact => "ee artifact inspect --help",
            Self::CurationCandidate => "ee curate show --help",
            Self::Unknown => "ee search --help",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WhyTarget<'a> {
    document_id: &'a str,
    result_source: Option<WhyResultDocumentSource>,
}

impl WhyTarget<'_> {
    const fn unsupported_result_source(self) -> Option<WhyResultDocumentSource> {
        match self.result_source {
            Some(
                WhyResultDocumentSource::Memory
                | WhyResultDocumentSource::Rule
                | WhyResultDocumentSource::Evidence,
            )
            | None => None,
            Some(source) => Some(source),
        }
    }
}

fn resolve_why_target(target_id: &str) -> WhyTarget<'_> {
    let resolved = target_id
        .strip_prefix("result:")
        .filter(|doc_id| !doc_id.trim().is_empty())
        .map_or(
            WhyTarget {
                document_id: target_id,
                result_source: None,
            },
            |document_id| WhyTarget {
                document_id,
                result_source: Some(WhyResultDocumentSource::from_document_id(document_id)),
            },
        );
    let source = WhyResultDocumentSource::from_document_id(resolved.document_id);
    if resolved.result_source.is_none()
        && matches!(
            source,
            WhyResultDocumentSource::Rule | WhyResultDocumentSource::Evidence
        )
    {
        WhyTarget {
            document_id: resolved.document_id,
            result_source: Some(source),
        }
    } else {
        resolved
    }
}

#[cfg(test)]
fn resolve_why_memory_id(target_id: &str) -> &str {
    resolve_why_target(target_id).document_id
}

fn unsupported_result_target_storage(
    document_id: &str,
    source: WhyResultDocumentSource,
    conn: &DbConnection,
) -> StorageExplanation {
    match source {
        WhyResultDocumentSource::Session => conn
            .get_session(document_id)
            .ok()
            .flatten()
            .filter(|session| {
                !conn
                    .is_stored_session_excluded(&session.workspace_id, session)
                    .unwrap_or(true)
            })
            .map_or_else(
                || generic_unsupported_storage(document_id, source),
                |session| StorageExplanation {
                    origin: "Imported CASS session search document".to_owned(),
                    trust_class: "cass_evidence".to_owned(),
                    trust_subclass: Some("search_result_session".to_owned()),
                    provenance_uri: Some(format!("cass-session://{}", session.id)),
                    workflow_id: None,
                    created_at: session.imported_at,
                    valid_from: session.started_at,
                    valid_to: session.ended_at,
                    validity_status: "not_applicable".to_owned(),
                    validity_window_kind: "search_document".to_owned(),
                },
            ),
        WhyResultDocumentSource::Artifact => {
            conn.get_artifact(document_id).ok().flatten().map_or_else(
                || generic_unsupported_storage(document_id, source),
                |artifact| StorageExplanation {
                    origin: "Registered artifact search document".to_owned(),
                    trust_class: "artifact_metadata".to_owned(),
                    trust_subclass: Some(artifact.artifact_type),
                    provenance_uri: artifact
                        .provenance_uri
                        .or(artifact.original_path)
                        .or(artifact.external_ref)
                        .map(redact_why_search_result_provenance_uri),
                    workflow_id: None,
                    created_at: artifact.created_at,
                    valid_from: None,
                    valid_to: None,
                    validity_status: "not_applicable".to_owned(),
                    validity_window_kind: "search_document".to_owned(),
                },
            )
        }
        WhyResultDocumentSource::Evidence => generic_unsupported_storage(document_id, source),
        WhyResultDocumentSource::CurationCandidate | WhyResultDocumentSource::Unknown => {
            generic_unsupported_storage(document_id, source)
        }
        WhyResultDocumentSource::Memory | WhyResultDocumentSource::Rule => {
            generic_unsupported_storage(document_id, source)
        }
    }
}

fn redact_why_search_result_provenance_uri(value: String) -> String {
    let path_redacted = redact_why_absolute_path_like_segments(&value);
    let secret_redacted = crate::policy::redact_secret_like_content(&path_redacted).content;
    redact_why_absolute_path_like_segments(&secret_redacted)
}

fn redact_why_absolute_path_like_segments(input: &str) -> String {
    crate::search::redact_search_projection_absolute_path_like_segments(input)
}

fn generic_unsupported_storage(
    document_id: &str,
    source: WhyResultDocumentSource,
) -> StorageExplanation {
    StorageExplanation {
        origin: format!(
            "{} search result target `{document_id}` is not stored as a memory",
            source.human_label()
        ),
        trust_class: "search_document".to_owned(),
        trust_subclass: Some(format!("unsupported_{}", source.as_str())),
        provenance_uri: Some(format!("ee://search-result/{document_id}")),
        workflow_id: None,
        created_at: "unknown".to_owned(),
        valid_from: None,
        valid_to: None,
        validity_status: "not_applicable".to_owned(),
        validity_window_kind: "search_document".to_owned(),
    }
}

fn unsupported_result_target_retrieval(source: WhyResultDocumentSource) -> RetrievalExplanation {
    RetrievalExplanation {
        confidence: 0.0,
        utility: 0.0,
        importance: 0.0,
        tags: vec![
            "result_target".to_owned(),
            format!("source:{}", source.as_str()),
            "unsupported_for_why".to_owned(),
        ],
        level: "search_document".to_owned(),
        kind: source.as_str().to_owned(),
    }
}

struct ReportSelectionInputs {
    is_active: bool,
    selection_score: f32,
    above_threshold: bool,
    latest_pack_selection: Option<PackSelectionExplanation>,
    lifecycle: LifecycleExplanation,
    contradictions: Vec<ContradictionMetadata>,
    links: Vec<MemoryLinkSummary>,
    history: Option<MemoryHistorySummary>,
    rationale_traces: Vec<RationaleTraceSummary>,
    verification_evidence: Vec<VerificationEvidenceRecord>,
    coordination_fallback_evidence: Vec<CoordinationFallbackEvidenceSummary>,
    attestation_manifest: Option<JsonValue>,
    graph_retrieval: Option<GraphRetrievalExplanation>,
    load_bearing: Option<LoadBearingWhyExplanation>,
    degraded: Vec<WhyDegradation>,
    agent_profile: Option<AgentProfileSelectionExplanation>,
    dedup_link: Option<DedupLinkEvidence>,
    seal: Option<JsonValue>,
}

fn why_conformal_candidates(
    memory_id: &str,
    selection_score: f32,
    links: &[MemoryLinkSummary],
) -> Vec<WhyConformalCandidate> {
    let mut candidates = Vec::with_capacity(links.len().saturating_add(1));
    candidates.push(WhyConformalCandidate {
        memory_id: memory_id.to_owned(),
        score: selection_score,
        source: "target".to_owned(),
    });
    candidates.extend(links.iter().map(|link| WhyConformalCandidate {
        memory_id: link.linked_memory_id.clone(),
        score: link.confidence,
        source: format!("link:{}", link.relation),
    }));
    candidates
}

fn why_influence_candidates(links: &[MemoryLinkSummary]) -> Vec<WhyInfluenceCandidate> {
    links
        .iter()
        .map(|link| WhyInfluenceCandidate {
            memory_id: link.linked_memory_id.clone(),
            relation: link.relation.clone(),
            score: link_influence_score(link),
            direction: relation_influence_direction(&link.relation),
        })
        .collect()
}

fn link_influence_score(link: &MemoryLinkSummary) -> f32 {
    let confidence = finite_unit_score(link.confidence);
    let weight = finite_unit_score(link.weight.abs());
    confidence * weight
}

fn relation_influence_direction(relation: &str) -> WhyInfluenceDirection {
    match relation.trim().to_ascii_lowercase().as_str() {
        "contradicts" | "contradiction" | "contradicted_by" | "invalidates" | "refutes"
        | "conflicts_with" | "supersedes" | "superseded_by" => WhyInfluenceDirection::Negative,
        _ => WhyInfluenceDirection::Positive,
    }
}

fn finite_unit_score(score: f32) -> f32 {
    if score.is_finite() {
        score.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn build_report(
    memory_id: &str,
    storage: StorageExplanation,
    retrieval: RetrievalExplanation,
    selection_inputs: ReportSelectionInputs,
) -> WhyReport {
    let selection = SelectionExplanation {
        selection_score: selection_inputs.selection_score,
        above_confidence_threshold: selection_inputs.above_threshold,
        is_active: selection_inputs.is_active,
        score_breakdown: format!(
            "selection_score = 0.5 * confidence({:.2}) + 0.3 * utility({:.2}) + 0.2 * importance({:.2}) = {:.2}",
            retrieval.confidence,
            retrieval.utility,
            retrieval.importance,
            selection_inputs.selection_score
        ),
        latest_pack_selection: selection_inputs.latest_pack_selection,
    };

    let report = WhyReport::found(memory_id.to_string(), storage, retrieval, selection)
        .with_agent_profile(selection_inputs.agent_profile)
        .with_lifecycle(selection_inputs.lifecycle)
        .with_contradictions(selection_inputs.contradictions)
        .with_links(selection_inputs.links)
        .with_optional_history(selection_inputs.history)
        .with_optional_load_bearing(selection_inputs.load_bearing)
        .with_rationale_traces(selection_inputs.rationale_traces)
        .with_verification_evidence(selection_inputs.verification_evidence)
        .with_coordination_fallback_evidence(selection_inputs.coordination_fallback_evidence)
        .with_attestation_manifest(selection_inputs.attestation_manifest)
        .with_degradations(selection_inputs.degraded)
        .with_optional_dedup_link(selection_inputs.dedup_link)
        .with_optional_seal(selection_inputs.seal);
    match selection_inputs.graph_retrieval {
        Some(graph) => report.with_graph_retrieval(graph),
        None => report,
    }
}

/// Project the already-verified seal authority without another storage read.
fn seal_explanation(seal: crate::models::MemorySeal) -> JsonValue {
    serde_json::json!({
        "schema": crate::models::MEMORY_SEAL_SCHEMA_V1,
        "contentCommitment": seal.content_commitment,
        "sealedAt": seal.sealed_at,
        "revealedAt": seal.revealed_at,
        "revealVerified": seal.reveal_verified,
        "sealed": seal.is_sealed(),
    })
}

fn lifecycle_for_memory(
    memory: &crate::db::StoredMemory,
    history: Option<&MemoryHistorySummary>,
) -> LifecycleExplanation {
    let tombstoned_at = memory.tombstoned_at.clone();
    let tombstoned_reason = tombstoned_at
        .as_ref()
        .and_then(|_| tombstone_reason_from_history(history));
    LifecycleExplanation {
        status: if tombstoned_at.is_some() {
            "tombstoned"
        } else {
            "active"
        },
        tombstoned_at,
        tombstoned_reason,
    }
}

fn tombstone_reason_from_history(history: Option<&MemoryHistorySummary>) -> Option<String> {
    history?
        .entries
        .iter()
        .find(|entry| entry.action == crate::db::audit_actions::MEMORY_TOMBSTONE)
        .and_then(|entry| entry.details.as_deref())
        .and_then(|details| {
            serde_json::from_str::<serde_json::Value>(details)
                .ok()
                .and_then(|value| {
                    value
                        .get("reason")
                        .and_then(serde_json::Value::as_str)
                        .map(str::trim)
                        .filter(|reason| !reason.is_empty())
                        .map(str::to_owned)
                })
        })
}

fn build_graph_retrieval_explanation(
    conn: &DbConnection,
    workspace_id: &str,
    memory_id: &str,
    links: &[MemoryLinkSummary],
    contradictions: &[ContradictionMetadata],
    validity_status: &str,
) -> GraphRetrievalExplanation {
    let options = crate::graph::GraphFeatureEnrichmentOptions {
        max_features: usize::MAX,
        min_combined_score: 0.0,
        ..crate::graph::GraphFeatureEnrichmentOptions::default()
    };

    let snapshot = match conn
        .get_latest_graph_snapshot(workspace_id, crate::db::GraphSnapshotType::MemoryLinks)
    {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return graph_retrieval_unavailable(
                workspace_id,
                "graph_snapshot_query_failed",
                "medium",
                format!("Failed to query graph snapshot: {error}"),
                "ee graph centrality-refresh",
                links,
                contradictions,
            );
        }
    };

    let report = crate::graph::enrich_graph_features_from_graph_snapshot(
        snapshot.as_ref(),
        workspace_id,
        crate::db::GraphSnapshotType::MemoryLinks,
        &options,
    );

    let feature = report
        .features
        .iter()
        .find(|feature| feature.memory_id == memory_id);
    let pagerank = feature.map_or_else(default_graph_metric, |feature| GraphMetricExplanation {
        raw: round_graph_score(feature.pagerank),
        normalized: round_graph_score(feature.pagerank_normalized),
        rank: feature.pagerank_rank,
        weight: 0.6,
        contribution: round_graph_score(feature.pagerank_normalized * 0.6),
        formula: "pagerank_contribution = pagerank.normalized * 0.6".to_owned(),
    });
    let betweenness = feature.map_or_else(default_graph_metric, |feature| GraphMetricExplanation {
        raw: round_graph_score(feature.betweenness),
        normalized: round_graph_score(feature.betweenness_normalized),
        rank: feature.betweenness_rank,
        weight: 0.4,
        contribution: round_graph_score(feature.betweenness_normalized * 0.4),
        formula: "betweenness_contribution = betweenness.normalized * 0.4".to_owned(),
    });
    let mut degraded = graph_degradations_from_report(&report);
    let hits = match snapshot
        .as_ref()
        .map(|snapshot| graph_hits_explanation_from_snapshot(snapshot, memory_id))
    {
        Some(Ok(hits)) => hits,
        Some(Err(degradation)) => {
            degraded.push(degradation);
            None
        }
        None => None,
    };
    let status = if feature.is_some() {
        "available".to_owned()
    } else if report.status == crate::graph::GraphFeatureEnrichmentStatus::Enriched {
        degraded.push(WhyDegradation {
            code: "graph_memory_not_in_snapshot",
            severity: "low",
            message: "Graph snapshot exists, but this memory has no graph score.".to_owned(),
            repair: Some("ee graph centrality-refresh".to_owned()),
        });
        "memory_not_in_graph_snapshot".to_owned()
    } else {
        report.status.as_str().to_owned()
    };
    degraded.push(WhyDegradation {
        code: "graph_query_relative_features_unavailable",
        severity: "low",
        message: "Community and query-seed graph features are present as stable fields but unavailable without community detection and query-seed expansion."
            .to_owned(),
        repair: Some("ee graph communities && ee search --explain".to_owned()),
    });

    let evidence_support_count = evidence_support_count(links);
    let contradiction_count = contradiction_count(links, contradictions);
    let orphan_penalty = orphan_penalty(links);
    let stale_bridge_penalty = stale_bridge_penalty(validity_status, betweenness.normalized);

    GraphRetrievalExplanation {
        status,
        source: graph_retrieval_source_from_report(&report),
        centrality_score: round_graph_score(feature.map_or(0.0, |feature| feature.combined_score)),
        authority_score: hits
            .as_ref()
            .map_or(pagerank.normalized, |hits| hits.authority.normalized),
        hub_score: hits
            .as_ref()
            .map_or(pagerank.normalized, |hits| hits.hub.normalized),
        hits,
        community_id: None,
        distance_to_query_seed: None,
        same_cluster_as_top_result: None,
        evidence_support_count,
        contradiction_count,
        orphan_penalty,
        stale_bridge_penalty,
        pagerank,
        betweenness,
        labels: feature.map_or_else(Vec::new, |feature| feature.labels.clone()),
        reasons: feature.map_or_else(Vec::new, |feature| feature.reasons.clone()),
        centrality_formula: "centrality_score = 0.6 * pagerank.normalized + 0.4 * betweenness.normalized"
            .to_owned(),
        orphan_penalty_formula: "orphan_penalty = 1.0 when no incident memory_links exist, else 0.0"
            .to_owned(),
        stale_bridge_penalty_formula:
            "stale_bridge_penalty = betweenness.normalized when validity_status is expired, else 0.0"
                .to_owned(),
        degraded,
    }
}

fn graph_retrieval_unavailable(
    workspace_id: &str,
    code: &'static str,
    severity: &'static str,
    message: String,
    repair: &'static str,
    links: &[MemoryLinkSummary],
    contradictions: &[ContradictionMetadata],
) -> GraphRetrievalExplanation {
    let pagerank = default_graph_metric();
    let betweenness = default_graph_metric();
    GraphRetrievalExplanation {
        status: code.to_owned(),
        source: GraphRetrievalSourceExplanation {
            kind: "graph_snapshot".to_owned(),
            workspace_id: Some(workspace_id.to_owned()),
            graph_type: Some(crate::db::GraphSnapshotType::MemoryLinks.as_str().to_owned()),
            snapshot: None,
        },
        centrality_score: 0.0,
        authority_score: 0.0,
        hub_score: 0.0,
        hits: None,
        community_id: None,
        distance_to_query_seed: None,
        same_cluster_as_top_result: None,
        evidence_support_count: evidence_support_count(links),
        contradiction_count: contradiction_count(links, contradictions),
        orphan_penalty: orphan_penalty(links),
        stale_bridge_penalty: 0.0,
        pagerank,
        betweenness,
        labels: Vec::new(),
        reasons: Vec::new(),
        centrality_formula: "centrality_score = 0.6 * pagerank.normalized + 0.4 * betweenness.normalized"
            .to_owned(),
        orphan_penalty_formula: "orphan_penalty = 1.0 when no incident memory_links exist, else 0.0"
            .to_owned(),
        stale_bridge_penalty_formula:
            "stale_bridge_penalty = betweenness.normalized when validity_status is expired, else 0.0"
                .to_owned(),
        degraded: vec![WhyDegradation {
            code,
            severity,
            message,
            repair: Some(repair.to_owned()),
        }],
    }
}

fn graph_hits_explanation_from_snapshot(
    snapshot: &crate::db::StoredGraphSnapshot,
    memory_id: &str,
) -> Result<Option<GraphHitsExplanation>, WhyDegradation> {
    let centrality = crate::graph::graph_snapshot_centrality_report(snapshot).map_err(|error| {
        WhyDegradation {
            code: "graph_hits_scores_unavailable",
            severity: "medium",
            message: format!("Failed to read HITS scores from graph snapshot: {error}"),
            repair: Some("ee graph centrality-refresh".to_owned()),
        }
    })?;
    let Some(score) = centrality
        .scores
        .iter()
        .find(|score| score.memory_id == memory_id)
    else {
        return Ok(None);
    };

    let hub_max = max_finite_graph_score(centrality.scores.iter().map(|score| score.hub));
    let authority_max =
        max_finite_graph_score(centrality.scores.iter().map(|score| score.authority));
    let hub_ranks = graph_score_rank_map(&centrality.scores, |score| score.hub);
    let authority_ranks = graph_score_rank_map(&centrality.scores, |score| score.authority);
    let node_count = centrality.scores.len();
    let authority = graph_hits_score(
        score.authority,
        authority_max,
        authority_ranks.get(memory_id).copied(),
        node_count,
    );
    let hub = graph_hits_score(
        score.hub,
        hub_max,
        hub_ranks.get(memory_id).copied(),
        node_count,
    );
    let role_label = graph_hits_role_label(authority.normalized, hub.normalized);
    let role_rationale = format!(
        "HITS role `{role_label}` from authority {:.4} (rank {}) and hub {:.4} (rank {}).",
        authority.normalized,
        authority
            .rank
            .map_or_else(|| "none".to_owned(), |rank| rank.to_string()),
        hub.normalized,
        hub.rank
            .map_or_else(|| "none".to_owned(), |rank| rank.to_string())
    );

    Ok(Some(GraphHitsExplanation {
        schema: crate::graph::hits::HITS_REPORT_SCHEMA_V1,
        authority,
        hub,
        role_label,
        role_rationale,
    }))
}

fn graph_hits_score(
    raw: f64,
    max_score: f64,
    rank: Option<usize>,
    node_count: usize,
) -> GraphHitsScoreExplanation {
    GraphHitsScoreExplanation {
        raw: round_graph_score(raw),
        normalized: normalize_why_graph_score(raw, max_score),
        rank,
        percentile: graph_rank_percentile(rank, node_count),
    }
}

fn graph_hits_role_label(authority: f64, hub: f64) -> &'static str {
    const STRONG_THRESHOLD: f64 = 0.5;
    const BALANCE_EPSILON: f64 = 0.05;
    if authority < STRONG_THRESHOLD && hub < STRONG_THRESHOLD {
        "weak"
    } else if (authority - hub).abs() <= BALANCE_EPSILON {
        "balanced"
    } else if authority > hub {
        "authority"
    } else {
        "hub"
    }
}

fn graph_rank_percentile(rank: Option<usize>, node_count: usize) -> Option<f64> {
    rank.map(|rank| {
        if node_count <= 1 {
            1.0
        } else {
            let bounded_rank = rank.clamp(1, node_count);
            1.0 - ((bounded_rank - 1) as f64 / (node_count - 1) as f64)
        }
    })
    .map(round_graph_score)
}

fn graph_score_rank_map(
    scores: &[crate::graph::MemoryCentralityScore],
    score_fn: fn(&crate::graph::MemoryCentralityScore) -> f64,
) -> BTreeMap<String, usize> {
    let mut ranked = scores
        .iter()
        .filter(|score| score_fn(score).is_finite() && score_fn(score) > 0.0)
        .collect::<Vec<_>>();
    ranked.sort_by(|left, right| {
        score_fn(right)
            .total_cmp(&score_fn(left))
            .then_with(|| left.memory_id.cmp(&right.memory_id))
    });
    ranked
        .into_iter()
        .enumerate()
        .map(|(index, score)| (score.memory_id.clone(), index + 1))
        .collect()
}

fn max_finite_graph_score(values: impl Iterator<Item = f64>) -> f64 {
    values
        .filter(|value| value.is_finite())
        .fold(0.0_f64, |max, value| max.max(value))
}

fn normalize_why_graph_score(value: f64, max_value: f64) -> f64 {
    if value.is_finite() && max_value.is_finite() && max_value > 0.0 {
        round_graph_score((value / max_value).clamp(0.0, 1.0))
    } else {
        0.0
    }
}

fn graph_degradations_from_report(
    report: &crate::graph::GraphFeatureEnrichmentReport,
) -> Vec<WhyDegradation> {
    report
        .degraded
        .iter()
        .map(|entry| WhyDegradation {
            code: entry.code,
            severity: entry.severity,
            message: entry.message.clone(),
            repair: Some(entry.repair.clone()),
        })
        .collect()
}

fn graph_retrieval_source_from_report(
    report: &crate::graph::GraphFeatureEnrichmentReport,
) -> GraphRetrievalSourceExplanation {
    GraphRetrievalSourceExplanation {
        kind: report.source.kind.to_owned(),
        workspace_id: report.source.workspace_id.clone(),
        graph_type: report.source.graph_type.clone(),
        snapshot: report.source.snapshot.as_ref().map(|snapshot| {
            GraphRetrievalSnapshotExplanation {
                id: snapshot.id.clone(),
                schema_version: snapshot.schema_version.clone(),
                snapshot_version: snapshot.snapshot_version,
                source_generation: snapshot.source_generation,
                status: snapshot.status.clone(),
                content_hash: snapshot.content_hash.clone(),
                created_at: snapshot.created_at.clone(),
            }
        }),
    }
}

fn default_graph_metric() -> GraphMetricExplanation {
    GraphMetricExplanation {
        raw: 0.0,
        normalized: 0.0,
        rank: None,
        weight: 0.0,
        contribution: 0.0,
        formula: "metric unavailable".to_owned(),
    }
}

fn evidence_support_count(links: &[MemoryLinkSummary]) -> u32 {
    links
        .iter()
        .filter(|link| link.relation == "supports")
        .map(|link| link.evidence_count.max(1))
        .fold(0_u32, u32::saturating_add)
}

fn contradiction_count(
    links: &[MemoryLinkSummary],
    contradictions: &[ContradictionMetadata],
) -> u32 {
    let link_count = links
        .iter()
        .filter(|link| link.relation == "contradicts")
        .map(|link| link.evidence_count.max(1))
        .fold(0_u32, u32::saturating_add);
    link_count.saturating_add(u32::try_from(contradictions.len()).unwrap_or(u32::MAX))
}

fn orphan_penalty(links: &[MemoryLinkSummary]) -> f64 {
    if links.is_empty() { 1.0 } else { 0.0 }
}

fn stale_bridge_penalty(validity_status: &str, betweenness_normalized: f64) -> f64 {
    if validity_status == "expired" {
        round_graph_score(betweenness_normalized.clamp(0.0, 1.0))
    } else {
        0.0
    }
}

fn round_graph_score(value: f64) -> f64 {
    if value.is_finite() {
        (value * 10_000.0).round() / 10_000.0
    } else {
        0.0
    }
}

fn team_elevation_from_memory(
    memory: &crate::db::StoredMemory,
) -> Option<TeamElevationExplanation> {
    if memory.trust_class != "peer_human_attested" {
        return None;
    }
    let provenance = crate::core::memory_scope::team_provenance_from_memory(memory);
    Some(TeamElevationExplanation {
        schema: TEAM_ELEVATION_SCHEMA_V1,
        from_trust_class: provenance
            .as_ref()
            .map(|item| item.origin_trust_class)
            .unwrap_or("human_explicit"),
        to_trust_class: "peer_human_attested",
        reason: "valid signed origin event from an active member; elevated to peer_human_attested because the receiver derived the producer from the verified node and authorization position. producedAt is member-attested provenance, not ranking or authorization authority.".to_owned(),
        member_display_name: provenance
            .as_ref()
            .map(|value| value.member_display_name.clone()),
        origin_event_id: memory.provenance_uri.clone().and_then(|uri| {
            let trimmed = uri.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }),
        produced_at: provenance.as_ref().map(|value| value.produced_at.clone()),
        origin_time_assurance: "member_attested",
    })
}

fn determine_origin(trust_class: &str) -> String {
    match trust_class {
        "human_explicit" => "Explicitly remembered via `ee remember`".to_string(),
        "peer_human_attested" => {
            "A signed origin from an active member, elevated to peer_human_attested".to_string()
        }
        "agent_validated" => "Agent assertion with validated outcome evidence".to_string(),
        "agent_assertion" => "Agent assertion awaiting validation".to_string(),
        "cass_evidence" => "Imported from CASS session evidence".to_string(),
        "legacy_import" => "Imported from a legacy Eidetic Engine store".to_string(),
        _ => format!("Created with trust class: {trust_class}"),
    }
}

fn compute_selection_score(confidence: f32, utility: f32, importance: f32) -> f32 {
    0.5 * confidence + 0.3 * utility + 0.2 * importance
}

fn fetch_agent_profile_selection_explanation(
    conn: &DbConnection,
    workspace_id: &str,
    memory_id: &str,
) -> Option<AgentProfileSelectionExplanation> {
    let agent_name = crate::core::memory_scope::current_agent_name()?;
    let profile = conn
        .get_agent_context_profile(workspace_id, &agent_name, memory_id)
        .ok()
        .flatten()?;
    Some(agent_profile_selection_explanation(
        agent_name,
        profile.counts,
        profile.last_seen_at,
    ))
}

fn agent_profile_selection_explanation(
    agent_name: String,
    counts: AgentContextProfileCounts,
    last_seen_at: String,
) -> AgentProfileSelectionExplanation {
    let bias = counts.bias();
    AgentProfileSelectionExplanation {
        schema: AGENT_CONTEXT_PROFILE_SCHEMA_V1,
        agent_name_hash: agent_context_profile_agent_hash(&agent_name),
        agent_name,
        helpful_count: counts.helpful_count,
        harmful_count: counts.harmful_count,
        ignored_count: counts.ignored_count,
        observed_outcomes: counts.observed_outcomes(),
        bias: bias.weight,
        max_bias_magnitude: AGENT_PROFILE_BIAS_CAP,
        cold_start: bias.cold_start,
        cold_start_threshold: AGENT_PROFILE_COLD_START_OUTCOMES,
        last_seen_at,
    }
}

fn agent_context_profile_agent_hash(agent_name: &str) -> String {
    let digest = blake3::hash(agent_name.as_bytes()).to_hex().to_string();
    format!("blake3:{}", &digest[..12])
}

fn latest_pack_selection(
    conn: &DbConnection,
    workspace_id: &str,
    entity_kind: &str,
    entity_id: &str,
) -> Result<Option<PackSelectionExplanation>, String> {
    const RECORD_SCAN_LIMIT: u32 = 128;
    let pack_ids = conn
        .list_recent_pack_record_ids_for_workspace(
            workspace_id,
            RECORD_SCAN_LIMIT.saturating_add(1),
        )
        .map_err(|error| format!("Failed to query pack selection: {error}"))?;

    let scan_truncated = pack_ids.len() > RECORD_SCAN_LIMIT as usize;
    for pack_id in pack_ids.into_iter().take(RECORD_SCAN_LIMIT as usize) {
        let Some(record) = conn
            .get_pack_record(&pack_id)
            .map_err(|error| format!("Failed to load pack record: {error}"))?
        else {
            return Err("Pack history changed during selection inspection.".to_owned());
        };
        if record.workspace_id != workspace_id {
            return Err("Pack history changed workspace during selection inspection.".to_owned());
        }
        let parsed_ledger = crate::db::parse_stored_pack_ledger(&record);
        let Some(ledger) = parsed_ledger.available_ledger() else {
            return Err(format!(
                "Pack selection evidence is unavailable (status {}).",
                parsed_ledger.status.as_str()
            ));
        };
        let Some(item) = crate::db::pack_ledger_core_array(ledger, "selectedItems")
            .into_iter()
            .flatten()
            .find(|item| {
                let typed_match = item.get("entityKind").and_then(JsonValue::as_str)
                    == Some(entity_kind)
                    && item.get("entityId").and_then(JsonValue::as_str) == Some(entity_id);
                let legacy_memory_match = entity_kind == "memory"
                    && item.get("memoryId").and_then(JsonValue::as_str) == Some(entity_id);
                typed_match || legacy_memory_match
            })
        else {
            continue;
        };
        return pack_selection_from_ledger(record, ledger, item).map(Some);
    }
    if scan_truncated {
        return Err("Pack selection history exceeded the bounded integrity scan.".to_owned());
    }
    Ok(None)
}

fn pack_selection_from_ledger(
    record: crate::db::StoredPackRecord,
    ledger: &JsonValue,
    item: &JsonValue,
) -> Result<PackSelectionExplanation, String> {
    let ledger_storage = crate::db::pack_ledger_storage_summary(record.ledger_json.as_deref());
    let query = ledger
        .pointer("/request/query")
        .and_then(pack_ledger_safe_text)
        .ok_or_else(|| "Integrity-verified pack query projection was unavailable.".to_owned())?;
    let profile = ledger
        .pointer("/request/profile")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "Integrity-verified pack profile was unavailable.".to_owned())?;
    let why = item
        .get("why")
        .and_then(pack_ledger_safe_text)
        .ok_or_else(|| "Integrity-verified selection explanation was unavailable.".to_owned())?;

    Ok(PackSelectionExplanation {
        pack_id: crate::models::public_pack_id(&record.id),
        query,
        profile: profile.to_owned(),
        rank: pack_ledger_u32(item, "rank")?,
        section: pack_ledger_text(item, "section")?.to_owned(),
        estimated_tokens: pack_ledger_u32(item, "estimatedTokens")?,
        relevance: pack_ledger_score(item, "/scores/relevance")?,
        utility: pack_ledger_score(item, "/scores/utility")?,
        attempt_family_multiplicity: item
            .get("attemptFamilyMultiplicity")
            .filter(|snapshot| !snapshot.is_null())
            .cloned(),
        why,
        pack_hash: record.pack_hash,
        ledger_hash: record.ledger_hash,
        ledger_status: crate::db::PackLedgerStatus::Available.as_str().to_owned(),
        ledger_storage,
        selected_at: record.created_at,
    })
}

fn pack_ledger_safe_text(value: &JsonValue) -> Option<String> {
    let source = match value.get("redacted").and_then(JsonValue::as_bool) {
        Some(true) => value.get("redactedText").and_then(JsonValue::as_str),
        Some(false) => value.get("text").and_then(JsonValue::as_str),
        None => return None,
    }?;
    Some(crate::policy::redact_public_replay_text(source).content)
}

fn pack_ledger_text<'a>(value: &'a JsonValue, field: &str) -> Result<&'a str, String> {
    value
        .get(field)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("Integrity-verified selection field {field} was unavailable."))
}

fn pack_ledger_u32(value: &JsonValue, field: &str) -> Result<u32, String> {
    value
        .get(field)
        .and_then(JsonValue::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| format!("Integrity-verified selection field {field} was unavailable."))
}

fn pack_ledger_score(value: &JsonValue, pointer: &str) -> Result<f32, String> {
    value
        .pointer(pointer)
        .and_then(JsonValue::as_f64)
        .map(|value| value as f32)
        .filter(|value| value.is_finite())
        .ok_or_else(|| "Integrity-verified selection score was unavailable.".to_owned())
}

fn required_text(row: &Row, index: usize, column: &str) -> Result<String, String> {
    row.get(index)
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .ok_or_else(|| format!("Pack selection column {column} was missing or not text"))
}

struct WhyEvidenceFetch<T> {
    items: Vec<T>,
    degradation: Option<WhyDegradation>,
}

impl<T> WhyEvidenceFetch<T> {
    fn available(items: Vec<T>) -> Self {
        Self {
            items,
            degradation: None,
        }
    }

    fn unavailable(code: &'static str, label: &str, error: impl std::fmt::Display) -> Self {
        Self {
            items: Vec::new(),
            degradation: Some(WhyDegradation {
                code,
                severity: "medium",
                message: format!(
                    "Could not read {label} for this memory; the evidence is omitted instead of treated as absent. Error: {error}"
                ),
                repair: Some("ee migrate run --workspace . --json".to_owned()),
            }),
        }
    }
}

/// Fetch contradiction feedback events for a memory (EE-263).
fn fetch_contradictions(
    conn: &DbConnection,
    memory_id: &str,
) -> WhyEvidenceFetch<ContradictionMetadata> {
    let events = match conn.list_feedback_events_for_target("memory", memory_id) {
        Ok(e) => e,
        Err(error) => {
            return WhyEvidenceFetch::unavailable(
                "why_contradictions_unavailable",
                "contradiction feedback events",
                error,
            );
        }
    };

    WhyEvidenceFetch::available(
        events
            .into_iter()
            .filter(|e| e.signal == "contradiction")
            .map(|e| ContradictionMetadata {
                event_id: e.id,
                weight: e.weight,
                source_type: e.source_type,
                reason: e.reason,
                created_at: e.created_at,
                applied: e.applied_at.is_some(),
            })
            .collect(),
    )
}

/// Look up the embedding-dedup link for `memory_id`, if any. Returns the
/// first `memory_links` row whose `metadata_json` carries
/// `schema=ee.embed_dedup.link.v1` so an agent can see which prior memory's
/// embedding was reused. Returns `None` when the lookup fails, no link rows
/// exist, or none of the link rows carry the dedup schema marker; the why
/// surface is best-effort here because dedup linkage is supporting evidence,
/// not load-bearing for the rest of the report.
///
/// Public (bd-1iltv.3) so audit and search-provenance surfaces can embed
/// dedupLink evidence without duplicating the JSON-parsing logic. Returns
/// `None` when no `memory_links` row with schema `ee.embed_dedup.link.v1`
/// exists for the memory — the honest-degradation contract pinned by
/// `find_embed_dedup_link_returns_none_when_no_dedup_link_persisted`.
pub fn find_embed_dedup_link(conn: &DbConnection, memory_id: &str) -> Option<DedupLinkEvidence> {
    let links = conn.list_memory_links_for_memory(memory_id, None).ok()?;
    for link in links {
        let Some(raw_metadata) = link.metadata_json.as_deref() else {
            continue;
        };
        let Ok(metadata) = serde_json::from_str::<serde_json::Value>(raw_metadata) else {
            continue;
        };
        if metadata.get("schema").and_then(serde_json::Value::as_str)
            != Some(WHY_DEDUP_LINK_SCHEMA_REF)
        {
            continue;
        }
        let target_memory_id = if link.src_memory_id == memory_id {
            link.dst_memory_id.clone()
        } else {
            link.src_memory_id.clone()
        };
        let decision = metadata
            .get("decision")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let reason = metadata
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        let relationship = metadata
            .get("relationship")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("embedding_reuse")
            .to_string();
        let hamming_distance = metadata
            .get("hammingDistance")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| u32::try_from(value).ok());
        let cosine_similarity = metadata
            .get("cosineSimilarity")
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32);
        let cosine_floor = metadata
            .get("cosineFloor")
            .and_then(serde_json::Value::as_f64)
            .map(|value| value as f32);
        return Some(DedupLinkEvidence {
            schema: WHY_DEDUP_LINK_SCHEMA_REF,
            link_id: link.id,
            target_memory_id,
            decision,
            reason,
            relationship,
            hamming_distance,
            cosine_similarity,
            cosine_floor,
            link_source: link.source,
            link_weight: link.weight,
            link_confidence: link.confidence,
            created_at: link.created_at,
        });
    }
    None
}

/// Fetch memory links for a memory (EE-LINK-USAGE-001).
fn fetch_links(conn: &DbConnection, memory_id: &str) -> WhyEvidenceFetch<MemoryLinkSummary> {
    let stored_links = match conn.list_memory_links_for_memory(memory_id, None) {
        Ok(links) => links,
        Err(error) => {
            return WhyEvidenceFetch::unavailable("why_links_unavailable", "memory links", error);
        }
    };

    WhyEvidenceFetch::available(
        stored_links
            .into_iter()
            .filter(|link| {
                crate::graph::memory_link_mesh_metadata_visible(link.metadata_json.as_deref())
            })
            .map(|link| {
                let direction = if !link.directed {
                    "undirected".to_string()
                } else if link.src_memory_id == memory_id {
                    "outgoing".to_string()
                } else {
                    "incoming".to_string()
                };

                let linked_memory_id = if link.src_memory_id == memory_id {
                    link.dst_memory_id.clone()
                } else {
                    link.src_memory_id.clone()
                };

                MemoryLinkSummary {
                    link_id: link.id,
                    linked_memory_id,
                    relation: link.relation,
                    direction,
                    confidence: link.confidence,
                    weight: link.weight,
                    evidence_count: link.evidence_count,
                    source: link.source,
                    created_at: link.created_at,
                }
            })
            .collect(),
    )
}

const WHY_HISTORY_LIMIT: usize = 50;
const WHY_COORDINATION_FALLBACK_LIMIT: usize = 20;
const COORDINATION_FALLBACK_EVIDENCE_SCHEMA_V1: &str = "ee.coordination_fallback_evidence.v1";
const COORDINATION_FALLBACK_LEDGER_RECORD_SCHEMA_V1: &str =
    "ee.coordination_fallback_ledger_record.v1";
const COORDINATION_FALLBACK_LEDGER_FILE: &str = "coordination-fallback-evidence.jsonl";
/// Hard upper bound on the byte length of the coordination-fallback ledger
/// read by `ee why`. The ledger is workspace-local and APPEND-ONLY: every
/// `ee coordination evidence ingest` call writes another JSONL record. A
/// peer agent (or a runaway emitter) could grow the file unboundedly,
/// and the previous `BufReader::new(file).lines()` shape allocated each
/// line into a fresh String — so a single multi-GB line (no `\n`) or an
/// accidentally-inflated multi-GB ledger would force a matching `String`
/// pre-size and OOM `ee why`. 16 MiB matches `HANDOFF_FILE_MAX_BYTES` and
/// is generous for a realistic ledger of evidence summaries (each record
/// is a few KB at most). Truncation past this cap surfaces silently as
/// "malformed" lines through the existing `malformed_count` accounting;
/// the leading-comment in `support_bundle.rs::collect_coordination_fallback_summary`
/// uses the same cap on the same file.
const COORDINATION_FALLBACK_LEDGER_MAX_BYTES: u64 = 16 * 1024 * 1024;

fn fetch_history(conn: &DbConnection, memory_id: &str) -> WhyEvidenceFetch<MemoryHistorySummary> {
    let stored_entries = match conn.list_audit_by_target("memory", memory_id, None) {
        Ok(entries) => entries,
        Err(error) => {
            return WhyEvidenceFetch::unavailable(
                "why_history_unavailable",
                "memory audit history",
                error,
            );
        }
    };

    // `ee why` records a best-effort inspection audit after assembling the
    // report. Keep that ledger write, but exclude prior self-inspection rows
    // from the response so repeated read calls remain deterministic.
    let visible_entries: Vec<_> = stored_entries
        .into_iter()
        .filter(|entry| entry.action != crate::db::audit_actions::WHY_INSPECTED)
        .collect();
    let total_count = visible_entries.len() as u32;
    let truncated = visible_entries.len() > WHY_HISTORY_LIMIT;
    let entries = visible_entries
        .into_iter()
        .take(WHY_HISTORY_LIMIT)
        .map(|entry| MemoryHistorySummaryEntry {
            audit_id: entry.id,
            timestamp: entry.timestamp,
            actor: entry.actor,
            action: entry.action,
            details: entry.details.map(redact_why_history_details),
        })
        .collect();

    WhyEvidenceFetch::available(vec![MemoryHistorySummary {
        entries,
        total_count,
        truncated,
    }])
}

fn redact_why_history_details(details: String) -> String {
    match serde_json::from_str::<serde_json::Value>(&details) {
        Ok(mut value) => {
            redact_why_history_json_value(&mut value);
            serde_json::to_string(&value)
                .unwrap_or_else(|_| redact_why_search_result_provenance_uri(details))
        }
        Err(_) => redact_why_search_result_provenance_uri(details),
    }
}

fn redact_why_history_json_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::String(text) => {
            *text = redact_why_search_result_provenance_uri(std::mem::take(text));
        }
        serde_json::Value::Array(items) => {
            for item in items {
                redact_why_history_json_value(item);
            }
        }
        serde_json::Value::Object(fields) => {
            for item in fields.values_mut() {
                redact_why_history_json_value(item);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {}
    }
}

fn fetch_verification_evidence(
    conn: &DbConnection,
    target_type: &str,
    target_id: &str,
) -> WhyEvidenceFetch<VerificationEvidenceRecord> {
    match crate::core::verify::verification_records_for_target(conn, target_type, target_id) {
        Ok(records) => WhyEvidenceFetch::available(records),
        Err(error) => WhyEvidenceFetch::unavailable(
            "why_verification_evidence_unavailable",
            "verification evidence",
            error,
        ),
    }
}

fn fetch_coordination_fallback_evidence(
    database_path: &Path,
    memory: &crate::db::StoredMemory,
    tags: &[String],
    verification_evidence: &[VerificationEvidenceRecord],
) -> WhyEvidenceFetch<CoordinationFallbackEvidenceSummary> {
    let Some(workspace_root) = workspace_root_from_database_path(database_path) else {
        return WhyEvidenceFetch::available(Vec::new());
    };
    let ledger_path = workspace_root
        .join(".ee")
        .join(COORDINATION_FALLBACK_LEDGER_FILE);
    let file = match File::open(&ledger_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return WhyEvidenceFetch::available(Vec::new());
        }
        Err(error) => {
            return WhyEvidenceFetch::unavailable(
                "why_coordination_fallback_evidence_unavailable",
                "coordination fallback evidence",
                error,
            );
        }
    };

    let memory_link_ids = why_memory_coordination_link_ids(memory, tags);
    let verification_ids = verification_evidence
        .iter()
        .map(|evidence| evidence.verification_id.clone())
        .collect::<BTreeSet<_>>();
    let mut malformed_count = 0_u32;
    let mut items = Vec::new();

    // Cap the read at `COORDINATION_FALLBACK_LEDGER_MAX_BYTES`. The previous
    // unbounded `BufReader::new(file).lines()` would allocate each line into
    // a `String` whose capacity grows to fit the line; a peer-planted multi-
    // GB single-line record (no embedded `\n`) would OOM `ee why`. Wrapping
    // the handle in `file.take(MAX)` bounds peak allocation while preserving
    // the streaming line-by-line shape — a truncated tail line just becomes
    // "malformed" through the existing `malformed_count` path. Same defense
    // as the bounded reads on `.ee/config.toml` (`memory.rs::WORKSPACE_CONFIG_MAX_BYTES`,
    // `curate.rs::CURATE_CONFIG_MAX_BYTES`, `profile.rs::PROFILE_CONFIG_MAX_BYTES`,
    // `config_surface.rs::CONFIG_SURFACE_MAX_BYTES`) and on the handoff capsule
    // (`handoff.rs::HANDOFF_FILE_MAX_BYTES`) — and the parallel reader in
    // `support_bundle.rs::collect_coordination_fallback_summary` uses the same
    // cap on the same file.
    for line in BufReader::new(file.take(COORDINATION_FALLBACK_LEDGER_MAX_BYTES)).lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                return WhyEvidenceFetch::unavailable(
                    "why_coordination_fallback_evidence_unavailable",
                    "coordination fallback evidence",
                    error,
                );
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let Some(summary) = serde_json::from_str::<serde_json::Value>(&line)
            .ok()
            .and_then(|record| coordination_fallback_summary_from_record(&record))
        else {
            malformed_count = malformed_count.saturating_add(1);
            continue;
        };
        if coordination_fallback_matches_memory(&summary, &memory_link_ids, &verification_ids)
            && items.len() < WHY_COORDINATION_FALLBACK_LIMIT
        {
            items.push(summary);
        }
    }

    items.sort_by(|left, right| {
        left.evidence_id
            .cmp(&right.evidence_id)
            .then_with(|| left.content_hash.cmp(&right.content_hash))
    });
    items.dedup_by(|left, right| {
        left.evidence_id == right.evidence_id && left.content_hash == right.content_hash
    });

    let degradation = (malformed_count > 0).then(|| WhyDegradation {
        code: "why_coordination_fallback_evidence_malformed",
        severity: "low",
        message: format!(
            "Skipped {malformed_count} malformed coordination fallback ledger record(s) while explaining this memory."
        ),
        repair: Some("Repair or regenerate .ee/coordination-fallback-evidence.jsonl with `ee coordination evidence ingest`.".to_owned()),
    });

    WhyEvidenceFetch { items, degradation }
}

fn why_memory_coordination_link_ids(
    memory: &crate::db::StoredMemory,
    tags: &[String],
) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    if let Some(workflow_id) = memory.workflow_id.as_deref().map(str::trim)
        && !workflow_id.is_empty()
    {
        ids.insert(workflow_id.to_owned());
    }
    for tag in tags {
        if let Some(bead_id) = coordination_bead_id_from_tag(tag) {
            ids.insert(bead_id);
        }
    }
    ids
}

fn coordination_bead_id_from_tag(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    let candidate = trimmed
        .strip_prefix("bead:")
        .or_else(|| trimmed.strip_prefix("bead="))
        .or_else(|| trimmed.strip_prefix("issue:"))
        .or_else(|| trimmed.strip_prefix("issue="))
        .unwrap_or(trimmed)
        .trim();
    candidate.starts_with("bd-").then(|| candidate.to_owned())
}

fn coordination_fallback_matches_memory(
    summary: &CoordinationFallbackEvidenceSummary,
    memory_link_ids: &BTreeSet<String>,
    verification_ids: &BTreeSet<String>,
) -> bool {
    summary
        .linked_bead_ids
        .iter()
        .any(|id| memory_link_ids.contains(id))
        || summary
            .linked_verification_ids
            .iter()
            .any(|id| verification_ids.contains(id))
}

fn coordination_fallback_summary_from_record(
    record: &serde_json::Value,
) -> Option<CoordinationFallbackEvidenceSummary> {
    if record.get("schema").and_then(serde_json::Value::as_str)
        != Some(COORDINATION_FALLBACK_LEDGER_RECORD_SCHEMA_V1)
    {
        return None;
    }
    let content_hash = coordination_fallback_string(record, "/contentHash")?;
    let evidence = record.get("evidence")?;
    if evidence.get("schema").and_then(serde_json::Value::as_str)
        != Some(COORDINATION_FALLBACK_EVIDENCE_SCHEMA_V1)
    {
        return None;
    }
    if evidence.pointer("/summary/redacted") != Some(&serde_json::Value::Bool(true))
        || evidence.pointer("/redaction/rawInboxIncluded") != Some(&serde_json::Value::Bool(false))
        || evidence.pointer("/redaction/rawLogIncluded") != Some(&serde_json::Value::Bool(false))
        || evidence.pointer("/redaction/secretScanApplied") != Some(&serde_json::Value::Bool(true))
    {
        return None;
    }
    if !matches!(
        evidence
            .pointer("/redaction/pathPolicy")
            .and_then(serde_json::Value::as_str),
        Some("redact_home" | "hash_paths" | "labels_only")
    ) {
        return None;
    }

    Some(CoordinationFallbackEvidenceSummary {
        source_schema: COORDINATION_FALLBACK_EVIDENCE_SCHEMA_V1,
        evidence_id: coordination_fallback_string(evidence, "/evidenceId")?,
        status: coordination_fallback_string(evidence, "/status")?,
        source_kind: coordination_fallback_string(evidence, "/source/kind")?,
        reason_code: coordination_fallback_string(evidence, "/reasonCode")?,
        captured_at: coordination_fallback_string(evidence, "/capturedAt")?,
        content_hash,
        linked_bead_ids: coordination_fallback_string_array(evidence.pointer("/links/beadIds")),
        linked_verification_ids: coordination_fallback_string_array(
            evidence.pointer("/links/verificationIds"),
        ),
        linked_support_bundle_ids: coordination_fallback_string_array(
            evidence.pointer("/links/supportBundleIds"),
        ),
    })
}

fn coordination_fallback_string(value: &serde_json::Value, pointer: &str) -> Option<String> {
    value
        .pointer(pointer)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

fn coordination_fallback_string_array(value: Option<&serde_json::Value>) -> Vec<String> {
    let mut values = value
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    values.sort();
    values.dedup();
    values
}

/// Fetch rationale traces linked to a memory (EE-RATIONALE-TRACE-001).
fn fetch_rationale_traces(
    conn: &DbConnection,
    workspace_id: &str,
    memory_id: &str,
) -> WhyEvidenceFetch<RationaleTraceSummary> {
    let stored = match conn.list_rationale_traces_for_target(workspace_id, "memory", memory_id) {
        Ok(traces) => traces,
        Err(error) => {
            return WhyEvidenceFetch::unavailable(
                "why_rationale_traces_unavailable",
                "rationale traces",
                error,
            );
        }
    };

    WhyEvidenceFetch::available(
        stored
            .into_iter()
            .filter_map(|s| RationaleTraceSummary::from_trace(&s.trace))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{
        CreateArtifactInput, CreateEvidenceSpanInput, CreateGraphSnapshotInput, CreateMemoryInput,
        CreateProceduralRuleInput, CreateSessionInput, CreateWorkspaceInput, EvidenceProducerKind,
        GraphSnapshotType,
    };
    use crate::models::{
        RationaleTraceKind, RationaleTracePosture, RationaleTraceVisibility, RedactionStatus,
    };

    type TestResult = Result<(), String>;

    #[test]
    fn explanation_budget_preserves_primary_findings_and_skips_optional_queries() -> TestResult {
        let (conn, workspace_id, _) = native_rule_why_fixture()?;
        let memory_id = canonical_memory_id(930);
        conn.insert_memory(
            &memory_id,
            &CreateMemoryInput {
                workspace_id,
                level: "semantic".to_owned(),
                kind: "fact".to_owned(),
                content: "Retain the release verification record.".to_owned(),
                workflow_id: None,
                confidence: 0.8,
                utility: 0.7,
                importance: 0.6,
                provenance_uri: None,
                trust_class: "human_explicit".to_owned(),
                trust_subclass: None,
                tags: vec!["verification-required".to_owned()],
                valid_from: None,
                valid_to: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let options = native_rule_why_options(&memory_id);
        let mut disabled = ExplanationWorkBudget::new(None);
        let baseline = explain_memory_in_scope_with_budget(&options, &conn, None, &mut disabled);
        for limit in [Some(0), Some(u64::MAX)] {
            let mut generous = ExplanationWorkBudget::new(limit);
            generous.set_elapsed_ms(0);
            let unchanged =
                explain_memory_in_scope_with_budget(&options, &conn, None, &mut generous);
            assert_eq!(
                crate::output::render_why_json(&baseline),
                crate::output::render_why_json(&unchanged)
            );
        }
        // Poison the optional query: a cosmetic omission would still emit the
        // unavailable-table finding, proving work was not actually skipped.
        conn.execute_raw("ALTER TABLE rationale_traces RENAME TO withheld_rationale_traces")
            .map_err(|error| error.to_string())?;
        let mut expired = ExplanationWorkBudget::new(Some(10));
        expired.set_elapsed_ms(10);
        let mut limited = explain_memory_in_scope_with_budget(&options, &conn, None, &mut expired);
        append_explanation_budget_notices(&mut limited, &mut expired, &options, None);
        assert!(limited.found);
        assert_eq!(limited.content, baseline.content);
        assert_eq!(limited.storage, baseline.storage);
        assert_eq!(limited.retrieval, baseline.retrieval);
        assert_eq!(limited.selection, baseline.selection);
        assert_eq!(limited.lifecycle, baseline.lifecycle);
        assert_eq!(limited.contradictions, baseline.contradictions);
        assert!(limited.graph_retrieval.is_none());
        assert!(limited.attestation_manifest.is_none());
        assert!(
            limited
                .degraded
                .iter()
                .any(|d| d.code == "verification_evidence_not_found")
        );
        assert!(
            !limited
                .degraded
                .iter()
                .any(|d| d.code == "why_rationale_traces_unavailable")
        );
        assert!(
            limited
                .degraded
                .iter()
                .any(|d| d.code == "explanation_budget_exhausted"
                    && d.message.contains("rationale_traces"))
        );
        let mut no_cap = ExplanationWorkBudget::new(None);
        let control = explain_memory_in_scope_with_budget(&options, &conn, None, &mut no_cap);
        assert!(
            control
                .degraded
                .iter()
                .any(|d| d.code == "why_rationale_traces_unavailable"),
            "negative control must exercise the broken optional table"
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

    #[test]
    fn determine_origin_explains_peer_human_attestation_without_overclaiming() {
        let origin = determine_origin("peer_human_attested");
        assert!(origin.contains("signed origin"));
        assert!(origin.contains("active member"));
        assert!(!origin.contains("typed"));
    }

    #[test]
    fn why_report_not_found_is_correct() -> TestResult {
        let report = WhyReport::not_found("mem_test".to_string());

        ensure(report.found, false, "found")?;
        ensure(report.memory_id, "mem_test".to_string(), "memory_id")?;
        ensure(report.storage.is_none(), true, "storage is none")?;
        ensure(report.error.is_none(), true, "no error")
    }

    #[test]
    fn why_report_error_captures_message() -> TestResult {
        let report = WhyReport::error("mem_test".to_string(), "db error".to_string());

        ensure(report.found, false, "found")?;
        ensure(report.error, Some("db error".to_string()), "error message")
    }

    #[test]
    fn why_report_version_matches_package() -> TestResult {
        let report = WhyReport::not_found("mem_test".to_string());
        ensure(report.version, env!("CARGO_PKG_VERSION"), "version")
    }

    fn native_rule_why_fixture() -> Result<(DbConnection, String, String), String> {
        let conn = DbConnection::open_memory().map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        let workspace_id = crate::testing::wsp("nativewhy");
        conn.insert_workspace(
            &workspace_id,
            &CreateWorkspaceInput {
                path: "/why/native".to_owned(),
                name: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let rule_id = canonical_rule_id(1);
        conn.insert_procedural_rule(
            &rule_id,
            &CreateProceduralRuleInput {
                workspace_id: workspace_id.clone(),
                content: "Use release checks before publishing a tag.".to_owned(),
                confidence: 0.8,
                utility: 0.7,
                importance: 0.6,
                trust_class: "human_explicit".to_owned(),
                scope: "workspace".to_owned(),
                scope_pattern: None,
                maturity: "candidate".to_owned(),
                protected: false,
                source_memory_ids: Vec::new(),
                tags: Vec::new(),
            },
        )
        .map_err(|error| error.to_string())?;
        Ok((conn, workspace_id, rule_id))
    }

    fn native_rule_why_options(rule_id: &str) -> WhyOptions<'_> {
        WhyOptions {
            database_path: Path::new(":memory:"),
            memory_id: rule_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        }
    }

    /// Native rule lookup and rule provenance admit only the exact canonical id
    /// (the uppercase Crockford display form of `RuleId` / `MemoryId`). The
    /// schema-valid `crate::testing` ids are lowercase and may not even parse,
    /// so these tests use canonical ids.
    fn canonical_rule_id(seed: u128) -> String {
        RuleId::from_uuid(uuid::Uuid::from_u128(seed)).to_string()
    }

    fn canonical_memory_id(seed: u128) -> String {
        MemoryId::from_uuid(uuid::Uuid::from_u128(seed)).to_string()
    }

    fn insert_why_seal_memory(
        conn: &DbConnection,
        workspace_id: &str,
        seed: u128,
        content: &str,
        logical_id: Option<&str>,
    ) -> Result<String, String> {
        let memory_id = canonical_memory_id(seed);
        conn.insert_memory_with_timestamps(
            &memory_id,
            &CreateMemoryInput {
                workspace_id: workspace_id.to_owned(),
                level: "semantic".to_owned(),
                kind: "fact".to_owned(),
                content: content.to_owned(),
                workflow_id: None,
                confidence: 0.8,
                utility: 0.7,
                importance: 0.6,
                provenance_uri: None,
                trust_class: "human_explicit".to_owned(),
                trust_subclass: None,
                tags: Vec::new(),
                valid_from: None,
                valid_to: None,
            },
            "2026-08-08T05:00:00Z",
            "2026-08-08T05:00:00Z",
            logical_id.unwrap_or(&memory_id),
        )
        .map_err(|error| error.to_string())?;
        Ok(memory_id)
    }

    #[test]
    fn why_uses_seal_authority_instead_of_body_shape_on_both_report_paths() -> TestResult {
        const CLOSED_BODY: &str = "WITHHELD_WHY_PROTOCOL: review the unpublished deployment plan.";
        let (conn, workspace_id, _) = native_rule_why_fixture()?;
        for (seed, body, has_seal, revealed) in [
            (940, "Inspect the public release checklist.", false, false),
            (
                941,
                crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT,
                false,
                false,
            ),
            (942, CLOSED_BODY, true, false),
            (943, "The revealed experiment is reproducible.", true, true),
            (
                944,
                crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT,
                true,
                true,
            ),
        ] {
            let memory_id = insert_why_seal_memory(&conn, &workspace_id, seed, body, None)?;
            if has_seal {
                conn.insert_memory_seal(
                    &memory_id,
                    &crate::models::memory_seal_commitment(body.as_bytes()),
                    "2026-08-08T06:00:00Z",
                )
                .map_err(|error| error.to_string())?;
            }
            if revealed {
                assert!(
                    conn.mark_memory_seal_revealed(&memory_id, "2026-08-08T07:00:00Z")
                        .map_err(|error| error.to_string())?
                );
            }
            let report =
                explain_memory_with_connection(&native_rule_why_options(&memory_id), &conn);
            assert!(report.found);
            assert!(report.error.is_none());
            let expected = if has_seal && !revealed {
                crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT
            } else {
                body
            };
            assert_eq!(report.content.as_deref(), Some(expected));
            assert_eq!(
                report
                    .seal
                    .as_ref()
                    .and_then(|seal| seal["sealed"].as_bool()),
                has_seal.then_some(!revealed)
            );
            if has_seal && !revealed {
                assert!(!crate::output::render_why_json(&report).contains(CLOSED_BODY));
                assert_eq!(
                    conn.get_memory(&memory_id)
                        .map_err(|error| error.to_string())?
                        .ok_or_else(|| "sealed memory disappeared".to_owned())?
                        .content,
                    CLOSED_BODY,
                    "explanation must withhold bytes without rewriting storage"
                );
            }
        }

        // The partial-report branch must preserve the same content authority.
        conn.execute_raw("ALTER TABLE pack_records RENAME TO unavailable_why_pack_records")
            .map_err(|error| error.to_string())?;
        let memory_id = canonical_memory_id(942);
        let report = explain_memory_with_connection(&native_rule_why_options(&memory_id), &conn);
        assert!(report.found);
        assert!(report.error.is_none());
        assert_eq!(
            report.content.as_deref(),
            Some(crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT)
        );
        assert_eq!(
            report.seal.as_ref().map(|seal| &seal["sealed"]),
            Some(&JsonValue::Bool(true))
        );
        assert!(
            report
                .degraded
                .iter()
                .any(|notice| notice.code == "why_pack_selection_unavailable")
        );
        assert!(!crate::output::render_why_json(&report).contains(CLOSED_BODY));
        Ok(())
    }

    #[test]
    fn why_preserves_seal_authority_across_revision_lineage_and_reveal() -> TestResult {
        const BODY: &str = "WITHHELD_REVISION_PROTOCOL: a preregistered release experiment.";
        let (conn, workspace_id, _) = native_rule_why_fixture()?;
        let root = insert_why_seal_memory(
            &conn,
            &workspace_id,
            950,
            crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT,
            None,
        )?;
        conn.insert_memory_seal(
            &root,
            &crate::models::memory_seal_commitment(BODY.as_bytes()),
            "2026-08-08T06:00:00Z",
        )
        .map_err(|error| error.to_string())?;
        let revision = insert_why_seal_memory(&conn, &workspace_id, 951, BODY, Some(&root))?;
        let options = native_rule_why_options(&revision);
        let closed = explain_memory_with_connection(&options, &conn);
        assert!(closed.found);
        assert!(closed.error.is_none());
        assert_eq!(
            closed.content.as_deref(),
            Some(crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT)
        );
        assert_eq!(
            closed.seal.as_ref().map(|seal| &seal["sealed"]),
            Some(&JsonValue::Bool(true))
        );
        assert!(!crate::output::render_why_json(&closed).contains(BODY));

        assert!(
            conn.mark_memory_seal_revealed(&root, "2026-08-08T07:00:00Z")
                .map_err(|error| error.to_string())?
        );
        let revealed = explain_memory_with_connection(&options, &conn);
        let root_report = explain_memory_with_connection(&native_rule_why_options(&root), &conn);
        assert_eq!(revealed.content.as_deref(), Some(BODY));
        assert_eq!(revealed.seal, root_report.seal);
        assert_eq!(
            revealed.seal.as_ref().map(|seal| &seal["sealed"]),
            Some(&JsonValue::Bool(false))
        );
        assert_eq!(
            revealed.seal.as_ref().map(|seal| &seal["revealVerified"]),
            Some(&JsonValue::Bool(true))
        );
        Ok(())
    }

    #[test]
    fn why_withholds_body_when_seal_authority_is_missing_or_malformed() -> TestResult {
        const BODY: &str = "WITHHELD_AUTHORITY_PROTOCOL: an unverified release experiment.";
        for malformed in [false, true] {
            let (conn, workspace_id, _) = native_rule_why_fixture()?;
            let memory_id = insert_why_seal_memory(&conn, &workspace_id, 960, BODY, None)?;
            if malformed {
                conn.insert_memory_seal(
                    &memory_id,
                    &crate::models::memory_seal_commitment(BODY.as_bytes()),
                    "2026-08-08T06:00:00Z",
                )
                .map_err(|error| error.to_string())?;
                conn.execute_raw("UPDATE memory_seals SET sealed_at = 'PRIVATE_INVALID_SEAL_TIME'")
                    .map_err(|error| error.to_string())?;
            } else {
                conn.execute_raw("ALTER TABLE memory_seals RENAME TO unavailable_why_seals")
                    .map_err(|error| error.to_string())?;
            }
            assert!(conn.get_memory_seal(&memory_id).is_err());
            let report =
                explain_memory_with_connection(&native_rule_why_options(&memory_id), &conn);
            assert!(!report.found);
            assert!(report.content.is_none());
            assert!(report.seal.is_none());
            assert!(report.storage.is_none());
            assert_eq!(
                report.error.as_deref(),
                Some("Could not verify memory seal; content was withheld")
            );
            let rendered = crate::output::render_why_json(&report);
            assert!(!rendered.contains(BODY));
            assert!(!rendered.contains("PRIVATE_INVALID_SEAL_TIME"));
        }
        Ok(())
    }

    #[test]
    fn why_rejects_invalid_explicit_roots_but_preserves_unsealed_and_legacy_rows() -> TestResult {
        const BODY: &str = "WITHHELD_BROKEN_LINEAGE: unpublished release analysis.";
        const ROOT_BODY: &str = "PRIVATE_ROOT_AUTHORITY: unpublished source analysis.";
        let (conn, workspace_id, _) = native_rule_why_fixture()?;
        let valid_root = insert_why_seal_memory(&conn, &workspace_id, 970, ROOT_BODY, None)?;
        let missing_root = canonical_memory_id(971);
        let foreign_workspace = crate::testing::wsp("foreignwhy");
        conn.insert_workspace(
            &foreign_workspace,
            &CreateWorkspaceInput {
                path: "/why/foreign".to_owned(),
                name: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let foreign_root = insert_why_seal_memory(&conn, &foreign_workspace, 972, ROOT_BODY, None)?;
        let rebound_root =
            insert_why_seal_memory(&conn, &workspace_id, 973, ROOT_BODY, Some(&valid_root))?;
        let null_root = insert_why_seal_memory(&conn, &workspace_id, 974, ROOT_BODY, None)?;
        conn.execute_raw(&format!(
            "UPDATE memories SET logical_id = NULL WHERE id = '{null_root}'"
        ))
        .map_err(|error| error.to_string())?;

        for (index, root) in [missing_root, foreign_root, rebound_root, null_root]
            .iter()
            .enumerate()
        {
            let memory_id = insert_why_seal_memory(
                &conn,
                &workspace_id,
                980 + index as u128,
                BODY,
                Some(root),
            )?;
            for direct_reveal in [false, true] {
                if direct_reveal {
                    conn.insert_memory_seal(
                        &memory_id,
                        &crate::models::memory_seal_commitment(BODY.as_bytes()),
                        "2026-08-08T06:00:00Z",
                    )
                    .map_err(|error| error.to_string())?;
                    assert!(
                        conn.mark_memory_seal_revealed(&memory_id, "2026-08-08T07:00:00Z")
                            .map_err(|error| error.to_string())?
                    );
                }
                let report =
                    explain_memory_with_connection(&native_rule_why_options(&memory_id), &conn);
                assert!(!report.found);
                assert!(report.content.is_none());
                assert!(report.seal.is_none());
                assert!(report.storage.is_none());
                assert_eq!(
                    report.error.as_deref(),
                    Some("Could not verify memory seal; content was withheld")
                );
                let rendered = crate::output::render_why_json(&report);
                assert!(!rendered.contains(BODY));
                assert!(!rendered.contains(ROOT_BODY));
                assert!(!rendered.contains(root.as_str()));
            }
        }

        // A valid unsealed chain and a legacy row with no explicit root still
        // admit their bodies; stricter inspection does not rewrite either.
        let public_body = "Inspect the public release checklist.";
        let revision =
            insert_why_seal_memory(&conn, &workspace_id, 990, public_body, Some(&valid_root))?;
        let legacy = insert_why_seal_memory(&conn, &workspace_id, 991, public_body, None)?;
        conn.execute_raw(&format!(
            "UPDATE memories SET logical_id = NULL WHERE id = '{legacy}'"
        ))
        .map_err(|error| error.to_string())?;
        let before = conn
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        for memory_id in [revision, legacy] {
            let report =
                explain_memory_with_connection(&native_rule_why_options(&memory_id), &conn);
            assert!(report.found);
            assert!(report.error.is_none());
            assert!(report.seal.is_none());
            assert_eq!(report.content.as_deref(), Some(public_body));
        }
        assert_eq!(
            conn.logical_table_digests()
                .map_err(|error| error.to_string())?,
            before
        );
        Ok(())
    }

    const EVIDENCE_WHY_TEXT: &str =
        "The cache commits its transaction before publishing the new checksum.";

    fn evidence_why_fixture(
        producer_kind: EvidenceProducerKind,
    ) -> Result<(DbConnection, String, String, String), String> {
        let (conn, workspace_id, _) = native_rule_why_fixture()?;
        let session_id =
            crate::models::SessionId::from_uuid(uuid::Uuid::from_u128(0x8547_1001)).to_string();
        let evidence_id =
            crate::models::EvidenceId::from_uuid(uuid::Uuid::from_u128(0x8547_1002)).to_string();
        let content_hash = format!("blake3:{}", blake3::hash(EVIDENCE_WHY_TEXT.as_bytes()));
        conn.insert_session(
            &session_id,
            &CreateSessionInput {
                workspace_id: workspace_id.clone(),
                cass_session_id: "why-evidence-session".to_owned(),
                source_path: None,
                agent_name: None,
                model: None,
                started_at: None,
                ended_at: None,
                message_count: 1,
                token_count: None,
                content_hash: content_hash.clone(),
                metadata_json: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let (role, span_kind) = if producer_kind == EvidenceProducerKind::DocsBootstrap {
            ("docs_bootstrap", "file")
        } else {
            ("assistant", "message")
        };
        conn.insert_evidence_span(
            &evidence_id,
            &CreateEvidenceSpanInput {
                workspace_id: workspace_id.clone(),
                session_id: session_id.clone(),
                memory_id: None,
                producer_kind,
                cass_span_id: "why-evidence-span".to_owned(),
                span_kind: span_kind.to_owned(),
                start_line: 1,
                end_line: 1,
                start_byte: None,
                end_byte: None,
                role: Some(role.to_owned()),
                excerpt: EVIDENCE_WHY_TEXT.to_owned(),
                content_hash,
                metadata_json: None,
                inherited_redaction_classes: Vec::new(),
            },
        )
        .map_err(|error| error.to_string())?;
        Ok((conn, workspace_id, session_id, evidence_id))
    }

    fn assert_evidence_why_withheld(report: &WhyReport, evidence_id: &str) {
        assert_eq!(
            crate::output::render_why_json(report),
            crate::output::render_why_json(&WhyReport::not_found(evidence_id.to_owned())),
            "a withheld source must expose neither its body nor its provenance"
        );
    }

    #[test]
    fn why_evidence_obeys_explicit_workspace_for_direct_and_result_targets() -> TestResult {
        let (conn, _, _, evidence_id) = evidence_why_fixture(EvidenceProducerKind::CassImport)?;
        conn.insert_workspace(
            &crate::testing::wsp("evidencewhyforeign"),
            &CreateWorkspaceInput {
                path: "/why/foreign".to_owned(),
                name: None,
            },
        )
        .map_err(|error| error.to_string())?;
        for target in [evidence_id.clone(), format!("result:{evidence_id}")] {
            let options = native_rule_why_options(&target);
            let owner = explain_memory_for_workspace_with_connection(
                &options,
                &conn,
                Path::new("/why/native"),
            );
            assert!(
                owner.found,
                "the owning workspace must still explain evidence"
            );
            assert_eq!(owner.content.as_deref(), Some(EVIDENCE_WHY_TEXT));
            assert!(
                owner
                    .storage
                    .as_ref()
                    .is_some_and(|s| s.provenance_uri.is_some())
            );
            let unscoped = explain_memory_with_connection(&options, &conn);
            assert_eq!(
                crate::output::render_why_json(&owner),
                crate::output::render_why_json(&unscoped),
                "the legacy unscoped API remains store scoped"
            );
            for workspace in ["/why/foreign", "/why/missing"] {
                let denied = explain_memory_for_workspace_with_connection(
                    &options,
                    &conn,
                    Path::new(workspace),
                );
                assert_evidence_why_withheld(&denied, &evidence_id);
            }
        }
        Ok(())
    }

    #[test]
    fn why_evidence_revalidates_missing_and_mismatched_recorded_verdicts() -> TestResult {
        let (conn, workspace_id, _, evidence_id) =
            evidence_why_fixture(EvidenceProducerKind::CassImport)?;
        let options = native_rule_why_options(&evidence_id);
        let explain = || {
            explain_memory_for_workspace_with_connection(&options, &conn, Path::new("/why/native"))
        };
        let original = explain();
        assert!(original.found);
        let original_json = crate::output::render_why_json(&original);
        let hydrated = conn
            .get_evidence_span_with_session(&evidence_id, Some(&workspace_id))
            .map_err(|error| error.to_string())?
            .ok_or("evidence source missing")?;
        assert!(hydrated.recorded_verdict.is_some());
        assert!(hydrated.is_search_admitted(&workspace_id));

        conn.execute_raw(&format!(
            "DELETE FROM evidence_admission_verdicts WHERE evidence_span_id = '{evidence_id}'"
        ))
        .map_err(|error| error.to_string())?;
        assert_eq!(crate::output::render_why_json(&explain()), original_json);
        conn.backfill_evidence_admission_verdicts(Some(&workspace_id))
            .map_err(|error| error.to_string())?;
        let unrelated_binding = format!("blake3:{}", blake3::hash(b"unrelated-why-verdict"));
        conn.execute_raw(&format!(
            "UPDATE evidence_admission_verdicts SET verdict_binding = '{unrelated_binding}' WHERE evidence_span_id = '{evidence_id}'"
        ))
        .map_err(|error| error.to_string())?;
        assert_eq!(crate::output::render_why_json(&explain()), original_json);
        Ok(())
    }

    #[test]
    fn why_evidence_refuses_stale_denied_and_quarantined_sources() -> TestResult {
        for changes in [
            "security_policy_epoch = 0",
            "search_eligibility = 'denied', pack_eligibility = 'denied'",
            "search_eligibility = 'quarantined', pack_eligibility = 'quarantined'",
        ] {
            let (conn, _, _, evidence_id) = evidence_why_fixture(EvidenceProducerKind::CassImport)?;
            conn.execute_raw(&format!(
                "UPDATE evidence_spans SET {changes} WHERE id = '{evidence_id}'"
            ))
            .map_err(|error| error.to_string())?;
            let report = explain_memory_for_workspace_with_connection(
                &native_rule_why_options(&evidence_id),
                &conn,
                Path::new("/why/native"),
            );
            assert_evidence_why_withheld(&report, &evidence_id);
        }
        Ok(())
    }

    #[test]
    fn why_evidence_requires_the_live_owning_session_despite_a_recorded_verdict() -> TestResult {
        let (conn, workspace_id, session_id, evidence_id) =
            evidence_why_fixture(EvidenceProducerKind::CassImport)?;
        let options = native_rule_why_options(&evidence_id);
        let original = conn
            .get_evidence_span_with_session(&evidence_id, Some(&workspace_id))
            .map_err(|error| error.to_string())?
            .ok_or("evidence source missing")?;
        assert!(original.recorded_verdict.is_some());
        let foreign_id = crate::testing::wsp("evidencewhysession");
        conn.insert_workspace(
            &foreign_id,
            &CreateWorkspaceInput {
                path: "/why/foreign-session".to_owned(),
                name: None,
            },
        )
        .map_err(|error| error.to_string())?;
        conn.execute_raw(&format!(
            "UPDATE sessions SET workspace_id = '{foreign_id}' WHERE id = '{session_id}'"
        ))
        .map_err(|error| error.to_string())?;
        let moved = conn
            .get_evidence_span_with_session(&evidence_id, Some(&workspace_id))
            .map_err(|error| error.to_string())?
            .ok_or("retained evidence source missing")?;
        assert_eq!(moved.recorded_verdict, original.recorded_verdict);
        assert!(!moved.is_search_admitted(&workspace_id));
        assert_evidence_why_withheld(
            &explain_memory_for_workspace_with_connection(
                &options,
                &conn,
                Path::new("/why/native"),
            ),
            &evidence_id,
        );

        // Simulate an orphaned legacy row without deleting its retained body.
        conn.execute_raw("PRAGMA foreign_keys = OFF")
            .map_err(|error| error.to_string())?;
        conn.execute_raw(&format!("DELETE FROM sessions WHERE id = '{session_id}'"))
            .map_err(|error| error.to_string())?;
        let orphan = conn
            .get_evidence_span_with_session(&evidence_id, Some(&workspace_id))
            .map_err(|error| error.to_string())?
            .ok_or("the orphaned source must remain for the negative control")?;
        assert!(orphan.session.is_none());
        assert_evidence_why_withheld(
            &explain_memory_for_workspace_with_connection(
                &options,
                &conn,
                Path::new("/why/native"),
            ),
            &evidence_id,
        );
        Ok(())
    }

    #[test]
    fn why_evidence_keeps_native_derivation_sources_out_of_direct_inspection() -> TestResult {
        let (conn, workspace_id, session_id, evidence_id) =
            evidence_why_fixture(EvidenceProducerKind::DocsBootstrap)?;
        let span = conn
            .get_evidence_span(&evidence_id)
            .map_err(|error| error.to_string())?
            .ok_or("native evidence missing")?;
        let session = conn
            .get_session(&session_id)
            .map_err(|error| error.to_string())?
            .ok_or("native session missing")?;
        assert!(span.is_derivation_admitted_for_session(&workspace_id, &session));
        assert_evidence_why_withheld(
            &explain_memory_for_workspace_with_connection(
                &native_rule_why_options(&evidence_id),
                &conn,
                Path::new("/why/native"),
            ),
            &evidence_id,
        );
        Ok(())
    }

    #[test]
    fn why_native_rule_rejects_missing_malformed_deleted_and_foreign_workspace() -> TestResult {
        let (conn, _, rule_id) = native_rule_why_fixture()?;
        let options = native_rule_why_options(&rule_id);
        ensure(
            explain_memory_for_workspace_with_connection(&options, &conn, Path::new("/why/native"))
                .found,
            true,
            "owning workspace admits native rule",
        )?;
        let foreign_id = crate::testing::wsp("nativewhyforeign");
        conn.insert_workspace(
            &foreign_id,
            &CreateWorkspaceInput {
                path: "/why/foreign".to_owned(),
                name: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let denied = explain_memory_for_workspace_with_connection(
            &options,
            &conn,
            Path::new("/why/foreign"),
        );
        ensure(
            denied.found,
            false,
            "different workspace withholds native rule",
        )?;
        ensure(denied.content.is_none(), true, "foreign rule body withheld")?;
        ensure(
            denied.entity.is_none(),
            true,
            "foreign rule metadata withheld",
        )?;
        for target in [
            "rule_invalid".to_owned(),
            format!("result:{}", canonical_rule_id(2)),
        ] {
            let absent = explain_memory_with_connection(&native_rule_why_options(&target), &conn);
            ensure(absent.found, false, "malformed or absent native target")?;
            ensure(
                absent.error.is_none(),
                true,
                "absence is not a storage error",
            )?;
        }
        conn.execute_raw(&format!(
            "UPDATE procedural_rules SET tombstoned_at = '2026-09-25T00:00:00Z' WHERE id = '{rule_id}'"
        ))
        .map_err(|error| error.to_string())?;
        let deleted = explain_memory_with_connection(&options, &conn);
        ensure(deleted.found, false, "deleted rule is not resurrected")?;
        ensure(
            deleted.content.is_none(),
            true,
            "deleted rule body withheld",
        )
    }

    #[test]
    fn why_native_rule_explains_replacement_and_invalid_scope_without_admission() -> TestResult {
        let (conn, workspace_id, rule_id) = native_rule_why_fixture()?;
        let options = native_rule_why_options(&rule_id);
        let initial = explain_memory_with_connection(&options, &conn);
        let initial_revision = initial
            .entity
            .as_ref()
            .ok_or("native entity")?
            .revision
            .clone();
        conn.execute_raw(&format!(
            "UPDATE procedural_rules SET scope = 'file_pattern', scope_pattern = '../escape.txt' WHERE id = '{rule_id}'"
        ))
        .map_err(|error| error.to_string())?;
        let invalid_scope = explain_memory_with_connection(&options, &conn);
        ensure(
            invalid_scope.found,
            true,
            "invalid scope remains explainable",
        )?;
        ensure(
            invalid_scope
                .selection
                .as_ref()
                .ok_or("rule selection")?
                .is_active,
            false,
            "invalid scope is ineligible",
        )?;
        ensure(
            invalid_scope.entity.as_ref().ok_or("rule entity")?.details["scope"]["patternPosture"]
                .as_str(),
            Some("invalid"),
            "invalid scope posture",
        )?;
        let replacement_id = canonical_rule_id(3);
        conn.insert_procedural_rule(
            &replacement_id,
            &CreateProceduralRuleInput {
                workspace_id,
                content: "Use the updated release checklist.".to_owned(),
                confidence: 0.9,
                utility: 0.7,
                importance: 0.6,
                trust_class: "human_explicit".to_owned(),
                scope: "workspace".to_owned(),
                scope_pattern: None,
                maturity: "candidate".to_owned(),
                protected: false,
                source_memory_ids: Vec::new(),
                tags: Vec::new(),
            },
        )
        .map_err(|error| error.to_string())?;
        conn.execute_raw(&format!(
            "UPDATE procedural_rules SET maturity = 'superseded', superseded_by = '{replacement_id}' WHERE id = '{rule_id}'"
        ))
        .map_err(|error| error.to_string())?;
        let replaced = explain_memory_with_connection(&options, &conn);
        ensure(
            replaced.found,
            true,
            "replacement leaves old rule explainable",
        )?;
        ensure(
            replaced.lifecycle.as_ref().ok_or("rule lifecycle")?.status,
            "superseded",
            "superseded lifecycle",
        )?;
        ensure(
            replaced
                .selection
                .as_ref()
                .ok_or("rule selection")?
                .is_active,
            false,
            "replaced rule is ineligible",
        )?;
        let entity = replaced.entity.as_ref().ok_or("rule entity")?;
        ensure(
            entity.id.as_str(),
            rule_id.as_str(),
            "replacement does not change requested identity",
        )?;
        ensure(
            entity.details["lifecycle"]["supersededBy"].as_str(),
            Some(replacement_id.as_str()),
            "verified replacement identity",
        )?;
        ensure(
            entity.revision != initial_revision,
            true,
            "native lifecycle and scope affect revision",
        )
    }

    #[test]
    fn why_native_rule_provenance_withholds_foreign_and_noncurrent_sources() -> TestResult {
        let (conn, workspace_id, rule_id) = native_rule_why_fixture()?;
        let foreign_workspace = crate::testing::wsp("nativewhysourceforeign");
        conn.insert_workspace(
            &foreign_workspace,
            &CreateWorkspaceInput {
                path: "/why/source-foreign".to_owned(),
                name: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let live_id = canonical_memory_id(11);
        let foreign_id = canonical_memory_id(12);
        let expired_id = canonical_memory_id(13);
        let replaced_id = canonical_memory_id(14);
        let deleted_id = canonical_memory_id(15);
        for id in [
            &live_id,
            &foreign_id,
            &expired_id,
            &replaced_id,
            &deleted_id,
        ] {
            conn.insert_memory(
                id,
                &CreateMemoryInput {
                    workspace_id: if id == &foreign_id {
                        foreign_workspace.clone()
                    } else {
                        workspace_id.clone()
                    },
                    level: "episodic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "Never disclose this source body from native rule why.".to_owned(),
                    workflow_id: None,
                    confidence: 0.7,
                    utility: 0.5,
                    importance: 0.5,
                    provenance_uri: Some("file:/Users/alice/private/source.txt".to_owned()),
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: Some("2020-01-01T00:00:00Z".to_owned()),
                    valid_to: (id == &expired_id).then(|| "2020-01-02T00:00:00Z".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
            conn.execute_raw(&format!(
                "INSERT INTO rule_source_memories (rule_id, memory_id) VALUES ('{rule_id}', '{id}')"
            ))
            .map_err(|error| error.to_string())?;
        }
        conn.mark_memory_superseded(&replaced_id, "2020-01-03T00:00:00Z")
            .map_err(|error| error.to_string())?;
        conn.execute_raw(&format!(
            "UPDATE memories SET tombstoned_at = '2020-01-03T00:00:00Z' WHERE id = '{deleted_id}'"
        ))
        .map_err(|error| error.to_string())?;
        let report = explain_memory_with_connection(&native_rule_why_options(&rule_id), &conn);
        ensure(
            report.found,
            true,
            "native rule remains explainable with unavailable sources",
        )?;
        let entity = report.entity.as_ref().ok_or("native entity")?;
        ensure(
            entity.details["provenance"]["sourceMemories"].clone(),
            serde_json::json!([{ "id": live_id, "uri": format!("ee://memory/{live_id}") }]),
            "only admitted source metadata",
        )?;
        ensure(
            entity.details["provenance"]["unavailableSourceCount"].as_u64(),
            Some(4),
            "unavailable source count",
        )?;
        ensure(
            entity.details["admission"]["lineageValid"].as_bool(),
            Some(false),
            "foreign lineage denies admission",
        )?;
        ensure(
            report.selection.as_ref().ok_or("rule selection")?.is_active,
            false,
            "foreign lineage cannot authorize rule",
        )?;
        let public = format!("{report:?}");
        for withheld in [
            foreign_id.as_str(),
            expired_id.as_str(),
            replaced_id.as_str(),
            deleted_id.as_str(),
            "/Users/alice",
            "Never disclose this source body",
        ] {
            ensure(
                public.contains(withheld),
                false,
                "unavailable source content and metadata withheld",
            )?;
        }
        Ok(())
    }

    #[test]
    fn why_evidence_freshness_degradation_redacts_provenance_detail_and_repair() -> TestResult {
        let secret = "AbCDefGhIjKlMnOpQrStUvWxYz0123456789abCDefGhIj";
        let freshness = EvidenceFreshness {
            status: EvidenceFreshnessStatus::MissingSource,
            provenance_uri: Some(
                "file:/Users/jemanuel/projects/eidetic_engine_cli/CLOSE_THE_GAP_PLAN.md#L1186"
                    .to_string(),
            ),
            detail: format!(
                "Referenced provenance file /Users/jemanuel/projects/eidetic_engine_cli/CLOSE_THE_GAP_PLAN.md is missing; token={secret}."
            ),
            repair: Some(format!(
                "Restore /Users/jemanuel/projects/eidetic_engine_cli/CLOSE_THE_GAP_PLAN.md with token={secret}."
            )),
        };

        let degradation = why_evidence_freshness_degradation("mem_test", &freshness)
            .ok_or("expected freshness degradation")?;

        ensure(
            degradation.message.contains("[REDACTED_PATH]"),
            true,
            "message path placeholder",
        )?;
        ensure(
            degradation.message.contains("[REDACTED:token]"),
            true,
            "message token placeholder",
        )?;
        ensure(
            degradation.message.contains("/Users/jemanuel"),
            false,
            "message raw path leak",
        )?;
        ensure(
            degradation.message.contains(secret),
            false,
            "message raw token leak",
        )?;
        let repair = degradation
            .repair
            .as_deref()
            .ok_or("expected redacted repair")?;
        ensure(
            repair.contains("[REDACTED_PATH]"),
            true,
            "repair path placeholder",
        )?;
        ensure(
            repair.contains("[REDACTED:token]"),
            true,
            "repair token placeholder",
        )?;
        ensure(
            repair.contains("/Users/jemanuel"),
            false,
            "repair raw path leak",
        )
    }

    #[test]
    fn selection_score_computation() -> TestResult {
        let score = compute_selection_score(0.8, 0.6, 0.7);
        let expected = 0.5 * 0.8 + 0.3 * 0.6 + 0.2 * 0.7;
        ensure((score - expected).abs() < 0.001, true, "score computation")
    }

    #[test]
    fn explain_memory_emits_team_provenance_for_peer_human_attested() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let workspace_id = "wsp_00000000000000000000001077";
        let memory_id = "mem_00000000000000000000001077";
        let connection =
            crate::db::DbConnection::open_file(&database_path).map_err(|e| e.to_string())?;
        connection.migrate().map_err(|e| e.to_string())?;
        connection
            .insert_workspace(
                workspace_id,
                &CreateWorkspaceInput {
                    path: temp.path().display().to_string(),
                    name: Some("why team provenance".to_owned()),
                },
            )
            .map_err(|e| e.to_string())?;
        connection
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "Teammate analysis of the checkout.".to_owned(),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.7,
                    importance: 0.6,
                    provenance_uri: Some("evt_team_origin_analysts_0001".to_owned()),
                    trust_class: "peer_human_attested".to_owned(),
                    trust_subclass: Some(
                        "agent:Analysts; produced_at=2026-08-16T00:00:00Z; project=acme-analysis; origin_trust=agent_assertion"
                            .to_owned(),
                    ),
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|e| e.to_string())?;
        drop(connection);

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id,
            confidence_threshold: 0.5,
        });
        let provenance = report
            .team_provenance
            .as_ref()
            .ok_or("expected teamProvenance on teammate memory")?;
        ensure(
            provenance.member_display_name.as_str(),
            "Analysts",
            "member display name",
        )?;
        ensure(
            provenance.origin_trust_class,
            "agent_assertion",
            "origin trust class",
        )?;
        ensure(
            provenance.project_name.as_deref().unwrap_or(""),
            "acme-analysis",
            "project name",
        )?;
        ensure(
            provenance.produced_at.as_str(),
            "2026-08-16T00:00:00Z",
            "produced at",
        )?;
        let elevation = report
            .elevation
            .as_ref()
            .ok_or("expected elevation on teammate memory")?;
        ensure(
            elevation.to_trust_class,
            "peer_human_attested",
            "elevated trust class",
        )?;
        ensure(
            elevation.from_trust_class,
            "agent_assertion",
            "origin declared trust class",
        )?;
        ensure(
            elevation.reason.contains("signed origin event"),
            true,
            "elevation names the signed origin",
        )?;
        ensure(
            elevation.origin_event_id.as_deref(),
            Some("evt_team_origin_analysts_0001"),
            "origin event id",
        )?;
        let json = crate::output::render_why_json(&report);
        ensure(
            json.contains("\"teamProvenance\""),
            true,
            "why JSON must carry teamProvenance",
        )?;
        ensure(json.contains("Analysts"), true, "why JSON member name")?;
        ensure(
            json.contains("\"elevation\""),
            true,
            "why JSON must carry elevation",
        )?;
        ensure(
            json.contains("peer_human_attested"),
            true,
            "why JSON elevation trust class",
        )
    }

    #[test]
    fn explain_memory_attaches_hits_role_scores_from_graph_snapshot() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let workspace_id = "wsp_00000000000000000000001001";
        let memory_id = "mem_00000000000000000000001001";
        let connection =
            crate::db::DbConnection::open_file(&database_path).map_err(|e| e.to_string())?;
        connection.migrate().map_err(|e| e.to_string())?;
        connection
            .insert_workspace(
                workspace_id,
                &CreateWorkspaceInput {
                    path: temp.path().display().to_string(),
                    name: Some("why HITS".to_owned()),
                },
            )
            .map_err(|e| e.to_string())?;
        connection
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "Hub memory orients a dependency map.".to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.8,
                    importance: 0.7,
                    provenance_uri: None,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: Some("2026-05-20T00:00:00Z".to_owned()),
                    valid_to: None,
                },
            )
            .map_err(|e| e.to_string())?;
        connection
            .insert_graph_snapshot(
                "gsnap_0000000000000000000001001",
                &CreateGraphSnapshotInput {
                    workspace_id: workspace_id.to_owned(),
                    snapshot_version: 7,
                    schema_version: "ee.graph.snapshot.v1".to_owned(),
                    graph_type: GraphSnapshotType::MemoryLinks,
                    node_count: 3,
                    edge_count: 2,
                    metrics_json: serde_json::json!({
                        "nodes": [
                            {
                                "memoryId": memory_id,
                                "pagerank": 0.2,
                                "betweenness": 0.1,
                                "hub": 0.9,
                                "authority": 0.2
                            },
                            {
                                "memoryId": "mem_00000000000000000000001002",
                                "pagerank": 0.8,
                                "betweenness": 0.2,
                                "hub": 0.1,
                                "authority": 0.8
                            },
                            {
                                "memoryId": "mem_00000000000000000000001003",
                                "pagerank": 0.4,
                                "betweenness": 0.3,
                                "hub": 0.3,
                                "authority": 0.4
                            }
                        ],
                        "edges": []
                    })
                    .to_string(),
                    content_hash: "blake3:why-hits".to_owned(),
                    source_generation: 11,
                    expires_at: None,
                },
            )
            .map_err(|e| e.to_string())?;
        drop(connection);

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });

        let graph = report
            .graph_retrieval
            .as_ref()
            .ok_or_else(|| "why should include graph retrieval features".to_owned())?;
        let hits = graph
            .hits
            .as_ref()
            .ok_or_else(|| "why should include HITS scores".to_owned())?;
        ensure(
            hits.schema,
            crate::graph::hits::HITS_REPORT_SCHEMA_V1,
            "schema",
        )?;
        ensure(hits.role_label, "hub", "role label")?;
        ensure(hits.hub.rank, Some(1_usize), "hub rank")?;
        ensure(hits.hub.percentile, Some(1.0), "hub percentile")?;
        ensure(hits.authority.rank, Some(3_usize), "authority rank")?;
        ensure(hits.authority.percentile, Some(0.0), "authority percentile")?;
        ensure(graph.hub_score, 1.0, "top-level hub score")?;
        ensure(graph.authority_score, 0.25, "top-level authority score")
    }

    #[test]
    fn agent_profile_selection_explanation_reports_counts_and_cap() -> TestResult {
        let explanation = agent_profile_selection_explanation(
            "FrostyMoose".to_string(),
            AgentContextProfileCounts::new(20, 1, 3),
            "2026-05-16T01:12:00Z".to_string(),
        );

        ensure(
            explanation.schema,
            AGENT_CONTEXT_PROFILE_SCHEMA_V1,
            "schema",
        )?;
        ensure(explanation.helpful_count, 20, "helpful count")?;
        ensure(explanation.harmful_count, 1, "harmful count")?;
        ensure(explanation.ignored_count, 3, "ignored count")?;
        ensure(explanation.observed_outcomes, 24, "observed outcomes")?;
        ensure(explanation.cold_start, false, "cold start")?;
        ensure(
            explanation.bias.abs() <= AGENT_PROFILE_BIAS_CAP,
            true,
            "bias cap",
        )?;
        ensure(
            explanation.cold_start_threshold,
            AGENT_PROFILE_COLD_START_OUTCOMES,
            "cold start threshold",
        )
    }

    #[test]
    fn result_target_resolves_to_search_doc_id() -> TestResult {
        ensure(
            resolve_why_memory_id("result:mem_00000000000000000000000001"),
            "mem_00000000000000000000000001",
            "result target",
        )
    }

    #[test]
    fn result_source_repair_strings_are_actionable_after_bd_11pjb() -> TestResult {
        // bd-38fob (slice of bd-11pjb): every variant's repair hint must be
        // runnable verbatim. Pin the actionable classification so future
        // edits do not silently reintroduce <metavar> templates.
        for source in [
            WhyResultDocumentSource::Memory,
            WhyResultDocumentSource::Session,
            WhyResultDocumentSource::Artifact,
            WhyResultDocumentSource::CurationCandidate,
            WhyResultDocumentSource::Unknown,
        ] {
            let repair = source.repair();
            ensure(
                crate::core::degraded_honesty::classify_repair_command(repair),
                crate::core::degraded_honesty::RepairCommandKind::Actionable,
                &format!("repair for {source:?} should be Actionable"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn result_target_classifies_non_memory_sources() -> TestResult {
        ensure(
            resolve_why_target("result:sess_00000000000000000000000001")
                .unsupported_result_source(),
            Some(WhyResultDocumentSource::Session),
            "session result target",
        )?;
        ensure(
            resolve_why_target("result:art_00000000000000000000000001").unsupported_result_source(),
            Some(WhyResultDocumentSource::Artifact),
            "artifact result target",
        )?;
        ensure(
            resolve_why_target("result:curate_0000000000000000000001").unsupported_result_source(),
            Some(WhyResultDocumentSource::CurationCandidate),
            "curation candidate result target",
        )?;
        ensure(
            resolve_why_target("result:mem_00000000000000000000000001").unsupported_result_source(),
            None,
            "memory result target",
        )
    }

    #[test]
    fn empty_result_target_stays_queryable_for_not_found_errors() -> TestResult {
        ensure(
            resolve_why_memory_id("result:"),
            "result:",
            "empty result target",
        )
    }

    #[test]
    fn determine_origin_for_explicit_memory() -> TestResult {
        let origin = determine_origin("human_explicit");
        ensure(
            origin.contains("ee remember"),
            true,
            "human_explicit origin mentions ee remember",
        )
    }

    #[test]
    fn determine_origin_for_cass_import() -> TestResult {
        let origin = determine_origin("cass_evidence");
        ensure(
            origin.contains("CASS"),
            true,
            "cass_evidence origin mentions CASS",
        )
    }

    #[test]
    fn found_report_can_carry_pack_selection() -> TestResult {
        let selection = PackSelectionExplanation {
            pack_id: "pack_00000000000000000000000001".to_string(),
            query: "prepare release".to_string(),
            profile: "compact".to_string(),
            rank: 1,
            section: "procedural_rules".to_string(),
            estimated_tokens: 8,
            relevance: 0.91,
            utility: 0.8,
            attempt_family_multiplicity: None,
            why: "selected because it matches the release task".to_string(),
            pack_hash: "hash".to_string(),
            ledger_hash: None,
            ledger_status: "missing".to_string(),
            ledger_storage: serde_json::json!({"mode": "missing"}),
            selected_at: "2026-04-29T12:00:00Z".to_string(),
        };
        let report = build_report(
            "mem_00000000000000000000000001",
            StorageExplanation {
                origin: "Explicitly remembered via `ee remember`".to_string(),
                trust_class: "human_explicit".to_string(),
                trust_subclass: None,
                provenance_uri: None,
                workflow_id: None,
                created_at: "2026-04-29T12:00:00Z".to_string(),
                valid_from: None,
                valid_to: None,
                validity_status: "unknown".to_string(),
                validity_window_kind: "unbounded".to_string(),
            },
            RetrievalExplanation {
                confidence: 0.9,
                utility: 0.8,
                importance: 0.7,
                tags: Vec::new(),
                level: "procedural".to_string(),
                kind: "rule".to_string(),
            },
            ReportSelectionInputs {
                is_active: true,
                selection_score: 0.83,
                above_threshold: true,
                latest_pack_selection: Some(selection),
                lifecycle: LifecycleExplanation {
                    status: "active",
                    tombstoned_at: None,
                    tombstoned_reason: None,
                },
                contradictions: Vec::new(),
                links: Vec::new(),
                history: None,
                rationale_traces: Vec::new(),
                verification_evidence: Vec::new(),
                coordination_fallback_evidence: Vec::new(),
                attestation_manifest: None,
                graph_retrieval: Some(graph_retrieval_unavailable(
                    "wsp_01234567890123456789012345",
                    "graph_snapshot_missing",
                    "medium",
                    "No persisted graph snapshot exists for feature enrichment.".to_string(),
                    "ee graph centrality-refresh",
                    &[],
                    &[],
                )),
                load_bearing: None,
                degraded: Vec::new(),
                agent_profile: None,
                dedup_link: None,
                seal: None,
            },
        );

        ensure(report.found, true, "found")?;
        ensure(
            report
                .selection
                .and_then(|selection| selection.latest_pack_selection)
                .map(|selection| selection.rank),
            Some(1),
            "pack rank",
        )
    }

    #[test]
    fn explain_memory_includes_linked_verification_evidence() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let memory_id = "mem_00000000000000000000001005";
        let evidence = crate::models::sample_verification_evidence_records()
            .into_iter()
            .next()
            .ok_or("sample evidence exists")?;
        let record_report = crate::core::verify::record_verification_evidence(
            crate::core::verify::VerificationRecordOptions {
                database_path: &database_path,
                workspace_path: temp.path(),
                target_type: "memory",
                target_id: memory_id,
                actor: Some("codex:test"),
                evidence: evidence.clone(),
            },
        )
        .map_err(|error| error.to_string())?;

        let connection = crate::db::DbConnection::open_file(&database_path)
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory(
                memory_id,
                &crate::db::CreateMemoryInput {
                    workspace_id: record_report.workspace_id,
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: "Run verification gates before closing beads.".to_owned(),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.7,
                    importance: 0.6,
                    provenance_uri: None,
                    trust_class: "agent_assertion".to_owned(),
                    trust_subclass: None,
                    tags: vec!["verification".to_owned()],
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|error| error.to_string())?;

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });

        ensure(report.found, true, "why found memory")?;
        ensure(
            report.verification_evidence.len(),
            1_usize,
            "verification evidence count",
        )?;
        ensure(
            report.verification_evidence[0].verification_id.as_str(),
            evidence.verification_id.as_str(),
            "verification id",
        )
    }

    #[test]
    fn explain_memory_includes_linked_coordination_fallback_evidence() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        let ledger_dir = database_path
            .parent()
            .ok_or("database path should have parent")?;
        std::fs::create_dir_all(ledger_dir).map_err(|error| error.to_string())?;
        let conn = DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        let workspace_id = "wsp_00000000000000000000001004";
        let memory_id = "mem_00000000000000000000001004";
        conn.insert_workspace(
            workspace_id,
            &CreateWorkspaceInput {
                path: temp.path().display().to_string(),
                name: Some("coordination-fallback-why".to_string()),
            },
        )
        .map_err(|error| error.to_string())?;
        conn.insert_memory(
            memory_id,
            &crate::db::CreateMemoryInput {
                workspace_id: workspace_id.to_string(),
                level: "procedural".to_string(),
                kind: "rule".to_string(),
                content: "Preserve coordination fallback evidence for handoff.".to_string(),
                workflow_id: Some("bd-1zb7k.13.2".to_string()),
                confidence: 0.8,
                utility: 0.7,
                importance: 0.6,
                provenance_uri: None,
                trust_class: "agent_assertion".to_string(),
                trust_subclass: None,
                tags: Vec::new(),
                valid_from: None,
                valid_to: None,
            },
        )
        .map_err(|error| error.to_string())?;

        let matched = serde_json::json!({
            "schema": COORDINATION_FALLBACK_LEDGER_RECORD_SCHEMA_V1,
            "contentHash": "blake3:matched",
            "evidence": {
                "schema": COORDINATION_FALLBACK_EVIDENCE_SCHEMA_V1,
                "evidenceId": "coord_fallback_why_01",
                "capturedAt": "2026-05-16T21:06:00Z",
                "status": "blocked",
                "source": {
                    "kind": "agent_mail",
                    "sourceId": "file:///Users/alice/private/agent-mail.jsonl?api_key=redaction-fixture"
                },
                "reasonCode": "agent_mail_transport_unavailable",
                "summary": {
                    "text": "raw summary text must not enter why",
                    "contentHash": "blake3:summary",
                    "redacted": true
                },
                "links": {
                    "beadIds": ["bd-1zb7k.13.2"],
                    "verificationIds": ["rch_cmd_test"],
                    "supportBundleIds": ["bundle_01"]
                },
                "fallbackAction": {
                    "kind": "record_only",
                    "summary": "Preserve redacted fallback evidence.",
                    "command": null,
                    "manualStep": null
                },
                "redaction": {
                    "rawInboxIncluded": false,
                    "rawLogIncluded": false,
                    "secretScanApplied": true,
                    "pathPolicy": "labels_only"
                },
                "producer": {
                    "schema": "ee.producer.metadata.v1",
                    "sourceSystem": "coordination_fallback",
                    "identity": {"status": "unknown", "agentName": null, "harness": null, "model": null},
                    "run": {"runId": "coord-fallback-test", "sessionId": null, "workspaceFingerprint": "repo:test"},
                    "observedAt": "2026-05-16T21:06:00Z"
                }
            }
        });
        let unmatched = serde_json::json!({
            "schema": COORDINATION_FALLBACK_LEDGER_RECORD_SCHEMA_V1,
            "contentHash": "blake3:unmatched",
            "evidence": {
                "schema": COORDINATION_FALLBACK_EVIDENCE_SCHEMA_V1,
                "evidenceId": "coord_fallback_why_02",
                "capturedAt": "2026-05-16T21:07:00Z",
                "status": "unavailable",
                "source": {"kind": "beads", "sourceId": "beads-local"},
                "reasonCode": "beads_snapshot_stale",
                "summary": {"text": "unmatched", "contentHash": "blake3:summary2", "redacted": true},
                "links": {"beadIds": ["bd-unrelated"], "verificationIds": [], "supportBundleIds": []},
                "fallbackAction": {"kind": "record_only", "summary": "Preserve.", "command": null, "manualStep": null},
                "redaction": {
                    "rawInboxIncluded": false,
                    "rawLogIncluded": false,
                    "secretScanApplied": true,
                    "pathPolicy": "labels_only"
                }
            }
        });
        std::fs::write(
            ledger_dir.join(COORDINATION_FALLBACK_LEDGER_FILE),
            format!("{matched}\n{unmatched}\n"),
        )
        .map_err(|error| error.to_string())?;

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });

        ensure(report.found, true, "why found memory")?;
        ensure(
            report.coordination_fallback_evidence.len(),
            1_usize,
            "coordination fallback evidence count",
        )?;
        let fallback = &report.coordination_fallback_evidence[0];
        ensure(
            fallback.evidence_id.as_str(),
            "coord_fallback_why_01",
            "linked evidence id",
        )?;
        ensure(
            fallback.linked_bead_ids.clone(),
            vec!["bd-1zb7k.13.2".to_string()],
            "linked bead ids",
        )?;
        ensure(
            fallback.content_hash.as_str(),
            "blake3:matched",
            "content hash",
        )
    }

    #[test]
    fn explain_memory_redacts_stored_memory_provenance_uri() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let conn = DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        conn.insert_workspace(
            "wsp_00000000000000000000001005",
            &CreateWorkspaceInput {
                path: temp.path().display().to_string(),
                name: Some("why-redaction".to_string()),
            },
        )
        .map_err(|error| error.to_string())?;
        conn.insert_memory(
            "mem_00000000000000000000001005",
            &crate::db::CreateMemoryInput {
                workspace_id: "wsp_00000000000000000000001005".to_string(),
                level: "procedural".to_string(),
                kind: "rule".to_string(),
                content: "Do not leak stored provenance in why output.".to_string(),
                workflow_id: None,
                confidence: 0.8,
                utility: 0.7,
                importance: 0.6,
                provenance_uri: Some(
                    concat!(
                        "file:///Users/alice/private/repo/notes.md?",
                        "api",
                        "_key=redaction-fixture"
                    )
                    .to_string(),
                ),
                trust_class: "human_explicit".to_string(),
                trust_subclass: None,
                tags: Vec::new(),
                valid_from: None,
                valid_to: None,
            },
        )
        .map_err(|error| error.to_string())?;

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id: "mem_00000000000000000000001005",
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });
        let provenance = report
            .storage
            .as_ref()
            .and_then(|storage| storage.provenance_uri.as_deref())
            .ok_or_else(|| "stored memory provenance present".to_string())?;

        ensure(
            provenance.contains("/Users/alice"),
            false,
            "stored provenance path redacted",
        )?;
        ensure(
            provenance.contains("[REDACTED_PATH]"),
            true,
            "stored provenance path placeholder",
        )?;
        ensure(
            provenance.contains("redaction-fixture"),
            false,
            "stored provenance secret value redacted",
        )?;
        ensure(
            provenance.contains("[REDACTED:"),
            true,
            "stored provenance secret placeholder",
        )
    }

    #[test]
    fn explain_memory_redacts_history_details_without_mutating_audit_row() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let conn = DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        let workspace_id = "wsp_00000000000000000000001006";
        let memory_id = "mem_00000000000000000000001006";
        conn.insert_workspace(
            workspace_id,
            &CreateWorkspaceInput {
                path: temp.path().display().to_string(),
                name: Some("why-history-redaction".to_string()),
            },
        )
        .map_err(|error| error.to_string())?;
        conn.insert_memory(
            memory_id,
            &crate::db::CreateMemoryInput {
                workspace_id: workspace_id.to_string(),
                level: "procedural".to_string(),
                kind: "rule".to_string(),
                content: "History details are redacted at the why surface.".to_string(),
                workflow_id: None,
                confidence: 0.8,
                utility: 0.7,
                importance: 0.6,
                provenance_uri: None,
                trust_class: "human_explicit".to_string(),
                trust_subclass: None,
                tags: Vec::new(),
                valid_from: None,
                valid_to: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let raw_details = serde_json::json!({
            "schema": "ee.audit.memory_create.v1",
            "provenanceUri": concat!(
                "file:///Users/alice/private/repo/notes.md?",
                "api",
                "_key=redaction-fixture"
            ),
            "nested": {
                "reason": "reviewed /Volumes/USBNVME16TB/private/session.jsonl"
            },
            "safe": "cass://session/public#L1"
        })
        .to_string();
        conn.insert_audit(
            &crate::testing::audit("whyhist"),
            &crate::db::CreateAuditInput {
                workspace_id: Some(workspace_id.to_string()),
                actor: Some("test-agent".to_string()),
                action: crate::db::audit_actions::MEMORY_CREATE.to_string(),
                target_type: Some("memory".to_string()),
                target_id: Some(memory_id.to_string()),
                details: Some(raw_details.clone()),
            },
        )
        .map_err(|error| error.to_string())?;

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });
        let details = report
            .history
            .as_ref()
            .and_then(|history| history.entries.first())
            .and_then(|entry| entry.details.as_deref())
            .ok_or_else(|| "why history details present".to_string())?;

        ensure(
            details.contains("/Users/alice") || details.contains("/Volumes/USBNVME16TB"),
            false,
            "why history details path redacted",
        )?;
        ensure(
            details.contains("redaction-fixture"),
            false,
            "why history details secret value redacted",
        )?;
        ensure(
            details.contains("[REDACTED_PATH]"),
            true,
            "why history details path placeholder",
        )?;
        ensure(
            details.contains("[REDACTED:"),
            true,
            "why history details secret placeholder",
        )?;
        ensure(
            details.contains("cass://session/public#L1"),
            true,
            "safe cass source remains visible",
        )?;

        let raw_audit_details = conn
            .list_audit_by_target("memory", memory_id, None)
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|entry| entry.action == crate::db::audit_actions::MEMORY_CREATE)
            .and_then(|entry| entry.details)
            .ok_or_else(|| "raw memory-create audit details present".to_string())?;
        ensure(
            raw_audit_details,
            raw_details,
            "raw audit details preserved",
        )
    }

    #[test]
    fn explain_memory_seeded_remains_read_only() -> TestResult {
        fn run_seeded(seed: u64) -> Result<(), String> {
            let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
            let database_path = temp.path().join(".ee").join("ee.db");
            std::fs::create_dir_all(
                database_path
                    .parent()
                    .ok_or("database path should have parent")?,
            )
            .map_err(|error| error.to_string())?;
            let workspace_id = "wsp_00000000000000000000000001";
            let memory_id = "mem_00000000000000000000000001";
            let connection = crate::db::DbConnection::open_file(&database_path)
                .map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    workspace_id,
                    &crate::db::CreateWorkspaceInput {
                        path: temp.path().display().to_string(),
                        name: Some("why-seeded".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            connection
                .insert_memory(
                    memory_id,
                    &crate::db::CreateMemoryInput {
                        workspace_id: workspace_id.to_owned(),
                        level: "procedural".to_owned(),
                        kind: "rule".to_owned(),
                        content: "Use seeded why audit IDs in replay tests.".to_owned(),
                        workflow_id: None,
                        confidence: 0.8,
                        utility: 0.7,
                        importance: 0.6,
                        provenance_uri: None,
                        trust_class: "agent_assertion".to_owned(),
                        trust_subclass: None,
                        tags: Vec::new(),
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;

            let mut determinism = Deterministic::from_seed(seed);
            let report = explain_memory_seeded(
                &WhyOptions {
                    database_path: &database_path,
                    memory_id,
                    confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
                },
                &mut determinism,
            );

            ensure(report.found, true, "why found memory")?;
            let audits = connection
                .list_audit_by_target("memory", memory_id, None)
                .map_err(|error| error.to_string())?;
            let why_audit_count = audits
                .iter()
                .filter(|entry| entry.action == crate::db::audit_actions::WHY_INSPECTED)
                .count();
            ensure(why_audit_count, 0_usize, "why audit row count")?;
            Ok(())
        }

        run_seeded(45_001)?;
        run_seeded(45_001)?;
        run_seeded(45_002)
    }

    #[test]
    fn why_projection_stays_consistent_across_concurrent_writer_commit() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let workspace_id = "wsp_00000000000000000000000031";
        let memory_id = "mem_00000000000000000000000031";
        let writer =
            crate::db::DbConnection::open_file(&database_path).map_err(|e| e.to_string())?;
        writer.migrate().map_err(|e| e.to_string())?;
        writer
            .insert_workspace(
                workspace_id,
                &CreateWorkspaceInput {
                    path: temp.path().display().to_string(),
                    name: Some("why-snapshot".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        writer
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: "snapshot content before writer commit".to_owned(),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.7,
                    importance: 0.6,
                    provenance_uri: None,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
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
        let options = WhyOptions {
            database_path: &database_path,
            memory_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        };
        let before = explain_memory_with_connection(&options, connection);
        ensure(
            before.content,
            Some("snapshot content before writer commit".to_owned()),
            "why snapshot initial content",
        )?;

        writer
            .execute_raw(
                "UPDATE memories SET content = 'content committed by concurrent writer' \
                 WHERE id = 'mem_00000000000000000000000031'",
            )
            .map_err(|error| error.to_string())?;

        let during = explain_memory_with_connection(&options, connection);
        ensure(
            during.content,
            Some("snapshot content before writer commit".to_owned()),
            "why snapshot excludes concurrent commit",
        )?;
        snapshot.commit().map_err(|error| error.to_string())?;

        let after = explain_memory(&options);
        ensure(
            after.content,
            Some("content committed by concurrent writer".to_owned()),
            "new why snapshot observes concurrent commit",
        )
    }

    #[test]
    fn explain_memory_attaches_revision_lineage_for_revised_memory() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        std::fs::write(
            temp.path().join(".ee").join("config.toml"),
            "[graph.feature.revision_dominance]\nenabled = true\n",
        )
        .map_err(|error| error.to_string())?;
        let original_id = "mem_00000000000000000000001007";
        let workspace_id = "wsp_00000000000000000000001007";
        let connection =
            crate::db::DbConnection::open_file(&database_path).map_err(|e| e.to_string())?;
        connection.migrate().map_err(|e| e.to_string())?;
        connection
            .insert_workspace(
                workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: temp.path().display().to_string(),
                    name: Some("why-revision-lineage".to_owned()),
                },
            )
            .map_err(|e| e.to_string())?;
        connection
            .insert_memory(
                original_id,
                &crate::db::CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "Revision lineage starts here.".to_owned(),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.7,
                    importance: 0.6,
                    provenance_uri: None,
                    trust_class: "agent_assertion".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: Some("2026-05-15T00:00:00Z".to_owned()),
                    valid_to: None,
                },
            )
            .map_err(|e| e.to_string())?;
        drop(connection);

        let revised =
            crate::core::memory::revise_memory(&crate::core::memory::ReviseMemoryOptions {
                database_path: &database_path,
                original_memory_id: original_id,
                content: Some("Revision lineage continues here."),
                level: None,
                kind: None,
                confidence: None,
                tags: None,
                provenance_uri: None,
                reason: crate::core::memory::ReviseReason::Update,
                actor: Some("StormyCove"),
                dry_run: false,
            });
        let revised_id = revised
            .new_id
            .clone()
            .ok_or_else(|| "revision should create a new memory id".to_string())?;

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id: &revised_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });

        ensure(report.found, true, "why found revised memory")?;
        let lineage = report
            .revision_lineage
            .as_ref()
            .ok_or_else(|| "why should attach revision lineage".to_string())?;
        ensure(
            lineage["memoryId"].as_str(),
            Some(revised_id.as_str()),
            "lineage memory id",
        )?;
        ensure(
            lineage["immediateDominator"].as_str(),
            Some(original_id),
            "lineage immediate dominator",
        )?;
        ensure(
            lineage["ancestorsAtDepth"]["0"][0].as_str(),
            Some(revised_id.as_str()),
            "lineage depth 0",
        )?;
        ensure(
            lineage["ancestorsAtDepth"]["1"][0].as_str(),
            Some(original_id),
            "lineage depth 1",
        )
    }

    #[test]
    fn explain_memory_reports_disabled_revision_lineage_by_default() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let memory_id = "mem_00000000000000000000001008";
        let workspace_id = "wsp_00000000000000000000001008";
        let connection =
            crate::db::DbConnection::open_file(&database_path).map_err(|e| e.to_string())?;
        connection.migrate().map_err(|e| e.to_string())?;
        connection
            .insert_workspace(
                workspace_id,
                &crate::db::CreateWorkspaceInput {
                    path: temp.path().display().to_string(),
                    name: Some("why-disabled-revision-lineage".to_owned()),
                },
            )
            .map_err(|e| e.to_string())?;
        connection
            .insert_memory(
                memory_id,
                &crate::db::CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "Revision dominance should be feature-gated.".to_owned(),
                    workflow_id: None,
                    confidence: 0.8,
                    utility: 0.7,
                    importance: 0.6,
                    provenance_uri: None,
                    trust_class: "agent_assertion".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: Some("2026-05-15T00:00:00Z".to_owned()),
                    valid_to: None,
                },
            )
            .map_err(|e| e.to_string())?;
        drop(connection);

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });

        ensure(report.found, true, "why found memory")?;
        let lineage = report
            .revision_lineage
            .as_ref()
            .ok_or_else(|| "disabled gate should attach a lineage sentinel".to_string())?;
        ensure(
            lineage["validationStatus"].as_str(),
            Some("disabled"),
            "disabled validation status",
        )?;
        ensure(
            lineage["degraded"][0]["code"].as_str(),
            Some("graph_feature_disabled"),
            "disabled degraded code",
        )?;
        ensure(
            lineage["degraded"][0]["repair"].as_str(),
            Some("ee config set graph.feature.revision_dominance.enabled true"),
            "disabled repair",
        )?;
        ensure(
            lineage["degraded"][0]["sources"][0].as_str(),
            Some("why_revision_lineage"),
            "disabled degraded source",
        )
    }

    #[test]
    fn explain_memory_attaches_load_bearing_rule_provenance() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let workspace_id = "wsp_00000000000000000000001009";
        let memory_id = "mem_00000000000000000000001009";
        let connection =
            crate::db::DbConnection::open_file(&database_path).map_err(|e| e.to_string())?;
        connection.migrate().map_err(|e| e.to_string())?;
        connection
            .insert_workspace(
                workspace_id,
                &CreateWorkspaceInput {
                    path: temp.path().display().to_string(),
                    name: Some("why load-bearing".to_owned()),
                },
            )
            .map_err(|e| e.to_string())?;
        connection
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "Load-bearing memory should be protected.".to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.8,
                    importance: 0.7,
                    provenance_uri: None,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: Some("2026-05-20T00:00:00Z".to_owned()),
                    valid_to: None,
                },
            )
            .map_err(|e| e.to_string())?;
        for rule_id in [
            crate::testing::rule("whyloadbearingalpha"),
            crate::testing::rule("whyloadbearingbeta"),
        ] {
            connection
                .insert_procedural_rule(
                    &rule_id,
                    &CreateProceduralRuleInput {
                        workspace_id: workspace_id.to_owned(),
                        content: format!("{rule_id} cites load-bearing evidence."),
                        confidence: 0.9,
                        utility: 0.8,
                        importance: 0.7,
                        trust_class: "human_explicit".to_owned(),
                        scope: "workspace".to_owned(),
                        scope_pattern: None,
                        maturity: "validated".to_owned(),
                        protected: false,
                        source_memory_ids: vec![memory_id.to_owned()],
                        tags: Vec::new(),
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        drop(connection);

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });

        let load_bearing = report
            .load_bearing
            .as_ref()
            .ok_or_else(|| "why should attach load-bearing explanation".to_owned())?;
        ensure(load_bearing.is_load_bearing, true, "load-bearing flag")?;
        ensure(
            load_bearing.authority_rank,
            Some(1_usize),
            "load-bearing rank",
        )?;
        ensure(
            load_bearing.citing_rule_count,
            2_usize,
            "load-bearing citing rule count",
        )?;
        ensure(
            load_bearing.interpretation,
            "load_bearing",
            "load-bearing interpretation",
        )?;
        ensure(
            load_bearing.evidence.projection,
            "rule_provenance_bipartite",
            "load-bearing projection",
        )
    }

    /// The schema's `required` list, walked against a REAL rendered payload.
    ///
    /// The pre-existing guard for this contract
    /// (`why_schema_documents_load_bearing_graph_block`,
    /// tests/contracts/graph_schemas_v1.rs) only reads
    /// docs/schemas/ee.why.v1.json and asserts the schema says what the test
    /// says it says. It renders nothing, so it cannot fail when the RENDERER
    /// stops emitting the block -- which is exactly what happened in
    /// bd-maisx, with that test and the ee.why.v1 snapshot both green. The
    /// snapshot is no help either: it is five lines whose entire content is
    /// the string "ee.why.v1".
    ///
    /// This drives the field list FROM THE SCHEMA FILE rather than a
    /// hardcoded copy, so adding a required field widens the test by itself,
    /// and it carries its own negative control. bd-6ox3b.
    #[test]
    fn why_load_bearing_payload_satisfies_every_schema_required_field() -> TestResult {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let workspace_id = "wsp_00000000000000000000001011";
        let memory_id = "mem_00000000000000000000001011";
        let connection =
            crate::db::DbConnection::open_file(&database_path).map_err(|e| e.to_string())?;
        connection.migrate().map_err(|e| e.to_string())?;
        connection
            .insert_workspace(
                workspace_id,
                &CreateWorkspaceInput {
                    path: temp.path().display().to_string(),
                    name: Some("why load-bearing schema contract".to_owned()),
                },
            )
            .map_err(|e| e.to_string())?;
        connection
            .insert_memory(
                memory_id,
                &CreateMemoryInput {
                    workspace_id: workspace_id.to_owned(),
                    level: "semantic".to_owned(),
                    kind: "fact".to_owned(),
                    content: "Load-bearing memory anchors the schema contract.".to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.8,
                    importance: 0.7,
                    provenance_uri: None,
                    trust_class: "human_explicit".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: Some("2026-05-20T00:00:00Z".to_owned()),
                    valid_to: None,
                },
            )
            .map_err(|e| e.to_string())?;
        for rule_id in [
            crate::testing::rule("whyschemarequiredalpha"),
            crate::testing::rule("whyschemarequiredbeta"),
        ] {
            connection
                .insert_procedural_rule(
                    &rule_id,
                    &CreateProceduralRuleInput {
                        workspace_id: workspace_id.to_owned(),
                        content: format!("{rule_id} cites load-bearing evidence."),
                        confidence: 0.9,
                        utility: 0.8,
                        importance: 0.7,
                        trust_class: "human_explicit".to_owned(),
                        scope: "workspace".to_owned(),
                        scope_pattern: None,
                        maturity: "validated".to_owned(),
                        protected: false,
                        source_memory_ids: vec![memory_id.to_owned()],
                        tags: Vec::new(),
                    },
                )
                .map_err(|e| e.to_string())?;
        }
        drop(connection);

        let report = explain_memory(&WhyOptions {
            database_path: &database_path,
            memory_id,
            confidence_threshold: WhyOptions::DEFAULT_CONFIDENCE_THRESHOLD,
        });
        let rendered: serde_json::Value =
            serde_json::from_str(&crate::output::render_why_json(&report))
                .map_err(|error| error.to_string())?;
        let block = rendered
            .pointer("/data/graph/loadBearing")
            .ok_or_else(|| "rendered why payload carries no data.graph.loadBearing".to_owned())?;

        let schema_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("docs")
            .join("schemas")
            .join("ee.why.v1.json");
        let schema: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&schema_path).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let required = schema
            .pointer("/$defs/loadBearingWhy/required")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| "ee.why.v1.json has no $defs.loadBearingWhy.required".to_owned())?;
        // An empty required list would make every assertion below vacuous.
        ensure(
            required.is_empty(),
            false,
            "the schema's required list must not be empty",
        )?;

        let missing = |value: &serde_json::Value| -> Vec<String> {
            required
                .iter()
                .filter_map(serde_json::Value::as_str)
                .filter(|name| value.get(*name).is_none())
                .map(str::to_owned)
                .collect()
        };
        ensure(
            missing(block),
            Vec::<String>::new(),
            "every field ee.why.v1.json requires of loadBearingWhy must appear in the rendered payload",
        )?;

        // NEGATIVE CONTROL. Remove one required field from the rendered value
        // and the walk must name exactly that field. Without this the walk
        // could be silently matching nothing and still report success.
        let first = required
            .first()
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "required list should have a first entry".to_owned())?;
        let mut stripped = block.clone();
        stripped
            .as_object_mut()
            .ok_or_else(|| "loadBearing should render as an object".to_owned())?
            .remove(first);
        ensure(
            missing(&stripped),
            vec![first.to_owned()],
            "the presence walk must notice a removed required field",
        )
    }

    #[test]
    fn why_revision_lineage_aggregates_dominance_degradations() -> TestResult {
        let degraded = aggregate_why_dominance_degraded(&[
            crate::graph::dominance::DominanceDegradation {
                code: "graph_dominance_no_revision_chain".to_owned(),
                severity: "info".to_owned(),
                message: "low-detail graph dominance message".to_owned(),
                repair: None,
            },
            crate::graph::dominance::DominanceDegradation {
                code: "graph_dominance_no_revision_chain".to_owned(),
                severity: "warning".to_owned(),
                message: "higher-severity graph dominance message".to_owned(),
                repair: Some("ee graph snapshot refresh --workspace .".to_owned()),
            },
        ]);

        ensure(degraded.len(), 1_usize, "aggregate duplicate code count")?;
        ensure(
            degraded[0]["code"].as_str(),
            Some("graph_dominance_no_revision_chain"),
            "aggregate code",
        )?;
        ensure(
            degraded[0]["severity"].as_str(),
            Some("warning"),
            "aggregate severity",
        )?;
        ensure(
            degraded[0]["message"].as_str(),
            Some("higher-severity graph dominance message"),
            "aggregate message",
        )?;
        ensure(
            degraded[0]["repair"].as_str(),
            Some("ee graph snapshot refresh --workspace ."),
            "aggregate repair",
        )?;
        ensure(
            degraded[0]["sources"][0].as_str(),
            Some("graph_dominance"),
            "aggregate source",
        )
    }

    #[test]
    fn memory_link_summary_direction_outgoing() -> TestResult {
        let link = MemoryLinkSummary {
            link_id: "link_test".to_string(),
            linked_memory_id: "mem_other".to_string(),
            relation: "supports".to_string(),
            direction: "outgoing".to_string(),
            confidence: 0.9,
            weight: 1.0,
            evidence_count: 3,
            source: "agent".to_string(),
            created_at: "2026-04-30T12:00:00Z".to_string(),
        };
        ensure(link.direction, "outgoing".to_string(), "direction")?;
        ensure(link.relation, "supports".to_string(), "relation")
    }

    #[test]
    fn memory_link_summary_direction_incoming() -> TestResult {
        let link = MemoryLinkSummary {
            link_id: "link_test".to_string(),
            linked_memory_id: "mem_source".to_string(),
            relation: "contradicts".to_string(),
            direction: "incoming".to_string(),
            confidence: 0.85,
            weight: 0.8,
            evidence_count: 1,
            source: "human".to_string(),
            created_at: "2026-04-30T12:00:00Z".to_string(),
        };
        ensure(link.direction, "incoming".to_string(), "direction")?;
        ensure(link.relation, "contradicts".to_string(), "relation")
    }

    #[test]
    fn memory_link_summary_undirected() -> TestResult {
        let link = MemoryLinkSummary {
            link_id: "link_test".to_string(),
            linked_memory_id: "mem_related".to_string(),
            relation: "related".to_string(),
            direction: "undirected".to_string(),
            confidence: 0.7,
            weight: 0.5,
            evidence_count: 2,
            source: "auto".to_string(),
            created_at: "2026-04-30T12:00:00Z".to_string(),
        };
        ensure(link.direction, "undirected".to_string(), "direction")?;
        ensure(link.relation, "related".to_string(), "relation")
    }

    #[test]
    fn why_report_with_links() -> TestResult {
        let links = vec![
            MemoryLinkSummary {
                link_id: "link_01".to_string(),
                linked_memory_id: "mem_support".to_string(),
                relation: "supports".to_string(),
                direction: "outgoing".to_string(),
                confidence: 0.9,
                weight: 1.0,
                evidence_count: 2,
                source: "agent".to_string(),
                created_at: "2026-04-30T12:00:00Z".to_string(),
            },
            MemoryLinkSummary {
                link_id: "link_02".to_string(),
                linked_memory_id: "mem_contradict".to_string(),
                relation: "contradicts".to_string(),
                direction: "incoming".to_string(),
                confidence: 0.8,
                weight: 0.5,
                evidence_count: 1,
                source: "human".to_string(),
                created_at: "2026-04-30T12:01:00Z".to_string(),
            },
        ];

        let report = WhyReport::not_found("mem_test".to_string()).with_links(links);

        ensure(report.links.len(), 2, "link count")?;
        ensure(
            report.links[0].relation.clone(),
            "supports".to_string(),
            "first link relation",
        )?;
        ensure(
            report.links[1].relation.clone(),
            "contradicts".to_string(),
            "second link relation",
        )
    }

    #[test]
    fn why_report_links_default_empty() -> TestResult {
        let report = WhyReport::not_found("mem_test".to_string());
        ensure(
            report.links.is_empty(),
            true,
            "links should be empty by default",
        )
    }

    fn insert_why_artifact(
        conn: &DbConnection,
        artifact_id: &str,
        provenance_uri: Option<&str>,
        original_path: Option<&str>,
        external_ref: Option<&str>,
    ) -> TestResult {
        let source_kind = if external_ref.is_some() {
            "external"
        } else {
            "file"
        };
        conn.upsert_artifact(
            artifact_id,
            &CreateArtifactInput {
                workspace_id: "wsp_00000000000000000000000001".to_owned(),
                source_kind: source_kind.to_owned(),
                artifact_type: "log".to_owned(),
                original_path: original_path.map(ToOwned::to_owned),
                canonical_path: original_path.map(ToOwned::to_owned),
                external_ref: external_ref.map(ToOwned::to_owned),
                content_hash:
                    "blake3:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                        .to_owned(),
                media_type: "text/plain".to_owned(),
                size_bytes: 42,
                redaction_status: "checked".to_owned(),
                snippet: None,
                snippet_hash: None,
                provenance_uri: provenance_uri.map(ToOwned::to_owned),
                metadata_json: Some(r#"{"title":"why artifact"}"#.to_owned()),
            },
        )
        .map_err(|error| error.to_string())
    }

    fn insert_why_session(
        conn: &DbConnection,
        session_id: &str,
        cass_session_id: &str,
        source_path: Option<&str>,
    ) -> TestResult {
        conn.insert_session(
            session_id,
            &CreateSessionInput {
                workspace_id: "wsp_00000000000000000000000001".to_owned(),
                cass_session_id: cass_session_id.to_owned(),
                source_path: source_path.map(ToOwned::to_owned),
                agent_name: Some("test-agent".to_owned()),
                model: Some("test-model".to_owned()),
                started_at: Some("2026-05-17T00:00:00Z".to_owned()),
                ended_at: Some("2026-05-17T00:01:00Z".to_owned()),
                message_count: 2,
                token_count: Some(100),
                content_hash:
                    "blake3:1111111111111111111111111111111111111111111111111111111111111111"
                        .to_owned(),
                metadata_json: Some(r#"{"fixture":"why-session"}"#.to_owned()),
            },
        )
        .map_err(|error| error.to_string())
    }

    #[test]
    fn why_session_result_storage_uses_opaque_canonical_session_provenance() -> TestResult {
        let conn = DbConnection::open_memory().map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        conn.insert_workspace(
            "wsp_00000000000000000000000001",
            &CreateWorkspaceInput {
                path: "/tmp/why-session-redaction".to_owned(),
                name: Some("why-session-redaction".to_owned()),
            },
        )
        .map_err(|error| error.to_string())?;

        insert_why_session(
            &conn,
            "sess_00000000000000000000000001",
            "cass-session-a",
            Some(concat!(
                "file:///Volumes/USBNVME16TB/private/cass/session.jsonl?",
                "api",
                "_key=redaction-fixture"
            )),
        )?;

        let report = WhyReport::unsupported_result_target(
            "sess_00000000000000000000000001".to_owned(),
            WhyResultDocumentSource::Session,
            &conn,
        );
        let provenance = report
            .storage
            .as_ref()
            .and_then(|storage| storage.provenance_uri.as_deref())
            .ok_or_else(|| "session provenance present".to_owned())?;

        ensure(
            provenance.to_owned(),
            "cass-session://sess_00000000000000000000000001".to_owned(),
            "canonical opaque session provenance",
        )?;
        ensure(
            provenance.contains("/Volumes/USBNVME16TB")
                || provenance.contains("cass-session-a")
                || provenance.contains("redaction-fixture")
                || provenance.contains("[REDACTED"),
            false,
            "canonical provenance omits source path, upstream id, secret, and placeholders",
        )
    }

    #[test]
    fn why_session_result_storage_does_not_expose_safe_upstream_cass_id() -> TestResult {
        let conn = DbConnection::open_memory().map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        conn.insert_workspace(
            "wsp_00000000000000000000000001",
            &CreateWorkspaceInput {
                path: "/tmp/why-session-fallback".to_owned(),
                name: Some("why-session-fallback".to_owned()),
            },
        )
        .map_err(|error| error.to_string())?;

        insert_why_session(
            &conn,
            "sess_00000000000000000000000002",
            "cass-session-b",
            None,
        )?;

        let report = WhyReport::unsupported_result_target(
            "sess_00000000000000000000000002".to_owned(),
            WhyResultDocumentSource::Session,
            &conn,
        );
        let provenance = report
            .storage
            .as_ref()
            .and_then(|storage| storage.provenance_uri.as_deref())
            .ok_or_else(|| "session fallback provenance present".to_owned())?;

        ensure(
            provenance.to_owned(),
            "cass-session://sess_00000000000000000000000002".to_owned(),
            "canonical session provenance uses only the stable internal id",
        )
    }

    #[test]
    fn why_artifact_result_storage_redacts_path_and_secret_provenance() -> TestResult {
        let conn = DbConnection::open_memory().map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        conn.insert_workspace(
            "wsp_00000000000000000000000001",
            &CreateWorkspaceInput {
                path: "/tmp/why-artifact-redaction".to_owned(),
                name: Some("why-artifact-redaction".to_owned()),
            },
        )
        .map_err(|error| error.to_string())?;

        insert_why_artifact(
            &conn,
            "art_00000000000000000000000001",
            None,
            Some("/Users/alice/private/repo/build.log"),
            None,
        )?;
        insert_why_artifact(
            &conn,
            "art_00000000000000000000000002",
            None,
            None,
            Some("https://example.invalid/logs?api_key=redaction-fixture"),
        )?;

        let path_report = WhyReport::unsupported_result_target(
            "art_00000000000000000000000001".to_owned(),
            WhyResultDocumentSource::Artifact,
            &conn,
        );
        let path_provenance = path_report
            .storage
            .as_ref()
            .and_then(|storage| storage.provenance_uri.as_deref())
            .ok_or_else(|| "path artifact provenance present".to_owned())?;
        ensure(
            path_provenance.contains("/Users/alice"),
            false,
            "raw path redacted",
        )?;
        ensure(
            path_provenance.contains("[REDACTED_PATH]"),
            true,
            "path placeholder present",
        )?;

        let secret_report = WhyReport::unsupported_result_target(
            "art_00000000000000000000000002".to_owned(),
            WhyResultDocumentSource::Artifact,
            &conn,
        );
        let secret_provenance = secret_report
            .storage
            .as_ref()
            .and_then(|storage| storage.provenance_uri.as_deref())
            .ok_or_else(|| "secret artifact provenance present".to_owned())?;
        ensure(
            secret_provenance.contains("api_key"),
            true,
            "non-secret key name remains as diagnostic context",
        )?;
        ensure(
            secret_provenance.contains("redaction-fixture"),
            false,
            "secret value redacted",
        )?;
        ensure(
            secret_provenance.contains("[REDACTED:"),
            true,
            "secret placeholder present",
        )
    }

    fn insert_why_link_memory(
        conn: &DbConnection,
        workspace_id: &str,
        memory_id: &str,
        content: &str,
    ) -> TestResult {
        conn.insert_memory(
            memory_id,
            &crate::db::CreateMemoryInput {
                workspace_id: workspace_id.to_owned(),
                level: "semantic".to_owned(),
                kind: "fact".to_owned(),
                content: content.to_owned(),
                workflow_id: None,
                confidence: 0.8,
                utility: 0.7,
                importance: 0.6,
                provenance_uri: None,
                trust_class: "agent_assertion".to_owned(),
                trust_subclass: None,
                tags: Vec::new(),
                valid_from: None,
                valid_to: None,
            },
        )
        .map_err(|error| error.to_string())
    }

    fn denied_mesh_link_metadata() -> String {
        serde_json::json!({
            "mesh": {
                "workspaceScopeDecision": "deny",
                "materialLane": "graphSignal",
                "cachedMaterialId": "mesh_why_denied",
                "originWorkspaceId": "wsp_remote_private",
                "originWorkspaceLabel": "/Users/alice/private/repo",
                "producerPeerId": "peer_builder_one",
                "producerPeerLabel": "/Users/alice/private/peer-agent",
                "importDecisionId": "mesh_why_decision_denied",
                "trustLane": "quarantined",
                "redactionPosture": "metadata_only"
            }
        })
        .to_string()
    }

    #[test]
    fn why_fetch_links_ignores_denied_mesh_links() -> TestResult {
        let conn = DbConnection::open_memory().map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        let workspace_id = "wsp_00000000000000000000000001";
        let source_memory_id = "mem_00000000000000000000000001";
        let allowed_memory_id = "mem_00000000000000000000000002";
        let denied_memory_id = "mem_00000000000000000000000003";

        conn.insert_workspace(
            workspace_id,
            &crate::db::CreateWorkspaceInput {
                path: "/tmp/why-mesh-filter".to_owned(),
                name: Some("why-mesh-filter".to_owned()),
            },
        )
        .map_err(|error| error.to_string())?;
        insert_why_link_memory(&conn, workspace_id, source_memory_id, "source why memory")?;
        insert_why_link_memory(&conn, workspace_id, allowed_memory_id, "allowed neighbor")?;
        insert_why_link_memory(
            &conn,
            workspace_id,
            denied_memory_id,
            "denied mesh neighbor",
        )?;

        conn.insert_memory_link(
            "link_00000000000000000000000001",
            &crate::db::CreateMemoryLinkInput {
                src_memory_id: source_memory_id.to_owned(),
                dst_memory_id: allowed_memory_id.to_owned(),
                relation: crate::db::MemoryLinkRelation::Supports,
                weight: 1.0,
                confidence: 0.9,
                directed: true,
                evidence_count: 2,
                last_reinforced_at: None,
                source: crate::db::MemoryLinkSource::Agent,
                created_by: Some("why-mesh-filter-test".to_owned()),
                metadata_json: None,
            },
        )
        .map_err(|error| error.to_string())?;
        conn.insert_memory_link(
            "link_00000000000000000000000002",
            &crate::db::CreateMemoryLinkInput {
                src_memory_id: source_memory_id.to_owned(),
                dst_memory_id: denied_memory_id.to_owned(),
                relation: crate::db::MemoryLinkRelation::Supports,
                weight: 1.0,
                confidence: 0.9,
                directed: true,
                evidence_count: 2,
                last_reinforced_at: None,
                source: crate::db::MemoryLinkSource::Import,
                created_by: Some("why-mesh-filter-test".to_owned()),
                metadata_json: Some(denied_mesh_link_metadata()),
            },
        )
        .map_err(|error| error.to_string())?;

        let links = fetch_links(&conn, source_memory_id);
        ensure(
            links.degradation.is_none(),
            true,
            "visible filtering is not a degradation",
        )?;
        ensure(links.items.len(), 1_usize, "visible link count")?;
        ensure(
            links.items[0].linked_memory_id.as_str(),
            allowed_memory_id,
            "allowed link remains",
        )?;
        ensure(
            links
                .items
                .iter()
                .any(|link| link.linked_memory_id == denied_memory_id),
            false,
            "denied mesh link is absent",
        )
    }

    #[test]
    fn why_evidence_fetchers_report_query_failures_as_degradations() -> TestResult {
        let conn = DbConnection::open_memory().map_err(|error| error.to_string())?;

        let contradictions = fetch_contradictions(&conn, "mem_missing_schema");
        ensure(
            contradictions.items.is_empty(),
            true,
            "failed contradiction query has no items",
        )?;
        let contradiction_degradation = contradictions
            .degradation
            .ok_or_else(|| "missing contradiction query degradation".to_string())?;
        ensure(
            contradiction_degradation.code,
            "why_contradictions_unavailable",
            "contradiction degradation code",
        )?;

        let links = fetch_links(&conn, "mem_missing_schema");
        ensure(
            links.items.is_empty(),
            true,
            "failed link query has no items",
        )?;
        let link_degradation = links
            .degradation
            .ok_or_else(|| "missing link query degradation".to_string())?;
        ensure(
            link_degradation.code,
            "why_links_unavailable",
            "link degradation code",
        )?;

        let rationale = fetch_rationale_traces(&conn, "wsp_missing_schema", "mem_missing_schema");
        ensure(
            rationale.items.is_empty(),
            true,
            "failed rationale trace query has no items",
        )?;
        let rationale_degradation = rationale
            .degradation
            .ok_or_else(|| "missing rationale trace query degradation".to_string())?;
        ensure(
            rationale_degradation.code,
            "why_rationale_traces_unavailable",
            "rationale trace degradation code",
        )?;

        ensure(
            contradiction_degradation.severity,
            "medium",
            "contradiction severity",
        )?;
        ensure(link_degradation.severity, "medium", "link severity")?;
        ensure(
            rationale_degradation.severity,
            "medium",
            "rationale severity",
        )
    }

    #[test]
    fn why_evidence_fetchers_keep_true_empty_evidence_undegraded() -> TestResult {
        let conn = DbConnection::open_memory().map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;

        let contradictions = fetch_contradictions(&conn, "mem_no_evidence");
        ensure(
            contradictions.items.is_empty(),
            true,
            "empty contradiction items",
        )?;
        ensure(
            contradictions.degradation.is_none(),
            true,
            "empty contradiction evidence is not degraded",
        )?;

        let links = fetch_links(&conn, "mem_no_evidence");
        ensure(links.items.is_empty(), true, "empty link items")?;
        ensure(
            links.degradation.is_none(),
            true,
            "empty links are not degraded",
        )?;

        let rationale = fetch_rationale_traces(&conn, "wsp_no_evidence", "mem_no_evidence");
        ensure(rationale.items.is_empty(), true, "empty rationale items")?;
        ensure(
            rationale.degradation.is_none(),
            true,
            "empty rationale traces are not degraded",
        )
    }

    #[test]
    fn rationale_trace_summary_uses_only_storable_visible_trace() -> TestResult {
        let trace = RationaleTrace::new(
            "rat_supported_release",
            RationaleTraceKind::Decision,
            "agent:test",
            "Release checklist evidence supports keeping formatting verification in the pack.",
            "2026-05-03T18:50:00Z",
        )
        .map_err(|error| error.to_string())?
        .with_posture(RationaleTracePosture::Supported)
        .with_visibility(RationaleTraceVisibility::Redacted, RedactionStatus::Partial)
        .with_evidence_uri("cass://session#L10-L14")
        .with_memory_id("mem_release_rule")
        .with_context_pack_id("pack_release")
        .with_recorder_run_id("run_release")
        .with_recorder_event_id("event_release")
        .with_causal_trace_id("causal_release");

        let summary = RationaleTraceSummary::from_trace(&trace)
            .ok_or_else(|| "storable rationale trace was filtered".to_string())?;

        ensure(
            summary.trace_id,
            "rat_supported_release".to_string(),
            "trace id",
        )?;
        ensure(summary.kind, "decision".to_string(), "kind")?;
        ensure(summary.posture, "supported".to_string(), "posture")?;
        ensure(summary.visibility, "redacted".to_string(), "visibility")?;
        ensure(
            summary.linked_memory_ids,
            vec!["mem_release_rule".to_string()],
            "linked memory ids",
        )?;
        ensure(
            summary.linked_causal_trace_ids,
            vec!["causal_release".to_string()],
            "linked causal trace ids",
        )?;
        let mut unknown = trace;
        unknown.schema = "ee.rationale_trace.v999".to_owned();
        ensure(
            RationaleTraceSummary::from_trace(&unknown).is_none(),
            true,
            "unknown rationale schema is not relabeled as supported",
        )
    }

    #[test]
    fn rationale_trace_summary_rejects_private_visibility() -> TestResult {
        let trace = RationaleTrace::new(
            "rat_private_rejected",
            RationaleTraceKind::Hypothesis,
            "agent:test",
            "Visible rejection marker for unexportable material.",
            "2026-05-03T18:51:00Z",
        )
        .map_err(|error| error.to_string())?
        .with_visibility(
            RationaleTraceVisibility::PrivateRejected,
            RedactionStatus::Full,
        );

        ensure(
            RationaleTraceSummary::from_trace(&trace).is_none(),
            true,
            "private rejected rationale traces are not why evidence",
        )
    }

    #[test]
    fn why_report_rationale_traces_are_sorted_and_deduplicated() -> TestResult {
        let report = WhyReport::not_found("mem_test".to_string()).with_rationale_traces(vec![
            RationaleTraceSummary {
                schema: crate::models::RATIONALE_TRACE_SCHEMA_V1,
                trace_id: "rat_b".to_string(),
                kind: "decision".to_string(),
                posture: "supported".to_string(),
                visibility: "public".to_string(),
                author: "agent:test".to_string(),
                summary: "Second trace.".to_string(),
                confidence_basis_points: 7000,
                evidence_uris: Vec::new(),
                linked_memory_ids: Vec::new(),
                linked_context_pack_ids: Vec::new(),
                linked_recorder_run_ids: Vec::new(),
                linked_recorder_event_ids: Vec::new(),
                linked_causal_trace_ids: Vec::new(),
                supersedes_trace_ids: Vec::new(),
                contradicted_by_trace_ids: Vec::new(),
                created_at: "2026-05-03T18:52:00Z".to_string(),
            },
            RationaleTraceSummary {
                schema: crate::models::RATIONALE_TRACE_SCHEMA_V1,
                trace_id: "rat_a".to_string(),
                kind: "hypothesis".to_string(),
                posture: "asserted".to_string(),
                visibility: "public".to_string(),
                author: "agent:test".to_string(),
                summary: "First trace.".to_string(),
                confidence_basis_points: 5000,
                evidence_uris: Vec::new(),
                linked_memory_ids: Vec::new(),
                linked_context_pack_ids: Vec::new(),
                linked_recorder_run_ids: Vec::new(),
                linked_recorder_event_ids: Vec::new(),
                linked_causal_trace_ids: Vec::new(),
                supersedes_trace_ids: Vec::new(),
                contradicted_by_trace_ids: Vec::new(),
                created_at: "2026-05-03T18:51:00Z".to_string(),
            },
            RationaleTraceSummary {
                schema: crate::models::RATIONALE_TRACE_SCHEMA_V1,
                trace_id: "rat_a".to_string(),
                kind: "hypothesis".to_string(),
                posture: "asserted".to_string(),
                visibility: "public".to_string(),
                author: "agent:test".to_string(),
                summary: "Duplicate trace.".to_string(),
                confidence_basis_points: 5000,
                evidence_uris: Vec::new(),
                linked_memory_ids: Vec::new(),
                linked_context_pack_ids: Vec::new(),
                linked_recorder_run_ids: Vec::new(),
                linked_recorder_event_ids: Vec::new(),
                linked_causal_trace_ids: Vec::new(),
                supersedes_trace_ids: Vec::new(),
                contradicted_by_trace_ids: Vec::new(),
                created_at: "2026-05-03T18:51:00Z".to_string(),
            },
            RationaleTraceSummary {
                schema: crate::models::RATIONALE_TRACE_SCHEMA_V1,
                trace_id: "rat_private".to_string(),
                kind: "hypothesis".to_string(),
                posture: "asserted".to_string(),
                visibility: "private_rejected".to_string(),
                author: "agent:test".to_string(),
                summary: "Private rejected material should never render.".to_string(),
                confidence_basis_points: 5000,
                evidence_uris: Vec::new(),
                linked_memory_ids: Vec::new(),
                linked_context_pack_ids: Vec::new(),
                linked_recorder_run_ids: Vec::new(),
                linked_recorder_event_ids: Vec::new(),
                linked_causal_trace_ids: Vec::new(),
                supersedes_trace_ids: Vec::new(),
                contradicted_by_trace_ids: Vec::new(),
                created_at: "2026-05-03T18:53:00Z".to_string(),
            },
        ]);

        ensure(report.rationale_traces.len(), 2, "rationale trace count")?;
        ensure(
            report
                .rationale_traces
                .iter()
                .any(|trace| trace.visibility.as_str().eq("private_rejected")),
            false,
            "private rejected summaries are filtered at report boundary",
        )?;
        ensure(
            report.rationale_traces[0].trace_id.clone(),
            "rat_a".to_string(),
            "first trace id",
        )?;
        ensure(
            report.rationale_traces[1].trace_id.clone(),
            "rat_b".to_string(),
            "second trace id",
        )
    }

    #[test]
    fn all_link_relation_types_supported() -> TestResult {
        let relations = [
            "supports",
            "contradicts",
            "derived_from",
            "supersedes",
            "related",
            "co_tag",
            "co_mention",
        ];

        for relation in &relations {
            let link = MemoryLinkSummary {
                link_id: format!("link_{relation}"),
                linked_memory_id: "mem_other".to_string(),
                relation: relation.to_string(),
                direction: "outgoing".to_string(),
                confidence: 0.9,
                weight: 1.0,
                evidence_count: 1,
                source: "agent".to_string(),
                created_at: "2026-04-30T12:00:00Z".to_string(),
            };
            ensure(link.relation, relation.to_string(), "relation type")?;
        }
        Ok(())
    }

    #[test]
    fn all_link_sources_supported() -> TestResult {
        let sources = ["agent", "auto", "import", "maintenance", "human"];

        for source in &sources {
            let link = MemoryLinkSummary {
                link_id: format!("link_{source}"),
                linked_memory_id: "mem_other".to_string(),
                relation: "supports".to_string(),
                direction: "outgoing".to_string(),
                confidence: 0.9,
                weight: 1.0,
                evidence_count: 1,
                source: source.to_string(),
                created_at: "2026-04-30T12:00:00Z".to_string(),
            };
            ensure(link.source, source.to_string(), "source type")?;
        }
        Ok(())
    }

    #[test]
    fn find_embed_dedup_link_returns_none_when_no_dedup_link_persisted() -> TestResult {
        // bd-1iltv.3: explicit honest-degradation contract. A memory that
        // was NOT deduped at insert time must produce `None` from the why
        // helper so `WhyReport.dedup_link` stays `None` rather than
        // fabricating an evidence block.
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let database_path = temp.path().join(".ee").join("ee.db");
        std::fs::create_dir_all(
            database_path
                .parent()
                .ok_or("database path should have parent")?,
        )
        .map_err(|error| error.to_string())?;
        let conn = DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        conn.migrate().map_err(|error| error.to_string())?;
        let workspace_id = "wsp_00000000000000000000001010";
        let memory_id = "mem_00000000000000000000001010";
        conn.insert_workspace(
            workspace_id,
            &CreateWorkspaceInput {
                path: temp.path().display().to_string(),
                name: Some("dedup-why-none".to_string()),
            },
        )
        .map_err(|error| error.to_string())?;
        conn.insert_memory(
            memory_id,
            &crate::db::CreateMemoryInput {
                workspace_id: workspace_id.to_string(),
                level: "procedural".to_string(),
                kind: "rule".to_string(),
                content: "memory without any dedup link".to_string(),
                workflow_id: None,
                confidence: 0.5,
                utility: 0.5,
                importance: 0.5,
                provenance_uri: None,
                trust_class: "agent_assertion".to_string(),
                trust_subclass: None,
                tags: Vec::new(),
                valid_from: None,
                valid_to: None,
            },
        )
        .map_err(|error| error.to_string())?;

        let result = super::find_embed_dedup_link(&conn, memory_id);

        ensure(
            result.is_none(),
            true,
            "find_embed_dedup_link must return None when no embed-dedup memory_link row exists for the memory",
        )
    }

    #[test]
    fn why_redacts_path_segments_with_spaces_without_tail_leakage() -> TestResult {
        let redacted = super::redact_why_absolute_path_like_segments(
            r#"source=file:///Users/alice/My Project/session.jsonl label=/workspace/Plain Path/log.txt note=done"#,
        );

        ensure(
            redacted,
            r#"source=file://[REDACTED_PATH] label=[REDACTED_PATH] note=done"#.to_owned(),
            "why path redaction must consume spaced path tails",
        )
    }

    #[test]
    fn why_redacts_case_insensitive_macos_roots_and_env_paths() -> TestResult {
        let redacted = super::redact_why_absolute_path_like_segments(
            r#"users=/USERS/alice/private/session.jsonl volumes=/VOLUMES/USB/private/log.txt home=$HOME/.ssh/config ordinary=docs/USERS.md done=ok"#,
        );

        ensure(
            redacted,
            r#"users=[REDACTED_PATH] volumes=[REDACTED_PATH] home=[REDACTED_PATH] ordinary=docs/USERS.md done=ok"#.to_owned(),
            "why redaction should mirror search projection path roots",
        )
    }

    #[test]
    fn why_redacts_windows_drive_prefix_casing_and_separator_variants() -> TestResult {
        let redacted = super::redact_why_absolute_path_like_segments(
            r#"upper=C:\Users\alice\secret lower=c:\Users\alice\secret slash=Z:/Users/alice/secret mixed=d:/data/private done=ok"#,
        );

        ensure(
            redacted,
            r#"upper=[REDACTED_PATH] lower=[REDACTED_PATH] slash=[REDACTED_PATH] mixed=[REDACTED_PATH] done=ok"#
                .to_owned(),
            "Windows drive variants must all be redacted in why provenance URIs",
        )
    }
}
