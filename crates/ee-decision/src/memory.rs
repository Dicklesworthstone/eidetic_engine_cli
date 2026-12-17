//! Portable memory types and strict eligibility admission gate.
//!
//! Any record that is not [`RecordEligibility::Eligible`] or whose validity
//! window excludes the injected clock is stripped at admission BEFORE any
//! counting, ranking, clustering, explanation, or error formatting. Ineligible
//! records therefore have ZERO observable effect on outputs or diagnostics.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ports::{CancellationToken, DecisionClock, parse_rfc3339_unix_secs};
use crate::wire::DecisionError;

/// Memory consolidation level.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MemoryLevel {
    Working,
    #[default]
    Episodic,
    Semantic,
    Procedural,
}

impl MemoryLevel {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Episodic => "episodic",
            Self::Semantic => "semantic",
            Self::Procedural => "procedural",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "working" => Some(Self::Working),
            "episodic" => Some(Self::Episodic),
            "semantic" => Some(Self::Semantic),
            "procedural" => Some(Self::Procedural),
            _ => None,
        }
    }
}

impl fmt::Display for MemoryLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Canonical memory trust class and scoring tilt (`ADR 0067 §2`).
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum TrustClass {
    HumanExplicit,
    PeerHumanAttested,
    AgentValidated,
    #[default]
    AgentAssertion,
    CassEvidence,
    LegacyImport,
}

impl TrustClass {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HumanExplicit => "human_explicit",
            Self::PeerHumanAttested => "peer_human_attested",
            Self::AgentValidated => "agent_validated",
            Self::AgentAssertion => "agent_assertion",
            Self::CassEvidence => "cass_evidence",
            Self::LegacyImport => "legacy_import",
        }
    }

    /// Trust tilt multiplier matching `ee ask` (`src/core/ask.rs::trust_tilt`).
    #[must_use]
    pub const fn ask_trust_tilt(self) -> f32 {
        match self {
            Self::HumanExplicit => 1.00,
            Self::PeerHumanAttested => 0.92,
            Self::AgentValidated => 0.85,
            Self::AgentAssertion => 0.70,
            Self::CassEvidence => 0.55,
            Self::LegacyImport => 0.40,
        }
    }

    /// Parse any trust-class string, returning `None` for unknown tokens.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "human_explicit" => Some(Self::HumanExplicit),
            "peer_human_attested" => Some(Self::PeerHumanAttested),
            "agent_validated" => Some(Self::AgentValidated),
            "agent_assertion" => Some(Self::AgentAssertion),
            "cass_evidence" => Some(Self::CassEvidence),
            "legacy_import" => Some(Self::LegacyImport),
            _ => None,
        }
    }
}

impl fmt::Display for TrustClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Trust-tilt lookup for arbitrary string trust classes, matching `ee ask`.
#[must_use]
pub fn trust_tilt_str(trust_class: &str) -> f32 {
    TrustClass::parse(trust_class).map_or(0.60, TrustClass::ask_trust_tilt)
}

/// Caller-assigned eligibility classification for a record.
///
/// The portable decision library evaluates ONLY [`RecordEligibility::Eligible`].
/// Every other variant is completely invisible to scoring, counting,
/// explanations, citations, nearest-evidence hints, and error messages.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RecordEligibility {
    #[default]
    Eligible,
    Hidden,
    Revoked,
    Tombstoned,
    Expired,
    OutOfScope,
    Quarantined,
}

impl RecordEligibility {
    #[must_use]
    pub const fn is_eligible(self) -> bool {
        matches!(self, Self::Eligible)
    }
}

/// Optional temporal validity window attached to a portable memory record.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidityWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_to: Option<String>,
}

impl ValidityWindow {
    /// Returns `true` when `now_unix_secs` falls within `[valid_from, valid_to]`.
    /// Unparseable bounds fail closed (treated as ineligible).
    #[must_use]
    pub fn is_active_at(&self, now_unix_secs: i64) -> bool {
        if let Some(from_raw) = self.valid_from.as_deref() {
            let Ok(from_secs) = parse_rfc3339_unix_secs(from_raw) else {
                return false;
            };
            if now_unix_secs < from_secs {
                return false;
            }
        }
        if let Some(to_raw) = self.valid_to.as_deref() {
            let Ok(to_secs) = parse_rfc3339_unix_secs(to_raw) else {
                return false;
            };
            if now_unix_secs > to_secs {
                return false;
            }
        }
        true
    }
}

/// Portable memory record injected by the caller into the decision engine.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecord {
    pub id: String,
    pub content: String,
    pub confidence: f32,
    pub trust_class: TrustClass,
    #[serde(default)]
    pub level: MemoryLevel,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_uri: Option<String>,
    /// Optional explicit duplicate-evidence group key (e.g., shared source
    /// session or origin artifact). Records sharing a duplicate group key are
    /// collapsed so duplicate evidence cannot inflate corroboration or rank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_group_key: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub eligibility: RecordEligibility,
    #[serde(default)]
    pub validity: ValidityWindow,
}

