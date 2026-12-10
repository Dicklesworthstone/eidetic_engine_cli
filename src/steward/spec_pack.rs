//! Deterministic core for speculative context-pack pre-assembly.
//!
//! Foreground persisted `context`/`pack` runs record L2-eligible request shapes
//! into a bounded durable ring alongside the workspace's L2 pack cache. On a
//! steward `spec_pack` tick, the runner selects top-k stale/missing entries,
//! enforces QoS admission gates, re-runs the recorded request through the
//! foreground assembly path in side-effect-free L2-only mode, and emits
//! hashed-only `ee.spec_pack.v1` telemetry events.

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::core::context::{ContextPackOptions, ContextPackOutputOptions, ContextPagination};
use crate::core::search::SearchSourceMode;
use crate::models::{MemoryScope, QueryFilters, RedactionLevel};
use crate::pack::ContextPackProfile;
use crate::search::SpeedMode;

pub const SPEC_PACK_SCHEMA_V1: &str = "ee.spec_pack.v1";
pub const SPEC_PACK_RING_SCHEMA_V1: &str = "ee.spec_pack_ring.v1";
pub const SPEC_PACK_RING_SUBDIR: &str = "spec_pack";
pub const SPEC_PACK_RING_FILENAME: &str = "ring.json";
const SPEC_PACK_RING_MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
static SPEC_PACK_RING_WRITE_NONCE: AtomicU64 = AtomicU64::new(0);
pub const DEFAULT_SPEC_PACK_TTL_SECONDS: u64 = 30;
pub const DEFAULT_SPEC_PACK_CONCURRENCY: usize = 4;
pub const DEFAULT_SPEC_PACK_RING_CAPACITY: usize = 64;
pub const DEFAULT_SPEC_PACK_RING_TOKEN_CAPACITY: u64 = 64 * 4_000;
pub const DEFAULT_SPEC_PACK_TOP_K: usize = 4;

pub const SPEC_PACK_RING_EMPTY_CODE: &str = "ring_empty";
pub const SPEC_PACK_QOS_BACK_PRESSURE_CODE: &str = "qos_back_pressure";
pub const SPEC_PACK_CACHE_ADMISSION_DENIED_CODE: &str = "cache_admission_denied";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpecPackConfig {
    pub ttl_seconds: u64,
    pub per_workspace_concurrency: usize,
    pub ring_capacity: usize,
    pub ring_token_capacity: u64,
    pub top_k: usize,
}

impl Default for SpecPackConfig {
    fn default() -> Self {
        Self {
            ttl_seconds: DEFAULT_SPEC_PACK_TTL_SECONDS,
            per_workspace_concurrency: DEFAULT_SPEC_PACK_CONCURRENCY,
            ring_capacity: DEFAULT_SPEC_PACK_RING_CAPACITY,
            ring_token_capacity: DEFAULT_SPEC_PACK_RING_TOKEN_CAPACITY,
            top_k: DEFAULT_SPEC_PACK_TOP_K,
        }
    }
}

impl SpecPackConfig {
    #[must_use]
    pub const fn new(
        ttl_seconds: u64,
        per_workspace_concurrency: usize,
        ring_capacity: usize,
        ring_token_capacity: u64,
        top_k: usize,
    ) -> Self {
        Self {
            ttl_seconds,
            per_workspace_concurrency,
            ring_capacity,
            ring_token_capacity,
            top_k,
        }
    }

    #[must_use]
    pub fn effective_ttl_seconds(&self) -> u64 {
        self.ttl_seconds.min(3_600)
    }

    #[must_use]
    pub fn effective_concurrency(&self) -> usize {
        self.per_workspace_concurrency.max(1)
    }

    #[must_use]
    pub fn effective_ring_capacity(&self) -> usize {
        self.ring_capacity.max(1)
    }

