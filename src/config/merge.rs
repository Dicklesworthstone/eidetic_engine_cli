//! Config precedence merging (EE-022).
//!
//! This module combines the optional values parsed from config files,
//! environment variables, and CLI-derived overrides into one deterministic
//! config view. It does not perform filesystem discovery or write config
//! files; callers feed it already-parsed layers in the documented order:
//! CLI > environment > project config > user config > built-in defaults.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::PathBuf;

use serde::Serialize;

use crate::models::{RedactionLevel, TaskLens};

use super::env_registry::EnvVar;
use super::file::{
    CacheConfig, CassConfig, ConfigFile, CurationConfig, DecideConfig, FeedbackConfig,
    GraphCausalConfig, GraphConfig, GraphCurateConfig, GraphFeatureFlagsConfig,
    GraphGomoryHuConfig, GraphHealthConfig, GraphHitsConfig, GraphMemoryConfig, GraphPackDnaConfig,
    GraphPprConfig, GraphWitnessesConfig, HandoffConfig, HandoffStaleThresholdConfig,
    JournalConfig, LearnConfig, LearnDecayConfig, MemoryConfig, MeshCommandMode, MeshConfig,
    OutputRedactionConfig, PackConfig, PackL2CacheConfig, PolicyConfig, PrimerConfig,
    PrimerKeywordGate, PrivacyConfig, ReadPoolConfig, RedactionConfig, RedactionDefaultsConfig,
    RetrievalConfig, RuntimeConfig, ScoringConfig, SearchConfig, SearchLexicalRamTierConfig,
    SearchRerankMode, SearchSpeed, SecretDetectorConfig, StorageConfig, SwarmAdaptiveConfig,
    SwarmConfig, TaskLensConfig, TrustConfig, WriteConfig,
};
use super::parse_env_bool_flag;
use super::path::{PathExpander, PathExpansionError};

pub const STORAGE_DATABASE_PATH_KEY: &str = "storage.database_path";
pub const STORAGE_INDEX_DIR_KEY: &str = "storage.index_dir";
pub const STORAGE_JSONL_EXPORT_KEY: &str = "storage.jsonl_export";
pub const STORAGE_READ_POOL_SIZE_KEY: &str = "storage.read_pool.size";
pub const STORAGE_READ_POOL_IDLE_TIMEOUT_SECONDS_KEY: &str =
    "storage.read_pool.idle_timeout_seconds";
pub const STORAGE_READ_POOL_MAX_PIN_DURATION_SECONDS_KEY: &str =
    "storage.read_pool.max_pin_duration_seconds";
pub const STORAGE_READ_POOL_ACQUIRE_TIMEOUT_MS_KEY: &str = "storage.read_pool.acquire_timeout_ms";
pub const STORAGE_READ_POOL_PIN_SNAPSHOT_KEY: &str = "storage.read_pool.pin_snapshot";
pub const RUNTIME_DAEMON_KEY: &str = "runtime.daemon";
pub const RUNTIME_JOB_BUDGET_MS_KEY: &str = "runtime.job_budget_ms";
pub const RUNTIME_EXPLANATION_BUDGET_MS_KEY: &str = "runtime.explanation_budget_ms";
pub const RUNTIME_IMPORT_BATCH_SIZE_KEY: &str = "runtime.import_batch_size";
pub const WRITE_GROUP_COMMIT_ENABLED_KEY: &str = "write.group_commit_enabled";
pub const WRITE_BATCH_WINDOW_MS_KEY: &str = "write.batch_window_ms";
pub const WRITE_MAX_BATCH_SIZE_KEY: &str = "write.max_batch_size";
pub const WRITE_MAX_INFLIGHT_BYTES_KEY: &str = "write.max_inflight_bytes";
pub const CASS_ENABLED_KEY: &str = "cass.enabled";
pub const CASS_BINARY_KEY: &str = "cass.binary";
pub const CASS_SINCE_KEY: &str = "cass.since";
pub const CASS_SUBPROCESS_TIMEOUT_SECS_KEY: &str = "cass.subprocess_timeout_secs";
pub const MEMORY_INCLUDE_GLOBAL_KEY: &str = "memory.include_global";
pub const MEMORY_PARTICIPATE_KEY: &str = "memory.participate";
pub const SEARCH_DEFAULT_SPEED_KEY: &str = "search.default_speed";
pub const SEARCH_LEXICAL_WEIGHT_KEY: &str = "search.lexical_weight";
pub const SEARCH_SEMANTIC_WEIGHT_KEY: &str = "search.semantic_weight";
pub const SEARCH_GRAPH_WEIGHT_KEY: &str = "search.graph_weight";
pub const RETRIEVAL_STALE_ANCHOR_PENALTY_KEY: &str = "retrieval.stale_anchor_penalty";
pub const SCORING_RECENCY_TAU_DAYS_KEY: &str = "scoring.recency_tau_days";
pub const SCORING_CONFIDENCE_FLOOR_KEY: &str = "scoring.confidence_floor";
pub const SCORING_UTILITY_FLOOR_KEY: &str = "scoring.utility_floor";
pub const SCORING_HARMFUL_PENALTY_PER_HIT_KEY: &str = "scoring.harmful_penalty_per_hit";
pub const SCORING_HARMFUL_PENALTY_FLOOR_KEY: &str = "scoring.harmful_penalty_floor";
pub const SCORING_SCOPE_MATCH_BONUS_KEY: &str = "scoring.scope_match_bonus";
pub const SCORING_CANDIDATE_MULTIPLIER_KEY: &str = "scoring.candidate_multiplier";
pub const SCORING_ESTABLISHED_MULTIPLIER_KEY: &str = "scoring.established_multiplier";
pub const SCORING_ANCHOR_MATCH_BIAS_CAP_KEY: &str = "scoring.anchor_match_bias_cap";
pub const SEARCH_RERANK_KEY: &str = "search.rerank";
pub const SEARCH_RERANK_TOP_K_KEY: &str = "search.rerank_top_k";
pub const SEARCH_QUERY_MISS_RETENTION_DAYS_KEY: &str = "search.query_miss_retention_days";
pub const SEARCH_LEXICAL_RAM_TIER_ENABLED_KEY: &str = "search.lexical_ram_tier.enabled";
pub const SEARCH_LEXICAL_RAM_TIER_REQUEST_HUGEPAGES_KEY: &str =
    "search.lexical_ram_tier.request_hugepages";
pub const SEARCH_LEXICAL_RAM_TIER_POPULATE_ON_OPEN_KEY: &str =
    "search.lexical_ram_tier.populate_on_open";
pub const PACK_DEFAULT_PROFILE_KEY: &str = "pack.default_profile";
pub const PACK_DEFAULT_FORMAT_KEY: &str = "pack.default_format";
pub const PACK_DEFAULT_MAX_TOKENS_KEY: &str = "pack.default_max_tokens";
pub const PACK_ADAPTIVE_BUDGET_KEY: &str = "pack.adaptive_budget";
pub const PACK_MMR_LAMBDA_KEY: &str = "pack.mmr_lambda";
pub const DEFAULT_PACK_MMR_LAMBDA: f32 = 0.75;
pub const PACK_CANDIDATE_POOL_KEY: &str = "pack.candidate_pool";
pub const PACK_MEMORY_TIER_ADMISSION_KEY: &str = "pack.memory_tier_admission";
pub const PACK_LOD_FULL_BASIS_POINTS_KEY: &str = "pack.lod_full_basis_points";
pub const PACK_LOD_TRUNCATED_PREVIEW_BASIS_POINTS_KEY: &str =
    "pack.lod_truncated_preview_basis_points";
pub const PACK_LOD_LINK_ONLY_BASIS_POINTS_KEY: &str = "pack.lod_link_only_basis_points";
pub const PACK_BASELINE_LEDGER_MAX_ROWS_KEY: &str = "pack.baseline_ledger_max_rows";
pub const CACHE_PACK_L2_ENABLED_KEY: &str = "cache.pack_l2.enabled";
pub const CACHE_PACK_L2_DIRECTORY_KEY: &str = "cache.pack_l2.directory";
pub const CACHE_PACK_L2_MAX_BYTES_KEY: &str = "cache.pack_l2.max_bytes";
pub const CACHE_PACK_L2_MAX_AGE_DAYS_KEY: &str = "cache.pack_l2.max_age_days";
pub const MESH_ENABLED_KEY: &str = "mesh.enabled";
pub const MESH_COMMAND_MODE_KEY: &str = "mesh.command_mode";
pub const MESH_PEER_GROUP_BINDINGS_KEY: &str = "mesh.peer_group_bindings";
pub const MESH_PEER_POLICIES_KEY: &str = "mesh.peer_policies";
pub const SWARM_ADAPTIVE_ENABLED_KEY: &str = "swarm.adaptive.enabled";
pub const SWARM_ADAPTIVE_PREFETCH_TOP_K_KEY: &str = "swarm.adaptive.prefetch_top_k";
pub const SWARM_ADAPTIVE_PREFETCH_BUDGET_MS_KEY: &str = "swarm.adaptive.prefetch_budget_ms";
pub const SWARM_ADAPTIVE_SIMILARITY_THRESHOLD_KEY: &str = "swarm.adaptive.similarity_threshold";
pub const SWARM_ADAPTIVE_NOISY_NEIGHBOR_P99_MS_KEY: &str = "swarm.adaptive.noisy_neighbor_p99_ms";
pub const SWARM_ADAPTIVE_NOISY_NEIGHBOR_BACKOFF_MS_KEY: &str =
    "swarm.adaptive.noisy_neighbor_backoff_ms";
pub const GRAPH_PPR_ALPHA_KEY: &str = "graph.ppr.alpha";
pub const GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY: &str = "graph.health.contradiction_threshold";
pub const GRAPH_CURATE_ONION_DECAY_MAX_KEY: &str = "graph.curate.onion_decay_max";
pub const GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY: &str =
    "graph.curate.articulation_protection_multiplier";
pub const GRAPH_HITS_PROFILE_BOOST_KEY: &str = "graph.hits.profile_boost";
pub const GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY: &str = "graph.causal.min_cost_normalization";
pub const GRAPH_PACK_DNA_MAX_ITEMS_KEY: &str = "graph.pack_dna.max_items";
pub const GRAPH_PACK_DNA_MAX_EDGES_KEY: &str = "graph.pack_dna.max_edges";
pub const GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY: &str = "graph.gomory_hu.sample_threshold";
pub const GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY: &str = "graph.gomory_hu.sample_size";
pub const GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY: &str = "graph.memory.snapshot_cap_mb";
pub const GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY: &str = "graph.memory.per_algorithm_cap_mb";
pub const GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY: &str = "graph.memory.degraded_below_pct";
pub const GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY: &str =
    "graph.memory.growth_multiplier_basis_points";
pub const GRAPH_WITNESSES_RETENTION_DAYS_KEY: &str = "graph.witnesses.retention_days";
pub const GRAPH_WITNESSES_ALGORITHM_TTL_DAYS_KEY: &str = "graph.witnesses.algorithm_ttl_days";
pub const GRAPH_FEATURE_PPR_ENABLED_KEY: &str = "graph.feature.ppr.enabled";
pub const GRAPH_FEATURE_PACK_DNA_ENABLED_KEY: &str = "graph.feature.pack_dna.enabled";
pub const GRAPH_FEATURE_CAUSAL_EXPLAIN_ENABLED_KEY: &str = "graph.feature.causal_explain.enabled";
pub const GRAPH_FEATURE_STRUCTURAL_HEALTH_ENABLED_KEY: &str =
    "graph.feature.structural_health.enabled";
pub const GRAPH_FEATURE_STRUCTURAL_DECAY_ENABLED_KEY: &str =
    "graph.feature.structural_decay.enabled";
pub const GRAPH_FEATURE_PROXIMITY_ENABLED_KEY: &str = "graph.feature.proximity.enabled";
pub const GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY: &str =
    "graph.feature.revision_dominance.enabled";
pub const GRAPH_FEATURE_SKYLINE_ENABLED_KEY: &str = "graph.feature.skyline.enabled";
pub const GRAPH_FEATURE_LOAD_BEARING_ENABLED_KEY: &str = "graph.feature.load_bearing.enabled";
pub const GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY: &str = "graph.feature.hits_profiles.enabled";
pub const CURATION_DUPLICATE_SIMILARITY_KEY: &str = "curation.duplicate_similarity";
pub const CURATION_HARMFUL_WEIGHT_KEY: &str = "curation.harmful_weight";
pub const CURATION_DECAY_HALF_LIFE_DAYS_KEY: &str = "curation.decay_half_life_days";
pub const CURATION_SPECIFICITY_MIN_KEY: &str = "curation.specificity_min";
pub const JOURNAL_ENABLED_KEY: &str = "journal.enabled";
pub const JOURNAL_RETENTION_DAYS_KEY: &str = "journal.retention_days";
pub const PRIMER_DEFAULT_TOKENS_KEY: &str = "primer.default_tokens";
pub const DECIDE_REVISIT_WARNING_DAYS_KEY: &str = "decide.revisit_warning_days";
pub const HANDOFF_STALE_MEMORIES_ADDED_KEY: &str = "handoff.stale_threshold.memories_added";
pub const HANDOFF_STALE_ANY_EXPIRED_IN_PACK_KEY: &str =
    "handoff.stale_threshold.any_expired_in_pack";
pub const HANDOFF_STALE_CONTENT_DRIFT_SCORE_KEY: &str =
    "handoff.stale_threshold.content_drift_score";
pub const HANDOFF_STALE_MEMORIES_REVISED_KEY: &str = "handoff.stale_threshold.memories_revised";
pub const LEARN_DECAY_DEMOTE_THRESHOLD_KEY: &str = "learn.decay.demote_threshold";
pub const LEARN_DECAY_FORGET_THRESHOLD_KEY: &str = "learn.decay.forget_threshold";
pub const LEARN_DECAY_WORKING_HALF_LIFE_DAYS_KEY: &str = "learn.decay.working_half_life_days";
pub const LEARN_DECAY_EPISODIC_EVENT_HALF_LIFE_DAYS_KEY: &str =
    "learn.decay.episodic_event_half_life_days";
pub const LEARN_DECAY_EPISODIC_FAILURE_HALF_LIFE_DAYS_KEY: &str =
    "learn.decay.episodic_failure_half_life_days";
pub const LEARN_DECAY_SEMANTIC_FACT_HALF_LIFE_DAYS_KEY: &str =
    "learn.decay.semantic_fact_half_life_days";
pub const LEARN_DECAY_PROCEDURAL_RULE_HALF_LIFE_DAYS_KEY: &str =
    "learn.decay.procedural_rule_half_life_days";
pub const LEARN_DECAY_DEFAULT_HALF_LIFE_DAYS_KEY: &str = "learn.decay.default_half_life_days";
pub const LEARN_CLUSTER_COHERENCE_THRESHOLD_KEY: &str = "learn.cluster_coherence_threshold";
pub const FEEDBACK_HARMFUL_PER_SOURCE_PER_HOUR_KEY: &str = "feedback.harmful_per_source_per_hour";
pub const FEEDBACK_HARMFUL_BURST_WINDOW_SECONDS_KEY: &str = "feedback.harmful_burst_window_seconds";
pub const FEEDBACK_WRITE_IMMUNE_WRITES_PER_HOUR_KEY: &str = "feedback.write_immune_writes_per_hour";
pub const FEEDBACK_WRITE_IMMUNE_NEAR_DUPLICATE_RATIO_KEY: &str =
    "feedback.write_immune_near_duplicate_ratio";
pub const FEEDBACK_WRITE_IMMUNE_SOURCE_WHITELIST_KEY: &str =
    "feedback.write_immune_source_whitelist";
pub const REDACTION_DEFAULT_EXPORT_KEY: &str = "redaction.defaults.export";
pub const REDACTION_DEFAULT_HANDOFF_CREATE_KEY: &str = "redaction.defaults.handoff_create";
pub const REDACTION_DEFAULT_CONTEXT_JSON_KEY: &str = "redaction.defaults.context_json";
pub const REDACTION_DEFAULT_SUPPORT_BUNDLE_KEY: &str = "redaction.defaults.support_bundle";
pub const POLICY_SECRET_DETECTOR_ALLOW_PHRASES_KEY: &str = "policy.secret_detector.allow_phrases";
pub const POLICY_SECRET_DETECTOR_ALLOW_REGEX_KEY: &str = "policy.secret_detector.allow_regex";
pub const POLICY_OUTPUT_REDACTION_ENABLED_KEY: &str = "policy.output_redaction.enabled";
pub const PRIVACY_REDACT_SECRETS_KEY: &str = "privacy.redact_secrets";
pub const PRIVACY_REDACTION_CLASSES_KEY: &str = "privacy.redaction_classes";
pub const PRIVACY_PRIMER_KEYWORD_GATE_KEY: &str = "privacy.primer_keyword_gate";
pub const TRUST_DEFAULT_CLASS_KEY: &str = "trust.default_class";
pub const TRUST_PROMPT_INJECTION_GUARD_KEY: &str = "trust.prompt_injection_guard";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ConfigValueSource {
    Cli,
    Environment,
    Project,
    User,
    Default,
}

impl ConfigValueSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Environment => "environment",
            Self::Project => "project",
            Self::User => "user",
            Self::Default => "default",
        }
    }
}

/// Parsed config layers in precedence order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigLayers {
    pub cli: ConfigFile,
    pub environment: ConfigFile,
    pub project: ConfigFile,
    pub user: ConfigFile,
    pub defaults: ConfigFile,
}

impl ConfigLayers {
    #[must_use]
    pub fn with_defaults(defaults: ConfigFile) -> Self {
        Self {
            defaults,
            ..Self::default()
        }
    }
}

/// A merged config plus source metadata for each value that resolved.
#[derive(Clone, Debug, PartialEq)]
pub struct MergedConfig {
    pub values: ConfigFile,
    sources: BTreeMap<&'static str, ConfigValueSource>,
}

impl MergedConfig {
    #[must_use]
    pub fn source(&self, key: &str) -> Option<ConfigValueSource> {
        self.sources.get(key).copied()
    }

