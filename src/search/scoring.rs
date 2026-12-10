//! Deterministic ee-owned retrieval quality multipliers.
//!
//! Frankensearch owns candidate retrieval and fused base scores. This module
//! applies quality policy to positively admitted source rows after retrieval.
//! Raw engine relevance and calibration remain unchanged; the composite score
//! drives final search ordering and context candidate selection.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::models::MemoryAnchorFreshnessState;

/// Active formula and candidate-pool policy. V1 requests four times the final
/// limit, at least the speed-mode candidate budget, capped at 4096 additional
/// candidates. Pack scores divide by the common maximum active multiplier.
/// Unobserved optional signals remain neutral.
pub const SEARCH_SCORING_POLICY_V1: &str = "ee.search.quality_scoring.v1";

/// The UTC minute cohort used by the recency term. Feedback and validity
/// still use the original reference instant.
pub(crate) fn recency_unix_minute(instant: DateTime<Utc>) -> i64 {
    instant.timestamp().div_euclid(60)
}

pub(crate) fn recency_age_days(created_at: DateTime<Utc>, reference_unix_minute: i64) -> f32 {
    let age_minutes = (reference_unix_minute - recency_unix_minute(created_at)).max(0);
    (age_minutes as f64 / 1_440.0) as f32
}

/// Default recency time constant from the retrieval contract.
pub const DEFAULT_RECENCY_TAU_DAYS: f32 = 30.0;
/// Lower bound of the recency multiplier.
///
/// Every other quality multiplier in this stack has a floor (confidence 0.1,
/// utility 0.5, harmful feedback 0.2, anchor drift 0.4) because each one is a
/// ranking adjustment, not an eviction. Recency had none, so `exp(-age/tau)`
/// with `tau = 30` scored a six-month-old exact match at 0.0025 of a fresh one,
/// and a pack's relevance projection (ranking score over the policy bound) fell
/// below the coverage-fill floor for any memory older than about three months.
/// Durable memory is the product: age orders otherwise-equal results and stops
/// demoting once a memory is about three weeks old (`tau * ln 2`). Staleness is
/// expressed by confidence decay, harmful feedback and validity windows, which
/// keep their own floors.
pub const DEFAULT_RECENCY_FLOOR: f32 = 0.5;
/// Lower bound the code-coupled freshness drift multiplier is clamped to
/// (ADR 0056, bd-1n0np.3.7). A `floor` of `1.0` means "no penalty"; a smaller
/// floor lets a drifted anchor rank DOWN but never vanish. Use
/// [`stale_anchor_floor`] to derive this from the configurable
/// `stale_anchor_penalty`.
pub const DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR: f32 = 0.4;
/// Default `stale_anchor_penalty` for the retrieval contract (bd-2vq2z.1,
/// Phase-6 pass 2 — supersedes ADR 0056 part B). `0.0` means **FLAG, DON'T
/// PENALIZE**: a memory whose code anchor drifted is surfaced via its freshness
/// flag but keeps its rank, because a memory about code that just changed is
/// often exactly what the agent wants when touching that code again. Operators
/// may opt into a small tie-breaker via `[retrieval] stale_anchor_penalty`; even
/// then a drifted memory never vanishes because the multiplier is bounded by
/// [`DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR`].
pub const DEFAULT_STALE_ANCHOR_PENALTY: f32 = 0.0;
/// Default confidence floor from the retrieval contract.
pub const DEFAULT_CONFIDENCE_FLOOR: f32 = 0.1;
/// Default lower bound for the utility multiplier.
pub const DEFAULT_UTILITY_FLOOR: f32 = 0.5;
/// Default harmful-feedback penalty per hit.
pub const DEFAULT_HARMFUL_PENALTY_PER_HIT: f32 = 0.1;
/// Default lower bound for the harmful-feedback multiplier.
pub const DEFAULT_HARMFUL_PENALTY_FLOOR: f32 = 0.2;
/// Default multiplier for exact workspace/scope matches.
pub const DEFAULT_SCOPE_MATCH_BONUS: f32 = 1.2;
/// Default graph-centrality weight. A centrality signal of 1.0 yields 1.10.
pub const DEFAULT_GRAPH_CENTRALITY_WEIGHT: f32 = 0.10;
/// Default MMR lambda used to dampen redundant candidates.
pub const DEFAULT_REDUNDANCY_LAMBDA: f32 = 0.7;
/// Default hard cap for bead-aware additive retrieval bias.
pub const DEFAULT_BEAD_AFFINITY_BIAS_CAP: f32 = 0.05;
/// Default hard cap for exact memory-anchor additive retrieval bias.
pub const DEFAULT_ANCHOR_MATCH_BIAS_CAP: f32 = 0.08;

/// Scoring constants normally sourced from the `[scoring]` config block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SearchScoringConfig {
    pub recency_tau_days: f32,
    pub confidence_floor: f32,
    pub utility_floor: f32,
    pub harmful_penalty_per_hit: f32,
    pub harmful_penalty_floor: f32,
    pub scope_match_bonus: f32,
    pub candidate_maturity_multiplier: f32,
    pub established_maturity_multiplier: f32,
    pub graph_centrality_weight: f32,
    pub redundancy_lambda: f32,
    pub anchor_match_bias_cap: f32,
    pub bead_affinity_bias_cap: f32,
    /// Opt-in rank reduction for a memory whose code anchor drifted
    /// (bd-2vq2z.1). `0.0` (the default) means FLAG, DON'T PENALIZE: a drifted
    /// anchor keeps its rank and is surfaced only via its freshness flag. A
    /// value `p` in `(0.0, 1.0]` lets a `Stale` anchor fall at most to
    /// `max(1.0 - p, DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR)`, never vanishing.
    pub stale_anchor_penalty: f32,
}

impl Default for SearchScoringConfig {
    fn default() -> Self {
        Self {
            recency_tau_days: DEFAULT_RECENCY_TAU_DAYS,
            confidence_floor: DEFAULT_CONFIDENCE_FLOOR,
            utility_floor: DEFAULT_UTILITY_FLOOR,
            harmful_penalty_per_hit: DEFAULT_HARMFUL_PENALTY_PER_HIT,
            harmful_penalty_floor: DEFAULT_HARMFUL_PENALTY_FLOOR,
            scope_match_bonus: DEFAULT_SCOPE_MATCH_BONUS,
            candidate_maturity_multiplier: 0.5,
            established_maturity_multiplier: 1.0,
            graph_centrality_weight: DEFAULT_GRAPH_CENTRALITY_WEIGHT,
            redundancy_lambda: DEFAULT_REDUNDANCY_LAMBDA,
            anchor_match_bias_cap: DEFAULT_ANCHOR_MATCH_BIAS_CAP,
            bead_affinity_bias_cap: DEFAULT_BEAD_AFFINITY_BIAS_CAP,
            stale_anchor_penalty: DEFAULT_STALE_ANCHOR_PENALTY,
        }
    }
}

impl SearchScoringConfig {
    /// Resolve validated values from the actual merged request configuration.
    pub fn from_config(config: &crate::config::ScoringConfig) -> Result<Self, String> {
        config.validate().map_err(|error| error.to_string())?;
        let defaults = Self::default();
        fn resolved(value: Option<f64>, default: f32) -> f32 {
            let value = value.map_or(default, |value| value as f32);
            if value == 0.0 { 0.0 } else { value }
        }
        Ok(Self {
            recency_tau_days: resolved(config.recency_tau_days, defaults.recency_tau_days),
            confidence_floor: resolved(config.confidence_floor, defaults.confidence_floor),
            utility_floor: resolved(config.utility_floor, defaults.utility_floor),
            harmful_penalty_per_hit: resolved(
                config.harmful_penalty_per_hit,
                defaults.harmful_penalty_per_hit,
            ),
            harmful_penalty_floor: resolved(
                config.harmful_penalty_floor,
                defaults.harmful_penalty_floor,
            ),
            scope_match_bonus: resolved(config.scope_match_bonus, defaults.scope_match_bonus),
            candidate_maturity_multiplier: resolved(
                config.candidate_multiplier,
                defaults.candidate_maturity_multiplier,
            ),
            established_maturity_multiplier: resolved(
                config.established_multiplier,
                defaults.established_maturity_multiplier,
            ),
            anchor_match_bias_cap: resolved(
                config.anchor_match_bias_cap,
                defaults.anchor_match_bias_cap,
            ),
            ..defaults
        })
    }