fn default_kind() -> String {
    "fact".to_owned()
}

impl MemoryRecord {
    #[must_use]
    pub fn eligible(
        id: impl Into<String>,
        content: impl Into<String>,
        confidence: f32,
        trust_class: TrustClass,
    ) -> Self {
        Self {
            id: id.into(),
            content: content.into(),
            confidence,
            trust_class,
            level: MemoryLevel::Semantic,
            kind: "fact".to_owned(),
            provenance_uri: None,
            evidence_group_key: None,
            tags: Vec::new(),
            eligibility: RecordEligibility::Eligible,
            validity: ValidityWindow::default(),
        }
    }

    #[must_use]
    pub fn with_provenance_uri(mut self, uri: impl Into<String>) -> Self {
        self.provenance_uri = Some(uri.into());
        self
    }

    #[must_use]
    pub fn with_level(mut self, level: MemoryLevel) -> Self {
        self.level = level;
        self
    }

    #[must_use]
    pub fn with_kind(mut self, kind: impl Into<String>) -> Self {
        self.kind = kind.into();
        self
    }

    #[must_use]
    pub fn with_evidence_group_key(mut self, key: impl Into<String>) -> Self {
        self.evidence_group_key = Some(key.into());
        self
    }

    #[must_use]
    pub fn with_eligibility(mut self, eligibility: RecordEligibility) -> Self {
        self.eligibility = eligibility;
        self
    }

    #[must_use]
    pub fn with_validity(mut self, validity: ValidityWindow) -> Self {
        self.validity = validity;
        self
    }

    /// Exact structural equality (bit-exact confidence) for duplicate-row checks.
    #[must_use]
    pub fn same_payload(&self, other: &Self) -> bool {
        self.id == other.id
            && self.content == other.content
            && self.confidence.to_bits() == other.confidence.to_bits()
            && self.trust_class == other.trust_class
            && self.level == other.level
            && self.kind == other.kind
            && self.provenance_uri == other.provenance_uri
            && self.evidence_group_key == other.evidence_group_key
            && self.tags == other.tags
            && self.validity == other.validity
    }
}

/// Explicit contradiction link between two records in the same caller scope.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContradictionEdge {
    pub id: String,
    pub src_memory_id: String,
    pub dst_memory_id: String,
    pub confidence: f32,
    pub source: String,
}

/// Strictly filtered corpus containing ONLY caller-eligible, currently active
/// records. Notice that this type deliberately does NOT retain any hidden or
/// ineligible record count, ID, or content.
#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedCorpus {
    pub records: Vec<MemoryRecord>,
    pub duplicate_rows_collapsed: usize,
}

/// Admit only [`RecordEligibility::Eligible`] records whose validity window is
/// active at `clock.now_unix_secs()`.
///
/// Guarantees:
/// - Ineligible / hidden / revoked / tombstoned / expired / out-of-scope records
///   are dropped immediately and NEVER affect counts, ordering, validation
///   errors, or error text (even if an ineligible record has malformed
///   confidence or collides with another ID).
/// - Identical duplicate copies of an eligible record ID are collapsed.
/// - Conflicting copies of the SAME eligible record ID fail closed with a
///   privacy-safe [`DecisionError::AmbiguousEligibleRecord`].
pub fn admit_eligible_records(
    raw_records: &[MemoryRecord],
    clock: &dyn DecisionClock,
    cancel: &dyn CancellationToken,
) -> Result<AdmittedCorpus, DecisionError> {
    cancel.check("admit_eligible_records.start")?;
    let now_secs = clock.now_unix_secs();

    let mut unique: BTreeMap<&str, &MemoryRecord> = BTreeMap::new();
    let mut invalid_confidence = false;
    let mut ambiguous_record = false;
    let mut duplicate_rows_collapsed = 0usize;

    for record in raw_records {
        cancel.check("admit_eligible_records.scan")?;
        if !record.eligibility.is_eligible() || !record.validity.is_active_at(now_secs) {
            continue;
        }
        if record.id.trim().is_empty() {
            return Err(DecisionError::InvalidInput {
                message: "eligible record id must not be empty".to_owned(),
            });
        }
        invalid_confidence |=
            !record.confidence.is_finite() || !(0.0..=1.0).contains(&record.confidence);
        if let Some(previous) = unique.get(record.id.as_str()) {
            if previous.same_payload(record) {
                duplicate_rows_collapsed += 1;
            } else {
                ambiguous_record = true;
            }
        } else {
            unique.insert(record.id.as_str(), record);
        }
    }

    if invalid_confidence {
        return Err(DecisionError::InvalidInput {
            message: "eligible record confidence must be finite and within 0.0..=1.0".to_owned(),
        });
    }
    if ambiguous_record {
        return Err(DecisionError::AmbiguousEligibleRecord {
            message: "conflicting payloads share the same eligible record identifier".to_owned(),
        });
    }

    let records = unique.into_values().cloned().collect();
    Ok(AdmittedCorpus {
        records,
        duplicate_rows_collapsed,
    })
}