    #[must_use]
    pub const fn sources(&self) -> &BTreeMap<&'static str, ConfigValueSource> {
        &self.sources
    }

    /// Generate a config show report with source attribution for each key.
    #[must_use]
    pub fn to_show_report(&self) -> ConfigShowReport {
        let mut entries = Vec::new();

        // Storage section
        if let Some(ref path) = self.values.storage.database_path {
            entries.push(ConfigShowEntry::new(
                STORAGE_DATABASE_PATH_KEY,
                path.display().to_string(),
                self.source(STORAGE_DATABASE_PATH_KEY),
            ));
        }
        if let Some(ref path) = self.values.storage.index_dir {
            entries.push(ConfigShowEntry::new(
                STORAGE_INDEX_DIR_KEY,
                path.display().to_string(),
                self.source(STORAGE_INDEX_DIR_KEY),
            ));
        }
        if let Some(export) = self.values.storage.jsonl_export {
            entries.push(ConfigShowEntry::new(
                STORAGE_JSONL_EXPORT_KEY,
                export.to_string(),
                self.source(STORAGE_JSONL_EXPORT_KEY),
            ));
        }
        if let Some(size) = self.values.storage.read_pool.size {
            entries.push(ConfigShowEntry::new(
                STORAGE_READ_POOL_SIZE_KEY,
                size.to_string(),
                self.source(STORAGE_READ_POOL_SIZE_KEY),
            ));
        }
        if let Some(seconds) = self.values.storage.read_pool.idle_timeout_seconds {
            entries.push(ConfigShowEntry::new(
                STORAGE_READ_POOL_IDLE_TIMEOUT_SECONDS_KEY,
                seconds.to_string(),
                self.source(STORAGE_READ_POOL_IDLE_TIMEOUT_SECONDS_KEY),
            ));
        }
        if let Some(seconds) = self.values.storage.read_pool.max_pin_duration_seconds {
            entries.push(ConfigShowEntry::new(
                STORAGE_READ_POOL_MAX_PIN_DURATION_SECONDS_KEY,
                seconds.to_string(),
                self.source(STORAGE_READ_POOL_MAX_PIN_DURATION_SECONDS_KEY),
            ));
        }
        if let Some(ms) = self.values.storage.read_pool.acquire_timeout_ms {
            entries.push(ConfigShowEntry::new(
                STORAGE_READ_POOL_ACQUIRE_TIMEOUT_MS_KEY,
                ms.to_string(),
                self.source(STORAGE_READ_POOL_ACQUIRE_TIMEOUT_MS_KEY),
            ));
        }
        if let Some(pin_snapshot) = self.values.storage.read_pool.pin_snapshot {
            entries.push(ConfigShowEntry::new(
                STORAGE_READ_POOL_PIN_SNAPSHOT_KEY,
                pin_snapshot.to_string(),
                self.source(STORAGE_READ_POOL_PIN_SNAPSHOT_KEY),
            ));
        }

        // Runtime section
        if let Some(daemon) = self.values.runtime.daemon {
            entries.push(ConfigShowEntry::new(
                RUNTIME_DAEMON_KEY,
                daemon.to_string(),
                self.source(RUNTIME_DAEMON_KEY),
            ));
        }
        if let Some(budget) = self.values.runtime.job_budget_ms {
            entries.push(ConfigShowEntry::new(
                RUNTIME_JOB_BUDGET_MS_KEY,
                budget.to_string(),
                self.source(RUNTIME_JOB_BUDGET_MS_KEY),
            ));
        }
        if let Some(budget) = self.values.runtime.explanation_budget_ms {
            entries.push(ConfigShowEntry::new(
                RUNTIME_EXPLANATION_BUDGET_MS_KEY,
                budget.to_string(),
                self.source(RUNTIME_EXPLANATION_BUDGET_MS_KEY),
            ));
        }
        if let Some(batch) = self.values.runtime.import_batch_size {
            entries.push(ConfigShowEntry::new(
                RUNTIME_IMPORT_BATCH_SIZE_KEY,
                batch.to_string(),
                self.source(RUNTIME_IMPORT_BATCH_SIZE_KEY),
            ));
        }

        // Write section
        if let Some(enabled) = self.values.write.group_commit_enabled {
            entries.push(ConfigShowEntry::new(
                WRITE_GROUP_COMMIT_ENABLED_KEY,
                enabled.to_string(),
                self.source(WRITE_GROUP_COMMIT_ENABLED_KEY),
            ));
        }
        if let Some(window_ms) = self.values.write.batch_window_ms {
            entries.push(ConfigShowEntry::new(
                WRITE_BATCH_WINDOW_MS_KEY,
                window_ms.to_string(),
                self.source(WRITE_BATCH_WINDOW_MS_KEY),
            ));
        }
        if let Some(max_batch_size) = self.values.write.max_batch_size {
            entries.push(ConfigShowEntry::new(
                WRITE_MAX_BATCH_SIZE_KEY,
                max_batch_size.to_string(),
                self.source(WRITE_MAX_BATCH_SIZE_KEY),
            ));
        }
        if let Some(max_inflight_bytes) = self.values.write.max_inflight_bytes {
            entries.push(ConfigShowEntry::new(
                WRITE_MAX_INFLIGHT_BYTES_KEY,
                max_inflight_bytes.to_string(),
                self.source(WRITE_MAX_INFLIGHT_BYTES_KEY),
            ));
        }

        // CASS section
        if let Some(enabled) = self.values.cass.enabled {
            entries.push(ConfigShowEntry::new(
                CASS_ENABLED_KEY,
                enabled.to_string(),
                self.source(CASS_ENABLED_KEY),
            ));
        }
        if let Some(ref binary) = self.values.cass.binary {
            entries.push(ConfigShowEntry::new(
                CASS_BINARY_KEY,
                binary.clone(),
                self.source(CASS_BINARY_KEY),
            ));
        }
        if let Some(ref since) = self.values.cass.since {
            entries.push(ConfigShowEntry::new(
                CASS_SINCE_KEY,
                since.clone(),
                self.source(CASS_SINCE_KEY),
            ));
        }
        if let Some(timeout_secs) = self.values.cass.subprocess_timeout_secs {
            entries.push(ConfigShowEntry::new(
                CASS_SUBPROCESS_TIMEOUT_SECS_KEY,
                timeout_secs.to_string(),
                self.source(CASS_SUBPROCESS_TIMEOUT_SECS_KEY),
            ));
        }

        // Search section
        if let Some(ref speed) = self.values.search.default_speed {
            entries.push(ConfigShowEntry::new(
                SEARCH_DEFAULT_SPEED_KEY,
                speed.as_str().to_owned(),
                self.source(SEARCH_DEFAULT_SPEED_KEY),
            ));
        }
        if let Some(weight) = self.values.search.lexical_weight {
            entries.push(ConfigShowEntry::new(
                SEARCH_LEXICAL_WEIGHT_KEY,
                weight.to_string(),
                self.source(SEARCH_LEXICAL_WEIGHT_KEY),
            ));
        }
        if let Some(weight) = self.values.search.semantic_weight {
            entries.push(ConfigShowEntry::new(
                SEARCH_SEMANTIC_WEIGHT_KEY,
                weight.to_string(),
                self.source(SEARCH_SEMANTIC_WEIGHT_KEY),
            ));
        }
        if let Some(weight) = self.values.search.graph_weight {
            entries.push(ConfigShowEntry::new(
                SEARCH_GRAPH_WEIGHT_KEY,
                weight.to_string(),
                self.source(SEARCH_GRAPH_WEIGHT_KEY),
            ));
        }
        if let Some(mode) = self.values.search.rerank {
            entries.push(ConfigShowEntry::new(
                SEARCH_RERANK_KEY,
                mode.as_str().to_owned(),
                self.source(SEARCH_RERANK_KEY),
            ));
        }
        if let Some(top_k) = self.values.search.rerank_top_k {
            entries.push(ConfigShowEntry::new(
                SEARCH_RERANK_TOP_K_KEY,
                top_k.to_string(),
                self.source(SEARCH_RERANK_TOP_K_KEY),
            ));
        }
        if let Some(days) = self.values.search.query_miss_retention_days {
            entries.push(ConfigShowEntry::new(
                SEARCH_QUERY_MISS_RETENTION_DAYS_KEY,
                days.to_string(),
                self.source(SEARCH_QUERY_MISS_RETENTION_DAYS_KEY),
            ));
        }
        if let Some(enabled) = self.values.search.lexical_ram_tier.enabled {
            entries.push(ConfigShowEntry::new(
                SEARCH_LEXICAL_RAM_TIER_ENABLED_KEY,
                enabled.to_string(),
                self.source(SEARCH_LEXICAL_RAM_TIER_ENABLED_KEY),
            ));
        }
        if let Some(request_hugepages) = self.values.search.lexical_ram_tier.request_hugepages {
            entries.push(ConfigShowEntry::new(
                SEARCH_LEXICAL_RAM_TIER_REQUEST_HUGEPAGES_KEY,
                request_hugepages.to_string(),
                self.source(SEARCH_LEXICAL_RAM_TIER_REQUEST_HUGEPAGES_KEY),
            ));
        }
        if let Some(populate_on_open) = self.values.search.lexical_ram_tier.populate_on_open {
            entries.push(ConfigShowEntry::new(
                SEARCH_LEXICAL_RAM_TIER_POPULATE_ON_OPEN_KEY,
                populate_on_open.to_string(),
                self.source(SEARCH_LEXICAL_RAM_TIER_POPULATE_ON_OPEN_KEY),
            ));
        }

        for (key, value) in [
            (
                RETRIEVAL_STALE_ANCHOR_PENALTY_KEY,
                self.values.retrieval.stale_anchor_penalty,
            ),
            (
                SCORING_RECENCY_TAU_DAYS_KEY,
                self.values.scoring.recency_tau_days,
            ),
            (
                SCORING_CONFIDENCE_FLOOR_KEY,
                self.values.scoring.confidence_floor,
            ),
            (SCORING_UTILITY_FLOOR_KEY, self.values.scoring.utility_floor),
            (
                SCORING_HARMFUL_PENALTY_PER_HIT_KEY,
                self.values.scoring.harmful_penalty_per_hit,
            ),
            (
                SCORING_HARMFUL_PENALTY_FLOOR_KEY,
                self.values.scoring.harmful_penalty_floor,
            ),
            (
                SCORING_SCOPE_MATCH_BONUS_KEY,
                self.values.scoring.scope_match_bonus,
            ),
            (
                SCORING_CANDIDATE_MULTIPLIER_KEY,
                self.values.scoring.candidate_multiplier,
            ),
            (
                SCORING_ESTABLISHED_MULTIPLIER_KEY,
                self.values.scoring.established_multiplier,
            ),
            (
                SCORING_ANCHOR_MATCH_BIAS_CAP_KEY,
                self.values.scoring.anchor_match_bias_cap,
            ),
        ] {
            if let Some(value) = value {
                entries.push(ConfigShowEntry::new(
                    key,
                    value.to_string(),
                    self.source(key),
                ));
            }
        }

        // Pack section
        if let Some(ref profile) = self.values.pack.default_profile {
            entries.push(ConfigShowEntry::new(
                PACK_DEFAULT_PROFILE_KEY,
                profile.clone(),
                self.source(PACK_DEFAULT_PROFILE_KEY),
            ));
        }
        if let Some(ref format) = self.values.pack.default_format {
            entries.push(ConfigShowEntry::new(
                PACK_DEFAULT_FORMAT_KEY,
                format.clone(),
                self.source(PACK_DEFAULT_FORMAT_KEY),
            ));
        }
        if let Some(tokens) = self.values.pack.default_max_tokens {
            entries.push(ConfigShowEntry::new(
                PACK_DEFAULT_MAX_TOKENS_KEY,
                tokens.to_string(),
                self.source(PACK_DEFAULT_MAX_TOKENS_KEY),
            ));
        }
        if let Some(adaptive) = self.values.pack.adaptive_budget {
            entries.push(ConfigShowEntry::new(
                PACK_ADAPTIVE_BUDGET_KEY,
                adaptive.to_string(),
                self.source(PACK_ADAPTIVE_BUDGET_KEY),
            ));
        }
        if let Some(lambda) = self.values.pack.mmr_lambda {
            entries.push(ConfigShowEntry::new(
                PACK_MMR_LAMBDA_KEY,
                lambda.to_string(),
                self.source(PACK_MMR_LAMBDA_KEY),
            ));
        }
        if let Some(pool) = self.values.pack.candidate_pool {
            entries.push(ConfigShowEntry::new(
                PACK_CANDIDATE_POOL_KEY,
                pool.to_string(),
                self.source(PACK_CANDIDATE_POOL_KEY),
            ));
        }
        if let Some(enabled) = self.values.pack.memory_tier_admission {
            entries.push(ConfigShowEntry::new(
                PACK_MEMORY_TIER_ADMISSION_KEY,
                enabled.to_string(),
                self.source(PACK_MEMORY_TIER_ADMISSION_KEY),
            ));
        }

        // Cache section
        if let Some(enabled) = self.values.cache.pack_l2.enabled {
            entries.push(ConfigShowEntry::new(
                CACHE_PACK_L2_ENABLED_KEY,
                enabled.to_string(),
                self.source(CACHE_PACK_L2_ENABLED_KEY),
            ));
        }
        if let Some(ref directory) = self.values.cache.pack_l2.directory {
            entries.push(ConfigShowEntry::new(
                CACHE_PACK_L2_DIRECTORY_KEY,
                directory.display().to_string(),
                self.source(CACHE_PACK_L2_DIRECTORY_KEY),
            ));
        }
        if let Some(max_bytes) = self.values.cache.pack_l2.max_bytes {
            entries.push(ConfigShowEntry::new(
                CACHE_PACK_L2_MAX_BYTES_KEY,
                max_bytes.to_string(),
                self.source(CACHE_PACK_L2_MAX_BYTES_KEY),
            ));
        }
        if let Some(max_age_days) = self.values.cache.pack_l2.max_age_days {
            entries.push(ConfigShowEntry::new(
                CACHE_PACK_L2_MAX_AGE_DAYS_KEY,
                max_age_days.to_string(),
                self.source(CACHE_PACK_L2_MAX_AGE_DAYS_KEY),
            ));
        }

        // Mesh section
        if let Some(enabled) = self.values.mesh.enabled {
            entries.push(ConfigShowEntry::new(
                MESH_ENABLED_KEY,
                enabled.to_string(),
                self.source(MESH_ENABLED_KEY),
            ));
        }
        if let Some(command_mode) = self.values.mesh.command_mode {
            entries.push(ConfigShowEntry::new(
                MESH_COMMAND_MODE_KEY,
                command_mode.as_str().to_string(),
                self.source(MESH_COMMAND_MODE_KEY),
            ));
        }
        if let Some(ref bindings) = self.values.mesh.peer_group_bindings {
            entries.push(ConfigShowEntry::new(
                MESH_PEER_GROUP_BINDINGS_KEY,
                bindings.len().to_string(),
                self.source(MESH_PEER_GROUP_BINDINGS_KEY),
            ));
        }
        if let Some(ref policies) = self.values.mesh.peer_policies {
            entries.push(ConfigShowEntry::new(
                MESH_PEER_POLICIES_KEY,
                policies.len().to_string(),
                self.source(MESH_PEER_POLICIES_KEY),
            ));
        }

        // Swarm adaptive section
        if let Some(enabled) = self.values.swarm.adaptive.enabled {
            entries.push(ConfigShowEntry::new(
                SWARM_ADAPTIVE_ENABLED_KEY,
                enabled.to_string(),
                self.source(SWARM_ADAPTIVE_ENABLED_KEY),
            ));
        }
        if let Some(top_k) = self.values.swarm.adaptive.prefetch_top_k {
            entries.push(ConfigShowEntry::new(
                SWARM_ADAPTIVE_PREFETCH_TOP_K_KEY,
                top_k.to_string(),
                self.source(SWARM_ADAPTIVE_PREFETCH_TOP_K_KEY),
            ));
        }
        if let Some(budget_ms) = self.values.swarm.adaptive.prefetch_budget_ms {
            entries.push(ConfigShowEntry::new(
                SWARM_ADAPTIVE_PREFETCH_BUDGET_MS_KEY,
                budget_ms.to_string(),
                self.source(SWARM_ADAPTIVE_PREFETCH_BUDGET_MS_KEY),
            ));
        }
        if let Some(threshold) = self.values.swarm.adaptive.similarity_threshold {
            entries.push(ConfigShowEntry::new(
                SWARM_ADAPTIVE_SIMILARITY_THRESHOLD_KEY,
                threshold.to_string(),
                self.source(SWARM_ADAPTIVE_SIMILARITY_THRESHOLD_KEY),
            ));
        }
        if let Some(p99_ms) = self.values.swarm.adaptive.noisy_neighbor_p99_ms {
            entries.push(ConfigShowEntry::new(
                SWARM_ADAPTIVE_NOISY_NEIGHBOR_P99_MS_KEY,
                p99_ms.to_string(),
                self.source(SWARM_ADAPTIVE_NOISY_NEIGHBOR_P99_MS_KEY),
            ));
        }
        if let Some(backoff_ms) = self.values.swarm.adaptive.noisy_neighbor_backoff_ms {
            entries.push(ConfigShowEntry::new(
                SWARM_ADAPTIVE_NOISY_NEIGHBOR_BACKOFF_MS_KEY,
                backoff_ms.to_string(),
                self.source(SWARM_ADAPTIVE_NOISY_NEIGHBOR_BACKOFF_MS_KEY),
            ));
        }

        // Graph section
        if let Some(alpha) = self.values.graph.ppr.alpha {
            entries.push(ConfigShowEntry::new(
                GRAPH_PPR_ALPHA_KEY,
                alpha.to_string(),
                self.source(GRAPH_PPR_ALPHA_KEY),
            ));
        }
        if let Some(threshold) = self.values.graph.health.contradiction_threshold {
            entries.push(ConfigShowEntry::new(
                GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY,
                threshold.to_string(),
                self.source(GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY),
            ));
        }
        if let Some(multiplier) = self.values.graph.curate.onion_decay_max {
            entries.push(ConfigShowEntry::new(
                GRAPH_CURATE_ONION_DECAY_MAX_KEY,
                multiplier.to_string(),
                self.source(GRAPH_CURATE_ONION_DECAY_MAX_KEY),
            ));
        }
        if let Some(multiplier) = self.values.graph.curate.articulation_protection_multiplier {
            entries.push(ConfigShowEntry::new(
                GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY,
                multiplier.to_string(),
                self.source(GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY),
            ));
        }
        if let Some(boost) = self.values.graph.hits.profile_boost {
            entries.push(ConfigShowEntry::new(
                GRAPH_HITS_PROFILE_BOOST_KEY,
                boost.to_string(),
                self.source(GRAPH_HITS_PROFILE_BOOST_KEY),
            ));
        }
        if let Some(normalization) = self.values.graph.causal.min_cost_normalization {
            entries.push(ConfigShowEntry::new(
                GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY,
                normalization.to_string(),
                self.source(GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY),
            ));
        }
        if let Some(max_items) = self.values.graph.pack_dna.max_items {
            entries.push(ConfigShowEntry::new(
                GRAPH_PACK_DNA_MAX_ITEMS_KEY,
                max_items.to_string(),
                self.source(GRAPH_PACK_DNA_MAX_ITEMS_KEY),
            ));
        }
        if let Some(max_edges) = self.values.graph.pack_dna.max_edges {
            entries.push(ConfigShowEntry::new(
                GRAPH_PACK_DNA_MAX_EDGES_KEY,
                max_edges.to_string(),
                self.source(GRAPH_PACK_DNA_MAX_EDGES_KEY),
            ));
        }
        if let Some(threshold) = self.values.graph.gomory_hu.sample_threshold {
            entries.push(ConfigShowEntry::new(
                GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY,
                threshold.to_string(),
                self.source(GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY),
            ));
        }
        if let Some(size) = self.values.graph.gomory_hu.sample_size {
            entries.push(ConfigShowEntry::new(
                GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY,
                size.to_string(),
                self.source(GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY),
            ));
        }
        if let Some(cap) = self.values.graph.memory.snapshot_cap_mb {
            entries.push(ConfigShowEntry::new(
                GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY,
                cap.to_string(),
                self.source(GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY),
            ));
        }
        if let Some(cap) = self.values.graph.memory.per_algorithm_cap_mb {
            entries.push(ConfigShowEntry::new(
                GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY,
                cap.to_string(),
                self.source(GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY),
            ));
        }
        if let Some(percent) = self.values.graph.memory.degraded_below_pct {
            entries.push(ConfigShowEntry::new(
                GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY,
                percent.to_string(),
                self.source(GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY),
            ));
        }
        if let Some(basis_points) = self.values.graph.memory.growth_multiplier_basis_points {
            entries.push(ConfigShowEntry::new(
                GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY,
                basis_points.to_string(),
                self.source(GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY),
            ));
        }
        if let Some(days) = self.values.graph.witnesses.retention_days {
            entries.push(ConfigShowEntry::new(
                GRAPH_WITNESSES_RETENTION_DAYS_KEY,
                days.to_string(),
                self.source(GRAPH_WITNESSES_RETENTION_DAYS_KEY),
            ));
        }
        if let Some(ref overrides) = self.values.graph.witnesses.algorithm_ttl_days {
            entries.push(ConfigShowEntry::new(
                GRAPH_WITNESSES_ALGORITHM_TTL_DAYS_KEY,
                overrides.len().to_string(),
                self.source(GRAPH_WITNESSES_ALGORITHM_TTL_DAYS_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.ppr_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_PPR_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_PPR_ENABLED_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.pack_dna_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_PACK_DNA_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_PACK_DNA_ENABLED_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.causal_explain_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_CAUSAL_EXPLAIN_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_CAUSAL_EXPLAIN_ENABLED_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.structural_health_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_STRUCTURAL_HEALTH_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_STRUCTURAL_HEALTH_ENABLED_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.structural_decay_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_STRUCTURAL_DECAY_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_STRUCTURAL_DECAY_ENABLED_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.proximity_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_PROXIMITY_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_PROXIMITY_ENABLED_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.revision_dominance_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.skyline_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_SKYLINE_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_SKYLINE_ENABLED_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.load_bearing_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_LOAD_BEARING_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_LOAD_BEARING_ENABLED_KEY),
            ));
        }
        if let Some(enabled) = self.values.graph.feature.hits_profiles_enabled {
            entries.push(ConfigShowEntry::new(
                GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY,
                enabled.to_string(),
                self.source(GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY),
            ));
        }

        // Curation section
        if let Some(sim) = self.values.curation.duplicate_similarity {
            entries.push(ConfigShowEntry::new(
                CURATION_DUPLICATE_SIMILARITY_KEY,
                sim.to_string(),
                self.source(CURATION_DUPLICATE_SIMILARITY_KEY),
            ));
        }
        if let Some(weight) = self.values.curation.harmful_weight {
            entries.push(ConfigShowEntry::new(
                CURATION_HARMFUL_WEIGHT_KEY,
                weight.to_string(),
                self.source(CURATION_HARMFUL_WEIGHT_KEY),
            ));
        }
        if let Some(days) = self.values.curation.decay_half_life_days {
            entries.push(ConfigShowEntry::new(
                CURATION_DECAY_HALF_LIFE_DAYS_KEY,
                days.to_string(),
                self.source(CURATION_DECAY_HALF_LIFE_DAYS_KEY),
            ));
        }
        if let Some(threshold) = self.values.curation.specificity_min {
            entries.push(ConfigShowEntry::new(
                CURATION_SPECIFICITY_MIN_KEY,
                threshold.to_string(),
                self.source(CURATION_SPECIFICITY_MIN_KEY),
            ));
        }

        // Journal section
        if let Some(enabled) = self.values.journal.enabled {
            entries.push(ConfigShowEntry::new(
                JOURNAL_ENABLED_KEY,
                enabled.to_string(),
                self.source(JOURNAL_ENABLED_KEY),
            ));
        }
        if let Some(days) = self.values.journal.retention_days {
            entries.push(ConfigShowEntry::new(
                JOURNAL_RETENTION_DAYS_KEY,
                days.to_string(),
                self.source(JOURNAL_RETENTION_DAYS_KEY),
            ));
        }

        // Primer section
        if let Some(tokens) = self.values.primer.default_tokens {
            entries.push(ConfigShowEntry::new(
                PRIMER_DEFAULT_TOKENS_KEY,
                tokens.to_string(),
                self.source(PRIMER_DEFAULT_TOKENS_KEY),
            ));
        }

        // Decide section
        if let Some(days) = self.values.decide.revisit_warning_days {
            entries.push(ConfigShowEntry::new(
                DECIDE_REVISIT_WARNING_DAYS_KEY,
                days.to_string(),
                self.source(DECIDE_REVISIT_WARNING_DAYS_KEY),
            ));
        }

        // Handoff section
        if let Some(threshold) = self.values.handoff.stale_threshold.memories_added {
            entries.push(ConfigShowEntry::new(
                HANDOFF_STALE_MEMORIES_ADDED_KEY,
                threshold.to_string(),
                self.source(HANDOFF_STALE_MEMORIES_ADDED_KEY),
            ));
        }
        if let Some(threshold) = self.values.handoff.stale_threshold.any_expired_in_pack {
            entries.push(ConfigShowEntry::new(
                HANDOFF_STALE_ANY_EXPIRED_IN_PACK_KEY,
                threshold.to_string(),
                self.source(HANDOFF_STALE_ANY_EXPIRED_IN_PACK_KEY),
            ));
        }
        if let Some(threshold) = self.values.handoff.stale_threshold.content_drift_score {
            entries.push(ConfigShowEntry::new(
                HANDOFF_STALE_CONTENT_DRIFT_SCORE_KEY,
                threshold.to_string(),
                self.source(HANDOFF_STALE_CONTENT_DRIFT_SCORE_KEY),
            ));
        }
        if let Some(threshold) = self.values.handoff.stale_threshold.memories_revised {
            entries.push(ConfigShowEntry::new(
                HANDOFF_STALE_MEMORIES_REVISED_KEY,
                threshold.to_string(),
                self.source(HANDOFF_STALE_MEMORIES_REVISED_KEY),
            ));
        }

        // Learn section
        if let Some(threshold) = self.values.learn.cluster_coherence_threshold {
            entries.push(ConfigShowEntry::new(
                LEARN_CLUSTER_COHERENCE_THRESHOLD_KEY,
                threshold.to_string(),
                self.source(LEARN_CLUSTER_COHERENCE_THRESHOLD_KEY),
            ));
        }
        if let Some(threshold) = self.values.learn.decay.demote_threshold {
            entries.push(ConfigShowEntry::new(
                LEARN_DECAY_DEMOTE_THRESHOLD_KEY,
                threshold.to_string(),
                self.source(LEARN_DECAY_DEMOTE_THRESHOLD_KEY),
            ));
        }
        if let Some(threshold) = self.values.learn.decay.forget_threshold {
            entries.push(ConfigShowEntry::new(
                LEARN_DECAY_FORGET_THRESHOLD_KEY,
                threshold.to_string(),
                self.source(LEARN_DECAY_FORGET_THRESHOLD_KEY),
            ));
        }
        if let Some(days) = self.values.learn.decay.working_half_life_days {
            entries.push(ConfigShowEntry::new(
                LEARN_DECAY_WORKING_HALF_LIFE_DAYS_KEY,
                days.to_string(),
                self.source(LEARN_DECAY_WORKING_HALF_LIFE_DAYS_KEY),
            ));
        }
        if let Some(days) = self.values.learn.decay.episodic_event_half_life_days {
            entries.push(ConfigShowEntry::new(
                LEARN_DECAY_EPISODIC_EVENT_HALF_LIFE_DAYS_KEY,
                days.to_string(),
                self.source(LEARN_DECAY_EPISODIC_EVENT_HALF_LIFE_DAYS_KEY),
            ));
        }
        if let Some(days) = self.values.learn.decay.episodic_failure_half_life_days {
            entries.push(ConfigShowEntry::new(
                LEARN_DECAY_EPISODIC_FAILURE_HALF_LIFE_DAYS_KEY,
                days.to_string(),
                self.source(LEARN_DECAY_EPISODIC_FAILURE_HALF_LIFE_DAYS_KEY),
            ));
        }
        if let Some(days) = self.values.learn.decay.semantic_fact_half_life_days {
            entries.push(ConfigShowEntry::new(
                LEARN_DECAY_SEMANTIC_FACT_HALF_LIFE_DAYS_KEY,
                days.to_string(),
                self.source(LEARN_DECAY_SEMANTIC_FACT_HALF_LIFE_DAYS_KEY),
            ));
        }
        if let Some(days) = self.values.learn.decay.procedural_rule_half_life_days {
            entries.push(ConfigShowEntry::new(
                LEARN_DECAY_PROCEDURAL_RULE_HALF_LIFE_DAYS_KEY,
                days.to_string(),
                self.source(LEARN_DECAY_PROCEDURAL_RULE_HALF_LIFE_DAYS_KEY),
            ));
        }
        if let Some(days) = self.values.learn.decay.default_half_life_days {
            entries.push(ConfigShowEntry::new(
                LEARN_DECAY_DEFAULT_HALF_LIFE_DAYS_KEY,
                days.to_string(),
                self.source(LEARN_DECAY_DEFAULT_HALF_LIFE_DAYS_KEY),
            ));
        }

        // Feedback section
        if let Some(rate) = self.values.feedback.harmful_per_source_per_hour {
            entries.push(ConfigShowEntry::new(
                FEEDBACK_HARMFUL_PER_SOURCE_PER_HOUR_KEY,
                rate.to_string(),
                self.source(FEEDBACK_HARMFUL_PER_SOURCE_PER_HOUR_KEY),
            ));
        }
        if let Some(window) = self.values.feedback.harmful_burst_window_seconds {
            entries.push(ConfigShowEntry::new(
                FEEDBACK_HARMFUL_BURST_WINDOW_SECONDS_KEY,
                window.to_string(),
                self.source(FEEDBACK_HARMFUL_BURST_WINDOW_SECONDS_KEY),
            ));
        }
        if let Some(writes) = self.values.feedback.write_immune_writes_per_hour {
            entries.push(ConfigShowEntry::new(
                FEEDBACK_WRITE_IMMUNE_WRITES_PER_HOUR_KEY,
                writes.to_string(),
                self.source(FEEDBACK_WRITE_IMMUNE_WRITES_PER_HOUR_KEY),
            ));
        }
        if let Some(ratio) = self.values.feedback.write_immune_near_duplicate_ratio {
            entries.push(ConfigShowEntry::new(
                FEEDBACK_WRITE_IMMUNE_NEAR_DUPLICATE_RATIO_KEY,
                ratio.to_string(),
                self.source(FEEDBACK_WRITE_IMMUNE_NEAR_DUPLICATE_RATIO_KEY),
            ));
        }
        if let Some(ref sources) = self.values.feedback.write_immune_source_whitelist {
            entries.push(ConfigShowEntry::new(
                FEEDBACK_WRITE_IMMUNE_SOURCE_WHITELIST_KEY,
                sources.join(","),
                self.source(FEEDBACK_WRITE_IMMUNE_SOURCE_WHITELIST_KEY),
            ));
        }

        // Redaction defaults section
        if let Some(level) = self.values.redaction.defaults.export {
            entries.push(ConfigShowEntry::new(
                REDACTION_DEFAULT_EXPORT_KEY,
                level.as_str().to_string(),
                self.source(REDACTION_DEFAULT_EXPORT_KEY),
            ));
        }
        if let Some(level) = self.values.redaction.defaults.handoff_create {
            entries.push(ConfigShowEntry::new(
                REDACTION_DEFAULT_HANDOFF_CREATE_KEY,
                level.as_str().to_string(),
                self.source(REDACTION_DEFAULT_HANDOFF_CREATE_KEY),
            ));
        }
        if let Some(level) = self.values.redaction.defaults.context_json {
            entries.push(ConfigShowEntry::new(
                REDACTION_DEFAULT_CONTEXT_JSON_KEY,
                level.as_str().to_string(),
                self.source(REDACTION_DEFAULT_CONTEXT_JSON_KEY),
            ));
        }
        if let Some(level) = self.values.redaction.defaults.support_bundle {
            entries.push(ConfigShowEntry::new(
                REDACTION_DEFAULT_SUPPORT_BUNDLE_KEY,
                level.as_str().to_string(),
                self.source(REDACTION_DEFAULT_SUPPORT_BUNDLE_KEY),
            ));
        }

        // Policy section
        if let Some(ref phrases) = self.values.policy.secret_detector.allow_phrases {
            entries.push(ConfigShowEntry::new(
                POLICY_SECRET_DETECTOR_ALLOW_PHRASES_KEY,
                phrases.join(","),
                self.source(POLICY_SECRET_DETECTOR_ALLOW_PHRASES_KEY),
            ));
        }
        if let Some(ref regexes) = self.values.policy.secret_detector.allow_regex {
            entries.push(ConfigShowEntry::new(
                POLICY_SECRET_DETECTOR_ALLOW_REGEX_KEY,
                regexes.join(","),
                self.source(POLICY_SECRET_DETECTOR_ALLOW_REGEX_KEY),
            ));
        }
        if let Some(enabled) = self.values.policy.output_redaction.enabled {
            entries.push(ConfigShowEntry::new(
                POLICY_OUTPUT_REDACTION_ENABLED_KEY,
                enabled.to_string(),
                self.source(POLICY_OUTPUT_REDACTION_ENABLED_KEY),
            ));
        }

        // Privacy section
        if let Some(redact) = self.values.privacy.redact_secrets {
            entries.push(ConfigShowEntry::new(
                PRIVACY_REDACT_SECRETS_KEY,
                redact.to_string(),
                self.source(PRIVACY_REDACT_SECRETS_KEY),
            ));
        }
        if let Some(ref classes) = self.values.privacy.redaction_classes {
            entries.push(ConfigShowEntry::new(
                PRIVACY_REDACTION_CLASSES_KEY,
                classes.join(","),
                self.source(PRIVACY_REDACTION_CLASSES_KEY),
            ));
        }
        if let Some(gate) = self.values.privacy.primer_keyword_gate {
            entries.push(ConfigShowEntry::new(
                PRIVACY_PRIMER_KEYWORD_GATE_KEY,
                gate.as_str().to_owned(),
                self.source(PRIVACY_PRIMER_KEYWORD_GATE_KEY),
            ));
        }

        // Trust section
        if let Some(ref class) = self.values.trust.default_class {
            entries.push(ConfigShowEntry::new(
                TRUST_DEFAULT_CLASS_KEY,
                class.clone(),
                self.source(TRUST_DEFAULT_CLASS_KEY),
            ));
        }
        if let Some(guard) = self.values.trust.prompt_injection_guard {
            entries.push(ConfigShowEntry::new(
                TRUST_PROMPT_INJECTION_GUARD_KEY,
                guard.to_string(),
                self.source(TRUST_PROMPT_INJECTION_GUARD_KEY),
            ));
        }

        // Memory section (global-lane posture, bd-1bfwa.3)
        if let Some(include_global) = self.values.memory.include_global {
            entries.push(ConfigShowEntry::new(
                MEMORY_INCLUDE_GLOBAL_KEY,
                include_global.to_string(),
                self.source(MEMORY_INCLUDE_GLOBAL_KEY),
            ));
        }
        if let Some(participate) = self.values.memory.participate {
            entries.push(ConfigShowEntry::new(
                MEMORY_PARTICIPATE_KEY,
                participate.to_string(),
                self.source(MEMORY_PARTICIPATE_KEY),
            ));
        }

        let entry_count = entries.len();
        ConfigShowReport {
            schema: "ee.config.show.v1",
            entries,
            entry_count,
        }
    }
}