    /// Effective exact-anchor cap, shared by scoring and policy identity.
    #[must_use]
    pub fn anchor_match_cap(self) -> f32 {
        finite_nonnegative(self.anchor_match_bias_cap).min(DEFAULT_ANCHOR_MATCH_BIAS_CAP)
    }

    /// Accepted harmful outcomes use the same bounded multiplier on every
    /// retrieval surface. A missing observation must be handled by the caller,
    /// not silently converted into an observed zero here.
    #[must_use]
    pub fn harmful_feedback_multiplier(self, harmful_count: u32) -> f32 {
        harmful_penalty(
            harmful_count,
            self.harmful_penalty_per_hit,
            self.harmful_penalty_floor,
        )
    }

    /// Common bound for every lane, including candidates with neutral signals.
    /// Include the fixed proven-rule boost, configurable maturities and active
    /// anchor cap so unit-interval pack projection preserves distinct scores.
    #[must_use]
    pub fn ranking_bound(self) -> f32 {
        self.scope_match_bonus.max(1.0)
            * self
                .candidate_maturity_multiplier
                .max(self.established_maturity_multiplier)
                .max(RetrievalMaturity::ProceduralProven.multiplier())
                .max(1.0)
            + self.anchor_match_cap()
    }

    /// Identity of the active policy, binding exact resolved floating-point bits.
    /// Bind the projection bound too, so corrections to fixed maturity bonuses
    /// cannot reuse cached packs produced with an obsolete normalization bound.
    /// Inactive graph, redundancy and bead affinity knobs are excluded.
    #[must_use]
    pub fn policy_hash(self) -> String {
        let mut hasher = blake3::Hasher::new();
        hasher.update(SEARCH_SCORING_POLICY_V1.as_bytes());
        hasher.update(b"\0recency_clock=utc_unix_minute_v1");
        for (name, value) in [
            ("recency_tau_days", self.recency_tau_days),
            ("confidence_floor", self.confidence_floor),
            ("utility_floor", self.utility_floor),
            ("harmful_penalty_per_hit", self.harmful_penalty_per_hit),
            ("harmful_penalty_floor", self.harmful_penalty_floor),
            ("scope_match_bonus", self.scope_match_bonus),
            ("candidate_multiplier", self.candidate_maturity_multiplier),
            (
                "established_multiplier",
                self.established_maturity_multiplier,
            ),
            ("ranking_bound", self.ranking_bound()),
            // Packs ranked before recency had a floor must not be reused.
            ("recency_floor", DEFAULT_RECENCY_FLOOR),
            ("anchor_match_bias_cap", self.anchor_match_cap()),
        ] {
            hasher.update(&(name.len() as u64).to_le_bytes());
            hasher.update(name.as_bytes());
            hasher.update(&value.to_bits().to_le_bytes());
        }
        // Native evidence now observes its own accepted harmful outcomes.
        // Old search handoffs and pack caches must not reuse neutral signals.
        hasher.update(b"native_evidence_feedback_v1");
        hasher.update(b"unicode_bead_affinity_v1");
        let floor = stale_anchor_floor(self.stale_anchor_penalty);
        if floor < 1.0 {
            hasher.update(b"persisted_code_anchor_freshness_v1");
            hasher.update(&floor.to_bits().to_le_bytes());
        }
        format!("blake3:{}", hasher.finalize().to_hex())
    }
}

/// Redaction-safe anchor query context for deterministic exact-match boosts.
///
/// Entries are `(anchor_kind, anchor_value_hash)`. Callers must pass hashes or
/// redacted-safe values only; raw paths, symbols, commands, or schema values do
/// not belong in this scoring primitive.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AnchorMatchContext {
    pub anchors: BTreeSet<(String, String)>,
}

impl AnchorMatchContext {
    #[must_use]
    pub fn new<K, H, I>(anchors: I) -> Self
    where
        K: Into<String>,
        H: Into<String>,
        I: IntoIterator<Item = (K, H)>,
    {
        Self {
            anchors: normalize_anchor_pairs(anchors),
        }
    }

    #[must_use]
    pub fn is_cold_start(&self) -> bool {
        self.anchors.is_empty()
    }
}

/// Candidate-side redaction-safe anchor signals.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AnchorMatchCandidateSignals {
    pub anchors: BTreeSet<(String, String)>,
}

impl AnchorMatchCandidateSignals {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_anchors<K, H, I>(mut self, anchors: I) -> Self
    where
        K: Into<String>,
        H: Into<String>,
        I: IntoIterator<Item = (K, H)>,
    {
        self.anchors = normalize_anchor_pairs(anchors);
        self
    }
}

/// Explanation for exact-anchor additive score.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AnchorMatchScore {
    pub value: f32,
    pub exact_matches: usize,
    pub capped: bool,
}

impl AnchorMatchScore {
    #[must_use]
    pub fn applied(self) -> bool {
        self.value > 0.0
    }
}

/// Redacted, local bead context used to bias retrieval without reading raw
/// tracker internals at every candidate comparison.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BeadAffinityContext {
    pub bead_id: String,
    pub labels: BTreeSet<String>,
    pub tokens: BTreeSet<String>,
}

impl BeadAffinityContext {
    #[must_use]
    pub fn new(
        bead_id: impl Into<String>,
        labels: impl IntoIterator<Item = impl Into<String>>,
        text: &str,
    ) -> Self {
        Self {
            bead_id: bead_id.into(),
            labels: normalize_label_set(labels),
            tokens: bead_affinity_tokens(text),
        }
    }

    #[must_use]
    pub fn is_cold_start(&self) -> bool {
        self.bead_id.trim().is_empty() && self.labels.is_empty() && self.tokens.is_empty()
    }
}

/// Candidate-side signals used by the bead-affinity soft prior.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BeadAffinityCandidateSignals {
    pub tags: BTreeSet<String>,
    pub content_tokens: BTreeSet<String>,
    pub content_hash: Option<String>,
    pub link_refs: BTreeSet<String>,
}

impl BeadAffinityCandidateSignals {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tags = normalize_label_set(tags);
        self
    }

    #[must_use]
    pub fn with_content(mut self, content: &str) -> Self {
        self.content_tokens = bead_affinity_tokens(content);
        self
    }

    #[must_use]
    pub fn with_content_hash(mut self, content_hash: Option<impl Into<String>>) -> Self {
        self.content_hash = content_hash.map(Into::into);
        self
    }

    #[must_use]
    pub fn with_link_refs(mut self, refs: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.link_refs = refs.into_iter().map(Into::into).collect();
        self
    }
}

/// Explanation for the additive bead-affinity score.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BeadAffinityScore {
    pub value: f32,
    pub tag_overlap: usize,
    pub content_token_overlap: usize,
    pub content_hash_overlap: bool,
    pub link_overlap: usize,
    pub capped: bool,
}

impl BeadAffinityScore {
    #[must_use]
    pub fn applied(self) -> bool {
        self.value > 0.0
    }
}

/// Maturity class used by retrieval scoring.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetrievalMaturity {
    Working,
    Episodic,
    Semantic,
    ProceduralCandidate,
    ProceduralEstablished,
    ProceduralProven,
    ProceduralDeprecated,
    ProceduralRetired,
}

impl RetrievalMaturity {
    #[must_use]
    pub const fn multiplier(self) -> f32 {
        match self {
            Self::Working | Self::Episodic | Self::Semantic | Self::ProceduralEstablished => 1.0,
            Self::ProceduralCandidate => 0.5,
            Self::ProceduralProven => 1.5,
            Self::ProceduralDeprecated | Self::ProceduralRetired => 0.0,
        }
    }
}

/// Speed mode for retrieval (latency vs quality tradeoff).
///
/// Maps to TwoTier budget configuration without exposing embedding model names.
/// Model selection is owned by Frankensearch (ADR-0016).
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, PartialEq, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SpeedMode {
    /// Lexical only. No embedding computation. Fastest, lowest quality.
    Instant,
    /// Hybrid retrieval with reasonable latency. Balanced tradeoff.
    #[default]
    Default,
    /// Full semantic retrieval. Highest quality, slowest.
    Quality,
}