    #[must_use]
    pub fn effective_top_k(&self) -> usize {
        self.top_k.max(1)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecentQueryShape {
    pub workspace_id: String,
    pub query: String,
    pub bead_id: Option<String>,
    pub max_tokens: u32,
    pub profile: String,
    pub agent_name_when_bias_active: Option<String>,
}

impl RecentQueryShape {
    #[must_use]
    pub fn new(
        workspace_id: impl Into<String>,
        query: impl Into<String>,
        bead_id: Option<impl Into<String>>,
        max_tokens: u32,
        profile: impl Into<String>,
        agent_name_when_bias_active: Option<impl Into<String>>,
    ) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            query: query.into(),
            bead_id: bead_id.map(Into::into),
            max_tokens,
            profile: profile.into(),
            agent_name_when_bias_active: agent_name_when_bias_active.map(Into::into),
        }
    }

    #[must_use]
    pub fn workspace_id_hash(&self) -> String {
        blake3_hex_hash([("workspace_id", self.workspace_id.as_str())])
    }

    #[must_use]
    pub fn query_shape_hash(&self) -> String {
        let max_tokens = self.max_tokens.to_string();
        blake3_hex_hash([
            ("workspace_id", self.workspace_id.as_str()),
            ("query", self.query.as_str()),
            ("bead_id", self.bead_id.as_deref().unwrap_or("")),
            ("max_tokens", max_tokens.as_str()),
            ("profile", self.profile.as_str()),
            (
                "agent_name_when_bias_active",
                self.agent_name_when_bias_active.as_deref().unwrap_or(""),
            ),
        ])
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecentQueryObservation {
    pub shape: RecentQueryShape,
    pub tokens_used: u64,
    pub observed_at_ms: u64,
}

impl RecentQueryObservation {
    #[must_use]
    pub const fn new(shape: RecentQueryShape, tokens_used: u64, observed_at_ms: u64) -> Self {
        Self {
            shape,
            tokens_used,
            observed_at_ms,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecentQueryRing {
    max_entries: usize,
    max_tokens: u64,
    total_tokens: u64,
    entries: VecDeque<RecentQueryObservation>,
}

impl RecentQueryRing {
    #[must_use]
    pub fn new(max_entries: usize, max_tokens: u64) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_tokens,
            total_tokens: 0,
            entries: VecDeque::new(),
        }
    }

    pub fn record(&mut self, observation: RecentQueryObservation) {
        let query_hash = observation.shape.query_shape_hash();
        if let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.shape.query_shape_hash() == query_hash)
            && let Some(previous) = self.entries.remove(index)
        {
            self.total_tokens = self.total_tokens.saturating_sub(previous.tokens_used);
        }

        self.total_tokens = self.total_tokens.saturating_add(observation.tokens_used);
        self.entries.push_back(observation);
        self.evict_to_limits();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub const fn total_tokens(&self) -> u64 {
        self.total_tokens
    }

    #[must_use]
    pub fn entries_newest_first(&self) -> Vec<RecentQueryObservation> {
        self.entries.iter().rev().cloned().collect()
    }

    fn evict_to_limits(&mut self) {
        while self.entries.len() > self.max_entries {
            self.pop_oldest();
        }
        while self.entries.len() > 1 && self.total_tokens > self.max_tokens {
            self.pop_oldest();
        }
    }

    fn pop_oldest(&mut self) {
        if let Some(removed) = self.entries.pop_front() {
            self.total_tokens = self.total_tokens.saturating_sub(removed.tokens_used);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpecPackCacheFreshness {
    Fresh,
    Missing,
    Stale,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpecPackCandidate {
    pub observation: RecentQueryObservation,
    pub cache_freshness: SpecPackCacheFreshness,
}

impl SpecPackCandidate {
    #[must_use]
    pub const fn new(
        observation: RecentQueryObservation,
        cache_freshness: SpecPackCacheFreshness,
    ) -> Self {
        Self {
            observation,
            cache_freshness,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpecPackSelectedCandidate {
    pub workspace_id_hash: String,
    pub query_shape_hash: String,
    pub observed_at_ms: u64,
    pub tokens_used: u64,
    pub cache_freshness: SpecPackCacheFreshness,
}

#[must_use]
pub fn select_spec_pack_candidates(
    candidates: impl IntoIterator<Item = SpecPackCandidate>,
    top_k: usize,
) -> Vec<SpecPackSelectedCandidate> {
    let mut selected = candidates
        .into_iter()
        .filter(|candidate| candidate.cache_freshness != SpecPackCacheFreshness::Fresh)
        .map(|candidate| {
            let query_shape_hash = candidate.observation.shape.query_shape_hash();
            SpecPackSelectedCandidate {
                workspace_id_hash: candidate.observation.shape.workspace_id_hash(),
                query_shape_hash,
                observed_at_ms: candidate.observation.observed_at_ms,
                tokens_used: candidate.observation.tokens_used,
                cache_freshness: candidate.cache_freshness,
            }
        })
        .collect::<Vec<_>>();
    selected.sort_by(|left, right| {
        right
            .observed_at_ms
            .cmp(&left.observed_at_ms)
            .then_with(|| right.tokens_used.cmp(&left.tokens_used))
            .then_with(|| left.query_shape_hash.cmp(&right.query_shape_hash))
    });
    selected.truncate(top_k.max(1));
    selected
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecPackAdmissionVerdict {
    Admitted,
    DeniedForegroundRequestIdActive,
    DeniedReadPoolForegroundPinHeld,
    DeniedQosForegroundPressure,
    DeniedPerWorkspaceConcurrencyCap,
}

impl SpecPackAdmissionVerdict {
    #[must_use]
    pub const fn degraded_code(self) -> Option<&'static str> {
        match self {
            Self::Admitted => None,
            Self::DeniedForegroundRequestIdActive
            | Self::DeniedReadPoolForegroundPinHeld
            | Self::DeniedQosForegroundPressure => Some(SPEC_PACK_QOS_BACK_PRESSURE_CODE),
            Self::DeniedPerWorkspaceConcurrencyCap => Some(SPEC_PACK_CACHE_ADMISSION_DENIED_CODE),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpecPackQosSnapshot {
    pub foreground_request_id_active: bool,
    pub read_pool_foreground_pin_held: bool,
    pub qos_foreground_active: bool,
    pub active_speculations_for_workspace: usize,
}

impl SpecPackQosSnapshot {
    #[must_use]
    pub const fn idle() -> Self {
        Self {
            foreground_request_id_active: false,
            read_pool_foreground_pin_held: false,
            qos_foreground_active: false,
            active_speculations_for_workspace: 0,
        }
    }

    #[must_use]
    pub fn snapshot_hash(&self) -> String {
        let active = self.active_speculations_for_workspace.to_string();
        blake3_hex_hash([
            (
                "foreground_request_id_active",
                bool_str(self.foreground_request_id_active),
            ),
            (
                "read_pool_foreground_pin_held",
                bool_str(self.read_pool_foreground_pin_held),
            ),
            (
                "qos_foreground_active",
                bool_str(self.qos_foreground_active),
            ),
            ("active_speculations_for_workspace", active.as_str()),
        ])
    }
}

#[must_use]
pub fn admit_spec_pack_candidate(
    config: &SpecPackConfig,
    qos: SpecPackQosSnapshot,
) -> SpecPackAdmissionVerdict {
    if qos.foreground_request_id_active {
        return SpecPackAdmissionVerdict::DeniedForegroundRequestIdActive;
    }
    if qos.read_pool_foreground_pin_held {
        return SpecPackAdmissionVerdict::DeniedReadPoolForegroundPinHeld;
    }
    if qos.qos_foreground_active {
        return SpecPackAdmissionVerdict::DeniedQosForegroundPressure;
    }
    if qos.active_speculations_for_workspace >= config.effective_concurrency() {
        return SpecPackAdmissionVerdict::DeniedPerWorkspaceConcurrencyCap;
    }
    SpecPackAdmissionVerdict::Admitted
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecPackPhase {
    Admission,
    Prepare,
    Run,
    Abort,
    Store,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecPackAbortReason {
    ForegroundRequestArrived,
    Shutdown,
    MemoryPressure,
    TtlExpiredBeforeStore,
    SelectionNoLongerTopK,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpecPackTelemetryEvent {
    pub schema: &'static str,
    pub side_effect_free: bool,
    pub phase: SpecPackPhase,
    pub ts: String,
    pub workspace_id_hash: String,
    pub query_shape_hash: String,
    pub qos_lane_snapshot_hash: String,
    pub admission_verdict: SpecPackAdmissionVerdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surface_pack_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abort_reason: Option<SpecPackAbortReason>,
    pub degraded_codes: Vec<&'static str>,
}

impl SpecPackTelemetryEvent {
    #[must_use]
    pub fn admission(
        ts: impl Into<String>,
        shape: &RecentQueryShape,
        qos: SpecPackQosSnapshot,
        verdict: SpecPackAdmissionVerdict,
    ) -> Self {
        Self::new(ts, SpecPackPhase::Admission, shape, qos, verdict)
    }

    #[must_use]
    pub fn for_phase(
        ts: impl Into<String>,
        phase: SpecPackPhase,
        shape: &RecentQueryShape,
        qos: SpecPackQosSnapshot,
        verdict: SpecPackAdmissionVerdict,
    ) -> Self {
        Self::new(ts, phase, shape, qos, verdict)
    }

    #[must_use]
    pub fn with_surface_pack_id(mut self, surface_pack_id: impl Into<String>) -> Self {
        self.surface_pack_id = Some(surface_pack_id.into());
        self
    }

    #[must_use]
    pub fn with_ttl_seconds(mut self, ttl_seconds: u64) -> Self {
        self.ttl_seconds = Some(ttl_seconds.min(3_600));
        self
    }

    #[must_use]
    pub const fn with_tokens_used(mut self, tokens_used: u64) -> Self {
        self.tokens_used = Some(tokens_used);
        self
    }

    #[must_use]
    pub const fn with_elapsed_ms(mut self, elapsed_ms: u64) -> Self {
        self.elapsed_ms = Some(elapsed_ms);
        self
    }

    #[must_use]
    pub const fn with_abort_reason(mut self, abort_reason: SpecPackAbortReason) -> Self {
        self.abort_reason = Some(abort_reason);
        self
    }

    fn new(
        ts: impl Into<String>,
        phase: SpecPackPhase,
        shape: &RecentQueryShape,
        qos: SpecPackQosSnapshot,
        verdict: SpecPackAdmissionVerdict,
    ) -> Self {
        let degraded_codes = verdict.degraded_code().into_iter().collect();
        Self {
            schema: SPEC_PACK_SCHEMA_V1,
            side_effect_free: true,
            phase,
            ts: ts.into(),
            workspace_id_hash: shape.workspace_id_hash(),
            query_shape_hash: shape.query_shape_hash(),
            qos_lane_snapshot_hash: qos.snapshot_hash(),
            admission_verdict: verdict,
            surface_pack_id: None,
            ttl_seconds: None,
            tokens_used: None,
            elapsed_ms: None,
            abort_reason: None,
            degraded_codes,
        }
    }
}

fn bool_str(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

fn blake3_hex_hash<'a>(fields: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut hasher = blake3::Hasher::new();
    for (label, value) in fields {
        hash_field(&mut hasher, label, value);
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

fn hash_field(hasher: &mut blake3::Hasher, label: &str, value: &str) {
    hasher.update(label.as_bytes());
    hasher.update(&[0]);
    let value_len = u64::try_from(value.len()).unwrap_or(u64::MAX);
    hasher.update(&value_len.to_be_bytes());
    hasher.update(value.as_bytes());
    hasher.update(&[0xff]);
}

/// Complete serializable snapshot of an L2-eligible foreground `context`/`pack`
/// request, allowing a steward idle tick to re-run the exact same request
/// through the foreground assembly path so the speculative L2 entry is
/// byte-identical by construction.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpecPackReplayRequest {
    pub command: String,
    pub no_global: bool,
    pub query: String,
    pub speed: SpeedMode,
    pub source_mode: SearchSourceMode,
    pub strict_source_mode: bool,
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
    pub redaction_level: RedactionLevel,
    pub memory_scope: MemoryScope,
    pub strict_scope: bool,
    pub ppr_weight: Option<f32>,
    pub changed_symbols: Vec<String>,
    pub pagination: Option<ContextPagination>,
    pub coordination_stale_after_ms: u64,
    pub output_options: ContextPackOutputOptions,
    pub last_database_generation: u64,
    pub last_index_generation: u64,
    pub last_graph_generation: Option<u64>,
    pub last_personalization_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_l2_key: Option<String>,
}

impl SpecPackReplayRequest {
    #[must_use]
    pub fn from_context_pack_options(
        command: &str,
        options: &ContextPackOptions,
        last_database_generation: u64,
        last_index_generation: u64,
        last_graph_generation: Option<u64>,
        last_personalization_generation: Option<u64>,
        last_l2_key: Option<String>,
    ) -> Self {
        Self {
            command: command.to_owned(),
            no_global: options.no_global,
            query: options.query.clone(),
            speed: options.speed,
            source_mode: options.source_mode,
            strict_source_mode: options.strict_source_mode,
            profile: options.profile,
            max_tokens: options.max_tokens,
            candidate_pool: options.candidate_pool,
            max_results: options.max_results,
            include_tombstoned: options.include_tombstoned,
            as_of: options.as_of,
            include_expired: options.include_expired,
            include_future: options.include_future,
            include_stale: options.include_stale,
            relevance_floor: options.relevance_floor,
            redaction_level: options.redaction_level,
            memory_scope: options.memory_scope,
            strict_scope: options.strict_scope,
            ppr_weight: options.ppr_weight,
            changed_symbols: options.changed_symbols.clone(),
            pagination: options.pagination.clone(),
            coordination_stale_after_ms: options.coordination_stale_after_ms,
            output_options: options.output_options,
            last_database_generation,
            last_index_generation,
            last_graph_generation,
            last_personalization_generation,
            last_l2_key,
        }
    }

    /// Reconstruct side-effect-free `ContextPackOptions` for speculative L2
    /// pre-assembly. `persist_pack` and `baseline_write` are always disabled so
    /// speculative runs never mutate the source-of-truth database.
    #[must_use]
    pub fn to_speculative_context_pack_options(
        &self,
        workspace_path: PathBuf,
    ) -> ContextPackOptions {
        ContextPackOptions {
            no_global: self.no_global,
            task_paths: Vec::new(),
            workspace_path,
            database_path: None,
            index_dir: None,
            query: self.query.clone(),
            bead_id: None,
            speed: self.speed,
            source_mode: self.source_mode,
            strict_source_mode: self.strict_source_mode,
            filters: QueryFilters::default(),
            profile: self.profile,
            max_tokens: self.max_tokens,
            candidate_pool: self.candidate_pool,
            max_results: self.max_results,
            include_tombstoned: self.include_tombstoned,
            as_of: self.as_of,
            include_expired: self.include_expired,
            include_future: self.include_future,
            include_stale: self.include_stale,
            relevance_floor: self.relevance_floor,
            redaction_level: self.redaction_level,
            memory_scope: self.memory_scope,
            strict_scope: self.strict_scope,
            ppr_weight: self.ppr_weight,
            changed_symbols: self.changed_symbols.clone(),
            changed_symbols_from_git: false,
            pagination: self.pagination.clone(),
            coordination_snapshot_path: None,
            coordination_stale_after_ms: self.coordination_stale_after_ms,
            task_lens: None,
            require_fresh_sentinels: false,
            output_options: self.output_options,
            persist_pack: false,
            baseline_write: None,
            no_lod: false,
        }
    }

    #[must_use]
    pub fn static_command(&self) -> &'static str {
        match self.command.as_str() {
            "pack" => "pack",
            _ => "context",
        }
    }
}

/// One durable recent-query ring entry combining the compact selection shape
/// with the full replayable L2 request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DurableSpecPackEntry {
    pub observation: RecentQueryObservation,
    pub request: SpecPackReplayRequest,
}

/// On-disk bounded ring stored under `<l2_cache_workspace_root>/spec_pack/ring.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DurableSpecPackRing {
    pub schema: String,
    pub entries: Vec<DurableSpecPackEntry>,
}

impl DurableSpecPackRing {
    #[must_use]
    pub fn empty() -> Self {
        Self {
            schema: SPEC_PACK_RING_SCHEMA_V1.to_owned(),
            entries: Vec::new(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Canonical ring file location inside a workspace's L2 pack cache root.
///
/// Placed in a subdirectory (`spec_pack/ring.json`) rather than directly in the
/// L2 cache root so `PackL2Cache`'s flat `*.json` eviction scan ignores it.
#[must_use]
pub fn spec_pack_ring_path_for_cache_root(cache_root: &Path) -> PathBuf {
    cache_root
        .join(SPEC_PACK_RING_SUBDIR)
        .join(SPEC_PACK_RING_FILENAME)
}

/// Load the workspace's durable spec-pack ring safely without following symlinks.
pub fn load_durable_spec_pack_ring(ring_path: &Path) -> Result<DurableSpecPackRing, String> {
    if let Some(symlink) = crate::core::path_safety::first_existing_symlink_component(ring_path)
        .map_err(|error| {
            format!(
                "Inspect spec-pack ring path '{}': {error}",
                ring_path.display()
            )
        })?
    {
        return Err(format!(
            "Refusing to read spec-pack ring '{}': path traverses symlink '{}'",
            ring_path.display(),
            symlink.display()
        ));
    }
    let metadata = match fs::symlink_metadata(ring_path) {
        Ok(metadata) => metadata,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(DurableSpecPackRing::empty());
        }
        Err(error) => {
            return Err(format!(
                "Inspect spec-pack ring '{}': {error}",
                ring_path.display()
            ));
        }
    };
    if !metadata.file_type().is_file() {
        return Err(format!(
            "Refusing to read spec-pack ring '{}': not a regular file",
            ring_path.display()
        ));
    }
    if metadata.len() > SPEC_PACK_RING_MAX_FILE_BYTES {
        return Err(format!(
            "Refusing to read spec-pack ring '{}': size {} exceeds {} bytes",
            ring_path.display(),
            metadata.len(),
            SPEC_PACK_RING_MAX_FILE_BYTES
        ));
    }
    let bytes = fs::read(ring_path)
        .map_err(|error| format!("Read spec-pack ring '{}': {error}", ring_path.display()))?;
    let parsed: DurableSpecPackRing = serde_json::from_slice(&bytes)
        .map_err(|error| format!("Parse spec-pack ring '{}': {error}", ring_path.display()))?;
    if parsed.schema != SPEC_PACK_RING_SCHEMA_V1 {
        return Err(format!(
            "Unsupported spec-pack ring schema '{}' in '{}'",
            parsed.schema,
            ring_path.display()
        ));
    }
    Ok(parsed)
}

/// Record or update one entry in the workspace's durable spec-pack ring,
/// applying `RecentQueryRing` deduplication and count/token eviction before
/// atomically replacing `ring_path`.
pub fn record_durable_spec_pack_entry(
    ring_path: &Path,
    entry: DurableSpecPackEntry,
    config: &SpecPackConfig,
) -> Result<(), String> {
    if let Some(symlink) = crate::core::path_safety::first_existing_symlink_component(ring_path)
        .map_err(|error| {
            format!(
                "Inspect spec-pack ring path '{}': {error}",
                ring_path.display()
            )
        })?
    {
        return Err(format!(
            "Refusing to write spec-pack ring '{}': path traverses symlink '{}'",
            ring_path.display(),
            symlink.display()
        ));
    }
    let existing =
        load_durable_spec_pack_ring(ring_path).unwrap_or_else(|_| DurableSpecPackRing::empty());
    let mut ring =
        RecentQueryRing::new(config.effective_ring_capacity(), config.ring_token_capacity);
    let mut requests_by_hash = BTreeMap::new();
    for item in existing.entries {
        let hash = item.observation.shape.query_shape_hash();
        requests_by_hash.insert(hash, item.request);
        ring.record(item.observation);
    }
    let new_hash = entry.observation.shape.query_shape_hash();
    requests_by_hash.insert(new_hash, entry.request);
    ring.record(entry.observation);

    // Keep entries oldest-to-newest on disk so re-loading into RecentQueryRing
    // preserves exact LRU order.
    let mut newest_first = ring.entries_newest_first();
    newest_first.reverse();
    let entries = newest_first
        .into_iter()
        .filter_map(|observation| {
            let hash = observation.shape.query_shape_hash();
            requests_by_hash
                .get(&hash)
                .cloned()
                .map(|request| DurableSpecPackEntry {
                    observation,
                    request,
                })
        })
        .collect::<Vec<_>>();

    write_durable_spec_pack_ring(
        ring_path,
        &DurableSpecPackRing {
            schema: SPEC_PACK_RING_SCHEMA_V1.to_owned(),
            entries,
        },
    )
}

fn write_durable_spec_pack_ring(
    ring_path: &Path,
    ring: &DurableSpecPackRing,
) -> Result<(), String> {
    let parent = ring_path.parent().ok_or_else(|| {
        format!(
            "Spec-pack ring path '{}' has no parent directory",
            ring_path.display()
        )
    })?;
    if let Some(symlink) = crate::core::path_safety::first_existing_symlink_component(parent)
        .map_err(|error| {
            format!(
                "Inspect spec-pack ring parent '{}': {error}",
                parent.display()
            )
        })?
    {
        return Err(format!(
            "Refusing to create spec-pack ring directory '{}': path traverses symlink '{}'",
            parent.display(),
            symlink.display()
        ));
    }
    fs::create_dir_all(parent).map_err(|error| {
        format!(
            "Create spec-pack ring directory '{}': {error}",
            parent.display()
        )
    })?;
    let encoded =
        serde_json::to_vec(ring).map_err(|error| format!("Serialize spec-pack ring: {error}"))?;
    let nonce = SPEC_PACK_RING_WRITE_NONCE.fetch_add(1, Ordering::Relaxed);
    let temp_path = parent.join(format!(".ring.{}.{}.tmp", std::process::id(), nonce));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .map_err(|error| {
            format!(
                "Create temporary spec-pack ring '{}': {error}",
                temp_path.display()
            )
        })?;
    if let Err(error) = file.write_all(&encoded).and_then(|()| file.sync_all()) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "Write temporary spec-pack ring '{}': {error}",
            temp_path.display()
        ));
    }
    drop(file);
    if let Err(error) = fs::rename(&temp_path, ring_path) {
        let _ = fs::remove_file(&temp_path);
        return Err(format!(
            "Commit spec-pack ring '{}' -> '{}': {error}",
            temp_path.display(),
            ring_path.display()
        ));
    }
    Ok(())
}