/// A single config entry with source attribution.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ConfigShowEntry {
    pub key: &'static str,
    pub value: String,
    pub source: &'static str,
}

impl ConfigShowEntry {
    #[must_use]
    pub fn new(key: &'static str, value: String, source: Option<ConfigValueSource>) -> Self {
        Self {
            key,
            value,
            source: source.map_or("unknown", ConfigValueSource::as_str),
        }
    }
}

/// Report showing merged config with source attribution for each key.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ConfigShowReport {
    pub schema: &'static str,
    pub entries: Vec<ConfigShowEntry>,
    pub entry_count: usize,
}

/// Build the documented default config from one environment snapshot.
///
/// Storage defaults follow an absolute XDG data root, then the home directory.
/// When neither is available, those two entries remain absent: a caller may
/// already address a workspace store or provide explicit storage paths. Other
/// defaults do not depend on an ambient directory. Explicit configuration
/// paths are still expanded and validated by their own layer parsers.
#[must_use]
pub fn built_in_config(expander: &PathExpander) -> ConfigFile {
    let user_data_root = expander
        .absolute_env_path("XDG_DATA_HOME")
        .map(|root| root.join("ee"))
        .or_else(|| expander.home_dir().map(|home| home.join(".local/share/ee")));
    ConfigFile {
        storage: StorageConfig {
            database_path: user_data_root.as_ref().map(|root| root.join("ee.db")),
            index_dir: user_data_root.as_ref().map(|root| root.join("indexes")),
            jsonl_export: Some(false),
            read_pool: ReadPoolConfig {
                size: Some(1),
                idle_timeout_seconds: Some(30),
                max_pin_duration_seconds: Some(30),
                acquire_timeout_ms: Some(5000),
                pin_snapshot: Some(true),
            },
        },
        runtime: RuntimeConfig {
            daemon: Some(false),
            job_budget_ms: Some(5000),
            explanation_budget_ms: None,
            import_batch_size: Some(200),
        },
        write: WriteConfig {
            group_commit_enabled: Some(false),
            batch_window_ms: Some(2),
            max_batch_size: Some(64),
            max_inflight_bytes: Some(4_194_304),
        },
        cass: CassConfig {
            enabled: Some(true),
            binary: Some("cass".to_string()),
            since: Some("90d".to_string()),
            subprocess_timeout_secs: Some(30),
        },
        search: SearchConfig {
            default_speed: Some(SearchSpeed::Balanced),
            lexical_weight: Some(0.45),
            semantic_weight: Some(0.45),
            graph_weight: Some(0.10),
            rerank: Some(SearchRerankMode::Auto),
            rerank_top_k: Some(50),
            query_miss_retention_days: Some(30),
            lexical_ram_tier: SearchLexicalRamTierConfig {
                enabled: Some(false),
                request_hugepages: Some(false),
                populate_on_open: Some(true),
            },
        },
        retrieval: RetrievalConfig {
            stale_anchor_penalty: Some(f64::from(
                crate::search::scoring::DEFAULT_STALE_ANCHOR_PENALTY,
            )),
        },
        scoring: ScoringConfig {
            recency_tau_days: Some(30.0),
            confidence_floor: Some(0.1),
            utility_floor: Some(0.5),
            harmful_penalty_per_hit: Some(0.1),
            harmful_penalty_floor: Some(0.2),
            scope_match_bonus: Some(1.2),
            candidate_multiplier: Some(0.5),
            established_multiplier: Some(1.0),
            anchor_match_bias_cap: Some(0.08),
        },
        pack: PackConfig {
            default_profile: Some("balanced".to_string()),
            default_format: Some("markdown".to_string()),
            default_max_tokens: Some(4000),
            adaptive_budget: Some(false),
            mmr_lambda: Some(f64::from(DEFAULT_PACK_MMR_LAMBDA)),
            candidate_pool: Some(100),
            memory_tier_admission: Some(false),
            // Unset: the pack falls back to the in-code 70/20/10 LOD default,
            // keeping existing pack goldens byte-identical (bd-1n0np.5.2).
            lod_full_basis_points: None,
            lod_truncated_preview_basis_points: None,
            lod_link_only_basis_points: None,
            // Unset: the in-code 32-row default applies (bd-7lvbg.6).
            baseline_ledger_max_rows: None,
        },
        task_lens: TaskLensConfig::default(),
        handoff: HandoffConfig {
            stale_threshold: HandoffStaleThresholdConfig {
                memories_added: Some(20),
                any_expired_in_pack: Some(true),
                content_drift_score: Some(0.15),
                memories_revised: Some(0),
            },
        },
        cache: CacheConfig {
            pack_l2: PackL2CacheConfig {
                enabled: Some(true),
                directory: Some(PathBuf::new()),
                max_bytes: Some(1_073_741_824),
                max_age_days: Some(30),
            },
        },
        mesh: MeshConfig {
            enabled: Some(false),
            command_mode: Some(MeshCommandMode::Off),
            peer_group_bindings: Some(Vec::new()),
            peer_policies: Some(Vec::new()),
        },
        swarm: SwarmConfig {
            adaptive: SwarmAdaptiveConfig {
                enabled: Some(false),
                prefetch_top_k: Some(3),
                prefetch_budget_ms: Some(50),
                similarity_threshold: Some(0.10),
                noisy_neighbor_p99_ms: Some(200),
                noisy_neighbor_backoff_ms: Some(25),
            },
        },
        graph: GraphConfig {
            ppr: GraphPprConfig { alpha: Some(0.30) },
            health: GraphHealthConfig {
                contradiction_threshold: Some(0.20),
            },
            curate: GraphCurateConfig {
                onion_decay_max: Some(3.0),
                articulation_protection_multiplier: Some(0.5),
            },
            hits: GraphHitsConfig {
                profile_boost: Some(0.5),
            },
            causal: GraphCausalConfig {
                min_cost_normalization: Some(1.0),
            },
            pack_dna: GraphPackDnaConfig {
                max_items: Some(10),
                max_edges: Some(30),
            },
            gomory_hu: GraphGomoryHuConfig {
                sample_threshold: Some(500),
                sample_size: Some(100),
            },
            memory: GraphMemoryConfig {
                snapshot_cap_mb: Some(250),
                per_algorithm_cap_mb: Some(100),
                degraded_below_pct: Some(80),
                growth_multiplier_basis_points: Some(15_000),
            },
            witnesses: GraphWitnessesConfig {
                retention_days: Some(30),
                algorithm_ttl_days: Some(BTreeMap::new()),
            },
            feature: GraphFeatureFlagsConfig {
                ppr_enabled: Some(false),
                pack_dna_enabled: Some(false),
                causal_explain_enabled: Some(false),
                structural_health_enabled: Some(false),
                structural_decay_enabled: Some(false),
                proximity_enabled: Some(false),
                revision_dominance_enabled: Some(false),
                skyline_enabled: Some(false),
                load_bearing_enabled: Some(false),
                hits_profiles_enabled: Some(false),
            },
        },
        curation: CurationConfig {
            duplicate_similarity: Some(0.92),
            harmful_weight: Some(2.5),
            decay_half_life_days: Some(60),
            specificity_min: Some(0.45),
        },
        journal: JournalConfig {
            enabled: Some(true),
            retention_days: Some(14),
        },
        primer: PrimerConfig {
            default_tokens: Some(600),
        },
        decide: DecideConfig {
            revisit_warning_days: Some(14),
        },
        learn: LearnConfig {
            cluster_coherence_threshold: Some(0.55),
            decay: LearnDecayConfig {
                demote_threshold: Some(0.05),
                forget_threshold: Some(0.01),
                working_half_life_days: Some(1.0),
                episodic_event_half_life_days: Some(30.0),
                episodic_failure_half_life_days: Some(90.0),
                semantic_fact_half_life_days: Some(180.0),
                procedural_rule_half_life_days: Some(365.0),
                default_half_life_days: Some(30.0),
            },
        },
        // The write_immune_* defaults live with `ee remember` in
        // core::write_owner; config does not depend on core.
        feedback: FeedbackConfig {
            harmful_per_source_per_hour: Some(5),
            harmful_burst_window_seconds: Some(3600),
            write_immune_writes_per_hour: None,
            write_immune_near_duplicate_ratio: None,
            write_immune_source_whitelist: None,
        },
        redaction: RedactionConfig {
            defaults: RedactionDefaultsConfig {
                export: Some(RedactionLevel::Strict),
                handoff_create: Some(RedactionLevel::Standard),
                context_json: Some(RedactionLevel::Minimal),
                support_bundle: Some(RedactionLevel::Paranoid),
            },
        },
        policy: PolicyConfig {
            output_redaction: OutputRedactionConfig {
                enabled: Some(true),
            },
            ..PolicyConfig::default()
        },
        privacy: PrivacyConfig {
            redact_secrets: Some(true),
            redaction_classes: Some(vec![
                "api_key".to_string(),
                "jwt".to_string(),
                "password".to_string(),
                "private_key".to_string(),
                "ssh_key".to_string(),
                // SRR6.46.1 / bd-36bbk.1.1: tailscale identity material
                // (selfNodeKey, selfTailscaleIp, selfMagicDnsName, tailnetId,
                // tailnetDisplayName, selfAdvertisedTags, binaryVersionRaw,
                // binaryAbsolutePath) is sensitive in shared support bundles.
                // The strip pass for these fields lives in
                // src/obs/volatile_fields.rs (registered there as VOLATILE_FIELD_NAMES);
                // adding the class here tags any payload that contained
                // them with the well-known `tailscale_metadata` class name
                // so `ee support bundle --redaction standard|paranoid`
                // surfaces the redaction provenance in
                // ee.redaction.event.v1 records and the recorder
                // payload-class label.
                "tailscale_metadata".to_string(),
            ]),
            primer_keyword_gate: Some(PrimerKeywordGate::Keyword),
        },
        trust: TrustConfig {
            default_class: Some("agent_assertion".to_string()),
            prompt_injection_guard: Some(true),
        },
        memory: MemoryConfig {
            // Defaults preserve the opt-in-by-presence behavior: the global
            // lane is consulted whenever a store exists (ADR 0069 / bd-1bfwa.3).
            include_global: Some(true),
            participate: Some(true),
        },
    }
}

/// Parse supported `EE_*` environment variables into a config layer.
///
/// # Errors
///
/// Returns [`EnvironmentConfigError`] when an override cannot be decoded,
/// parsed, or path-expanded.
pub fn config_from_env(
    env: &BTreeMap<String, OsString>,
    expander: &PathExpander,
) -> Result<ConfigFile, EnvironmentConfigError> {
    let adaptive_enabled = optional_env_bool_flag(env, EnvVar::DisableAdaptive.name())?
        .and_then(|disabled| if disabled { Some(false) } else { None });

    Ok(ConfigFile {
        storage: StorageConfig {
            database_path: optional_env_path(env, EnvVar::DatabasePath.name(), expander)?,
            index_dir: optional_env_path(env, EnvVar::IndexDir.name(), expander)?,
            jsonl_export: None,
            read_pool: ReadPoolConfig {
                size: optional_env_u64(env, EnvVar::ReadPoolSize.name())?,
                idle_timeout_seconds: optional_env_u64(
                    env,
                    EnvVar::ReadPoolIdleTimeoutSeconds.name(),
                )?,
                max_pin_duration_seconds: optional_env_u64(
                    env,
                    EnvVar::ReadPoolMaxPinSeconds.name(),
                )?,
                acquire_timeout_ms: optional_env_u64(env, EnvVar::ReadPoolAcquireTimeoutMs.name())?,
                pin_snapshot: optional_env_bool_flag(env, EnvVar::ReadPoolDisablePin.name())?
                    .map(|disabled| !disabled),
            },
        },
        runtime: RuntimeConfig {
            // Optional explanation tuning must not make primary search fail to
            // load config. Its owner validates the raw override separately and
            // reports an advisory degradation when the value is malformed.
            explanation_budget_ms: optional_env_u64(env, EnvVar::ExplanationBudgetMs.name())
                .unwrap_or(None),
            ..RuntimeConfig::default()
        },
        write: WriteConfig {
            group_commit_enabled: optional_env_bool_flag(
                env,
                EnvVar::WriteGroupCommitEnabled.name(),
            )?,
            batch_window_ms: optional_env_u64(env, EnvVar::WriteGroupCommitBatchWindowMs.name())?,
            max_batch_size: optional_env_u64(env, EnvVar::WriteGroupCommitMaxBatchSize.name())?,
            max_inflight_bytes: optional_env_u64(
                env,
                EnvVar::WriteGroupCommitMaxInflightBytes.name(),
            )?,
        },
        cass: CassConfig {
            subprocess_timeout_secs: optional_env_u64(env, EnvVar::CassTimeoutSecs.name())?,
            ..CassConfig::default()
        },
        search: SearchConfig {
            query_miss_retention_days: optional_env_u64(
                env,
                EnvVar::QueryMissRetentionDays.name(),
            )?,
            lexical_ram_tier: SearchLexicalRamTierConfig {
                enabled: optional_env_bool_flag(env, EnvVar::LexicalIndexPinRam.name())?,
                request_hugepages: optional_env_bool_flag(
                    env,
                    EnvVar::LexicalIndexHugepages.name(),
                )?,
                populate_on_open: None,
            },
            ..SearchConfig::default()
        },
        handoff: HandoffConfig::default(),
        cache: CacheConfig {
            pack_l2: PackL2CacheConfig {
                enabled: optional_env_bool_flag(env, EnvVar::L2PackCacheDisable.name())?
                    .map(|disabled| !disabled),
                directory: optional_env_path(env, EnvVar::L2PackCacheDir.name(), expander)?,
                max_bytes: optional_env_u64(env, EnvVar::L2PackCacheBytes.name())?,
                max_age_days: None,
            },
        },
        mesh: MeshConfig {
            enabled: optional_env_bool_flag(env, EnvVar::MeshEnabled.name())?,
            command_mode: optional_env_mesh_command_mode(env, EnvVar::MeshMode.name())?,
            peer_group_bindings: None,
            peer_policies: None,
        },
        swarm: SwarmConfig {
            adaptive: SwarmAdaptiveConfig {
                enabled: adaptive_enabled,
                prefetch_top_k: None,
                prefetch_budget_ms: None,
                similarity_threshold: None,
                noisy_neighbor_p99_ms: optional_env_u64(env, EnvVar::AdaptiveNoisyP99Ms.name())?,
                noisy_neighbor_backoff_ms: optional_env_u64(env, EnvVar::AdaptiveBackoffMs.name())?,
            },
        },
        graph: GraphConfig {
            memory: GraphMemoryConfig {
                snapshot_cap_mb: optional_env_u64(env, EnvVar::GraphMemorySnapshotCapMb.name())?,
                per_algorithm_cap_mb: optional_env_u64(
                    env,
                    EnvVar::GraphMemoryPerAlgorithmCapMb.name(),
                )?,
                degraded_below_pct: optional_env_u64(
                    env,
                    EnvVar::GraphMemoryDegradedBelowPct.name(),
                )?,
                growth_multiplier_basis_points: optional_env_u64(
                    env,
                    EnvVar::GraphMemoryGrowthMultiplierBasisPoints.name(),
                )?,
            },
            witnesses: GraphWitnessesConfig {
                retention_days: optional_env_u64(env, EnvVar::GraphWitnessesRetentionDays.name())?,
                algorithm_ttl_days: None,
            },
            ..GraphConfig::default()
        },
        pack: PackConfig {
            default_profile: optional_env_string(env, EnvVar::Profile.name())?,
            default_format: None,
            default_max_tokens: optional_env_u64(env, EnvVar::MaxTokens.name())?,
            adaptive_budget: None,
            mmr_lambda: None,
            candidate_pool: None,
            memory_tier_admission: None,
            // No environment variables drive LOD tier ratios.
            lod_full_basis_points: None,
            lod_truncated_preview_basis_points: None,
            lod_link_only_basis_points: None,
            // No environment variable drives the baseline-ledger cap.
            baseline_ledger_max_rows: None,
        },
        task_lens: TaskLensConfig::default(),
        retrieval: RetrievalConfig::default(),
        scoring: ScoringConfig::default(),
        curation: CurationConfig::default(),
        journal: JournalConfig {
            enabled: optional_env_bool_flag(env, EnvVar::JournalEnabled.name())?,
            retention_days: optional_env_u64(env, EnvVar::JournalRetentionDays.name())?,
        },
        primer: PrimerConfig::default(),
        decide: DecideConfig::default(),
        learn: LearnConfig::default(),
        feedback: FeedbackConfig {
            harmful_per_source_per_hour: optional_env_u64(
                env,
                EnvVar::HarmfulPerSourcePerHour.name(),
            )?,
            harmful_burst_window_seconds: optional_env_u64(
                env,
                EnvVar::HarmfulBurstWindowSeconds.name(),
            )?,
            write_immune_writes_per_hour: None,
            write_immune_near_duplicate_ratio: None,
            write_immune_source_whitelist: None,
        },
        redaction: RedactionConfig::default(),
        policy: PolicyConfig::default(),
        privacy: PrivacyConfig::default(),
        trust: TrustConfig::default(),
        memory: MemoryConfig::default(),
    })
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EnvironmentConfigError {
    InvalidUnicode {
        variable: &'static str,
    },
    InvalidUnsignedInteger {
        variable: &'static str,
        value: String,
    },
    InvalidBoolean {
        variable: &'static str,
        value: String,
    },
    InvalidMeshCommandMode {
        variable: &'static str,
        value: String,
    },
    PathExpansion {
        variable: &'static str,
        source: PathExpansionError,
    },
}

impl fmt::Display for EnvironmentConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUnicode { variable } => {
                write!(
                    formatter,
                    "environment variable `{variable}` is not valid UTF-8"
                )
            }
            Self::InvalidUnsignedInteger { variable, value } => write!(
                formatter,
                "environment variable `{variable}` must be a non-negative integer, got `{value}`"
            ),
            Self::InvalidBoolean { variable, value } => write!(
                formatter,
                "environment variable `{variable}` must be `true`/`false`, `1`/`0`, `yes`/`no`, or `on`/`off`, got `{value}`"
            ),
            Self::InvalidMeshCommandMode { variable, value } => write!(
                formatter,
                "environment variable `{variable}` must be one of `off`, `cache`, `revisable`, or `blocking`, got `{value}`"
            ),
            Self::PathExpansion { variable, source } => {
                write!(formatter, "failed to expand `{variable}`: {source}")
            }
        }
    }
}

impl std::error::Error for EnvironmentConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::PathExpansion { source, .. } => Some(source),
            Self::InvalidUnicode { .. }
            | Self::InvalidUnsignedInteger { .. }
            | Self::InvalidBoolean { .. }
            | Self::InvalidMeshCommandMode { .. } => None,
        }
    }
}