impl SpeedMode {
    /// Stable string form for config and JSON output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Instant => "instant",
            Self::Default => "default",
            Self::Quality => "quality",
        }
    }

    /// All speed mode variants for iteration.
    #[must_use]
    pub const fn all() -> [Self; 3] {
        [Self::Instant, Self::Default, Self::Quality]
    }

    /// Whether this mode uses embedding-based retrieval.
    #[must_use]
    pub const fn uses_embeddings(self) -> bool {
        !matches!(self, Self::Instant)
    }

    /// Suggested candidate limit for this speed mode.
    ///
    /// Lower limits for faster modes, higher for quality modes.
    #[must_use]
    pub const fn candidate_limit(self) -> usize {
        match self {
            Self::Instant => 50,
            Self::Default => 100,
            Self::Quality => 200,
        }
    }

    /// Suggested rerank depth for MMR/diversity.
    ///
    /// Quality mode does deeper reranking for better diversity.
    #[must_use]
    pub const fn rerank_depth(self) -> usize {
        match self {
            Self::Instant => 10,
            Self::Default => 25,
            Self::Quality => 50,
        }
    }
}

impl std::fmt::Display for SpeedMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SpeedMode {
    type Err = ParseSpeedModeError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "instant" => Ok(Self::Instant),
            "default" => Ok(Self::Default),
            "quality" => Ok(Self::Quality),
            _ => Err(ParseSpeedModeError {
                input: s.to_owned(),
            }),
        }
    }
}

/// Error when parsing an invalid speed mode string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseSpeedModeError {
    input: String,
}

impl ParseSpeedModeError {
    /// The input string that failed to parse.
    pub fn input(&self) -> &str {
        &self.input
    }
}

impl std::fmt::Display for ParseSpeedModeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "unknown speed mode `{}`; expected one of instant, default, quality",
            self.input
        )
    }
}

impl std::error::Error for ParseSpeedModeError {}

/// Signals supplied by the retrieval pipeline for one candidate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SearchScoringSignals {
    pub base_score: f32,
    pub age_days: Option<f32>,
    pub confidence: f32,
    pub utility_score: f32,
    pub maturity: RetrievalMaturity,
    pub harmful_count: u32,
    pub scope_match: bool,
    pub graph_centrality: Option<f32>,
    pub redundancy: Option<f32>,
    pub anchor_match: Option<f32>,
    pub bead_affinity: Option<f32>,
    /// Code-coupled freshness state of the candidate's anchored symbol, if any
    /// (bd-1n0np.3.7). `None` means unanchored or freshness unknown — a neutral
    /// `1.0` multiplier, so existing callers are unaffected.
    pub freshness_drift: Option<MemoryAnchorFreshnessState>,
}

impl SearchScoringSignals {
    #[must_use]
    pub const fn new(base_score: f32, maturity: RetrievalMaturity) -> Self {
        Self {
            base_score,
            age_days: None,
            confidence: 1.0,
            utility_score: 1.0,
            maturity,
            harmful_count: 0,
            scope_match: false,
            graph_centrality: None,
            redundancy: None,
            anchor_match: None,
            bead_affinity: None,
            freshness_drift: None,
        }
    }
}

/// Component expansion for one final retrieval score.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchScoreComponents {
    pub base: f32,
    pub recency: f32,
    pub confidence: f32,
    pub utility: f32,
    pub maturity: f32,
    pub harmful_penalty: f32,
    pub scope_match: f32,
    pub graph_centrality: f32,
    pub redundancy: f32,
    pub anchor_match: f32,
    pub bead_affinity: f32,
    pub freshness_drift: f32,
    pub final_score: f32,
}

impl SearchScoreComponents {
    #[must_use]
    pub fn from_signals(
        signals: SearchScoringSignals,
        config: SearchScoringConfig,
    ) -> SearchScoreComponents {
        let base = finite_nonnegative(signals.base_score);
        let recency = recency_multiplier(signals.age_days, config.recency_tau_days);
        let confidence = finite_unit(signals.confidence).max(finite_unit(config.confidence_floor));
        let utility = lerp(
            finite_unit(config.utility_floor),
            1.0,
            finite_unit(signals.utility_score),
        );
        let maturity = match signals.maturity {
            RetrievalMaturity::ProceduralCandidate => {
                finite_nonnegative(config.candidate_maturity_multiplier)
            }
            RetrievalMaturity::ProceduralEstablished => {
                finite_nonnegative(config.established_maturity_multiplier)
            }
            maturity => maturity.multiplier(),
        };
        let harmful_penalty = config.harmful_feedback_multiplier(signals.harmful_count);
        let scope_match = if signals.scope_match {
            finite_nonnegative(config.scope_match_bonus)
        } else {
            1.0
        };
        let graph_centrality = 1.0
            + finite_unit(signals.graph_centrality.unwrap_or(0.0))
                * finite_nonnegative(config.graph_centrality_weight);
        let redundancy = redundancy_multiplier(signals.redundancy, config.redundancy_lambda);
        // Code-coupled freshness drift signal (bd-2vq2z.1, Phase-6 pass 2 —
        // supersedes ADR 0056 part B). FLAG, DON'T PENALIZE: the default
        // `stale_anchor_penalty` of 0.0 yields a neutral 1.0 multiplier, so a
        // drifted anchored memory keeps its rank (the drift is surfaced via the
        // freshness flag, not suppressed). An operator may opt into a small
        // tie-breaker via `[retrieval] stale_anchor_penalty`. `None` (unanchored
        // or unknown freshness) is neutral (1.0).
        let freshness_drift = signals.freshness_drift.map_or(1.0, |state| {
            freshness_drift_multiplier(state, stale_anchor_floor(config.stale_anchor_penalty))
        });
        let multiplicative_score = base
            * recency
            * confidence
            * utility
            * maturity
            * harmful_penalty
            * scope_match
            * graph_centrality
            * redundancy
            * freshness_drift;
        let anchor_match_cap = config.anchor_match_cap();
        let anchor_match = finite_signed(signals.anchor_match.unwrap_or(0.0))
            .clamp(-anchor_match_cap, anchor_match_cap);
        let bead_affinity_cap = finite_nonnegative(config.bead_affinity_bias_cap.abs());
        let bead_affinity = finite_signed(signals.bead_affinity.unwrap_or(0.0))
            .clamp(-bead_affinity_cap, bead_affinity_cap);
        let final_score = finite_nonnegative(multiplicative_score + anchor_match + bead_affinity);

        SearchScoreComponents {
            base,
            recency,
            confidence,
            utility,
            maturity,
            harmful_penalty,
            scope_match,
            graph_centrality,
            redundancy,
            anchor_match,
            bead_affinity,
            freshness_drift,
            final_score,
        }
    }
}

/// Score exact anchor overlap as a deterministic additive boost capped to the
/// configured magnitude. This preserves Frankensearch as candidate/ranking
/// owner while letting ee nudge already-retrieved candidates with matching
/// hash-only anchors.
#[must_use]
pub fn anchor_match_score(
    context: &AnchorMatchContext,
    candidate: &AnchorMatchCandidateSignals,
    max_abs_bias: f32,
) -> AnchorMatchScore {
    if context.is_cold_start() || candidate.anchors.is_empty() {
        return AnchorMatchScore::default();
    }

    let exact_matches = context.anchors.intersection(&candidate.anchors).count();
    let raw = exact_matches as f32 * 0.04;
    let cap = finite_nonnegative(max_abs_bias).min(DEFAULT_ANCHOR_MATCH_BIAS_CAP);
    let value = raw.min(cap);
    AnchorMatchScore {
        value,
        exact_matches,
        capped: raw > cap,
    }
}