#[must_use]
pub fn merge_config(layers: &ConfigLayers) -> MergedConfig {
    let mut sources = BTreeMap::new();
    let values = ConfigFile {
        storage: StorageConfig {
            database_path: pick_field(
                &mut sources,
                STORAGE_DATABASE_PATH_KEY,
                &layers.cli.storage.database_path,
                &layers.environment.storage.database_path,
                &layers.project.storage.database_path,
                &layers.user.storage.database_path,
                &layers.defaults.storage.database_path,
            ),
            index_dir: pick_field(
                &mut sources,
                STORAGE_INDEX_DIR_KEY,
                &layers.cli.storage.index_dir,
                &layers.environment.storage.index_dir,
                &layers.project.storage.index_dir,
                &layers.user.storage.index_dir,
                &layers.defaults.storage.index_dir,
            ),
            jsonl_export: pick_field(
                &mut sources,
                STORAGE_JSONL_EXPORT_KEY,
                &layers.cli.storage.jsonl_export,
                &layers.environment.storage.jsonl_export,
                &layers.project.storage.jsonl_export,
                &layers.user.storage.jsonl_export,
                &layers.defaults.storage.jsonl_export,
            ),
            read_pool: ReadPoolConfig {
                size: pick_field(
                    &mut sources,
                    STORAGE_READ_POOL_SIZE_KEY,
                    &layers.cli.storage.read_pool.size,
                    &layers.environment.storage.read_pool.size,
                    &layers.project.storage.read_pool.size,
                    &layers.user.storage.read_pool.size,
                    &layers.defaults.storage.read_pool.size,
                ),
                idle_timeout_seconds: pick_field(
                    &mut sources,
                    STORAGE_READ_POOL_IDLE_TIMEOUT_SECONDS_KEY,
                    &layers.cli.storage.read_pool.idle_timeout_seconds,
                    &layers.environment.storage.read_pool.idle_timeout_seconds,
                    &layers.project.storage.read_pool.idle_timeout_seconds,
                    &layers.user.storage.read_pool.idle_timeout_seconds,
                    &layers.defaults.storage.read_pool.idle_timeout_seconds,
                ),
                max_pin_duration_seconds: pick_field(
                    &mut sources,
                    STORAGE_READ_POOL_MAX_PIN_DURATION_SECONDS_KEY,
                    &layers.cli.storage.read_pool.max_pin_duration_seconds,
                    &layers
                        .environment
                        .storage
                        .read_pool
                        .max_pin_duration_seconds,
                    &layers.project.storage.read_pool.max_pin_duration_seconds,
                    &layers.user.storage.read_pool.max_pin_duration_seconds,
                    &layers.defaults.storage.read_pool.max_pin_duration_seconds,
                ),
                acquire_timeout_ms: pick_field(
                    &mut sources,
                    STORAGE_READ_POOL_ACQUIRE_TIMEOUT_MS_KEY,
                    &layers.cli.storage.read_pool.acquire_timeout_ms,
                    &layers.environment.storage.read_pool.acquire_timeout_ms,
                    &layers.project.storage.read_pool.acquire_timeout_ms,
                    &layers.user.storage.read_pool.acquire_timeout_ms,
                    &layers.defaults.storage.read_pool.acquire_timeout_ms,
                ),
                pin_snapshot: pick_field(
                    &mut sources,
                    STORAGE_READ_POOL_PIN_SNAPSHOT_KEY,
                    &layers.cli.storage.read_pool.pin_snapshot,
                    &layers.environment.storage.read_pool.pin_snapshot,
                    &layers.project.storage.read_pool.pin_snapshot,
                    &layers.user.storage.read_pool.pin_snapshot,
                    &layers.defaults.storage.read_pool.pin_snapshot,
                ),
            },
        },
        runtime: RuntimeConfig {
            daemon: pick_field(
                &mut sources,
                RUNTIME_DAEMON_KEY,
                &layers.cli.runtime.daemon,
                &layers.environment.runtime.daemon,
                &layers.project.runtime.daemon,
                &layers.user.runtime.daemon,
                &layers.defaults.runtime.daemon,
            ),
            job_budget_ms: pick_field(
                &mut sources,
                RUNTIME_JOB_BUDGET_MS_KEY,
                &layers.cli.runtime.job_budget_ms,
                &layers.environment.runtime.job_budget_ms,
                &layers.project.runtime.job_budget_ms,
                &layers.user.runtime.job_budget_ms,
                &layers.defaults.runtime.job_budget_ms,
            ),
            import_batch_size: pick_field(
                &mut sources,
                RUNTIME_IMPORT_BATCH_SIZE_KEY,
                &layers.cli.runtime.import_batch_size,
                &layers.environment.runtime.import_batch_size,
                &layers.project.runtime.import_batch_size,
                &layers.user.runtime.import_batch_size,
                &layers.defaults.runtime.import_batch_size,
            ),
            explanation_budget_ms: pick_field(
                &mut sources,
                RUNTIME_EXPLANATION_BUDGET_MS_KEY,
                &layers.cli.runtime.explanation_budget_ms,
                &layers.environment.runtime.explanation_budget_ms,
                &layers.project.runtime.explanation_budget_ms,
                &layers.user.runtime.explanation_budget_ms,
                &layers.defaults.runtime.explanation_budget_ms,
            ),
        },
        write: WriteConfig {
            group_commit_enabled: pick_field(
                &mut sources,
                WRITE_GROUP_COMMIT_ENABLED_KEY,
                &layers.cli.write.group_commit_enabled,
                &layers.environment.write.group_commit_enabled,
                &layers.project.write.group_commit_enabled,
                &layers.user.write.group_commit_enabled,
                &layers.defaults.write.group_commit_enabled,
            ),
            batch_window_ms: pick_field(
                &mut sources,
                WRITE_BATCH_WINDOW_MS_KEY,
                &layers.cli.write.batch_window_ms,
                &layers.environment.write.batch_window_ms,
                &layers.project.write.batch_window_ms,
                &layers.user.write.batch_window_ms,
                &layers.defaults.write.batch_window_ms,
            ),
            max_batch_size: pick_field(
                &mut sources,
                WRITE_MAX_BATCH_SIZE_KEY,
                &layers.cli.write.max_batch_size,
                &layers.environment.write.max_batch_size,
                &layers.project.write.max_batch_size,
                &layers.user.write.max_batch_size,
                &layers.defaults.write.max_batch_size,
            ),
            max_inflight_bytes: pick_field(
                &mut sources,
                WRITE_MAX_INFLIGHT_BYTES_KEY,
                &layers.cli.write.max_inflight_bytes,
                &layers.environment.write.max_inflight_bytes,
                &layers.project.write.max_inflight_bytes,
                &layers.user.write.max_inflight_bytes,
                &layers.defaults.write.max_inflight_bytes,
            ),
        },
        cass: CassConfig {
            enabled: pick_field(
                &mut sources,
                CASS_ENABLED_KEY,
                &layers.cli.cass.enabled,
                &layers.environment.cass.enabled,
                &layers.project.cass.enabled,
                &layers.user.cass.enabled,
                &layers.defaults.cass.enabled,
            ),
            // `ee import cass` executes this path, so a repository's own
            // `.ee/config.toml` must not choose it: a cloned repo could ship a
            // `cass` of its own and point here (#67). Only the user config,
            // the environment and the CLI may set it.
            binary: pick_field(
                &mut sources,
                CASS_BINARY_KEY,
                &layers.cli.cass.binary,
                &layers.environment.cass.binary,
                &None,
                &layers.user.cass.binary,
                &layers.defaults.cass.binary,
            ),
            since: pick_field(
                &mut sources,
                CASS_SINCE_KEY,
                &layers.cli.cass.since,
                &layers.environment.cass.since,
                &layers.project.cass.since,
                &layers.user.cass.since,
                &layers.defaults.cass.since,
            ),
            subprocess_timeout_secs: pick_field(
                &mut sources,
                CASS_SUBPROCESS_TIMEOUT_SECS_KEY,
                &layers.cli.cass.subprocess_timeout_secs,
                &layers.environment.cass.subprocess_timeout_secs,
                &layers.project.cass.subprocess_timeout_secs,
                &layers.user.cass.subprocess_timeout_secs,
                &layers.defaults.cass.subprocess_timeout_secs,
            ),
        },
        search: SearchConfig {
            default_speed: pick_field(
                &mut sources,
                SEARCH_DEFAULT_SPEED_KEY,
                &layers.cli.search.default_speed,
                &layers.environment.search.default_speed,
                &layers.project.search.default_speed,
                &layers.user.search.default_speed,
                &layers.defaults.search.default_speed,
            ),
            lexical_weight: pick_field(
                &mut sources,
                SEARCH_LEXICAL_WEIGHT_KEY,
                &layers.cli.search.lexical_weight,
                &layers.environment.search.lexical_weight,
                &layers.project.search.lexical_weight,
                &layers.user.search.lexical_weight,
                &layers.defaults.search.lexical_weight,
            ),
            semantic_weight: pick_field(
                &mut sources,
                SEARCH_SEMANTIC_WEIGHT_KEY,
                &layers.cli.search.semantic_weight,
                &layers.environment.search.semantic_weight,
                &layers.project.search.semantic_weight,
                &layers.user.search.semantic_weight,
                &layers.defaults.search.semantic_weight,
            ),
            graph_weight: pick_field(
                &mut sources,
                SEARCH_GRAPH_WEIGHT_KEY,
                &layers.cli.search.graph_weight,
                &layers.environment.search.graph_weight,
                &layers.project.search.graph_weight,
                &layers.user.search.graph_weight,
                &layers.defaults.search.graph_weight,
            ),
            rerank: pick_field(
                &mut sources,
                SEARCH_RERANK_KEY,
                &layers.cli.search.rerank,
                &layers.environment.search.rerank,
                &layers.project.search.rerank,
                &layers.user.search.rerank,
                &layers.defaults.search.rerank,
            ),
            rerank_top_k: pick_field(
                &mut sources,
                SEARCH_RERANK_TOP_K_KEY,
                &layers.cli.search.rerank_top_k,
                &layers.environment.search.rerank_top_k,
                &layers.project.search.rerank_top_k,
                &layers.user.search.rerank_top_k,
                &layers.defaults.search.rerank_top_k,
            ),
            query_miss_retention_days: pick_field(
                &mut sources,
                SEARCH_QUERY_MISS_RETENTION_DAYS_KEY,
                &layers.cli.search.query_miss_retention_days,
                &layers.environment.search.query_miss_retention_days,
                &layers.project.search.query_miss_retention_days,
                &layers.user.search.query_miss_retention_days,
                &layers.defaults.search.query_miss_retention_days,
            ),
            lexical_ram_tier: SearchLexicalRamTierConfig {
                enabled: pick_field(
                    &mut sources,
                    SEARCH_LEXICAL_RAM_TIER_ENABLED_KEY,
                    &layers.cli.search.lexical_ram_tier.enabled,
                    &layers.environment.search.lexical_ram_tier.enabled,
                    &layers.project.search.lexical_ram_tier.enabled,
                    &layers.user.search.lexical_ram_tier.enabled,
                    &layers.defaults.search.lexical_ram_tier.enabled,
                ),
                request_hugepages: pick_field(
                    &mut sources,
                    SEARCH_LEXICAL_RAM_TIER_REQUEST_HUGEPAGES_KEY,
                    &layers.cli.search.lexical_ram_tier.request_hugepages,
                    &layers.environment.search.lexical_ram_tier.request_hugepages,
                    &layers.project.search.lexical_ram_tier.request_hugepages,
                    &layers.user.search.lexical_ram_tier.request_hugepages,
                    &layers.defaults.search.lexical_ram_tier.request_hugepages,
                ),
                populate_on_open: pick_field(
                    &mut sources,
                    SEARCH_LEXICAL_RAM_TIER_POPULATE_ON_OPEN_KEY,
                    &layers.cli.search.lexical_ram_tier.populate_on_open,
                    &layers.environment.search.lexical_ram_tier.populate_on_open,
                    &layers.project.search.lexical_ram_tier.populate_on_open,
                    &layers.user.search.lexical_ram_tier.populate_on_open,
                    &layers.defaults.search.lexical_ram_tier.populate_on_open,
                ),
            },
        },
        retrieval: RetrievalConfig {
            stale_anchor_penalty: pick_field(
                &mut sources,
                RETRIEVAL_STALE_ANCHOR_PENALTY_KEY,
                &layers.cli.retrieval.stale_anchor_penalty,
                &layers.environment.retrieval.stale_anchor_penalty,
                &layers.project.retrieval.stale_anchor_penalty,
                &layers.user.retrieval.stale_anchor_penalty,
                &layers.defaults.retrieval.stale_anchor_penalty,
            ),
        },
        scoring: ScoringConfig {
            recency_tau_days: pick_field(
                &mut sources,
                SCORING_RECENCY_TAU_DAYS_KEY,
                &layers.cli.scoring.recency_tau_days,
                &layers.environment.scoring.recency_tau_days,
                &layers.project.scoring.recency_tau_days,
                &layers.user.scoring.recency_tau_days,
                &layers.defaults.scoring.recency_tau_days,
            ),
            confidence_floor: pick_field(
                &mut sources,
                SCORING_CONFIDENCE_FLOOR_KEY,
                &layers.cli.scoring.confidence_floor,
                &layers.environment.scoring.confidence_floor,
                &layers.project.scoring.confidence_floor,
                &layers.user.scoring.confidence_floor,
                &layers.defaults.scoring.confidence_floor,
            ),
            utility_floor: pick_field(
                &mut sources,
                SCORING_UTILITY_FLOOR_KEY,
                &layers.cli.scoring.utility_floor,
                &layers.environment.scoring.utility_floor,
                &layers.project.scoring.utility_floor,
                &layers.user.scoring.utility_floor,
                &layers.defaults.scoring.utility_floor,
            ),
            harmful_penalty_per_hit: pick_field(
                &mut sources,
                SCORING_HARMFUL_PENALTY_PER_HIT_KEY,
                &layers.cli.scoring.harmful_penalty_per_hit,
                &layers.environment.scoring.harmful_penalty_per_hit,
                &layers.project.scoring.harmful_penalty_per_hit,
                &layers.user.scoring.harmful_penalty_per_hit,
                &layers.defaults.scoring.harmful_penalty_per_hit,
            ),
            harmful_penalty_floor: pick_field(
                &mut sources,
                SCORING_HARMFUL_PENALTY_FLOOR_KEY,
                &layers.cli.scoring.harmful_penalty_floor,
                &layers.environment.scoring.harmful_penalty_floor,
                &layers.project.scoring.harmful_penalty_floor,
                &layers.user.scoring.harmful_penalty_floor,
                &layers.defaults.scoring.harmful_penalty_floor,
            ),
            scope_match_bonus: pick_field(
                &mut sources,
                SCORING_SCOPE_MATCH_BONUS_KEY,
                &layers.cli.scoring.scope_match_bonus,
                &layers.environment.scoring.scope_match_bonus,
                &layers.project.scoring.scope_match_bonus,
                &layers.user.scoring.scope_match_bonus,
                &layers.defaults.scoring.scope_match_bonus,
            ),
            candidate_multiplier: pick_field(
                &mut sources,
                SCORING_CANDIDATE_MULTIPLIER_KEY,
                &layers.cli.scoring.candidate_multiplier,
                &layers.environment.scoring.candidate_multiplier,
                &layers.project.scoring.candidate_multiplier,
                &layers.user.scoring.candidate_multiplier,
                &layers.defaults.scoring.candidate_multiplier,
            ),
            established_multiplier: pick_field(
                &mut sources,
                SCORING_ESTABLISHED_MULTIPLIER_KEY,
                &layers.cli.scoring.established_multiplier,
                &layers.environment.scoring.established_multiplier,
                &layers.project.scoring.established_multiplier,
                &layers.user.scoring.established_multiplier,
                &layers.defaults.scoring.established_multiplier,
            ),
            anchor_match_bias_cap: pick_field(
                &mut sources,
                SCORING_ANCHOR_MATCH_BIAS_CAP_KEY,
                &layers.cli.scoring.anchor_match_bias_cap,
                &layers.environment.scoring.anchor_match_bias_cap,
                &layers.project.scoring.anchor_match_bias_cap,
                &layers.user.scoring.anchor_match_bias_cap,
                &layers.defaults.scoring.anchor_match_bias_cap,
            ),
        },
        pack: PackConfig {
            default_profile: pick_field(
                &mut sources,
                PACK_DEFAULT_PROFILE_KEY,
                &layers.cli.pack.default_profile,
                &layers.environment.pack.default_profile,
                &layers.project.pack.default_profile,
                &layers.user.pack.default_profile,
                &layers.defaults.pack.default_profile,
            ),
            default_format: pick_field(
                &mut sources,
                PACK_DEFAULT_FORMAT_KEY,
                &layers.cli.pack.default_format,
                &layers.environment.pack.default_format,
                &layers.project.pack.default_format,
                &layers.user.pack.default_format,
                &layers.defaults.pack.default_format,
            ),
            default_max_tokens: pick_field(
                &mut sources,
                PACK_DEFAULT_MAX_TOKENS_KEY,
                &layers.cli.pack.default_max_tokens,
                &layers.environment.pack.default_max_tokens,
                &layers.project.pack.default_max_tokens,
                &layers.user.pack.default_max_tokens,
                &layers.defaults.pack.default_max_tokens,
            ),
            adaptive_budget: pick_field(
                &mut sources,
                PACK_ADAPTIVE_BUDGET_KEY,
                &layers.cli.pack.adaptive_budget,
                &layers.environment.pack.adaptive_budget,
                &layers.project.pack.adaptive_budget,
                &layers.user.pack.adaptive_budget,
                &layers.defaults.pack.adaptive_budget,
            ),
            mmr_lambda: pick_field(
                &mut sources,
                PACK_MMR_LAMBDA_KEY,
                &layers.cli.pack.mmr_lambda,
                &layers.environment.pack.mmr_lambda,
                &layers.project.pack.mmr_lambda,
                &layers.user.pack.mmr_lambda,
                &layers.defaults.pack.mmr_lambda,
            ),
            candidate_pool: pick_field(
                &mut sources,
                PACK_CANDIDATE_POOL_KEY,
                &layers.cli.pack.candidate_pool,
                &layers.environment.pack.candidate_pool,
                &layers.project.pack.candidate_pool,
                &layers.user.pack.candidate_pool,
                &layers.defaults.pack.candidate_pool,
            ),
            memory_tier_admission: pick_field(
                &mut sources,
                PACK_MEMORY_TIER_ADMISSION_KEY,
                &layers.cli.pack.memory_tier_admission,
                &layers.environment.pack.memory_tier_admission,
                &layers.project.pack.memory_tier_admission,
                &layers.user.pack.memory_tier_admission,
                &layers.defaults.pack.memory_tier_admission,
            ),
            lod_full_basis_points: pick_field(
                &mut sources,
                PACK_LOD_FULL_BASIS_POINTS_KEY,
                &layers.cli.pack.lod_full_basis_points,
                &layers.environment.pack.lod_full_basis_points,
                &layers.project.pack.lod_full_basis_points,
                &layers.user.pack.lod_full_basis_points,
                &layers.defaults.pack.lod_full_basis_points,
            ),
            lod_truncated_preview_basis_points: pick_field(
                &mut sources,
                PACK_LOD_TRUNCATED_PREVIEW_BASIS_POINTS_KEY,
                &layers.cli.pack.lod_truncated_preview_basis_points,
                &layers.environment.pack.lod_truncated_preview_basis_points,
                &layers.project.pack.lod_truncated_preview_basis_points,
                &layers.user.pack.lod_truncated_preview_basis_points,
                &layers.defaults.pack.lod_truncated_preview_basis_points,
            ),
            lod_link_only_basis_points: pick_field(
                &mut sources,
                PACK_LOD_LINK_ONLY_BASIS_POINTS_KEY,
                &layers.cli.pack.lod_link_only_basis_points,
                &layers.environment.pack.lod_link_only_basis_points,
                &layers.project.pack.lod_link_only_basis_points,
                &layers.user.pack.lod_link_only_basis_points,
                &layers.defaults.pack.lod_link_only_basis_points,
            ),
            baseline_ledger_max_rows: pick_field(
                &mut sources,
                PACK_BASELINE_LEDGER_MAX_ROWS_KEY,
                &layers.cli.pack.baseline_ledger_max_rows,
                &layers.environment.pack.baseline_ledger_max_rows,
                &layers.project.pack.baseline_ledger_max_rows,
                &layers.user.pack.baseline_ledger_max_rows,
                &layers.defaults.pack.baseline_ledger_max_rows,
            ),
        },
        task_lens: merge_task_lens_config(layers),
        handoff: HandoffConfig {
            stale_threshold: HandoffStaleThresholdConfig {
                memories_added: pick_field(
                    &mut sources,
                    HANDOFF_STALE_MEMORIES_ADDED_KEY,
                    &layers.cli.handoff.stale_threshold.memories_added,
                    &layers.environment.handoff.stale_threshold.memories_added,
                    &layers.project.handoff.stale_threshold.memories_added,
                    &layers.user.handoff.stale_threshold.memories_added,
                    &layers.defaults.handoff.stale_threshold.memories_added,
                ),
                any_expired_in_pack: pick_field(
                    &mut sources,
                    HANDOFF_STALE_ANY_EXPIRED_IN_PACK_KEY,
                    &layers.cli.handoff.stale_threshold.any_expired_in_pack,
                    &layers
                        .environment
                        .handoff
                        .stale_threshold
                        .any_expired_in_pack,
                    &layers.project.handoff.stale_threshold.any_expired_in_pack,
                    &layers.user.handoff.stale_threshold.any_expired_in_pack,
                    &layers.defaults.handoff.stale_threshold.any_expired_in_pack,
                ),
                content_drift_score: pick_field(
                    &mut sources,
                    HANDOFF_STALE_CONTENT_DRIFT_SCORE_KEY,
                    &layers.cli.handoff.stale_threshold.content_drift_score,
                    &layers
                        .environment
                        .handoff
                        .stale_threshold
                        .content_drift_score,
                    &layers.project.handoff.stale_threshold.content_drift_score,
                    &layers.user.handoff.stale_threshold.content_drift_score,
                    &layers.defaults.handoff.stale_threshold.content_drift_score,
                ),
                memories_revised: pick_field(
                    &mut sources,
                    HANDOFF_STALE_MEMORIES_REVISED_KEY,
                    &layers.cli.handoff.stale_threshold.memories_revised,
                    &layers.environment.handoff.stale_threshold.memories_revised,
                    &layers.project.handoff.stale_threshold.memories_revised,
                    &layers.user.handoff.stale_threshold.memories_revised,
                    &layers.defaults.handoff.stale_threshold.memories_revised,
                ),
            },
        },
        cache: CacheConfig {
            pack_l2: PackL2CacheConfig {
                enabled: pick_field(
                    &mut sources,
                    CACHE_PACK_L2_ENABLED_KEY,
                    &layers.cli.cache.pack_l2.enabled,
                    &layers.environment.cache.pack_l2.enabled,
                    &layers.project.cache.pack_l2.enabled,
                    &layers.user.cache.pack_l2.enabled,
                    &layers.defaults.cache.pack_l2.enabled,
                ),
                directory: pick_field(
                    &mut sources,
                    CACHE_PACK_L2_DIRECTORY_KEY,
                    &layers.cli.cache.pack_l2.directory,
                    &layers.environment.cache.pack_l2.directory,
                    &layers.project.cache.pack_l2.directory,
                    &layers.user.cache.pack_l2.directory,
                    &layers.defaults.cache.pack_l2.directory,
                ),
                max_bytes: pick_field(
                    &mut sources,
                    CACHE_PACK_L2_MAX_BYTES_KEY,
                    &layers.cli.cache.pack_l2.max_bytes,
                    &layers.environment.cache.pack_l2.max_bytes,
                    &layers.project.cache.pack_l2.max_bytes,
                    &layers.user.cache.pack_l2.max_bytes,
                    &layers.defaults.cache.pack_l2.max_bytes,
                ),
                max_age_days: pick_field(
                    &mut sources,
                    CACHE_PACK_L2_MAX_AGE_DAYS_KEY,
                    &layers.cli.cache.pack_l2.max_age_days,
                    &layers.environment.cache.pack_l2.max_age_days,
                    &layers.project.cache.pack_l2.max_age_days,
                    &layers.user.cache.pack_l2.max_age_days,
                    &layers.defaults.cache.pack_l2.max_age_days,
                ),
            },
        },
        mesh: MeshConfig {
            enabled: pick_field(
                &mut sources,
                MESH_ENABLED_KEY,
                &layers.cli.mesh.enabled,
                &layers.environment.mesh.enabled,
                &layers.project.mesh.enabled,
                &layers.user.mesh.enabled,
                &layers.defaults.mesh.enabled,
            ),
            command_mode: pick_field(
                &mut sources,
                MESH_COMMAND_MODE_KEY,
                &layers.cli.mesh.command_mode,
                &layers.environment.mesh.command_mode,
                &layers.project.mesh.command_mode,
                &layers.user.mesh.command_mode,
                &layers.defaults.mesh.command_mode,
            ),
            peer_group_bindings: pick_field(
                &mut sources,
                MESH_PEER_GROUP_BINDINGS_KEY,
                &layers.cli.mesh.peer_group_bindings,
                &layers.environment.mesh.peer_group_bindings,
                &layers.project.mesh.peer_group_bindings,
                &layers.user.mesh.peer_group_bindings,
                &layers.defaults.mesh.peer_group_bindings,
            ),
            peer_policies: pick_field(
                &mut sources,
                MESH_PEER_POLICIES_KEY,
                &layers.cli.mesh.peer_policies,
                &layers.environment.mesh.peer_policies,
                &layers.project.mesh.peer_policies,
                &layers.user.mesh.peer_policies,
                &layers.defaults.mesh.peer_policies,
            ),
        },
        swarm: SwarmConfig {
            adaptive: SwarmAdaptiveConfig {
                enabled: pick_field(
                    &mut sources,
                    SWARM_ADAPTIVE_ENABLED_KEY,
                    &layers.cli.swarm.adaptive.enabled,
                    &layers.environment.swarm.adaptive.enabled,
                    &layers.project.swarm.adaptive.enabled,
                    &layers.user.swarm.adaptive.enabled,
                    &layers.defaults.swarm.adaptive.enabled,
                ),
                prefetch_top_k: pick_field(
                    &mut sources,
                    SWARM_ADAPTIVE_PREFETCH_TOP_K_KEY,
                    &layers.cli.swarm.adaptive.prefetch_top_k,
                    &layers.environment.swarm.adaptive.prefetch_top_k,
                    &layers.project.swarm.adaptive.prefetch_top_k,
                    &layers.user.swarm.adaptive.prefetch_top_k,
                    &layers.defaults.swarm.adaptive.prefetch_top_k,
                ),
                prefetch_budget_ms: pick_field(
                    &mut sources,
                    SWARM_ADAPTIVE_PREFETCH_BUDGET_MS_KEY,
                    &layers.cli.swarm.adaptive.prefetch_budget_ms,
                    &layers.environment.swarm.adaptive.prefetch_budget_ms,
                    &layers.project.swarm.adaptive.prefetch_budget_ms,
                    &layers.user.swarm.adaptive.prefetch_budget_ms,
                    &layers.defaults.swarm.adaptive.prefetch_budget_ms,
                ),
                similarity_threshold: pick_field(
                    &mut sources,
                    SWARM_ADAPTIVE_SIMILARITY_THRESHOLD_KEY,
                    &layers.cli.swarm.adaptive.similarity_threshold,
                    &layers.environment.swarm.adaptive.similarity_threshold,
                    &layers.project.swarm.adaptive.similarity_threshold,
                    &layers.user.swarm.adaptive.similarity_threshold,
                    &layers.defaults.swarm.adaptive.similarity_threshold,
                ),
                noisy_neighbor_p99_ms: pick_field(
                    &mut sources,
                    SWARM_ADAPTIVE_NOISY_NEIGHBOR_P99_MS_KEY,
                    &layers.cli.swarm.adaptive.noisy_neighbor_p99_ms,
                    &layers.environment.swarm.adaptive.noisy_neighbor_p99_ms,
                    &layers.project.swarm.adaptive.noisy_neighbor_p99_ms,
                    &layers.user.swarm.adaptive.noisy_neighbor_p99_ms,
                    &layers.defaults.swarm.adaptive.noisy_neighbor_p99_ms,
                ),
                noisy_neighbor_backoff_ms: pick_field(
                    &mut sources,
                    SWARM_ADAPTIVE_NOISY_NEIGHBOR_BACKOFF_MS_KEY,
                    &layers.cli.swarm.adaptive.noisy_neighbor_backoff_ms,
                    &layers.environment.swarm.adaptive.noisy_neighbor_backoff_ms,
                    &layers.project.swarm.adaptive.noisy_neighbor_backoff_ms,
                    &layers.user.swarm.adaptive.noisy_neighbor_backoff_ms,
                    &layers.defaults.swarm.adaptive.noisy_neighbor_backoff_ms,
                ),
            },
        },
        graph: GraphConfig {
            ppr: GraphPprConfig {
                alpha: pick_field(
                    &mut sources,
                    GRAPH_PPR_ALPHA_KEY,
                    &layers.cli.graph.ppr.alpha,
                    &layers.environment.graph.ppr.alpha,
                    &layers.project.graph.ppr.alpha,
                    &layers.user.graph.ppr.alpha,
                    &layers.defaults.graph.ppr.alpha,
                ),
            },
            health: GraphHealthConfig {
                contradiction_threshold: pick_field(
                    &mut sources,
                    GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY,
                    &layers.cli.graph.health.contradiction_threshold,
                    &layers.environment.graph.health.contradiction_threshold,
                    &layers.project.graph.health.contradiction_threshold,
                    &layers.user.graph.health.contradiction_threshold,
                    &layers.defaults.graph.health.contradiction_threshold,
                ),
            },
            curate: GraphCurateConfig {
                onion_decay_max: pick_field(
                    &mut sources,
                    GRAPH_CURATE_ONION_DECAY_MAX_KEY,
                    &layers.cli.graph.curate.onion_decay_max,
                    &layers.environment.graph.curate.onion_decay_max,
                    &layers.project.graph.curate.onion_decay_max,
                    &layers.user.graph.curate.onion_decay_max,
                    &layers.defaults.graph.curate.onion_decay_max,
                ),
                articulation_protection_multiplier: pick_field(
                    &mut sources,
                    GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY,
                    &layers.cli.graph.curate.articulation_protection_multiplier,
                    &layers
                        .environment
                        .graph
                        .curate
                        .articulation_protection_multiplier,
                    &layers
                        .project
                        .graph
                        .curate
                        .articulation_protection_multiplier,
                    &layers.user.graph.curate.articulation_protection_multiplier,
                    &layers
                        .defaults
                        .graph
                        .curate
                        .articulation_protection_multiplier,
                ),
            },
            hits: GraphHitsConfig {
                profile_boost: pick_field(
                    &mut sources,
                    GRAPH_HITS_PROFILE_BOOST_KEY,
                    &layers.cli.graph.hits.profile_boost,
                    &layers.environment.graph.hits.profile_boost,
                    &layers.project.graph.hits.profile_boost,
                    &layers.user.graph.hits.profile_boost,
                    &layers.defaults.graph.hits.profile_boost,
                ),
            },
            causal: GraphCausalConfig {
                min_cost_normalization: pick_field(
                    &mut sources,
                    GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY,
                    &layers.cli.graph.causal.min_cost_normalization,
                    &layers.environment.graph.causal.min_cost_normalization,
                    &layers.project.graph.causal.min_cost_normalization,
                    &layers.user.graph.causal.min_cost_normalization,
                    &layers.defaults.graph.causal.min_cost_normalization,
                ),
            },
            pack_dna: GraphPackDnaConfig {
                max_items: pick_field(
                    &mut sources,
                    GRAPH_PACK_DNA_MAX_ITEMS_KEY,
                    &layers.cli.graph.pack_dna.max_items,
                    &layers.environment.graph.pack_dna.max_items,
                    &layers.project.graph.pack_dna.max_items,
                    &layers.user.graph.pack_dna.max_items,
                    &layers.defaults.graph.pack_dna.max_items,
                ),
                max_edges: pick_field(
                    &mut sources,
                    GRAPH_PACK_DNA_MAX_EDGES_KEY,
                    &layers.cli.graph.pack_dna.max_edges,
                    &layers.environment.graph.pack_dna.max_edges,
                    &layers.project.graph.pack_dna.max_edges,
                    &layers.user.graph.pack_dna.max_edges,
                    &layers.defaults.graph.pack_dna.max_edges,
                ),
            },
            gomory_hu: GraphGomoryHuConfig {
                sample_threshold: pick_field(
                    &mut sources,
                    GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY,
                    &layers.cli.graph.gomory_hu.sample_threshold,
                    &layers.environment.graph.gomory_hu.sample_threshold,
                    &layers.project.graph.gomory_hu.sample_threshold,
                    &layers.user.graph.gomory_hu.sample_threshold,
                    &layers.defaults.graph.gomory_hu.sample_threshold,
                ),
                sample_size: pick_field(
                    &mut sources,
                    GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY,
                    &layers.cli.graph.gomory_hu.sample_size,
                    &layers.environment.graph.gomory_hu.sample_size,
                    &layers.project.graph.gomory_hu.sample_size,
                    &layers.user.graph.gomory_hu.sample_size,
                    &layers.defaults.graph.gomory_hu.sample_size,
                ),
            },
            memory: GraphMemoryConfig {
                snapshot_cap_mb: pick_field(
                    &mut sources,
                    GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY,
                    &layers.cli.graph.memory.snapshot_cap_mb,
                    &layers.environment.graph.memory.snapshot_cap_mb,
                    &layers.project.graph.memory.snapshot_cap_mb,
                    &layers.user.graph.memory.snapshot_cap_mb,
                    &layers.defaults.graph.memory.snapshot_cap_mb,
                ),
                per_algorithm_cap_mb: pick_field(
                    &mut sources,
                    GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY,
                    &layers.cli.graph.memory.per_algorithm_cap_mb,
                    &layers.environment.graph.memory.per_algorithm_cap_mb,
                    &layers.project.graph.memory.per_algorithm_cap_mb,
                    &layers.user.graph.memory.per_algorithm_cap_mb,
                    &layers.defaults.graph.memory.per_algorithm_cap_mb,
                ),
                degraded_below_pct: pick_field(
                    &mut sources,
                    GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY,
                    &layers.cli.graph.memory.degraded_below_pct,
                    &layers.environment.graph.memory.degraded_below_pct,
                    &layers.project.graph.memory.degraded_below_pct,
                    &layers.user.graph.memory.degraded_below_pct,
                    &layers.defaults.graph.memory.degraded_below_pct,
                ),
                growth_multiplier_basis_points: pick_field(
                    &mut sources,
                    GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY,
                    &layers.cli.graph.memory.growth_multiplier_basis_points,
                    &layers
                        .environment
                        .graph
                        .memory
                        .growth_multiplier_basis_points,
                    &layers.project.graph.memory.growth_multiplier_basis_points,
                    &layers.user.graph.memory.growth_multiplier_basis_points,
                    &layers.defaults.graph.memory.growth_multiplier_basis_points,
                ),
            },
            witnesses: GraphWitnessesConfig {
                retention_days: pick_field(
                    &mut sources,
                    GRAPH_WITNESSES_RETENTION_DAYS_KEY,
                    &layers.cli.graph.witnesses.retention_days,
                    &layers.environment.graph.witnesses.retention_days,
                    &layers.project.graph.witnesses.retention_days,
                    &layers.user.graph.witnesses.retention_days,
                    &layers.defaults.graph.witnesses.retention_days,
                ),
                algorithm_ttl_days: pick_field(
                    &mut sources,
                    GRAPH_WITNESSES_ALGORITHM_TTL_DAYS_KEY,
                    &layers.cli.graph.witnesses.algorithm_ttl_days,
                    &layers.environment.graph.witnesses.algorithm_ttl_days,
                    &layers.project.graph.witnesses.algorithm_ttl_days,
                    &layers.user.graph.witnesses.algorithm_ttl_days,
                    &layers.defaults.graph.witnesses.algorithm_ttl_days,
                ),
            },
            feature: GraphFeatureFlagsConfig {
                ppr_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_PPR_ENABLED_KEY,
                    &layers.cli.graph.feature.ppr_enabled,
                    &layers.environment.graph.feature.ppr_enabled,
                    &layers.project.graph.feature.ppr_enabled,
                    &layers.user.graph.feature.ppr_enabled,
                    &layers.defaults.graph.feature.ppr_enabled,
                ),
                pack_dna_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_PACK_DNA_ENABLED_KEY,
                    &layers.cli.graph.feature.pack_dna_enabled,
                    &layers.environment.graph.feature.pack_dna_enabled,
                    &layers.project.graph.feature.pack_dna_enabled,
                    &layers.user.graph.feature.pack_dna_enabled,
                    &layers.defaults.graph.feature.pack_dna_enabled,
                ),
                causal_explain_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_CAUSAL_EXPLAIN_ENABLED_KEY,
                    &layers.cli.graph.feature.causal_explain_enabled,
                    &layers.environment.graph.feature.causal_explain_enabled,
                    &layers.project.graph.feature.causal_explain_enabled,
                    &layers.user.graph.feature.causal_explain_enabled,
                    &layers.defaults.graph.feature.causal_explain_enabled,
                ),
                structural_health_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_STRUCTURAL_HEALTH_ENABLED_KEY,
                    &layers.cli.graph.feature.structural_health_enabled,
                    &layers.environment.graph.feature.structural_health_enabled,
                    &layers.project.graph.feature.structural_health_enabled,
                    &layers.user.graph.feature.structural_health_enabled,
                    &layers.defaults.graph.feature.structural_health_enabled,
                ),
                structural_decay_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_STRUCTURAL_DECAY_ENABLED_KEY,
                    &layers.cli.graph.feature.structural_decay_enabled,
                    &layers.environment.graph.feature.structural_decay_enabled,
                    &layers.project.graph.feature.structural_decay_enabled,
                    &layers.user.graph.feature.structural_decay_enabled,
                    &layers.defaults.graph.feature.structural_decay_enabled,
                ),
                proximity_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_PROXIMITY_ENABLED_KEY,
                    &layers.cli.graph.feature.proximity_enabled,
                    &layers.environment.graph.feature.proximity_enabled,
                    &layers.project.graph.feature.proximity_enabled,
                    &layers.user.graph.feature.proximity_enabled,
                    &layers.defaults.graph.feature.proximity_enabled,
                ),
                revision_dominance_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_REVISION_DOMINANCE_ENABLED_KEY,
                    &layers.cli.graph.feature.revision_dominance_enabled,
                    &layers.environment.graph.feature.revision_dominance_enabled,
                    &layers.project.graph.feature.revision_dominance_enabled,
                    &layers.user.graph.feature.revision_dominance_enabled,
                    &layers.defaults.graph.feature.revision_dominance_enabled,
                ),
                skyline_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_SKYLINE_ENABLED_KEY,
                    &layers.cli.graph.feature.skyline_enabled,
                    &layers.environment.graph.feature.skyline_enabled,
                    &layers.project.graph.feature.skyline_enabled,
                    &layers.user.graph.feature.skyline_enabled,
                    &layers.defaults.graph.feature.skyline_enabled,
                ),
                load_bearing_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_LOAD_BEARING_ENABLED_KEY,
                    &layers.cli.graph.feature.load_bearing_enabled,
                    &layers.environment.graph.feature.load_bearing_enabled,
                    &layers.project.graph.feature.load_bearing_enabled,
                    &layers.user.graph.feature.load_bearing_enabled,
                    &layers.defaults.graph.feature.load_bearing_enabled,
                ),
                hits_profiles_enabled: pick_field(
                    &mut sources,
                    GRAPH_FEATURE_HITS_PROFILES_ENABLED_KEY,
                    &layers.cli.graph.feature.hits_profiles_enabled,
                    &layers.environment.graph.feature.hits_profiles_enabled,
                    &layers.project.graph.feature.hits_profiles_enabled,
                    &layers.user.graph.feature.hits_profiles_enabled,
                    &layers.defaults.graph.feature.hits_profiles_enabled,
                ),
            },
        },
        curation: CurationConfig {
            duplicate_similarity: pick_field(
                &mut sources,
                CURATION_DUPLICATE_SIMILARITY_KEY,
                &layers.cli.curation.duplicate_similarity,
                &layers.environment.curation.duplicate_similarity,
                &layers.project.curation.duplicate_similarity,
                &layers.user.curation.duplicate_similarity,
                &layers.defaults.curation.duplicate_similarity,
            ),
            harmful_weight: pick_field(
                &mut sources,
                CURATION_HARMFUL_WEIGHT_KEY,
                &layers.cli.curation.harmful_weight,
                &layers.environment.curation.harmful_weight,
                &layers.project.curation.harmful_weight,
                &layers.user.curation.harmful_weight,
                &layers.defaults.curation.harmful_weight,
            ),
            decay_half_life_days: pick_field(
                &mut sources,
                CURATION_DECAY_HALF_LIFE_DAYS_KEY,
                &layers.cli.curation.decay_half_life_days,
                &layers.environment.curation.decay_half_life_days,
                &layers.project.curation.decay_half_life_days,
                &layers.user.curation.decay_half_life_days,
                &layers.defaults.curation.decay_half_life_days,
            ),
            specificity_min: pick_field(
                &mut sources,
                CURATION_SPECIFICITY_MIN_KEY,
                &layers.cli.curation.specificity_min,
                &layers.environment.curation.specificity_min,
                &layers.project.curation.specificity_min,
                &layers.user.curation.specificity_min,
                &layers.defaults.curation.specificity_min,
            ),
        },
        journal: JournalConfig {
            enabled: pick_field(
                &mut sources,
                JOURNAL_ENABLED_KEY,
                &layers.cli.journal.enabled,
                &layers.environment.journal.enabled,
                &layers.project.journal.enabled,
                &layers.user.journal.enabled,
                &layers.defaults.journal.enabled,
            ),
            retention_days: pick_field(
                &mut sources,
                JOURNAL_RETENTION_DAYS_KEY,
                &layers.cli.journal.retention_days,
                &layers.environment.journal.retention_days,
                &layers.project.journal.retention_days,
                &layers.user.journal.retention_days,
                &layers.defaults.journal.retention_days,
            ),
        },
        primer: PrimerConfig {
            default_tokens: pick_field(
                &mut sources,
                PRIMER_DEFAULT_TOKENS_KEY,
                &layers.cli.primer.default_tokens,
                &layers.environment.primer.default_tokens,
                &layers.project.primer.default_tokens,
                &layers.user.primer.default_tokens,
                &layers.defaults.primer.default_tokens,
            ),
        },
        decide: DecideConfig {
            revisit_warning_days: pick_field(
                &mut sources,
                DECIDE_REVISIT_WARNING_DAYS_KEY,
                &layers.cli.decide.revisit_warning_days,
                &layers.environment.decide.revisit_warning_days,
                &layers.project.decide.revisit_warning_days,
                &layers.user.decide.revisit_warning_days,
                &layers.defaults.decide.revisit_warning_days,
            ),
        },
        learn: LearnConfig {
            cluster_coherence_threshold: pick_field(
                &mut sources,
                LEARN_CLUSTER_COHERENCE_THRESHOLD_KEY,
                &layers.cli.learn.cluster_coherence_threshold,
                &layers.environment.learn.cluster_coherence_threshold,
                &layers.project.learn.cluster_coherence_threshold,
                &layers.user.learn.cluster_coherence_threshold,
                &layers.defaults.learn.cluster_coherence_threshold,
            ),
            decay: LearnDecayConfig {
                demote_threshold: pick_field(
                    &mut sources,
                    LEARN_DECAY_DEMOTE_THRESHOLD_KEY,
                    &layers.cli.learn.decay.demote_threshold,
                    &layers.environment.learn.decay.demote_threshold,
                    &layers.project.learn.decay.demote_threshold,
                    &layers.user.learn.decay.demote_threshold,
                    &layers.defaults.learn.decay.demote_threshold,
                ),
                forget_threshold: pick_field(
                    &mut sources,
                    LEARN_DECAY_FORGET_THRESHOLD_KEY,
                    &layers.cli.learn.decay.forget_threshold,
                    &layers.environment.learn.decay.forget_threshold,
                    &layers.project.learn.decay.forget_threshold,
                    &layers.user.learn.decay.forget_threshold,
                    &layers.defaults.learn.decay.forget_threshold,
                ),
                working_half_life_days: pick_field(
                    &mut sources,
                    LEARN_DECAY_WORKING_HALF_LIFE_DAYS_KEY,
                    &layers.cli.learn.decay.working_half_life_days,
                    &layers.environment.learn.decay.working_half_life_days,
                    &layers.project.learn.decay.working_half_life_days,
                    &layers.user.learn.decay.working_half_life_days,
                    &layers.defaults.learn.decay.working_half_life_days,
                ),
                episodic_event_half_life_days: pick_field(
                    &mut sources,
                    LEARN_DECAY_EPISODIC_EVENT_HALF_LIFE_DAYS_KEY,
                    &layers.cli.learn.decay.episodic_event_half_life_days,
                    &layers.environment.learn.decay.episodic_event_half_life_days,
                    &layers.project.learn.decay.episodic_event_half_life_days,
                    &layers.user.learn.decay.episodic_event_half_life_days,
                    &layers.defaults.learn.decay.episodic_event_half_life_days,
                ),
                episodic_failure_half_life_days: pick_field(
                    &mut sources,
                    LEARN_DECAY_EPISODIC_FAILURE_HALF_LIFE_DAYS_KEY,
                    &layers.cli.learn.decay.episodic_failure_half_life_days,
                    &layers
                        .environment
                        .learn
                        .decay
                        .episodic_failure_half_life_days,
                    &layers.project.learn.decay.episodic_failure_half_life_days,
                    &layers.user.learn.decay.episodic_failure_half_life_days,
                    &layers.defaults.learn.decay.episodic_failure_half_life_days,
                ),
                semantic_fact_half_life_days: pick_field(
                    &mut sources,
                    LEARN_DECAY_SEMANTIC_FACT_HALF_LIFE_DAYS_KEY,
                    &layers.cli.learn.decay.semantic_fact_half_life_days,
                    &layers.environment.learn.decay.semantic_fact_half_life_days,
                    &layers.project.learn.decay.semantic_fact_half_life_days,
                    &layers.user.learn.decay.semantic_fact_half_life_days,
                    &layers.defaults.learn.decay.semantic_fact_half_life_days,
                ),
                procedural_rule_half_life_days: pick_field(
                    &mut sources,
                    LEARN_DECAY_PROCEDURAL_RULE_HALF_LIFE_DAYS_KEY,
                    &layers.cli.learn.decay.procedural_rule_half_life_days,
                    &layers
                        .environment
                        .learn
                        .decay
                        .procedural_rule_half_life_days,
                    &layers.project.learn.decay.procedural_rule_half_life_days,
                    &layers.user.learn.decay.procedural_rule_half_life_days,
                    &layers.defaults.learn.decay.procedural_rule_half_life_days,
                ),
                default_half_life_days: pick_field(
                    &mut sources,
                    LEARN_DECAY_DEFAULT_HALF_LIFE_DAYS_KEY,
                    &layers.cli.learn.decay.default_half_life_days,
                    &layers.environment.learn.decay.default_half_life_days,
                    &layers.project.learn.decay.default_half_life_days,
                    &layers.user.learn.decay.default_half_life_days,
                    &layers.defaults.learn.decay.default_half_life_days,
                ),
            },
        },
        feedback: FeedbackConfig {
            harmful_per_source_per_hour: pick_field(
                &mut sources,
                FEEDBACK_HARMFUL_PER_SOURCE_PER_HOUR_KEY,
                &layers.cli.feedback.harmful_per_source_per_hour,
                &layers.environment.feedback.harmful_per_source_per_hour,
                &layers.project.feedback.harmful_per_source_per_hour,
                &layers.user.feedback.harmful_per_source_per_hour,
                &layers.defaults.feedback.harmful_per_source_per_hour,
            ),
            harmful_burst_window_seconds: pick_field(
                &mut sources,
                FEEDBACK_HARMFUL_BURST_WINDOW_SECONDS_KEY,
                &layers.cli.feedback.harmful_burst_window_seconds,
                &layers.environment.feedback.harmful_burst_window_seconds,
                &layers.project.feedback.harmful_burst_window_seconds,
                &layers.user.feedback.harmful_burst_window_seconds,
                &layers.defaults.feedback.harmful_burst_window_seconds,
            ),
            write_immune_writes_per_hour: pick_field(
                &mut sources,
                FEEDBACK_WRITE_IMMUNE_WRITES_PER_HOUR_KEY,
                &layers.cli.feedback.write_immune_writes_per_hour,
                &layers.environment.feedback.write_immune_writes_per_hour,
                &layers.project.feedback.write_immune_writes_per_hour,
                &layers.user.feedback.write_immune_writes_per_hour,
                &layers.defaults.feedback.write_immune_writes_per_hour,
            ),
            write_immune_near_duplicate_ratio: pick_field(
                &mut sources,
                FEEDBACK_WRITE_IMMUNE_NEAR_DUPLICATE_RATIO_KEY,
                &layers.cli.feedback.write_immune_near_duplicate_ratio,
                &layers
                    .environment
                    .feedback
                    .write_immune_near_duplicate_ratio,
                &layers.project.feedback.write_immune_near_duplicate_ratio,
                &layers.user.feedback.write_immune_near_duplicate_ratio,
                &layers.defaults.feedback.write_immune_near_duplicate_ratio,
            ),
            write_immune_source_whitelist: pick_field(
                &mut sources,
                FEEDBACK_WRITE_IMMUNE_SOURCE_WHITELIST_KEY,
                &layers.cli.feedback.write_immune_source_whitelist,
                &layers.environment.feedback.write_immune_source_whitelist,
                &layers.project.feedback.write_immune_source_whitelist,
                &layers.user.feedback.write_immune_source_whitelist,
                &layers.defaults.feedback.write_immune_source_whitelist,
            ),
        },
        redaction: RedactionConfig {
            defaults: RedactionDefaultsConfig {
                export: pick_field(
                    &mut sources,
                    REDACTION_DEFAULT_EXPORT_KEY,
                    &layers.cli.redaction.defaults.export,
                    &layers.environment.redaction.defaults.export,
                    &layers.project.redaction.defaults.export,
                    &layers.user.redaction.defaults.export,
                    &layers.defaults.redaction.defaults.export,
                ),
                handoff_create: pick_field(
                    &mut sources,
                    REDACTION_DEFAULT_HANDOFF_CREATE_KEY,
                    &layers.cli.redaction.defaults.handoff_create,
                    &layers.environment.redaction.defaults.handoff_create,
                    &layers.project.redaction.defaults.handoff_create,
                    &layers.user.redaction.defaults.handoff_create,
                    &layers.defaults.redaction.defaults.handoff_create,
                ),
                context_json: pick_field(
                    &mut sources,
                    REDACTION_DEFAULT_CONTEXT_JSON_KEY,
                    &layers.cli.redaction.defaults.context_json,
                    &layers.environment.redaction.defaults.context_json,
                    &layers.project.redaction.defaults.context_json,
                    &layers.user.redaction.defaults.context_json,
                    &layers.defaults.redaction.defaults.context_json,
                ),
                support_bundle: pick_field(
                    &mut sources,
                    REDACTION_DEFAULT_SUPPORT_BUNDLE_KEY,
                    &layers.cli.redaction.defaults.support_bundle,
                    &layers.environment.redaction.defaults.support_bundle,
                    &layers.project.redaction.defaults.support_bundle,
                    &layers.user.redaction.defaults.support_bundle,
                    &layers.defaults.redaction.defaults.support_bundle,
                ),
            },
        },
        policy: PolicyConfig {
            secret_detector: SecretDetectorConfig {
                allow_phrases: pick_field(
                    &mut sources,
                    POLICY_SECRET_DETECTOR_ALLOW_PHRASES_KEY,
                    &layers.cli.policy.secret_detector.allow_phrases,
                    &layers.environment.policy.secret_detector.allow_phrases,
                    &layers.project.policy.secret_detector.allow_phrases,
                    &layers.user.policy.secret_detector.allow_phrases,
                    &layers.defaults.policy.secret_detector.allow_phrases,
                ),
                allow_regex: pick_field(
                    &mut sources,
                    POLICY_SECRET_DETECTOR_ALLOW_REGEX_KEY,
                    &layers.cli.policy.secret_detector.allow_regex,
                    &layers.environment.policy.secret_detector.allow_regex,
                    &layers.project.policy.secret_detector.allow_regex,
                    &layers.user.policy.secret_detector.allow_regex,
                    &layers.defaults.policy.secret_detector.allow_regex,
                ),
            },
            output_redaction: OutputRedactionConfig {
                enabled: pick_field(
                    &mut sources,
                    POLICY_OUTPUT_REDACTION_ENABLED_KEY,
                    &layers.cli.policy.output_redaction.enabled,
                    &layers.environment.policy.output_redaction.enabled,
                    &layers.project.policy.output_redaction.enabled,
                    &layers.user.policy.output_redaction.enabled,
                    &layers.defaults.policy.output_redaction.enabled,
                ),
            },
        },
        privacy: PrivacyConfig {
            redact_secrets: pick_field(
                &mut sources,
                PRIVACY_REDACT_SECRETS_KEY,
                &layers.cli.privacy.redact_secrets,
                &layers.environment.privacy.redact_secrets,
                &layers.project.privacy.redact_secrets,
                &layers.user.privacy.redact_secrets,
                &layers.defaults.privacy.redact_secrets,
            ),
            redaction_classes: pick_field(
                &mut sources,
                PRIVACY_REDACTION_CLASSES_KEY,
                &layers.cli.privacy.redaction_classes,
                &layers.environment.privacy.redaction_classes,
                &layers.project.privacy.redaction_classes,
                &layers.user.privacy.redaction_classes,
                &layers.defaults.privacy.redaction_classes,
            ),
            primer_keyword_gate: pick_field(
                &mut sources,
                PRIVACY_PRIMER_KEYWORD_GATE_KEY,
                &layers.cli.privacy.primer_keyword_gate,
                &layers.environment.privacy.primer_keyword_gate,
                &layers.project.privacy.primer_keyword_gate,
                &layers.user.privacy.primer_keyword_gate,
                &layers.defaults.privacy.primer_keyword_gate,
            ),
        },
        trust: TrustConfig {
            default_class: pick_field(
                &mut sources,
                TRUST_DEFAULT_CLASS_KEY,
                &layers.cli.trust.default_class,
                &layers.environment.trust.default_class,
                &layers.project.trust.default_class,
                &layers.user.trust.default_class,
                &layers.defaults.trust.default_class,
            ),
            prompt_injection_guard: pick_field(
                &mut sources,
                TRUST_PROMPT_INJECTION_GUARD_KEY,
                &layers.cli.trust.prompt_injection_guard,
                &layers.environment.trust.prompt_injection_guard,
                &layers.project.trust.prompt_injection_guard,
                &layers.user.trust.prompt_injection_guard,
                &layers.defaults.trust.prompt_injection_guard,
            ),
        },
        memory: MemoryConfig {
            include_global: pick_field(
                &mut sources,
                MEMORY_INCLUDE_GLOBAL_KEY,
                &layers.cli.memory.include_global,
                &layers.environment.memory.include_global,
                &layers.project.memory.include_global,
                &layers.user.memory.include_global,
                &layers.defaults.memory.include_global,
            ),
            participate: pick_field(
                &mut sources,
                MEMORY_PARTICIPATE_KEY,
                &layers.cli.memory.participate,
                &layers.environment.memory.participate,
                &layers.project.memory.participate,
                &layers.user.memory.participate,
                &layers.defaults.memory.participate,
            ),
        },
    };

    MergedConfig { values, sources }
}

fn pick_field<T: Clone>(
    sources: &mut BTreeMap<&'static str, ConfigValueSource>,
    key: &'static str,
    cli: &Option<T>,
    environment: &Option<T>,
    project: &Option<T>,
    user: &Option<T>,
    default: &Option<T>,
) -> Option<T> {
    if let Some(value) = cli {
        sources.insert(key, ConfigValueSource::Cli);
        return Some(value.clone());
    }
    if let Some(value) = environment {
        sources.insert(key, ConfigValueSource::Environment);
        return Some(value.clone());
    }
    if let Some(value) = project {
        sources.insert(key, ConfigValueSource::Project);
        return Some(value.clone());
    }
    if let Some(value) = user {
        sources.insert(key, ConfigValueSource::User);
        return Some(value.clone());
    }
    default.as_ref().map(|value| {
        sources.insert(key, ConfigValueSource::Default);
        value.clone()
    })
}

fn merge_task_lens_config(layers: &ConfigLayers) -> TaskLensConfig {
    let mut overrides = Vec::new();
    merge_task_lens_overrides(&mut overrides, &layers.defaults.task_lens.overrides);
    merge_task_lens_overrides(&mut overrides, &layers.user.task_lens.overrides);
    merge_task_lens_overrides(&mut overrides, &layers.project.task_lens.overrides);
    merge_task_lens_overrides(&mut overrides, &layers.environment.task_lens.overrides);
    merge_task_lens_overrides(&mut overrides, &layers.cli.task_lens.overrides);
    overrides.sort_by(|left, right| left.id.cmp(&right.id));
    TaskLensConfig { overrides }
}