/// Score bead affinity as an additive soft prior capped to the configured
/// magnitude. This function is deterministic and side-effect free; callers
/// decide whether to attach the returned value to [`SearchScoringSignals`].
#[must_use]
pub fn bead_affinity_score(
    context: &BeadAffinityContext,
    candidate: &BeadAffinityCandidateSignals,
    max_abs_bias: f32,
) -> BeadAffinityScore {
    if context.is_cold_start() {
        return BeadAffinityScore::default();
    }

    let tag_overlap = intersection_count(&context.labels, &candidate.tags);
    let content_token_overlap = intersection_count(&context.tokens, &candidate.content_tokens);
    let content_hash_overlap = candidate.content_hash.as_deref().is_some_and(|hash| {
        let digest = hash.strip_prefix("blake3:").unwrap_or(hash);
        context
            .tokens
            .iter()
            .any(|token| token.len() >= 8 && digest.contains(token))
    });
    let link_overlap = candidate
        .link_refs
        .iter()
        .filter(|link| link_ref_mentions_bead(link, &context.bead_id))
        .count();

    let raw = tag_overlap as f32 * 0.025
        + content_token_overlap as f32 * 0.015
        + if content_hash_overlap { 0.01 } else { 0.0 }
        + link_overlap as f32 * 0.01;
    let cap = finite_nonnegative(max_abs_bias).min(DEFAULT_BEAD_AFFINITY_BIAS_CAP);
    let value = raw.min(cap);
    BeadAffinityScore {
        value,
        tag_overlap,
        content_token_overlap,
        content_hash_overlap,
        link_overlap,
        capped: raw > cap,
    }
}

/// Apply ee retrieval multipliers to one Frankensearch base score.
#[must_use]
pub fn final_score(signals: SearchScoringSignals, config: SearchScoringConfig) -> f32 {
    SearchScoreComponents::from_signals(signals, config).final_score
}

/// Rank-down multiplier for an anchored memory's code-coupled freshness state
/// (ADR 0056, bd-1n0np.3.7). Multiply this into the recency/freshness term so a
/// memory whose anchored symbol drifted falls in rank without disappearing.
///
/// - `Current` (or unanchored): neutral `1.0`.
/// - `Suspect` (ambiguous drift, e.g. an unresolved rename): a partial penalty
///   halfway between `floor` and `1.0`.
/// - `Stale` (resolved content change or disappearance): the full penalty down
///   to `floor`.
///
/// The result is clamped to `[floor, 1.0]` (with `floor` itself clamped to the
/// unit interval), so a drifted memory ranks down but never vanishes. Mirrors
/// the standalone, deterministic shape of [`anchor_match_score`] /
/// [`bead_affinity_score`]. The current production policy leaves drift neutral
/// until an authoritative anchor observation is supplied.
/// Convert a configurable `stale_anchor_penalty` (the opt-in rank reduction for
/// a drifted code anchor; clamped to `0.0..=1.0`) into the `floor` consumed by
/// [`freshness_drift_multiplier`].
///
/// bd-2vq2z.1 (Phase-6 pass 2) makes anchor drift a FLAG, not a rank penalty:
/// the default penalty of `0.0` maps to a floor of `1.0`, so a `Stale` anchor
/// keeps a neutral `1.0` multiplier (no suppression). A penalty `p` lets a
/// `Stale` anchor fall at most to
/// `max(1.0 - p, DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR)`, never vanishing.
/// and the multiplier never reaches zero, so a drifted memory never vanishes.
#[must_use]
pub fn stale_anchor_floor(stale_anchor_penalty: f32) -> f32 {
    (1.0 - finite_unit(stale_anchor_penalty)).clamp(DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR, 1.0)
}

pub fn freshness_drift_multiplier(state: MemoryAnchorFreshnessState, floor: f32) -> f32 {
    let floor = finite_unit(floor);
    match state {
        MemoryAnchorFreshnessState::Current => 1.0,
        MemoryAnchorFreshnessState::Suspect => ((1.0 + floor) / 2.0).clamp(floor, 1.0),
        MemoryAnchorFreshnessState::Stale => floor,
    }
}

fn recency_multiplier(age_days: Option<f32>, tau_days: f32) -> f32 {
    let Some(age_days) = age_days else {
        return 1.0;
    };
    let tau = finite_positive(tau_days).unwrap_or(DEFAULT_RECENCY_TAU_DAYS);
    (-finite_nonnegative(age_days) / tau)
        .exp()
        .max(DEFAULT_RECENCY_FLOOR)
}

fn harmful_penalty(harmful_count: u32, per_hit: f32, floor: f32) -> f32 {
    let effective_count = f32::from(u16::try_from(harmful_count).unwrap_or(u16::MAX));
    let penalty = 1.0 - finite_nonnegative(per_hit) * effective_count;
    penalty.max(finite_nonnegative(floor)).min(1.0)
}

fn redundancy_multiplier(redundancy: Option<f32>, lambda: f32) -> f32 {
    let lambda = finite_unit_or(lambda, 1.0);
    1.0 - (1.0 - lambda) * finite_unit(redundancy.unwrap_or(0.0))
}

fn lerp(start: f32, end: f32, amount: f32) -> f32 {
    finite_nonnegative(start) + (end - finite_nonnegative(start)) * amount
}

fn finite_unit(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn finite_unit_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        fallback.clamp(0.0, 1.0)
    }
}

fn finite_nonnegative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn finite_signed(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

fn finite_positive(value: f32) -> Option<f32> {
    if value.is_finite() && value > 0.0 {
        Some(value)
    } else {
        None
    }
}

fn bead_affinity_tokens(text: &str) -> BTreeSet<String> {
    crate::util::normalized_word_tokens(text)
        .into_iter()
        // Single ASCII letters are noise; a single CJK character can be a word.
        .filter(|token| !token.is_ascii() || token.chars().nth(1).is_some())
        .collect()
}

fn normalize_label_set(values: impl IntoIterator<Item = impl Into<String>>) -> BTreeSet<String> {
    values
        .into_iter()
        .map(Into::into)
        .flat_map(|value| bead_affinity_tokens(&value))
        .collect()
}

fn normalize_anchor_pairs<K, H, I>(anchors: I) -> BTreeSet<(String, String)>
where
    K: Into<String>,
    H: Into<String>,
    I: IntoIterator<Item = (K, H)>,
{
    anchors
        .into_iter()
        .filter_map(|(kind, hash)| {
            let kind = kind.into().trim().to_ascii_lowercase();
            let hash = hash.into().trim().to_ascii_lowercase();
            (!kind.is_empty() && !hash.is_empty()).then_some((kind, hash))
        })
        .collect()
}

fn intersection_count(left: &BTreeSet<String>, right: &BTreeSet<String>) -> usize {
    left.intersection(right).count()
}

fn link_ref_mentions_bead(link_ref: &str, bead_id: &str) -> bool {
    let bead_id = bead_id.trim();
    if bead_id.is_empty() {
        return false;
    }

    let mut search_from = 0;
    while let Some(offset) = link_ref[search_from..].find(bead_id) {
        let start = search_from + offset;
        let end = start + bead_id.len();
        let before_is_boundary = link_ref[..start]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric());
        let after_is_boundary = link_ref[end..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric());

        if before_is_boundary && after_is_boundary {
            return true;
        }
        search_from = end;
    }

    false
}

#[cfg(test)]
mod tests {
    use super::{
        AnchorMatchCandidateSignals, AnchorMatchContext, BeadAffinityCandidateSignals,
        BeadAffinityContext, DEFAULT_ANCHOR_MATCH_BIAS_CAP, DEFAULT_BEAD_AFFINITY_BIAS_CAP,
        DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR, DEFAULT_GRAPH_CENTRALITY_WEIGHT,
        DEFAULT_RECENCY_FLOOR, DEFAULT_RECENCY_TAU_DAYS, DEFAULT_STALE_ANCHOR_PENALTY,
        RetrievalMaturity, SearchScoreComponents, SearchScoringConfig, SearchScoringSignals,
        SpeedMode, anchor_match_score, bead_affinity_score, final_score,
        freshness_drift_multiplier, recency_age_days, recency_unix_minute, stale_anchor_floor,
    };
    use crate::models::MemoryAnchorFreshnessState;