fn merge_task_lens_overrides(merged: &mut Vec<TaskLens>, layer: &[TaskLens]) {
    for lens in layer {
        if let Some(existing) = merged.iter_mut().find(|existing| existing.id == lens.id) {
            *existing = lens.clone();
        } else {
            merged.push(lens.clone());
        }
    }
}

fn optional_env_string(
    env: &BTreeMap<String, OsString>,
    variable: &'static str,
) -> Result<Option<String>, EnvironmentConfigError> {
    let Some(value) = env.get(variable) else {
        return Ok(None);
    };
    match value.to_str() {
        Some(value) => Ok(Some(value.to_string())),
        None => Err(EnvironmentConfigError::InvalidUnicode { variable }),
    }
}

fn optional_env_u64(
    env: &BTreeMap<String, OsString>,
    variable: &'static str,
) -> Result<Option<u64>, EnvironmentConfigError> {
    let Some(value) = optional_env_string(env, variable)? else {
        return Ok(None);
    };
    value
        .parse::<u64>()
        .map(Some)
        .map_err(|_| EnvironmentConfigError::InvalidUnsignedInteger { variable, value })
}

fn optional_env_bool_flag(
    env: &BTreeMap<String, OsString>,
    variable: &'static str,
) -> Result<Option<bool>, EnvironmentConfigError> {
    let Some(value) = optional_env_string(env, variable)? else {
        return Ok(None);
    };
    parse_env_bool_flag(&value)
        .map(Some)
        .ok_or(EnvironmentConfigError::InvalidBoolean { variable, value })
}

fn optional_env_mesh_command_mode(
    env: &BTreeMap<String, OsString>,
    variable: &'static str,
) -> Result<Option<MeshCommandMode>, EnvironmentConfigError> {
    let Some(value) = optional_env_string(env, variable)? else {
        return Ok(None);
    };
    match value.parse::<MeshCommandMode>() {
        Ok(mode) => Ok(Some(mode)),
        Err(_) => Err(EnvironmentConfigError::InvalidMeshCommandMode { variable, value }),
    }
}

fn optional_env_path(
    env: &BTreeMap<String, OsString>,
    variable: &'static str,
    expander: &PathExpander,
) -> Result<Option<PathBuf>, EnvironmentConfigError> {
    let Some(value) = optional_env_string(env, variable)? else {
        return Ok(None);
    };
    expand_env_path(variable, &value, expander).map(Some)
}