    fn assert_close(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() <= 0.000_01,
            "expected {actual} to be close to {expected}"
        );
    }

    #[test]
    fn recency_cohort_ignores_subminute_timestamp_jitter_and_keeps_aging() {
        use chrono::{DateTime, Utc};

        let instant = |seconds, nanos| DateTime::<Utc>::from_timestamp(seconds, nanos).unwrap();
        let early = instant(-60, 0);
        let late = instant(-1, 999_999_999);
        let cohort = recency_unix_minute(instant(120, 0));
        assert_eq!(recency_unix_minute(early), -1);
        assert_eq!(recency_unix_minute(late), -1);
        assert_eq!(recency_unix_minute(instant(179, 999_999_999)), cohort);
        assert_eq!(
            recency_age_days(early, cohort),
            recency_age_days(late, cohort)
        );
        assert!(recency_age_days(late, cohort + 1) > recency_age_days(late, cohort));
        assert_eq!(recency_age_days(instant(180, 0), cohort), 0.0);
    }

    #[test]
    fn recency_multiplier_decays_then_holds_at_its_floor() {
        let config = SearchScoringConfig::default();
        let base = SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic);
        let recency = |age_days: f32| {
            SearchScoreComponents::from_signals(
                SearchScoringSignals {
                    age_days: Some(age_days),
                    ..base
                },
                config,
            )
            .recency
        };

        assert_close(recency(0.0), 1.0);
        assert_close(recency(DEFAULT_RECENCY_TAU_DAYS / 2.0), (-0.5_f32).exp());
        // exp(-1) and beyond would rank an exact match below a fresh weak one
        // by orders of magnitude; age is a tie-breaker, never an eviction.
        assert_close(recency(DEFAULT_RECENCY_TAU_DAYS), DEFAULT_RECENCY_FLOOR);
        assert_close(
            recency(DEFAULT_RECENCY_TAU_DAYS * 2.0),
            DEFAULT_RECENCY_FLOOR,
        );
        assert_close(
            recency(DEFAULT_RECENCY_TAU_DAYS * 10.0),
            DEFAULT_RECENCY_FLOOR,
        );
        assert_close(recency(365.0 * 5.0), DEFAULT_RECENCY_FLOOR);
        assert!(recency(1.0) > recency(10.0));
    }

    #[test]
    fn harmful_penalty_uses_per_hit_penalty_with_floor() {
        let config = SearchScoringConfig::default();
        let base = SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic);

        let no_hits = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                harmful_count: 0,
                ..base
            },
            config,
        );
        let six_hits = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                harmful_count: 6,
                ..base
            },
            config,
        );
        let many_hits = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                harmful_count: 100,
                ..base
            },
            config,
        );

        assert_close(no_hits.harmful_penalty, 1.0);
        assert_close(six_hits.harmful_penalty, 0.4);
        assert_close(many_hits.harmful_penalty, 0.2);
    }

    #[test]
    fn maturity_multiplier_covers_plan_boundary_classes() {
        assert_close(RetrievalMaturity::Working.multiplier(), 1.0);
        assert_close(RetrievalMaturity::Episodic.multiplier(), 1.0);
        assert_close(RetrievalMaturity::Semantic.multiplier(), 1.0);
        assert_close(RetrievalMaturity::ProceduralCandidate.multiplier(), 0.5);
        assert_close(RetrievalMaturity::ProceduralEstablished.multiplier(), 1.0);
        assert_close(RetrievalMaturity::ProceduralProven.multiplier(), 1.5);
        assert_close(RetrievalMaturity::ProceduralDeprecated.multiplier(), 0.0);
        assert_close(RetrievalMaturity::ProceduralRetired.multiplier(), 0.0);
    }

    #[test]
    fn final_score_expands_all_components_deterministically() {
        let config = SearchScoringConfig::default();
        let signals = SearchScoringSignals {
            base_score: 2.0,
            age_days: Some(0.0),
            confidence: 0.8,
            utility_score: 0.6,
            maturity: RetrievalMaturity::ProceduralProven,
            harmful_count: 2,
            scope_match: true,
            graph_centrality: Some(0.5),
            redundancy: Some(0.25),
            anchor_match: Some(0.04),
            bead_affinity: Some(0.03),
            freshness_drift: None,
        };

        let components = SearchScoreComponents::from_signals(signals, config);
        assert_close(components.base, 2.0);
        assert_close(components.recency, 1.0);
        assert_close(components.confidence, 0.8);
        assert_close(components.utility, 0.8);
        assert_close(components.maturity, 1.5);
        assert_close(components.harmful_penalty, 0.8);
        assert_close(components.scope_match, 1.2);
        assert_close(
            components.graph_centrality,
            1.0 + DEFAULT_GRAPH_CENTRALITY_WEIGHT * 0.5,
        );
        assert_close(components.redundancy, 0.925);
        assert_close(components.anchor_match, 0.04);
        assert_close(components.bead_affinity, 0.03);
        assert_close(components.final_score, final_score(signals, config));
    }

    #[test]
    fn invalid_or_out_of_range_inputs_are_clamped() {
        let config = SearchScoringConfig {
            recency_tau_days: -1.0,
            confidence_floor: 0.1,
            utility_floor: 0.5,
            harmful_penalty_per_hit: f32::NAN,
            harmful_penalty_floor: 0.2,
            scope_match_bonus: -3.0,
            candidate_maturity_multiplier: 0.5,
            established_maturity_multiplier: 1.0,
            graph_centrality_weight: f32::NAN,
            redundancy_lambda: 2.0,
            anchor_match_bias_cap: DEFAULT_ANCHOR_MATCH_BIAS_CAP,
            bead_affinity_bias_cap: DEFAULT_BEAD_AFFINITY_BIAS_CAP,
            stale_anchor_penalty: DEFAULT_STALE_ANCHOR_PENALTY,
        };
        let components = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                base_score: f32::NAN,
                age_days: Some(-5.0),
                confidence: -0.4,
                utility_score: 8.0,
                maturity: RetrievalMaturity::Semantic,
                harmful_count: 5,
                scope_match: true,
                graph_centrality: Some(7.0),
                redundancy: Some(9.0),
                anchor_match: Some(f32::NAN),
                bead_affinity: Some(f32::NAN),
                freshness_drift: None,
            },
            config,
        );

        assert_close(components.base, 0.0);
        assert_close(components.recency, 1.0);
        assert_close(components.confidence, 0.1);
        assert_close(components.utility, 1.0);
        assert_close(components.harmful_penalty, 1.0);
        assert_close(components.scope_match, 0.0);
        assert_close(components.graph_centrality, 1.0);
        assert_close(components.redundancy, 1.0);
        assert_close(components.anchor_match, 0.0);
        assert_close(components.final_score, 0.0);
    }

    #[test]
    fn finite_utility_floor_above_one_is_clamped_to_one() {
        let config = SearchScoringConfig {
            utility_floor: 2.0,
            ..SearchScoringConfig::default()
        };
        let components = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                base_score: 1.0,
                utility_score: 0.0,
                maturity: RetrievalMaturity::Semantic,
                ..SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic)
            },
            config,
        );

        assert_close(components.utility, 1.0);
        assert_close(components.final_score, 1.0);
    }

    #[test]
    fn non_finite_config_values_fail_closed_without_panicking() {
        let config = SearchScoringConfig {
            recency_tau_days: f32::NAN,
            confidence_floor: f32::INFINITY,
            utility_floor: f32::INFINITY,
            harmful_penalty_per_hit: f32::NEG_INFINITY,
            harmful_penalty_floor: f32::INFINITY,
            scope_match_bonus: f32::INFINITY,
            candidate_maturity_multiplier: 0.5,
            established_maturity_multiplier: 1.0,
            graph_centrality_weight: f32::INFINITY,
            redundancy_lambda: f32::NEG_INFINITY,
            anchor_match_bias_cap: f32::NAN,
            bead_affinity_bias_cap: f32::NAN,
            stale_anchor_penalty: DEFAULT_STALE_ANCHOR_PENALTY,
        };
        let components = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                base_score: 1.0,
                age_days: Some(10.0),
                confidence: 1.0,
                utility_score: 1.0,
                maturity: RetrievalMaturity::Semantic,
                harmful_count: 1,
                scope_match: true,
                graph_centrality: Some(1.0),
                redundancy: Some(1.0),
                anchor_match: Some(DEFAULT_ANCHOR_MATCH_BIAS_CAP),
                bead_affinity: Some(DEFAULT_BEAD_AFFINITY_BIAS_CAP),
                freshness_drift: None,
            },
            config,
        );

        assert_close(components.confidence, 1.0);
        assert_close(components.utility, 1.0);
        assert_close(components.harmful_penalty, 1.0);
        assert_close(components.scope_match, 0.0);
        assert_close(components.graph_centrality, 1.0);
        assert_close(components.redundancy, 1.0);
        assert_close(components.anchor_match, 0.0);
        assert_close(components.bead_affinity, 0.0);
        assert!(
            components.final_score.is_finite(),
            "final score must stay finite for malformed scoring config"
        );
        assert_close(components.final_score, 0.0);
    }

    #[test]
    fn anchor_match_scores_exact_kind_hash_overlap_under_cap() {
        let context =
            AnchorMatchContext::new([("path", "blake3:aaaabbbb"), ("schema", "blake3:ccccdddd")]);
        let candidate = AnchorMatchCandidateSignals::new()
            .with_anchors([("schema", "BLAKE3:CCCCDDDD"), ("path", "blake3:eeeeffff")]);

        let score = anchor_match_score(&context, &candidate, DEFAULT_ANCHOR_MATCH_BIAS_CAP);

        assert!(score.applied());
        assert_eq!(score.exact_matches, 1);
        assert_close(score.value, 0.04);
        assert!(!score.capped);
    }

    #[test]
    fn anchor_match_cold_start_and_non_matches_are_zero() {
        let cold = AnchorMatchContext::default();
        let candidate =
            AnchorMatchCandidateSignals::new().with_anchors([("path", "blake3:aaaabbbb")]);
        assert_eq!(
            anchor_match_score(&cold, &candidate, DEFAULT_ANCHOR_MATCH_BIAS_CAP).value,
            0.0
        );

        let context = AnchorMatchContext::new([("schema", "blake3:ccccdddd")]);
        assert_eq!(
            anchor_match_score(&context, &candidate, DEFAULT_ANCHOR_MATCH_BIAS_CAP).value,
            0.0
        );
    }

    #[test]
    fn anchor_match_is_additive_and_clamped_in_final_score() {
        let config = SearchScoringConfig::default();
        let base = SearchScoringSignals::new(0.50, RetrievalMaturity::Semantic);
        let boosted = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                anchor_match: Some(1.0),
                ..base
            },
            config,
        );

        assert_close(boosted.anchor_match, DEFAULT_ANCHOR_MATCH_BIAS_CAP);
        assert_close(boosted.final_score, 0.58);
    }

    #[test]
    fn bead_affinity_matches_labels_content_hash_and_links_under_cap() {
        let context = BeadAffinityContext::new(
            "bd-2942u",
            ["swarmx", "retrieval"],
            "bead-aware retrieval prioritization for context and search",
        );
        let candidate = BeadAffinityCandidateSignals::new()
            .with_tags(["retrieval", "agent-ux"])
            .with_content("context retrieval ranking should use bead tokens")
            .with_content_hash(Some("blake3:retrieval-deadbeef"))
            .with_link_refs(["source_uri:bd-2942u-parent"]);

        let score = bead_affinity_score(&context, &candidate, DEFAULT_BEAD_AFFINITY_BIAS_CAP);

        assert!(score.applied());
        assert_eq!(score.tag_overlap, 1);
        assert!(score.content_token_overlap > 0);
        assert!(score.content_hash_overlap);
        assert_eq!(score.link_overlap, 1);
        assert!(score.value <= DEFAULT_BEAD_AFFINITY_BIAS_CAP);
        assert!(score.capped);
    }

    #[test]
    fn bead_affinity_matches_unicode_topics_and_labels_without_accent_collisions() {
        let context = BeadAffinityContext::new("bd-memory", ["資料", "MÉMOIRE"], "Ошибка ПАМЯТИ");
        let candidate = BeadAffinityCandidateSignals::new()
            .with_tags(["資料", "me\u{301}moire"])
            .with_content("памяти ошибка!");
        let score = bead_affinity_score(&context, &candidate, DEFAULT_BEAD_AFFINITY_BIAS_CAP);
        assert_eq!(score.tag_overlap, 2);
        assert_eq!(score.content_token_overlap, 2);
        assert!(score.applied());
        assert!(score.capped);

        for (query, other) in [("über", "ber"), ("café", "caf"), ("資料", "復元")] {
            let context = BeadAffinityContext::new("bd-memory", [query], query);
            let candidate = BeadAffinityCandidateSignals::new()
                .with_tags([other])
                .with_content(other);
            assert_eq!(
                bead_affinity_score(&context, &candidate, DEFAULT_BEAD_AFFINITY_BIAS_CAP).value,
                0.0,
                "distinct words {query} and {other} must not share a truncated signal",
            );
        }
    }

    #[test]
    fn bead_affinity_keeps_single_character_words_and_combining_marks() {
        let context = BeadAffinityContext::new("bd-memory", ["日"], "नमस्ते");
        let candidate = BeadAffinityCandidateSignals::new()
            .with_tags(["日"])
            .with_content("नमस्ते!");
        let score = bead_affinity_score(&context, &candidate, DEFAULT_BEAD_AFFINITY_BIAS_CAP);
        assert_eq!(score.tag_overlap, 1);
        assert_eq!(score.content_token_overlap, 1);
        assert_close(score.value, 0.04);
        assert!(super::bead_affinity_tokens("a I x \u{301}").is_empty());
    }

    #[test]
    fn bead_affinity_cold_start_and_non_matches_are_zero() {
        let cold = BeadAffinityContext::new("bd-empty", std::iter::empty::<String>(), "");
        let candidate = BeadAffinityCandidateSignals::new()
            .with_tags(["release"])
            .with_content("formatting release notes");

        assert_eq!(
            bead_affinity_score(&cold, &candidate, DEFAULT_BEAD_AFFINITY_BIAS_CAP).value,
            0.0
        );

        let context = BeadAffinityContext::new("bd-2942u", ["swarmx"], "retrieval prioritization");
        assert_eq!(
            bead_affinity_score(&context, &candidate, DEFAULT_BEAD_AFFINITY_BIAS_CAP).value,
            0.0
        );
    }

    #[test]
    fn bead_affinity_empty_bead_id_does_not_credit_every_link() {
        // Regression: an empty bead_id with non-empty labels/tokens used
        // to evade `is_cold_start()` and then `link.contains("")` matched
        // every candidate link, inflating `link_overlap` and pushing the
        // bias toward the cap. The link matcher now skips empty bead ids.
        let context = BeadAffinityContext::new("", ["retrieval"], "ranking");
        let candidate = BeadAffinityCandidateSignals::new()
            .with_tags(["release"])
            .with_link_refs([
                "source_uri:bd-aaaaa-parent",
                "source_uri:bd-bbbbb-child",
                "source_uri:bd-ccccc",
            ]);

        let score = bead_affinity_score(&context, &candidate, DEFAULT_BEAD_AFFINITY_BIAS_CAP);

        assert_eq!(score.link_overlap, 0);
    }

    #[test]
    fn bead_affinity_bead_id_only_context_can_match_links() {
        let context = BeadAffinityContext::new("bd-2942u", std::iter::empty::<String>(), "");
        let candidate = BeadAffinityCandidateSignals::new()
            .with_tags(["unrelated"])
            .with_link_refs(["source_uri:bd-2942u-parent"]);

        let score = bead_affinity_score(&context, &candidate, DEFAULT_BEAD_AFFINITY_BIAS_CAP);

        assert_eq!(score.link_overlap, 1);
        assert!(score.applied());
    }

    #[test]
    fn bead_affinity_link_overlap_matches_bead_id_boundaries() {
        let context = BeadAffinityContext::new("bd-1", ["retrieval"], "ranking");
        let candidate = BeadAffinityCandidateSignals::new().with_link_refs([
            "source_uri:bd-1-parent",
            "source_uri:bd-10-parent",
            "source_uri:bd-1a-child",
            "xdb-1",
            "bd-1",
        ]);

        let score = bead_affinity_score(&context, &candidate, DEFAULT_BEAD_AFFINITY_BIAS_CAP);

        assert_eq!(score.link_overlap, 2);
    }

    #[test]
    fn bead_affinity_is_additive_and_clamped_in_final_score() {
        let config = SearchScoringConfig::default();
        let base = SearchScoringSignals::new(0.50, RetrievalMaturity::Semantic);
        let boosted = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                bead_affinity: Some(1.0),
                ..base
            },
            config,
        );

        assert_close(boosted.bead_affinity, DEFAULT_BEAD_AFFINITY_BIAS_CAP);
        assert_close(boosted.final_score, 0.55);
    }

    #[test]
    fn speed_mode_strings() {
        assert_eq!(SpeedMode::Instant.as_str(), "instant");
        assert_eq!(SpeedMode::Default.as_str(), "default");
        assert_eq!(SpeedMode::Quality.as_str(), "quality");
    }

    #[test]
    fn speed_mode_parse() -> Result<(), String> {
        assert_eq!(
            "instant"
                .parse::<SpeedMode>()
                .map_err(|error| error.to_string())?,
            SpeedMode::Instant
        );
        assert_eq!(
            "default"
                .parse::<SpeedMode>()
                .map_err(|error| error.to_string())?,
            SpeedMode::Default
        );
        assert_eq!(
            "quality"
                .parse::<SpeedMode>()
                .map_err(|error| error.to_string())?,
            SpeedMode::Quality
        );
        assert_eq!(
            " Quality "
                .parse::<SpeedMode>()
                .map_err(|error| error.to_string())?,
            SpeedMode::Quality
        );
        assert!("fast".parse::<SpeedMode>().is_err());
        Ok(())
    }

    #[test]
    fn speed_mode_properties() {
        assert!(!SpeedMode::Instant.uses_embeddings());
        assert!(SpeedMode::Default.uses_embeddings());
        assert!(SpeedMode::Quality.uses_embeddings());

        assert!(SpeedMode::Instant.candidate_limit() < SpeedMode::Default.candidate_limit());
        assert!(SpeedMode::Default.candidate_limit() < SpeedMode::Quality.candidate_limit());

        assert!(SpeedMode::Instant.rerank_depth() < SpeedMode::Default.rerank_depth());
        assert!(SpeedMode::Default.rerank_depth() < SpeedMode::Quality.rerank_depth());
    }

    #[test]
    fn speed_mode_default() {
        assert_eq!(SpeedMode::default(), SpeedMode::Default);
    }

    #[test]
    fn freshness_drift_multiplier_ranks_down_without_vanishing() {
        let floor = DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR;
        let current = freshness_drift_multiplier(MemoryAnchorFreshnessState::Current, floor);
        let suspect = freshness_drift_multiplier(MemoryAnchorFreshnessState::Suspect, floor);
        let stale = freshness_drift_multiplier(MemoryAnchorFreshnessState::Stale, floor);

        assert_eq!(current, 1.0, "current freshness is neutral");
        assert_eq!(
            stale, floor,
            "stale takes the full penalty down to the floor"
        );
        assert!(stale > 0.0, "a stale memory ranks down but never vanishes");
        assert!(
            stale < suspect && suspect < current,
            "suspect penalty is partial: between stale floor and neutral"
        );
    }

    #[test]
    fn freshness_drift_multiplier_clamps_floor_to_unit_interval() {
        // A negative or >1 floor cannot make a memory vanish or boost it.
        assert_eq!(
            freshness_drift_multiplier(MemoryAnchorFreshnessState::Stale, 2.0),
            1.0
        );
        let stale_neg = freshness_drift_multiplier(MemoryAnchorFreshnessState::Stale, -1.0);
        assert!((0.0..=1.0).contains(&stale_neg));
    }

    #[test]
    fn stale_anchor_floor_maps_penalty_to_clamped_floor() {
        // bd-2vq2z.1: penalty 0.0 -> neutral floor 1.0 (flag, don't penalize).
        assert_eq!(stale_anchor_floor(DEFAULT_STALE_ANCHOR_PENALTY), 1.0);
        assert_eq!(stale_anchor_floor(0.0), 1.0);
        assert!((stale_anchor_floor(0.25) - 0.75).abs() < 1e-6);
        assert!((stale_anchor_floor(0.6) - 0.4).abs() < 1e-6);
        assert_eq!(
            stale_anchor_floor(1.0),
            DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR
        );
        // Out-of-range penalties are clamped into the unit interval.
        assert_eq!(
            stale_anchor_floor(2.0),
            DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR
        );
        assert_eq!(stale_anchor_floor(-1.0), 1.0);
        assert_eq!(stale_anchor_floor(f32::NAN), 1.0);
        assert_eq!(stale_anchor_floor(f32::INFINITY), 1.0);
        assert_eq!(stale_anchor_floor(f32::NEG_INFINITY), 1.0);
    }

    #[test]
    fn from_signals_flags_drift_without_penalizing_by_default() {
        // bd-2vq2z.1 (Phase-6 pass 2): the DEFAULT retrieval contract FLAGS a
        // drifted anchor but does NOT rank it down. A stale anchored memory keeps
        // the same final score as a neutral one under the default config.
        let config = SearchScoringConfig::default();
        assert_eq!(config.stale_anchor_penalty, DEFAULT_STALE_ANCHOR_PENALTY);
        let base = SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic);

        let neutral = SearchScoreComponents::from_signals(base, config);
        assert_eq!(neutral.freshness_drift, 1.0);

        let stale = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                freshness_drift: Some(MemoryAnchorFreshnessState::Stale),
                ..base
            },
            config,
        );
        assert_eq!(
            stale.freshness_drift, 1.0,
            "default penalty 0.0 leaves a stale anchor un-penalized (flag, don't penalize)"
        );
        assert_eq!(
            stale.final_score, neutral.final_score,
            "a drifted memory keeps its rank under the default config"
        );
    }

    #[test]
    fn from_signals_applies_opt_in_stale_anchor_penalty() {
        // An operator may opt into a small tie-breaker. With penalty p, a Stale
        // anchor's multiplier falls to max(1.0 - p, floor), and never vanishes.
        let config = SearchScoringConfig {
            stale_anchor_penalty: 0.6,
            ..SearchScoringConfig::default()
        };
        let base = SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic);

        let neutral = SearchScoreComponents::from_signals(base, config);
        let stale = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                freshness_drift: Some(MemoryAnchorFreshnessState::Stale),
                ..base
            },
            config,
        );
        assert!((stale.freshness_drift - DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR).abs() < 1e-6);
        assert!(stale.final_score < neutral.final_score);
        assert!(stale.final_score > 0.0, "penalized but never vanishes");
    }

    #[test]
    fn missing_freshness_signal_is_neutral_even_with_max_penalty() {
        let config = SearchScoringConfig {
            stale_anchor_penalty: 1.0,
            ..SearchScoringConfig::default()
        };
        let neutral = SearchScoreComponents::from_signals(
            SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic),
            config,
        );

        assert_eq!(
            neutral.freshness_drift, 1.0,
            "unanchored or unknown freshness must stay neutral"
        );
        assert!(neutral.final_score > 0.0);
    }

    #[test]
    fn invalid_stale_anchor_penalty_fails_closed_to_neutral() {
        let base = SearchScoringSignals {
            freshness_drift: Some(MemoryAnchorFreshnessState::Stale),
            ..SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic)
        };
        let neutral = SearchScoreComponents::from_signals(base, SearchScoringConfig::default());

        for invalid_penalty in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.25] {
            let scored = SearchScoreComponents::from_signals(
                base,
                SearchScoringConfig {
                    stale_anchor_penalty: invalid_penalty,
                    ..SearchScoringConfig::default()
                },
            );
            assert_eq!(
                scored.freshness_drift, 1.0,
                "invalid penalty {invalid_penalty:?} stays neutral"
            );
            assert_eq!(
                scored.final_score, neutral.final_score,
                "invalid penalty {invalid_penalty:?} must not silently demote stale anchors"
            );
        }
    }

    #[test]
    fn max_penalty_suspect_anchor_stays_between_current_and_stale() {
        let config = SearchScoringConfig {
            stale_anchor_penalty: 1.0,
            ..SearchScoringConfig::default()
        };
        let current = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                freshness_drift: Some(MemoryAnchorFreshnessState::Current),
                ..SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic)
            },
            config,
        );
        let suspect = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                freshness_drift: Some(MemoryAnchorFreshnessState::Suspect),
                ..SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic)
            },
            config,
        );
        let stale = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                freshness_drift: Some(MemoryAnchorFreshnessState::Stale),
                ..SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic)
            },
            config,
        );

        assert_eq!(current.freshness_drift, 1.0);
        assert_eq!(stale.freshness_drift, DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR);
        assert!(
            stale.final_score < suspect.final_score && suspect.final_score < current.final_score,
            "suspect remains a visible midpoint between stale and current at the max opt-in penalty"
        );
    }

    #[test]
    fn max_stale_anchor_penalty_keeps_drifted_memory_visible() {
        let config = SearchScoringConfig {
            stale_anchor_penalty: 1.0,
            ..SearchScoringConfig::default()
        };
        let stale = SearchScoreComponents::from_signals(
            SearchScoringSignals {
                freshness_drift: Some(MemoryAnchorFreshnessState::Stale),
                ..SearchScoringSignals::new(1.0, RetrievalMaturity::Semantic)
            },
            config,
        );

        assert_eq!(stale.freshness_drift, DEFAULT_FRESHNESS_DRIFT_PENALTY_FLOOR);
        assert!(
            stale.final_score > 0.0,
            "even the maximum opt-in penalty cannot suppress a drifted memory to zero"
        );
    }

    #[test]
    fn ranking_bound_covers_every_active_maturity_and_scope() {
        let defaults = SearchScoringConfig::default();
        let configs = [
            defaults,
            SearchScoringConfig {
                scope_match_bonus: 0.5,
                candidate_maturity_multiplier: 0.1,
                established_maturity_multiplier: 0.4,
                ..defaults
            },
            SearchScoringConfig {
                candidate_maturity_multiplier: 3.0,
                ..defaults
            },
            SearchScoringConfig {
                established_maturity_multiplier: 4.0,
                ..defaults
            },
            SearchScoringConfig {
                anchor_match_bias_cap: 0.0,
                ..defaults
            },
            SearchScoringConfig {
                anchor_match_bias_cap: 0.02,
                ..defaults
            },
            SearchScoringConfig {
                anchor_match_bias_cap: 10.0,
                ..defaults
            },
        ];
        let maturities = [
            RetrievalMaturity::Working,
            RetrievalMaturity::Episodic,
            RetrievalMaturity::Semantic,
            RetrievalMaturity::ProceduralCandidate,
            RetrievalMaturity::ProceduralEstablished,
            RetrievalMaturity::ProceduralProven,
            RetrievalMaturity::ProceduralDeprecated,
            RetrievalMaturity::ProceduralRetired,
        ];
        for config in configs {
            let bound = config.ranking_bound();
            assert!(bound.is_finite() && bound >= 1.0);
            for maturity in maturities {
                for scope_match in [false, true] {
                    for base in [0.0, 0.25, 0.75, 1.0] {
                        for anchor_match in [None, Some(config.anchor_match_cap())] {
                            let signals = SearchScoringSignals {
                                scope_match,
                                anchor_match,
                                ..SearchScoringSignals::new(base, maturity)
                            };
                            let score = final_score(signals, config);
                            assert!(
                                score <= bound + f32::EPSILON * bound,
                                "{maturity:?}, scope={scope_match}, base={base}, anchor={anchor_match:?}: {score} > {bound}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn pack_projection_preserves_distinct_proven_rule_scores() {
        let config = SearchScoringConfig::default();
        assert_close(config.ranking_bound(), 1.88);
        let bases = [0.7, 0.8, 0.9, 1.0];
        let projected = bases.map(|base| {
            let signals = SearchScoringSignals {
                scope_match: true,
                anchor_match: Some(config.anchor_match_cap()),
                ..SearchScoringSignals::new(base, RetrievalMaturity::ProceduralProven)
            };
            let score = final_score(signals, config);
            (score / config.ranking_bound()).clamp(0.0, 1.0)
        });
        // The old 1.2 bound clipped all of these; a 1.8 bound would clip the
        // strongest score once exact anchors are active.
        for (actual, base) in projected.into_iter().zip(bases) {
            assert_close(actual, (base * 1.8 + 0.08) / 1.88);
        }
        assert!(projected.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[test]
    fn policy_hash_invalidates_legacy_pack_normalization() {
        let config = SearchScoringConfig::default();
        // Hold clock semantics fixed while adding prior policy inputs in
        // stages, so an unrelated version change cannot make this gate pass.
        let mut legacy = blake3::Hasher::new();
        legacy.update(super::SEARCH_SCORING_POLICY_V1.as_bytes());
        legacy.update(b"\0recency_clock=utc_unix_minute_v1");
        for (name, value) in [
            ("recency_tau_days", config.recency_tau_days),
            ("confidence_floor", config.confidence_floor),
            ("utility_floor", config.utility_floor),
            ("harmful_penalty_per_hit", config.harmful_penalty_per_hit),
            ("harmful_penalty_floor", config.harmful_penalty_floor),
            ("scope_match_bonus", config.scope_match_bonus),
            ("candidate_multiplier", config.candidate_maturity_multiplier),
            (
                "established_multiplier",
                config.established_maturity_multiplier,
            ),
        ] {
            legacy.update(&(name.len() as u64).to_le_bytes());
            legacy.update(name.as_bytes());
            legacy.update(&value.to_bits().to_le_bytes());
        }
        let legacy_hash = format!("blake3:{}", legacy.finalize().to_hex());
        assert_ne!(config.policy_hash(), legacy_hash);

        let name = "ranking_bound";
        legacy.update(&(name.len() as u64).to_le_bytes());
        legacy.update(name.as_bytes());
        legacy.update(&config.ranking_bound().to_bits().to_le_bytes());
        let unfloored_hash = format!("blake3:{}", legacy.finalize().to_hex());
        assert_ne!(
            config.policy_hash(),
            unfloored_hash,
            "packs ranked without a recency floor must not be reused"
        );

        let name = "recency_floor";
        legacy.update(&(name.len() as u64).to_le_bytes());
        legacy.update(name.as_bytes());
        legacy.update(&DEFAULT_RECENCY_FLOOR.to_bits().to_le_bytes());
        let inactive_anchors_hash = format!("blake3:{}", legacy.finalize().to_hex());
        assert_ne!(
            config.policy_hash(),
            inactive_anchors_hash,
            "packs ranked without exact anchors must not be reused"
        );

        let name = "anchor_match_bias_cap";
        legacy.update(&(name.len() as u64).to_le_bytes());
        legacy.update(name.as_bytes());
        legacy.update(&config.anchor_match_cap().to_bits().to_le_bytes());
        let evidence_unobserved_hash = format!("blake3:{}", legacy.finalize().to_hex());
        assert_ne!(
            config.policy_hash(),
            evidence_unobserved_hash,
            "packs and handoffs without native evidence feedback must not be reused"
        );
        legacy.update(b"native_evidence_feedback_v1");
        assert_ne!(
            config.policy_hash(),
            format!("blake3:{}", legacy.finalize().to_hex()),
            "packs and handoffs must not reuse ASCII-only bead affinity"
        );
        legacy.update(b"unicode_bead_affinity_v1");
        let expected_hash = format!("blake3:{}", legacy.finalize().to_hex());
        assert_eq!(config.policy_hash(), expected_hash);
    }

    #[test]
    fn policy_hash_binds_only_the_effective_anchor_drift_floor() {
        let hash = |stale_anchor_penalty| {
            SearchScoringConfig {
                stale_anchor_penalty,
                ..SearchScoringConfig::default()
            }
            .policy_hash()
        };
        assert_ne!(hash(0.0), hash(0.25));
        assert_ne!(hash(0.25), hash(0.6));
        assert_eq!(hash(0.6), hash(1.0));
        assert_eq!(hash(0.0), SearchScoringConfig::default().policy_hash());
    }

    #[test]
    fn anchor_policy_hash_and_bound_follow_the_effective_cap() {
        let defaults = SearchScoringConfig::default();
        let disabled = SearchScoringConfig {
            anchor_match_bias_cap: 0.0,
            ..defaults
        };
        let smaller = SearchScoringConfig {
            anchor_match_bias_cap: 0.02,
            ..defaults
        };
        assert_ne!(defaults.policy_hash(), disabled.policy_hash());
        assert_ne!(defaults.policy_hash(), smaller.policy_hash());
        assert_ne!(disabled.policy_hash(), smaller.policy_hash());
        assert_close(disabled.ranking_bound(), 1.8);
        assert_close(smaller.ranking_bound(), 1.82);
        for cap in [10.0, f32::MAX] {
            let config = SearchScoringConfig {
                anchor_match_bias_cap: cap,
                ..defaults
            };
            assert_eq!(config.policy_hash(), defaults.policy_hash());
            assert_eq!(config.ranking_bound(), defaults.ranking_bound());
        }
        for cap in [-1.0, f32::NAN, f32::INFINITY] {
            let config = SearchScoringConfig {
                anchor_match_bias_cap: cap,
                ..defaults
            };
            assert_eq!(config.policy_hash(), disabled.policy_hash());
            assert_eq!(config.ranking_bound(), disabled.ranking_bound());
        }
    }
}