fn expand_env_path(
    variable: &'static str,
    value: &str,
    expander: &PathExpander,
) -> Result<PathBuf, EnvironmentConfigError> {
    expander
        .expand(value)
        .map_err(|source| EnvironmentConfigError::PathExpansion { variable, source })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::{
        CACHE_PACK_L2_DIRECTORY_KEY, CACHE_PACK_L2_ENABLED_KEY, CACHE_PACK_L2_MAX_AGE_DAYS_KEY,
        CACHE_PACK_L2_MAX_BYTES_KEY, CURATION_SPECIFICITY_MIN_KEY, ConfigLayers, ConfigValueSource,
        EnvironmentConfigError, GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY,
        GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY, GRAPH_CURATE_ONION_DECAY_MAX_KEY,
        GRAPH_FEATURE_PPR_ENABLED_KEY, GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY,
        GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY, GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY,
        GRAPH_HITS_PROFILE_BOOST_KEY, GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY,
        GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY, GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY,
        GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY, GRAPH_PACK_DNA_MAX_EDGES_KEY,
        GRAPH_PACK_DNA_MAX_ITEMS_KEY, GRAPH_PPR_ALPHA_KEY, HANDOFF_STALE_ANY_EXPIRED_IN_PACK_KEY,
        HANDOFF_STALE_CONTENT_DRIFT_SCORE_KEY, HANDOFF_STALE_MEMORIES_ADDED_KEY,
        HANDOFF_STALE_MEMORIES_REVISED_KEY, LEARN_CLUSTER_COHERENCE_THRESHOLD_KEY,
        LEARN_DECAY_DEMOTE_THRESHOLD_KEY, LEARN_DECAY_PROCEDURAL_RULE_HALF_LIFE_DAYS_KEY,
        MESH_COMMAND_MODE_KEY, MESH_ENABLED_KEY, MESH_PEER_GROUP_BINDINGS_KEY,
        MESH_PEER_POLICIES_KEY, PACK_ADAPTIVE_BUDGET_KEY, PACK_DEFAULT_MAX_TOKENS_KEY,
        PACK_DEFAULT_PROFILE_KEY, PACK_MEMORY_TIER_ADMISSION_KEY,
        POLICY_SECRET_DETECTOR_ALLOW_PHRASES_KEY, SEARCH_DEFAULT_SPEED_KEY,
        SEARCH_LEXICAL_RAM_TIER_ENABLED_KEY, SEARCH_LEXICAL_RAM_TIER_POPULATE_ON_OPEN_KEY,
        SEARCH_LEXICAL_RAM_TIER_REQUEST_HUGEPAGES_KEY, SEARCH_QUERY_MISS_RETENTION_DAYS_KEY,
        SEARCH_RERANK_KEY, SEARCH_RERANK_TOP_K_KEY, STORAGE_DATABASE_PATH_KEY,
        STORAGE_INDEX_DIR_KEY, STORAGE_READ_POOL_ACQUIRE_TIMEOUT_MS_KEY,
        STORAGE_READ_POOL_IDLE_TIMEOUT_SECONDS_KEY, STORAGE_READ_POOL_MAX_PIN_DURATION_SECONDS_KEY,
        STORAGE_READ_POOL_PIN_SNAPSHOT_KEY, STORAGE_READ_POOL_SIZE_KEY, SWARM_ADAPTIVE_ENABLED_KEY,
        SWARM_ADAPTIVE_NOISY_NEIGHBOR_BACKOFF_MS_KEY, SWARM_ADAPTIVE_NOISY_NEIGHBOR_P99_MS_KEY,
        SWARM_ADAPTIVE_PREFETCH_BUDGET_MS_KEY, SWARM_ADAPTIVE_PREFETCH_TOP_K_KEY,
        SWARM_ADAPTIVE_SIMILARITY_THRESHOLD_KEY, WRITE_BATCH_WINDOW_MS_KEY,
        WRITE_GROUP_COMMIT_ENABLED_KEY, WRITE_MAX_BATCH_SIZE_KEY, WRITE_MAX_INFLIGHT_BYTES_KEY,
        built_in_config, config_from_env, merge_config,
    };
    use crate::config::file::TaskLensConfig;
    use crate::config::{
        CASS_BINARY_KEY, CASS_SUBPROCESS_TIMEOUT_SECS_KEY, CacheConfig, CassConfig, ConfigFile,
        CurationConfig, GraphConfig, GraphCurateConfig, GraphFeatureFlagsConfig,
        GraphGomoryHuConfig, GraphHealthConfig, GraphMemoryConfig, GraphPprConfig, HandoffConfig,
        HandoffStaleThresholdConfig, LearnConfig, LearnDecayConfig, MeshCommandMode, MeshConfig,
        PackConfig, PackL2CacheConfig, PathExpander, PolicyConfig, ReadPoolConfig, SearchConfig,
        SearchLexicalRamTierConfig, SearchRerankMode, SearchSpeed, SecretDetectorConfig,
        StorageConfig, SwarmAdaptiveConfig, SwarmConfig, WriteConfig,
    };
    use crate::models::{TaskLens, TaskLensInput, TaskLensOverlay};

    type TestResult = Result<(), String>;

    fn expander() -> PathExpander {
        PathExpander::with_env(Some(PathBuf::from("/home/agent")), BTreeMap::new())
    }

    fn ensure_equal<T>(actual: &T, expected: &T, context: &str) -> TestResult
    where
        T: std::fmt::Debug + PartialEq,
    {
        if actual == expected {
            Ok(())
        } else {
            Err(format!("{context}: expected {expected:?}, got {actual:?}"))
        }
    }

    fn task_lens_override(id: &str, version: u32, description: &str) -> Result<TaskLens, String> {
        TaskLens::new(TaskLensInput {
            id: id.to_string(),
            version,
            description: description.to_string(),
            overlay: TaskLensOverlay::default(),
        })
        .map_err(|error| error.to_string())
    }

    fn ensure_graph_feature_flags_default_disabled(config: &GraphFeatureFlagsConfig) -> TestResult {
        let flags = [
            ("ppr", config.ppr_enabled),
            ("pack_dna", config.pack_dna_enabled),
            ("causal_explain", config.causal_explain_enabled),
            ("structural_health", config.structural_health_enabled),
            ("structural_decay", config.structural_decay_enabled),
            ("proximity", config.proximity_enabled),
            ("revision_dominance", config.revision_dominance_enabled),
            ("skyline", config.skyline_enabled),
            ("load_bearing", config.load_bearing_enabled),
            ("hits_profiles", config.hits_profiles_enabled),
        ];
        for (name, value) in flags {
            ensure_equal(
                &value,
                &Some(false),
                &format!("graph feature {name} default"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn built_in_storage_prefers_absolute_xdg_with_or_without_home() {
        let data_root = std::env::temp_dir().join("ee-config-$literal-data");
        let environment = BTreeMap::from([(
            "XDG_DATA_HOME".to_owned(),
            data_root.as_os_str().to_os_string(),
        )]);
        for home in [None, Some(PathBuf::from("/home/agent"))] {
            let snapshot = PathExpander::with_env(home, environment.clone());
            let defaults = built_in_config(&snapshot);
            assert_eq!(
                defaults.storage.database_path,
                Some(data_root.join("ee").join("ee.db"))
            );
            assert_eq!(
                defaults.storage.index_dir,
                Some(data_root.join("ee").join("indexes"))
            );
        }
    }

    #[test]
    fn built_in_storage_ignores_relative_and_empty_xdg_roots() {
        for xdg in ["", "relative-data", "~/.local/share"] {
            let environment = BTreeMap::from([("XDG_DATA_HOME".to_owned(), OsString::from(xdg))]);
            let with_home =
                PathExpander::with_env(Some(PathBuf::from("/home/agent")), environment.clone());
            let defaults = built_in_config(&with_home);
            assert_eq!(
                defaults.storage.database_path,
                Some(PathBuf::from("/home/agent/.local/share/ee/ee.db"))
            );
            let without_home = PathExpander::with_env(None, environment);
            let defaults = built_in_config(&without_home);
            assert!(defaults.storage.database_path.is_none());
            assert!(defaults.storage.index_dir.is_none());
            assert_eq!(defaults.search.lexical_weight, Some(0.45));
            assert_eq!(defaults.memory.include_global, Some(true));
        }
    }

    #[test]
    fn storage_overlays_merge_in_every_layer_without_ambient_defaults() {
        let defaults = built_in_config(&PathExpander::default());
        assert!(defaults.storage.database_path.is_none());
        assert!(defaults.storage.index_dir.is_none());
        for source in [
            ConfigValueSource::Cli,
            ConfigValueSource::Environment,
            ConfigValueSource::Project,
            ConfigValueSource::User,
        ] {
            let mut layers = ConfigLayers::with_defaults(defaults.clone());
            let layer = match source {
                ConfigValueSource::Cli => &mut layers.cli,
                ConfigValueSource::Environment => &mut layers.environment,
                ConfigValueSource::Project => &mut layers.project,
                ConfigValueSource::User => &mut layers.user,
                ConfigValueSource::Default => unreachable!("explicit layer only"),
            };
            layer.storage.database_path = Some(PathBuf::from("explicit.db"));
            layer.storage.index_dir = Some(PathBuf::from("explicit-indexes"));
            let merged = merge_config(&layers);
            assert_eq!(
                merged.values.storage.database_path,
                Some(PathBuf::from("explicit.db"))
            );
            assert_eq!(
                merged.values.storage.index_dir,
                Some(PathBuf::from("explicit-indexes"))
            );
            assert_eq!(merged.source(STORAGE_DATABASE_PATH_KEY), Some(source));
            assert_eq!(merged.source(STORAGE_INDEX_DIR_KEY), Some(source));
            assert_eq!(merged.values.search.lexical_weight, Some(0.45));
            assert_eq!(merged.values.memory.include_global, Some(true));
        }
    }

    #[test]
    fn partial_storage_overlay_does_not_require_an_unused_builtin_path() {
        let defaults = built_in_config(&PathExpander::default());
        let mut database_only = ConfigLayers::with_defaults(defaults.clone());
        database_only.project.storage.database_path = Some(PathBuf::from("explicit.db"));
        let merged = merge_config(&database_only);
        assert_eq!(
            merged.values.storage.database_path,
            Some(PathBuf::from("explicit.db"))
        );
        assert!(merged.values.storage.index_dir.is_none());
        assert_eq!(merged.source(STORAGE_INDEX_DIR_KEY), None);
        assert_eq!(merged.values.search.lexical_weight, Some(0.45));

        let mut index_only = ConfigLayers::with_defaults(defaults);
        index_only.environment.storage.index_dir = Some(PathBuf::from("explicit-indexes"));
        let merged = merge_config(&index_only);
        assert!(merged.values.storage.database_path.is_none());
        assert_eq!(merged.source(STORAGE_DATABASE_PATH_KEY), None);
        assert_eq!(
            merged.values.storage.index_dir,
            Some(PathBuf::from("explicit-indexes"))
        );
        assert_eq!(merged.values.search.lexical_weight, Some(0.45));
    }

    #[test]
    fn built_in_defaults_match_readme_contract() -> TestResult {
        let defaults = built_in_config(&expander());

        ensure_equal(
            &defaults.storage.database_path,
            &Some(PathBuf::from("/home/agent/.local/share/ee/ee.db")),
            "database path",
        )?;
        ensure_equal(
            &defaults.storage.index_dir,
            &Some(PathBuf::from("/home/agent/.local/share/ee/indexes")),
            "index dir",
        )?;
        ensure_equal(&defaults.runtime.job_budget_ms, &Some(5000), "job budget")?;
        ensure_equal(
            &defaults.write.group_commit_enabled,
            &Some(false),
            "write group commit default disabled",
        )?;
        ensure_equal(
            &defaults.write.batch_window_ms,
            &Some(2),
            "write group commit batch window default",
        )?;
        ensure_equal(
            &defaults.write.max_batch_size,
            &Some(64),
            "write group commit max batch size default",
        )?;
        ensure_equal(
            &defaults.write.max_inflight_bytes,
            &Some(4_194_304),
            "write group commit max inflight bytes default",
        )?;
        ensure_equal(
            &defaults.search.default_speed,
            &Some(SearchSpeed::Balanced),
            "search speed",
        )?;
        ensure_equal(
            &defaults.search.lexical_ram_tier.enabled,
            &Some(false),
            "lexical RAM tier default off",
        )?;
        ensure_equal(
            &defaults.search.rerank,
            &Some(SearchRerankMode::Auto),
            "rerank default auto",
        )?;
        ensure_equal(
            &defaults.search.rerank_top_k,
            &Some(50),
            "rerank top-k default",
        )?;
        ensure_equal(
            &defaults.search.lexical_ram_tier.request_hugepages,
            &Some(false),
            "lexical RAM tier hugepages default off",
        )?;
        ensure_equal(
            &defaults.search.lexical_ram_tier.populate_on_open,
            &Some(true),
            "lexical RAM tier populate default on",
        )?;
        ensure_equal(
            &defaults.pack.default_profile.as_deref(),
            &Some("balanced"),
            "default profile",
        )?;
        ensure_equal(&defaults.pack.default_max_tokens, &Some(4000), "max tokens")?;
        ensure_equal(
            &defaults.pack.adaptive_budget,
            &Some(false),
            "adaptive budget default off",
        )?;
        ensure_equal(
            &defaults.pack.memory_tier_admission,
            &Some(false),
            "memory tier admission default off",
        )?;
        ensure_equal(
            &defaults.cache.pack_l2.enabled,
            &Some(true),
            "pack L2 cache enabled",
        )?;
        ensure_equal(
            &defaults.cache.pack_l2.directory,
            &Some(PathBuf::new()),
            "pack L2 cache directory",
        )?;
        ensure_equal(
            &defaults.cache.pack_l2.max_bytes,
            &Some(1_073_741_824),
            "pack L2 cache max bytes",
        )?;
        ensure_equal(
            &defaults.cache.pack_l2.max_age_days,
            &Some(30),
            "pack L2 cache max age",
        )?;
        ensure_equal(&defaults.mesh.enabled, &Some(false), "mesh default off")?;
        ensure_equal(
            &defaults.mesh.command_mode,
            &Some(MeshCommandMode::Off),
            "mesh default command mode",
        )?;
        ensure_equal(
            &defaults.swarm.adaptive.enabled,
            &Some(false),
            "swarm adaptive default off",
        )?;
        ensure_equal(
            &defaults.swarm.adaptive.prefetch_top_k,
            &Some(3),
            "swarm adaptive prefetch top-k default",
        )?;
        ensure_equal(
            &defaults.swarm.adaptive.prefetch_budget_ms,
            &Some(50),
            "swarm adaptive prefetch budget default",
        )?;
        ensure_equal(
            &defaults.swarm.adaptive.similarity_threshold,
            &Some(0.10),
            "swarm adaptive similarity threshold default",
        )?;
        ensure_equal(
            &defaults.swarm.adaptive.noisy_neighbor_p99_ms,
            &Some(200),
            "swarm adaptive noisy-neighbor p99 default",
        )?;
        ensure_equal(
            &defaults.swarm.adaptive.noisy_neighbor_backoff_ms,
            &Some(25),
            "swarm adaptive noisy-neighbor backoff default",
        )?;
        ensure_equal(&defaults.storage.read_pool.size, &Some(1), "read pool size")?;
        ensure_equal(
            &defaults.storage.read_pool.idle_timeout_seconds,
            &Some(30),
            "read pool idle timeout",
        )?;
        ensure_equal(
            &defaults.storage.read_pool.max_pin_duration_seconds,
            &Some(30),
            "read pool max pin duration",
        )?;
        ensure_equal(
            &defaults.storage.read_pool.acquire_timeout_ms,
            &Some(5000),
            "read pool acquire timeout",
        )?;
        ensure_equal(
            &defaults.storage.read_pool.pin_snapshot,
            &Some(true),
            "read pool snapshot pinning",
        )?;
        ensure_equal(&defaults.graph.ppr.alpha, &Some(0.30), "graph ppr alpha")?;
        ensure_equal(
            &defaults.graph.health.contradiction_threshold,
            &Some(0.20),
            "graph contradiction threshold",
        )?;
        ensure_equal(
            &defaults.graph.curate.onion_decay_max,
            &Some(3.0),
            "graph onion decay max",
        )?;
        ensure_equal(
            &defaults.graph.gomory_hu.sample_threshold,
            &Some(500),
            "graph gomory-hu sample threshold",
        )?;
        ensure_equal(
            &defaults.graph.memory.snapshot_cap_mb,
            &Some(250),
            "graph memory snapshot cap",
        )?;
        ensure_equal(
            &defaults.graph.memory.per_algorithm_cap_mb,
            &Some(100),
            "graph memory per-algorithm cap",
        )?;
        ensure_equal(
            &defaults.graph.memory.degraded_below_pct,
            &Some(80),
            "graph memory degraded threshold",
        )?;
        ensure_equal(
            &defaults.graph.memory.growth_multiplier_basis_points,
            &Some(15_000),
            "graph memory growth multiplier",
        )?;
        ensure_graph_feature_flags_default_disabled(&defaults.graph.feature)?;
        ensure_equal(
            &defaults.curation.specificity_min,
            &Some(0.45),
            "specificity min",
        )?;
        ensure_equal(
            &defaults.learn.cluster_coherence_threshold,
            &Some(0.55),
            "cluster coherence threshold",
        )?;
        ensure_equal(
            &defaults.learn.decay.procedural_rule_half_life_days,
            &Some(365.0),
            "procedural rule half-life",
        )?;
        ensure_equal(
            &defaults.trust.default_class.as_deref(),
            &Some("agent_assertion"),
            "trust default class",
        )
    }

    #[test]
    fn environment_layer_parses_documented_overrides() -> TestResult {
        let mut env = BTreeMap::new();
        env.insert(
            "EE_DATABASE_PATH".to_string(),
            OsString::from("~/custom/ee.db"),
        );
        env.insert("EE_INDEX_DIR".to_string(), OsString::from("/tmp/index"));
        env.insert("EE_READ_POOL_SIZE".to_string(), OsString::from("4"));
        env.insert(
            "EE_READ_POOL_IDLE_TIMEOUT_S".to_string(),
            OsString::from("120"),
        );
        env.insert(
            "EE_READ_POOL_MAX_PIN_SECONDS".to_string(),
            OsString::from("45"),
        );
        env.insert(
            "EE_READ_POOL_ACQUIRE_TIMEOUT_MS".to_string(),
            OsString::from("250"),
        );
        env.insert(
            "EE_READ_POOL_DISABLE_PIN".to_string(),
            OsString::from("true"),
        );
        env.insert(
            "EE_L2_PACK_CACHE_BYTES".to_string(),
            OsString::from("268435456"),
        );
        env.insert(
            "EE_L2_PACK_CACHE_DIR".to_string(),
            OsString::from("~/ee-pack-cache"),
        );
        env.insert(
            "EE_L2_PACK_CACHE_DISABLE".to_string(),
            OsString::from("true"),
        );
        env.insert("EE_MESH_ENABLED".to_string(), OsString::from("true"));
        env.insert("EE_MESH_MODE".to_string(), OsString::from("cache"));
        env.insert("EE_DISABLE_ADAPTIVE".to_string(), OsString::from("1"));
        env.insert(
            "EE_ADAPTIVE_NOISY_P99_MS".to_string(),
            OsString::from("275"),
        );
        env.insert("EE_ADAPTIVE_BACKOFF_MS".to_string(), OsString::from("40"));
        env.insert(
            "EE_GRAPH_MEMORY_SNAPSHOT_CAP_MB".to_string(),
            OsString::from("384"),
        );
        env.insert(
            "EE_GRAPH_MEMORY_PER_ALGORITHM_CAP_MB".to_string(),
            OsString::from("128"),
        );
        env.insert(
            "EE_GRAPH_MEMORY_DEGRADED_BELOW_PCT".to_string(),
            OsString::from("85"),
        );
        env.insert(
            "EE_GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS".to_string(),
            OsString::from("12500"),
        );
        env.insert("EE_LEXICAL_INDEX_PIN_RAM".to_string(), OsString::from("1"));
        env.insert(
            "EE_LEXICAL_INDEX_HUGEPAGES".to_string(),
            OsString::from("on"),
        );
        env.insert("EE_PROFILE".to_string(), OsString::from("thorough"));
        env.insert("EE_MAX_TOKENS".to_string(), OsString::from("8192"));
        env.insert("EE_JOURNAL_ENABLED".to_string(), OsString::from("false"));
        env.insert(
            "EE_JOURNAL_RETENTION_DAYS".to_string(),
            OsString::from("21"),
        );
        env.insert(
            "EE_WRITE_GROUP_COMMIT_ENABLED".to_string(),
            OsString::from("true"),
        );
        env.insert(
            "EE_WRITE_GROUP_COMMIT_BATCH_WINDOW_MS".to_string(),
            OsString::from("2"),
        );
        env.insert(
            "EE_WRITE_GROUP_COMMIT_MAX_BATCH_SIZE".to_string(),
            OsString::from("64"),
        );
        env.insert(
            "EE_WRITE_GROUP_COMMIT_MAX_INFLIGHT_BYTES".to_string(),
            OsString::from("1048576"),
        );

        let parsed =
            config_from_env(&env, &expander()).map_err(|error| format!("env failed: {error}"))?;

        ensure_equal(
            &parsed.storage.database_path,
            &Some(PathBuf::from("/home/agent/custom/ee.db")),
            "env database path",
        )?;
        ensure_equal(
            &parsed.storage.index_dir,
            &Some(PathBuf::from("/tmp/index")),
            "env index dir",
        )?;
        ensure_equal(
            &parsed.pack.default_profile.as_deref(),
            &Some("thorough"),
            "env profile",
        )?;
        ensure_equal(
            &parsed.pack.default_max_tokens,
            &Some(8192),
            "env max tokens",
        )?;
        ensure_equal(&parsed.journal.enabled, &Some(false), "env journal enabled")?;
        ensure_equal(
            &parsed.journal.retention_days,
            &Some(21),
            "env journal retention days",
        )?;
        ensure_equal(
            &parsed.write.group_commit_enabled,
            &Some(true),
            "env write group commit enabled",
        )?;
        ensure_equal(
            &parsed.write.batch_window_ms,
            &Some(2),
            "env write group commit batch window",
        )?;
        ensure_equal(
            &parsed.write.max_batch_size,
            &Some(64),
            "env write group commit max batch size",
        )?;
        ensure_equal(
            &parsed.write.max_inflight_bytes,
            &Some(1_048_576),
            "env write group commit max inflight bytes",
        )?;
        ensure_equal(
            &parsed.storage.read_pool.size,
            &Some(4),
            "env read pool size",
        )?;
        ensure_equal(
            &parsed.storage.read_pool.idle_timeout_seconds,
            &Some(120),
            "env read pool idle timeout",
        )?;
        ensure_equal(
            &parsed.storage.read_pool.max_pin_duration_seconds,
            &Some(45),
            "env read pool max pin duration",
        )?;
        ensure_equal(
            &parsed.storage.read_pool.acquire_timeout_ms,
            &Some(250),
            "env read pool acquire timeout",
        )?;
        ensure_equal(
            &parsed.storage.read_pool.pin_snapshot,
            &Some(false),
            "env read pool disable pin inversion",
        )?;
        ensure_equal(
            &parsed.cache.pack_l2.max_bytes,
            &Some(268_435_456),
            "env L2 pack cache max bytes",
        )?;
        ensure_equal(
            &parsed.cache.pack_l2.directory,
            &Some(PathBuf::from("/home/agent/ee-pack-cache")),
            "env L2 pack cache directory",
        )?;
        ensure_equal(
            &parsed.cache.pack_l2.enabled,
            &Some(false),
            "env L2 pack cache disable inversion",
        )?;
        ensure_equal(&parsed.mesh.enabled, &Some(true), "env mesh enabled")?;
        ensure_equal(
            &parsed.mesh.command_mode,
            &Some(MeshCommandMode::Cache),
            "env mesh command mode",
        )?;
        ensure_equal(
            &parsed.swarm.adaptive.enabled,
            &Some(false),
            "env disable adaptive",
        )?;
        ensure_equal(
            &parsed.swarm.adaptive.noisy_neighbor_p99_ms,
            &Some(275),
            "env adaptive noisy-neighbor p99",
        )?;
        ensure_equal(
            &parsed.swarm.adaptive.noisy_neighbor_backoff_ms,
            &Some(40),
            "env adaptive backoff",
        )?;
        ensure_equal(
            &parsed.graph.memory.snapshot_cap_mb,
            &Some(384),
            "env graph memory snapshot cap",
        )?;
        ensure_equal(
            &parsed.graph.memory.per_algorithm_cap_mb,
            &Some(128),
            "env graph memory per-algorithm cap",
        )?;
        ensure_equal(
            &parsed.graph.memory.degraded_below_pct,
            &Some(85),
            "env graph memory degraded threshold",
        )?;
        ensure_equal(
            &parsed.graph.memory.growth_multiplier_basis_points,
            &Some(12_500),
            "env graph memory growth multiplier",
        )?;
        ensure_equal(
            &parsed.search.lexical_ram_tier.enabled,
            &Some(true),
            "env lexical RAM tier enabled",
        )?;
        ensure_equal(
            &parsed.search.lexical_ram_tier.request_hugepages,
            &Some(true),
            "env lexical RAM tier hugepages",
        )?;
        ensure_equal(
            &parsed.search.lexical_ram_tier.populate_on_open,
            &None,
            "env lexical RAM tier populate omitted",
        )
    }

    #[test]
    fn environment_cass_timeout_secs_maps_into_cass_config() -> TestResult {
        let mut env = BTreeMap::new();
        env.insert("EE_CASS_TIMEOUT_SECS".to_string(), OsString::from("240"));

        let parsed =
            config_from_env(&env, &expander()).map_err(|error| format!("env failed: {error}"))?;

        ensure_equal(
            &parsed.cass.subprocess_timeout_secs,
            &Some(240),
            "EE_CASS_TIMEOUT_SECS must map into cass.subprocess_timeout_secs",
        )
    }

    #[test]
    fn merge_cass_binary_ignores_the_project_layer() -> TestResult {
        let project = ConfigFile {
            cass: CassConfig {
                binary: Some("/workspace/clone/tools/cass".to_string()),
                ..CassConfig::default()
            },
            ..ConfigFile::default()
        };
        let mut layers = ConfigLayers::with_defaults(built_in_config(&expander()));
        layers.project = project;
        let merged = merge_config(&layers);
        ensure_equal(
            &merged.values.cass.binary.as_deref(),
            &Some("cass"),
            "a repository's .ee/config.toml must not choose the cass executable (#67)",
        )?;
        ensure_equal(
            &merged.source(CASS_BINARY_KEY),
            &Some(ConfigValueSource::Default),
            "cass binary must never be attributed to the project layer",
        )?;

        layers.user = ConfigFile {
            cass: CassConfig {
                binary: Some("/opt/trusted/cass".to_string()),
                ..CassConfig::default()
            },
            ..ConfigFile::default()
        };
        let merged = merge_config(&layers);
        ensure_equal(
            &merged.values.cass.binary.as_deref(),
            &Some("/opt/trusted/cass"),
            "the user config still chooses the cass executable",
        )?;
        ensure_equal(
            &merged.source(CASS_BINARY_KEY),
            &Some(ConfigValueSource::User),
            "user source attribution",
        )
    }

    #[test]
    fn merge_cass_subprocess_timeout_layers_env_over_project_over_defaults() -> TestResult {
        let defaults = built_in_config(&expander());
        ensure_equal(
            &defaults.cass.subprocess_timeout_secs,
            &Some(30),
            "built-in cass subprocess timeout default",
        )?;

        let project = ConfigFile {
            cass: CassConfig {
                subprocess_timeout_secs: Some(60),
                ..CassConfig::default()
            },
            ..ConfigFile::default()
        };
        let mut layers = ConfigLayers::with_defaults(defaults);
        layers.project = project;

        let merged = merge_config(&layers);
        ensure_equal(
            &merged.values.cass.subprocess_timeout_secs,
            &Some(60),
            "project layer must override the built-in cass timeout",
        )?;
        ensure_equal(
            &merged.source(CASS_SUBPROCESS_TIMEOUT_SECS_KEY),
            &Some(ConfigValueSource::Project),
            "project source attribution",
        )?;

        let mut env = BTreeMap::new();
        env.insert("EE_CASS_TIMEOUT_SECS".to_string(), OsString::from("240"));
        layers.environment =
            config_from_env(&env, &expander()).map_err(|error| format!("env failed: {error}"))?;

        let merged = merge_config(&layers);
        ensure_equal(
            &merged.values.cass.subprocess_timeout_secs,
            &Some(240),
            "environment layer must override the project cass timeout",
        )?;
        ensure_equal(
            &merged.source(CASS_SUBPROCESS_TIMEOUT_SECS_KEY),
            &Some(ConfigValueSource::Environment),
            "environment source attribution",
        )
    }

    #[test]
    fn environment_layer_rejects_invalid_integer() -> TestResult {
        let mut env = BTreeMap::new();
        env.insert(
            "EE_ADAPTIVE_NOISY_P99_MS".to_string(),
            OsString::from("many"),
        );

        let error = match config_from_env(&env, &expander()) {
            Ok(config) => return Err(format!("expected env error, got {config:?}")),
            Err(error) => error,
        };

        ensure_equal(
            &error,
            &EnvironmentConfigError::InvalidUnsignedInteger {
                variable: "EE_ADAPTIVE_NOISY_P99_MS",
                value: "many".to_string(),
            },
            "invalid integer error",
        )
    }

    #[test]
    fn environment_layer_rejects_invalid_bool() -> TestResult {
        let mut env = BTreeMap::new();
        env.insert("EE_DISABLE_ADAPTIVE".to_string(), OsString::from("maybe"));

        let error = match config_from_env(&env, &expander()) {
            Ok(config) => return Err(format!("expected env error, got {config:?}")),
            Err(error) => error,
        };

        ensure_equal(
            &error,
            &EnvironmentConfigError::InvalidBoolean {
                variable: "EE_DISABLE_ADAPTIVE",
                value: "maybe".to_string(),
            },
            "invalid bool error",
        )
    }

    #[test]
    fn environment_layer_boolean_flags_accept_numeric_forms() -> TestResult {
        let mut env = BTreeMap::new();
        env.insert("EE_READ_POOL_DISABLE_PIN".to_string(), OsString::from("0"));
        env.insert("EE_L2_PACK_CACHE_DISABLE".to_string(), OsString::from("1"));
        env.insert("EE_MESH_ENABLED".to_string(), OsString::from("1"));

        let parsed =
            config_from_env(&env, &expander()).map_err(|error| format!("env failed: {error}"))?;

        ensure_equal(
            &parsed.storage.read_pool.pin_snapshot,
            &Some(true),
            "numeric false must preserve read-pool pinning",
        )?;
        ensure_equal(
            &parsed.cache.pack_l2.enabled,
            &Some(false),
            "numeric true must disable L2 pack cache",
        )?;
        ensure_equal(
            &parsed.mesh.enabled,
            &Some(true),
            "numeric true must enable mesh",
        )
    }

    #[test]
    fn environment_disable_adaptive_false_is_noop() -> TestResult {
        let mut env = BTreeMap::new();
        env.insert("EE_DISABLE_ADAPTIVE".to_string(), OsString::from("0"));

        let parsed =
            config_from_env(&env, &expander()).map_err(|error| format!("env failed: {error}"))?;

        ensure_equal(
            &parsed.swarm.adaptive.enabled,
            &None,
            "false disable flag must not opt in adaptive scheduling",
        )
    }

    #[test]
    fn environment_layer_rejects_invalid_mesh_mode() -> TestResult {
        let mut env = BTreeMap::new();
        env.insert("EE_MESH_MODE".to_string(), OsString::from("auto"));

        let error = match config_from_env(&env, &expander()) {
            Ok(config) => return Err(format!("expected env error, got {config:?}")),
            Err(error) => error,
        };

        ensure_equal(
            &error,
            &EnvironmentConfigError::InvalidMeshCommandMode {
                variable: "EE_MESH_MODE",
                value: "auto".to_string(),
            },
            "invalid mesh mode",
        )
    }

    #[test]
    fn merge_uses_cli_environment_project_user_default_order() -> TestResult {
        let defaults = built_in_config(&expander());
        let user_bugfix = task_lens_override("bugfix", 1, "User bugfix lens.")?;
        let user_custom = task_lens_override("local-review", 1, "User local review lens.")?;
        let project_bugfix = task_lens_override("bugfix", 2, "Project bugfix lens.")?;
        let user = ConfigFile {
            storage: StorageConfig {
                database_path: Some(PathBuf::from("/user/ee.db")),
                ..StorageConfig::default()
            },
            search: SearchConfig {
                default_speed: Some(SearchSpeed::Fast),
                query_miss_retention_days: Some(14),
                ..SearchConfig::default()
            },
            write: WriteConfig {
                max_batch_size: Some(32),
                ..WriteConfig::default()
            },
            task_lens: TaskLensConfig {
                overrides: vec![user_bugfix, user_custom.clone()],
            },
            ..ConfigFile::default()
        };
        let project = ConfigFile {
            storage: StorageConfig {
                database_path: Some(PathBuf::from("/project/ee.db")),
                ..StorageConfig::default()
            },
            search: SearchConfig {
                default_speed: Some(SearchSpeed::Thorough),
                rerank: Some(SearchRerankMode::Off),
                rerank_top_k: Some(7),
                query_miss_retention_days: Some(21),
                lexical_ram_tier: SearchLexicalRamTierConfig {
                    enabled: Some(false),
                    request_hugepages: Some(false),
                    populate_on_open: Some(false),
                },
                ..SearchConfig::default()
            },
            write: WriteConfig {
                group_commit_enabled: Some(true),
                batch_window_ms: Some(4),
                max_batch_size: Some(64),
                ..WriteConfig::default()
            },
            pack: PackConfig {
                adaptive_budget: Some(true),
                memory_tier_admission: Some(true),
                ..PackConfig::default()
            },
            handoff: HandoffConfig {
                stale_threshold: HandoffStaleThresholdConfig {
                    memories_added: Some(9),
                    any_expired_in_pack: Some(false),
                    content_drift_score: Some(0.30),
                    memories_revised: Some(4),
                },
            },
            swarm: SwarmConfig {
                adaptive: SwarmAdaptiveConfig {
                    enabled: Some(true),
                    prefetch_top_k: Some(3),
                    prefetch_budget_ms: Some(50),
                    similarity_threshold: Some(0.20),
                    noisy_neighbor_p99_ms: Some(200),
                    noisy_neighbor_backoff_ms: Some(25),
                },
            },
            graph: GraphConfig {
                ppr: GraphPprConfig { alpha: Some(0.40) },
                health: GraphHealthConfig {
                    contradiction_threshold: Some(0.25),
                },
                curate: GraphCurateConfig {
                    onion_decay_max: Some(2.5),
                    ..GraphCurateConfig::default()
                },
                gomory_hu: GraphGomoryHuConfig {
                    sample_threshold: Some(750),
                    ..GraphGomoryHuConfig::default()
                },
                memory: GraphMemoryConfig {
                    snapshot_cap_mb: Some(384),
                    per_algorithm_cap_mb: Some(192),
                    ..GraphMemoryConfig::default()
                },
                feature: GraphFeatureFlagsConfig {
                    ppr_enabled: Some(true),
                    ..GraphFeatureFlagsConfig::default()
                },
                ..GraphConfig::default()
            },
            curation: CurationConfig {
                specificity_min: Some(0.60),
                ..CurationConfig::default()
            },
            learn: LearnConfig {
                cluster_coherence_threshold: Some(0.80),
                decay: LearnDecayConfig {
                    demote_threshold: Some(0.08),
                    procedural_rule_half_life_days: Some(730.0),
                    ..LearnDecayConfig::default()
                },
            },
            policy: PolicyConfig {
                secret_detector: SecretDetectorConfig {
                    allow_phrases: Some(vec!["OAuth refresh token".to_string()]),
                    ..SecretDetectorConfig::default()
                },
                ..PolicyConfig::default()
            },
            task_lens: TaskLensConfig {
                overrides: vec![project_bugfix.clone()],
            },
            ..ConfigFile::default()
        };
        let environment = ConfigFile {
            storage: StorageConfig {
                index_dir: Some(PathBuf::from("/env/index")),
                read_pool: ReadPoolConfig {
                    size: Some(8),
                    acquire_timeout_ms: Some(750),
                    ..ReadPoolConfig::default()
                },
                ..StorageConfig::default()
            },
            pack: PackConfig {
                default_profile: Some("env-profile".to_string()),
                ..PackConfig::default()
            },
            cache: CacheConfig {
                pack_l2: PackL2CacheConfig {
                    max_bytes: Some(268_435_456),
                    ..PackL2CacheConfig::default()
                },
            },
            mesh: MeshConfig {
                enabled: Some(true),
                command_mode: Some(MeshCommandMode::Cache),
                peer_group_bindings: None,
                peer_policies: None,
            },
            swarm: SwarmConfig {
                adaptive: SwarmAdaptiveConfig {
                    enabled: Some(false),
                    noisy_neighbor_p99_ms: Some(275),
                    noisy_neighbor_backoff_ms: Some(40),
                    ..SwarmAdaptiveConfig::default()
                },
            },
            graph: GraphConfig {
                memory: GraphMemoryConfig {
                    snapshot_cap_mb: Some(512),
                    ..GraphMemoryConfig::default()
                },
                ..GraphConfig::default()
            },
            search: SearchConfig {
                query_miss_retention_days: Some(45),
                lexical_ram_tier: SearchLexicalRamTierConfig {
                    enabled: Some(true),
                    request_hugepages: Some(true),
                    populate_on_open: None,
                },
                ..SearchConfig::default()
            },
            write: WriteConfig {
                group_commit_enabled: Some(false),
                batch_window_ms: Some(2),
                ..WriteConfig::default()
            },
            ..ConfigFile::default()
        };
        let cli = ConfigFile {
            pack: PackConfig {
                default_profile: Some("cli-profile".to_string()),
                ..PackConfig::default()
            },
            search: SearchConfig {
                lexical_ram_tier: SearchLexicalRamTierConfig {
                    populate_on_open: Some(true),
                    ..SearchLexicalRamTierConfig::default()
                },
                ..SearchConfig::default()
            },
            swarm: SwarmConfig {
                adaptive: SwarmAdaptiveConfig {
                    prefetch_top_k: Some(5),
                    ..SwarmAdaptiveConfig::default()
                },
            },
            write: WriteConfig {
                max_inflight_bytes: Some(1_048_576),
                ..WriteConfig::default()
            },
            ..ConfigFile::default()
        };

        let merged = merge_config(&ConfigLayers {
            cli,
            environment,
            project,
            user,
            defaults,
        });

        ensure_equal(
            &merged.values.storage.database_path,
            &Some(PathBuf::from("/project/ee.db")),
            "project beats user database path",
        )?;
        ensure_equal(
            &merged.source(STORAGE_DATABASE_PATH_KEY),
            &Some(ConfigValueSource::Project),
            "database path source",
        )?;
        ensure_equal(
            &merged.values.storage.index_dir,
            &Some(PathBuf::from("/env/index")),
            "env index dir",
        )?;
        ensure_equal(
            &merged.source(STORAGE_INDEX_DIR_KEY),
            &Some(ConfigValueSource::Environment),
            "index dir source",
        )?;
        ensure_equal(
            &merged.values.storage.read_pool.size,
            &Some(8),
            "env read pool size",
        )?;
        ensure_equal(
            &merged.source(STORAGE_READ_POOL_SIZE_KEY),
            &Some(ConfigValueSource::Environment),
            "read pool size source",
        )?;
        ensure_equal(
            &merged.values.storage.read_pool.idle_timeout_seconds,
            &Some(30),
            "default read pool idle timeout",
        )?;
        ensure_equal(
            &merged.source(STORAGE_READ_POOL_IDLE_TIMEOUT_SECONDS_KEY),
            &Some(ConfigValueSource::Default),
            "read pool idle timeout source",
        )?;
        ensure_equal(
            &merged.values.storage.read_pool.max_pin_duration_seconds,
            &Some(30),
            "default read pool max pin duration",
        )?;
        ensure_equal(
            &merged.source(STORAGE_READ_POOL_MAX_PIN_DURATION_SECONDS_KEY),
            &Some(ConfigValueSource::Default),
            "read pool max pin duration source",
        )?;
        ensure_equal(
            &merged.values.search.rerank,
            &Some(SearchRerankMode::Off),
            "project rerank mode",
        )?;
        ensure_equal(
            &merged.source(SEARCH_RERANK_KEY),
            &Some(ConfigValueSource::Project),
            "rerank source",
        )?;
        ensure_equal(
            &merged.values.search.rerank_top_k,
            &Some(7),
            "project rerank top-k",
        )?;
        ensure_equal(
            &merged.source(SEARCH_RERANK_TOP_K_KEY),
            &Some(ConfigValueSource::Project),
            "rerank top-k source",
        )?;
        ensure_equal(
            &merged.values.write.group_commit_enabled,
            &Some(false),
            "env disables project group commit",
        )?;
        ensure_equal(
            &merged.source(WRITE_GROUP_COMMIT_ENABLED_KEY),
            &Some(ConfigValueSource::Environment),
            "write group commit enabled source",
        )?;
        ensure_equal(
            &merged.values.write.batch_window_ms,
            &Some(2),
            "env write batch window",
        )?;
        ensure_equal(
            &merged.source(WRITE_BATCH_WINDOW_MS_KEY),
            &Some(ConfigValueSource::Environment),
            "write batch window source",
        )?;
        ensure_equal(
            &merged.values.write.max_batch_size,
            &Some(64),
            "project write max batch size",
        )?;
        ensure_equal(
            &merged.source(WRITE_MAX_BATCH_SIZE_KEY),
            &Some(ConfigValueSource::Project),
            "write max batch size source",
        )?;
        ensure_equal(
            &merged.values.write.max_inflight_bytes,
            &Some(1_048_576),
            "cli write max inflight bytes",
        )?;
        ensure_equal(
            &merged.source(WRITE_MAX_INFLIGHT_BYTES_KEY),
            &Some(ConfigValueSource::Cli),
            "write max inflight bytes source",
        )?;
        ensure_equal(
            &merged.values.storage.read_pool.acquire_timeout_ms,
            &Some(750),
            "env read pool acquire timeout",
        )?;
        ensure_equal(
            &merged.source(STORAGE_READ_POOL_ACQUIRE_TIMEOUT_MS_KEY),
            &Some(ConfigValueSource::Environment),
            "read pool acquire timeout source",
        )?;
        ensure_equal(
            &merged.values.search.default_speed,
            &Some(SearchSpeed::Thorough),
            "project beats user search speed",
        )?;
        ensure_equal(
            &merged.source(SEARCH_DEFAULT_SPEED_KEY),
            &Some(ConfigValueSource::Project),
            "search speed source",
        )?;
        ensure_equal(
            &merged.values.search.query_miss_retention_days,
            &Some(45),
            "env query-miss retention",
        )?;
        ensure_equal(
            &merged.source(SEARCH_QUERY_MISS_RETENTION_DAYS_KEY),
            &Some(ConfigValueSource::Environment),
            "query-miss retention source",
        )?;
        ensure_equal(
            &merged.values.search.lexical_ram_tier.enabled,
            &Some(true),
            "environment beats project lexical RAM tier enabled",
        )?;
        ensure_equal(
            &merged.source(SEARCH_LEXICAL_RAM_TIER_ENABLED_KEY),
            &Some(ConfigValueSource::Environment),
            "lexical RAM tier enabled source",
        )?;
        ensure_equal(
            &merged.values.search.lexical_ram_tier.request_hugepages,
            &Some(true),
            "environment lexical RAM tier hugepages",
        )?;
        ensure_equal(
            &merged.source(SEARCH_LEXICAL_RAM_TIER_REQUEST_HUGEPAGES_KEY),
            &Some(ConfigValueSource::Environment),
            "lexical RAM tier hugepages source",
        )?;
        ensure_equal(
            &merged.values.search.lexical_ram_tier.populate_on_open,
            &Some(true),
            "cli lexical RAM tier populate override",
        )?;
        ensure_equal(
            &merged.source(SEARCH_LEXICAL_RAM_TIER_POPULATE_ON_OPEN_KEY),
            &Some(ConfigValueSource::Cli),
            "lexical RAM tier populate source",
        )?;
        ensure_equal(
            &merged.values.pack.default_profile.as_deref(),
            &Some("cli-profile"),
            "cli beats env profile",
        )?;
        ensure_equal(
            &merged.source(PACK_DEFAULT_PROFILE_KEY),
            &Some(ConfigValueSource::Cli),
            "profile source",
        )?;
        ensure_equal(
            &merged.source(PACK_DEFAULT_MAX_TOKENS_KEY),
            &Some(ConfigValueSource::Default),
            "default max tokens source",
        )?;
        ensure_equal(
            &merged.values.pack.adaptive_budget,
            &Some(true),
            "project adaptive budget",
        )?;
        ensure_equal(
            &merged.source(PACK_ADAPTIVE_BUDGET_KEY),
            &Some(ConfigValueSource::Project),
            "adaptive budget source",
        )?;
        ensure_equal(
            &merged.values.pack.memory_tier_admission,
            &Some(true),
            "project memory tier admission",
        )?;
        ensure_equal(
            &merged.source(PACK_MEMORY_TIER_ADMISSION_KEY),
            &Some(ConfigValueSource::Project),
            "memory tier admission source",
        )?;
        ensure_equal(
            &merged.values.handoff.stale_threshold.memories_added,
            &Some(9),
            "project handoff stale memories added",
        )?;
        ensure_equal(
            &merged.source(HANDOFF_STALE_MEMORIES_ADDED_KEY),
            &Some(ConfigValueSource::Project),
            "handoff stale memories added source",
        )?;
        ensure_equal(
            &merged.values.handoff.stale_threshold.any_expired_in_pack,
            &Some(false),
            "project handoff stale expired threshold",
        )?;
        ensure_equal(
            &merged.source(HANDOFF_STALE_ANY_EXPIRED_IN_PACK_KEY),
            &Some(ConfigValueSource::Project),
            "handoff stale expired source",
        )?;
        ensure_equal(
            &merged.values.handoff.stale_threshold.content_drift_score,
            &Some(0.30),
            "project handoff stale content drift",
        )?;
        ensure_equal(
            &merged.source(HANDOFF_STALE_CONTENT_DRIFT_SCORE_KEY),
            &Some(ConfigValueSource::Project),
            "handoff stale content drift source",
        )?;
        ensure_equal(
            &merged.values.handoff.stale_threshold.memories_revised,
            &Some(4),
            "project handoff stale memories revised",
        )?;
        ensure_equal(
            &merged.source(HANDOFF_STALE_MEMORIES_REVISED_KEY),
            &Some(ConfigValueSource::Project),
            "handoff stale memories revised source",
        )?;
        let task_lens_ids: Vec<&str> = merged
            .values
            .task_lens
            .overrides
            .iter()
            .map(|lens| lens.id.as_str())
            .collect();
        ensure_equal(
            &task_lens_ids,
            &vec!["bugfix", "local-review"],
            "merged task lens ids",
        )?;
        let merged_bugfix = merged
            .values
            .task_lens
            .overrides
            .iter()
            .find(|lens| lens.id == "bugfix")
            .ok_or_else(|| "merged bugfix task lens missing".to_string())?;
        ensure_equal(
            &merged_bugfix.lens_hash,
            &project_bugfix.lens_hash,
            "project task lens replaces user lens with same id",
        )?;
        let merged_custom = merged
            .values
            .task_lens
            .overrides
            .iter()
            .find(|lens| lens.id == "local-review")
            .ok_or_else(|| "merged custom task lens missing".to_string())?;
        ensure_equal(
            &merged_custom.lens_hash,
            &user_custom.lens_hash,
            "user custom task lens is preserved",
        )?;
        ensure_equal(
            &merged.values.cache.pack_l2.max_bytes,
            &Some(268_435_456),
            "env L2 pack cache max bytes",
        )?;
        ensure_equal(
            &merged.source(CACHE_PACK_L2_MAX_BYTES_KEY),
            &Some(ConfigValueSource::Environment),
            "L2 pack cache max bytes source",
        )?;
        ensure_equal(
            &merged.values.cache.pack_l2.max_age_days,
            &Some(30),
            "default L2 pack cache max age",
        )?;
        ensure_equal(
            &merged.source(CACHE_PACK_L2_MAX_AGE_DAYS_KEY),
            &Some(ConfigValueSource::Default),
            "L2 pack cache max age source",
        )?;
        ensure_equal(&merged.values.mesh.enabled, &Some(true), "env mesh enabled")?;
        ensure_equal(
            &merged.source(MESH_ENABLED_KEY),
            &Some(ConfigValueSource::Environment),
            "mesh enabled source",
        )?;
        ensure_equal(
            &merged.values.mesh.command_mode,
            &Some(MeshCommandMode::Cache),
            "env mesh command mode",
        )?;
        ensure_equal(
            &merged.source(MESH_COMMAND_MODE_KEY),
            &Some(ConfigValueSource::Environment),
            "mesh command mode source",
        )?;
        ensure_equal(
            &merged.values.swarm.adaptive.enabled,
            &Some(false),
            "environment disables project adaptive opt-in",
        )?;
        ensure_equal(
            &merged.source(SWARM_ADAPTIVE_ENABLED_KEY),
            &Some(ConfigValueSource::Environment),
            "swarm adaptive enabled source",
        )?;
        ensure_equal(
            &merged.values.swarm.adaptive.prefetch_top_k,
            &Some(5),
            "cli adaptive prefetch top-k",
        )?;
        ensure_equal(
            &merged.source(SWARM_ADAPTIVE_PREFETCH_TOP_K_KEY),
            &Some(ConfigValueSource::Cli),
            "swarm adaptive prefetch top-k source",
        )?;
        ensure_equal(
            &merged.values.swarm.adaptive.prefetch_budget_ms,
            &Some(50),
            "project adaptive prefetch budget",
        )?;
        ensure_equal(
            &merged.source(SWARM_ADAPTIVE_PREFETCH_BUDGET_MS_KEY),
            &Some(ConfigValueSource::Project),
            "swarm adaptive prefetch budget source",
        )?;
        ensure_equal(
            &merged.values.swarm.adaptive.similarity_threshold,
            &Some(0.20),
            "project adaptive similarity threshold",
        )?;
        ensure_equal(
            &merged.source(SWARM_ADAPTIVE_SIMILARITY_THRESHOLD_KEY),
            &Some(ConfigValueSource::Project),
            "swarm adaptive similarity threshold source",
        )?;
        ensure_equal(
            &merged.values.swarm.adaptive.noisy_neighbor_p99_ms,
            &Some(275),
            "env adaptive noisy-neighbor p99",
        )?;
        ensure_equal(
            &merged.source(SWARM_ADAPTIVE_NOISY_NEIGHBOR_P99_MS_KEY),
            &Some(ConfigValueSource::Environment),
            "swarm adaptive noisy-neighbor p99 source",
        )?;
        ensure_equal(
            &merged.values.swarm.adaptive.noisy_neighbor_backoff_ms,
            &Some(40),
            "env adaptive noisy-neighbor backoff",
        )?;
        ensure_equal(
            &merged.source(SWARM_ADAPTIVE_NOISY_NEIGHBOR_BACKOFF_MS_KEY),
            &Some(ConfigValueSource::Environment),
            "swarm adaptive noisy-neighbor backoff source",
        )?;
        ensure_equal(
            &merged.values.graph.ppr.alpha,
            &Some(0.40),
            "project graph ppr alpha",
        )?;
        ensure_equal(
            &merged.source(GRAPH_PPR_ALPHA_KEY),
            &Some(ConfigValueSource::Project),
            "graph ppr alpha source",
        )?;
        ensure_equal(
            &merged.values.graph.health.contradiction_threshold,
            &Some(0.25),
            "project graph contradiction threshold",
        )?;
        ensure_equal(
            &merged.source(GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY),
            &Some(ConfigValueSource::Project),
            "graph contradiction threshold source",
        )?;
        ensure_equal(
            &merged.values.graph.curate.onion_decay_max,
            &Some(2.5),
            "project graph onion decay max",
        )?;
        ensure_equal(
            &merged.source(GRAPH_CURATE_ONION_DECAY_MAX_KEY),
            &Some(ConfigValueSource::Project),
            "graph onion decay max source",
        )?;
        ensure_equal(
            &merged.values.graph.gomory_hu.sample_threshold,
            &Some(750),
            "project graph gomory-hu sample threshold",
        )?;
        ensure_equal(
            &merged.source(GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY),
            &Some(ConfigValueSource::Project),
            "graph gomory-hu sample threshold source",
        )?;
        ensure_equal(
            &merged.values.graph.memory.snapshot_cap_mb,
            &Some(512),
            "env graph memory snapshot cap",
        )?;
        ensure_equal(
            &merged.source(GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY),
            &Some(ConfigValueSource::Environment),
            "graph memory snapshot cap source",
        )?;
        ensure_equal(
            &merged.values.graph.memory.per_algorithm_cap_mb,
            &Some(192),
            "project graph memory per-algorithm cap",
        )?;
        ensure_equal(
            &merged.source(GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY),
            &Some(ConfigValueSource::Project),
            "graph memory per-algorithm cap source",
        )?;
        ensure_equal(
            &merged.values.graph.memory.degraded_below_pct,
            &Some(80),
            "default graph memory advisory threshold",
        )?;
        ensure_equal(
            &merged.source(GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY),
            &Some(ConfigValueSource::Default),
            "graph memory advisory threshold source",
        )?;
        ensure_equal(
            &merged.values.graph.feature.ppr_enabled,
            &Some(true),
            "project graph feature ppr enabled",
        )?;
        ensure_equal(
            &merged.source(GRAPH_FEATURE_PPR_ENABLED_KEY),
            &Some(ConfigValueSource::Project),
            "graph feature ppr source",
        )?;
        ensure_equal(
            &merged.values.curation.specificity_min,
            &Some(0.60),
            "project specificity threshold",
        )?;
        ensure_equal(
            &merged.source(CURATION_SPECIFICITY_MIN_KEY),
            &Some(ConfigValueSource::Project),
            "specificity threshold source",
        )?;
        ensure_equal(
            &merged.values.learn.cluster_coherence_threshold,
            &Some(0.80),
            "project learn cluster coherence threshold",
        )?;
        ensure_equal(
            &merged.source(LEARN_CLUSTER_COHERENCE_THRESHOLD_KEY),
            &Some(ConfigValueSource::Project),
            "learn cluster coherence threshold source",
        )?;
        ensure_equal(
            &merged.values.learn.decay.demote_threshold,
            &Some(0.08),
            "project learn decay demote threshold",
        )?;
        ensure_equal(
            &merged.source(LEARN_DECAY_DEMOTE_THRESHOLD_KEY),
            &Some(ConfigValueSource::Project),
            "learn decay demote threshold source",
        )?;
        ensure_equal(
            &merged.values.learn.decay.procedural_rule_half_life_days,
            &Some(730.0),
            "project procedural rule half-life",
        )?;
        ensure_equal(
            &merged.source(LEARN_DECAY_PROCEDURAL_RULE_HALF_LIFE_DAYS_KEY),
            &Some(ConfigValueSource::Project),
            "procedural rule half-life source",
        )?;
        ensure_equal(
            &merged.values.policy.secret_detector.allow_phrases,
            &Some(vec!["OAuth refresh token".to_string()]),
            "project policy allow phrase",
        )?;
        ensure_equal(
            &merged.source(POLICY_SECRET_DETECTOR_ALLOW_PHRASES_KEY),
            &Some(ConfigValueSource::Project),
            "policy allow phrase source",
        )
    }

    #[test]
    fn source_keys_are_deterministically_ordered() -> TestResult {
        let defaults = built_in_config(&expander());
        let merged = merge_config(&ConfigLayers::with_defaults(defaults));

        let keys: Vec<&str> = merged.sources().keys().copied().collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();

        ensure_equal(&keys, &sorted, "source key ordering")
    }

    #[test]
    fn show_report_includes_recent_surface_keys() -> TestResult {
        let defaults = built_in_config(&expander());
        let report = merge_config(&ConfigLayers::with_defaults(defaults)).to_show_report();
        let keys: Vec<&str> = report.entries.iter().map(|entry| entry.key).collect();

        for expected in [
            CACHE_PACK_L2_ENABLED_KEY,
            CACHE_PACK_L2_DIRECTORY_KEY,
            CACHE_PACK_L2_MAX_BYTES_KEY,
            CACHE_PACK_L2_MAX_AGE_DAYS_KEY,
            SWARM_ADAPTIVE_ENABLED_KEY,
            SWARM_ADAPTIVE_PREFETCH_TOP_K_KEY,
            SWARM_ADAPTIVE_PREFETCH_BUDGET_MS_KEY,
            SWARM_ADAPTIVE_SIMILARITY_THRESHOLD_KEY,
            SWARM_ADAPTIVE_NOISY_NEIGHBOR_P99_MS_KEY,
            SWARM_ADAPTIVE_NOISY_NEIGHBOR_BACKOFF_MS_KEY,
            GRAPH_PPR_ALPHA_KEY,
            GRAPH_HEALTH_CONTRADICTION_THRESHOLD_KEY,
            GRAPH_CURATE_ONION_DECAY_MAX_KEY,
            GRAPH_CURATE_ARTICULATION_PROTECTION_MULTIPLIER_KEY,
            GRAPH_HITS_PROFILE_BOOST_KEY,
            GRAPH_CAUSAL_MIN_COST_NORMALIZATION_KEY,
            GRAPH_PACK_DNA_MAX_ITEMS_KEY,
            GRAPH_PACK_DNA_MAX_EDGES_KEY,
            GRAPH_GOMORY_HU_SAMPLE_THRESHOLD_KEY,
            GRAPH_GOMORY_HU_SAMPLE_SIZE_KEY,
            GRAPH_MEMORY_SNAPSHOT_CAP_MB_KEY,
            GRAPH_MEMORY_PER_ALGORITHM_CAP_MB_KEY,
            GRAPH_MEMORY_DEGRADED_BELOW_PCT_KEY,
            GRAPH_MEMORY_GROWTH_MULTIPLIER_BASIS_POINTS_KEY,
            MESH_ENABLED_KEY,
            MESH_COMMAND_MODE_KEY,
            MESH_PEER_GROUP_BINDINGS_KEY,
            MESH_PEER_POLICIES_KEY,
            PACK_ADAPTIVE_BUDGET_KEY,
            STORAGE_READ_POOL_SIZE_KEY,
            STORAGE_READ_POOL_IDLE_TIMEOUT_SECONDS_KEY,
            STORAGE_READ_POOL_MAX_PIN_DURATION_SECONDS_KEY,
            STORAGE_READ_POOL_PIN_SNAPSHOT_KEY,
            SEARCH_LEXICAL_RAM_TIER_ENABLED_KEY,
            SEARCH_LEXICAL_RAM_TIER_REQUEST_HUGEPAGES_KEY,
            SEARCH_LEXICAL_RAM_TIER_POPULATE_ON_OPEN_KEY,
            SEARCH_RERANK_KEY,
            SEARCH_RERANK_TOP_K_KEY,
            HANDOFF_STALE_MEMORIES_ADDED_KEY,
            HANDOFF_STALE_ANY_EXPIRED_IN_PACK_KEY,
            HANDOFF_STALE_CONTENT_DRIFT_SCORE_KEY,
            HANDOFF_STALE_MEMORIES_REVISED_KEY,
            WRITE_GROUP_COMMIT_ENABLED_KEY,
            WRITE_BATCH_WINDOW_MS_KEY,
            WRITE_MAX_BATCH_SIZE_KEY,
            WRITE_MAX_INFLIGHT_BYTES_KEY,
        ] {
            if !keys.contains(&expected) {
                return Err(format!("show report missing {expected}"));
            }
        }

        Ok(())
    }

    #[test]
    fn show_report_covers_every_resolved_source_key() -> TestResult {
        let defaults = built_in_config(&expander());
        let merged = merge_config(&ConfigLayers::with_defaults(defaults));
        let report = merged.to_show_report();
        let report_keys: Vec<&str> = report.entries.iter().map(|entry| entry.key).collect();

        for key in merged.sources().keys() {
            if !report_keys.contains(key) {
                return Err(format!("show report missing resolved source key {key}"));
            }
        }
        ensure_equal(&report.entry_count, &report.entries.len(), "entry count")
    }

    #[test]
    fn retrieval_penalty_is_flag_only_by_default_and_attributed_to_its_layer() -> TestResult {
        let mut layers = ConfigLayers::with_defaults(built_in_config(&expander()));
        layers.user.retrieval.stale_anchor_penalty = Some(0.6);
        layers.project.retrieval.stale_anchor_penalty = Some(0.0);
        let key = super::RETRIEVAL_STALE_ANCHOR_PENALTY_KEY;
        for (expected, source) in [
            (0.0, ConfigValueSource::Project),
            (0.6, ConfigValueSource::User),
            (0.0, ConfigValueSource::Default),
        ] {
            let merged = merge_config(&layers);
            ensure_equal(
                &merged.values.retrieval.stale_anchor_penalty,
                &Some(expected),
                key,
            )?;
            ensure_equal(&merged.source(key), &Some(source), key)?;
            let shown = merged.to_show_report();
            let entry = shown
                .entries
                .iter()
                .find(|entry| entry.key == key)
                .ok_or_else(|| format!("missing {key}"))?;
            ensure_equal(&entry.value, &expected.to_string(), key)?;
            ensure_equal(&entry.source, &source.as_str(), key)?;
            match source {
                ConfigValueSource::Project => layers.project.retrieval.stale_anchor_penalty = None,
                ConfigValueSource::User => layers.user.retrieval.stale_anchor_penalty = None,
                _ => {}
            }
        }
        Ok(())
    }

    #[test]
    fn scoring_defaults_match_the_live_contract_and_are_visible() -> TestResult {
        let defaults = built_in_config(&expander());
        let expected = ConfigFile::parse(
            "[scoring]\nrecency_tau_days = 30\nconfidence_floor = 0.1\nutility_floor = 0.5\n\
             harmful_penalty_per_hit = 0.1\nharmful_penalty_floor = 0.2\nscope_match_bonus = 1.2\n\
             candidate_multiplier = 0.5\nestablished_multiplier = 1\nanchor_match_bias_cap = 0.08\n",
        )
        .map_err(|error| error.to_string())?;
        ensure_equal(&defaults.scoring, &expected.scoring, "scoring defaults")?;
        let merged = merge_config(&ConfigLayers::with_defaults(defaults));
        let report = merged.to_show_report();
        let entries = report
            .entries
            .iter()
            .filter(|entry| entry.key.starts_with("scoring."))
            .collect::<Vec<_>>();
        ensure_equal(&entries.len(), &9, "all active scoring knobs must be shown")?;
        for entry in entries {
            ensure_equal(
                &merged.source(entry.key),
                &Some(ConfigValueSource::Default),
                entry.key,
            )?;
        }
        Ok(())
    }

    #[test]
    fn scoring_fields_merge_independently_through_all_five_layers() -> TestResult {
        for key in [
            "recency_tau_days",
            "confidence_floor",
            "utility_floor",
            "harmful_penalty_per_hit",
            "harmful_penalty_floor",
            "scope_match_bonus",
            "candidate_multiplier",
            "established_multiplier",
            "anchor_match_bias_cap",
        ] {
            let values = match key {
                "scope_match_bonus" => ["1.1", "1.2", "1.3", "1.4", "1.5"],
                "anchor_match_bias_cap" => ["0.01", "0.02", "0.03", "0.04", "0"],
                _ => ["0.1", "0.2", "0.3", "0.4", "0.5"],
            };
            let layer = |value: &str| {
                ConfigFile::parse(&format!("[scoring]\n{key} = {value}\n"))
                    .map_err(|error| error.to_string())
            };
            let mut layers = ConfigLayers {
                defaults: layer(values[0])?,
                user: layer(values[1])?,
                project: layer(values[2])?,
                environment: layer(values[3])?,
                cli: layer(values[4])?,
            };
            for (index, source) in [
                (4, ConfigValueSource::Cli),
                (3, ConfigValueSource::Environment),
                (2, ConfigValueSource::Project),
                (1, ConfigValueSource::User),
                (0, ConfigValueSource::Default),
            ] {
                let merged = merge_config(&layers);
                let report = merged.to_show_report();
                let full_key = format!("scoring.{key}");
                let entry = report
                    .entries
                    .iter()
                    .find(|entry| entry.key == full_key)
                    .ok_or_else(|| format!("missing {full_key}"))?;
                ensure_equal(&entry.value.as_str(), &values[index], &full_key)?;
                ensure_equal(&merged.source(&full_key), &Some(source), &full_key)?;
                match source {
                    ConfigValueSource::Cli => layers.cli = ConfigFile::default(),
                    ConfigValueSource::Environment => layers.environment = ConfigFile::default(),
                    ConfigValueSource::Project => layers.project = ConfigFile::default(),
                    ConfigValueSource::User => layers.user = ConfigFile::default(),
                    ConfigValueSource::Default => {}
                }
            }
        }
        Ok(())
    }
}
