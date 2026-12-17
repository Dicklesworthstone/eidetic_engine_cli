//! Canonical, exit-code-independent typed evidence outcomes (`ee.evidence_outcome.v1`).
//!
//! Shared directly with `eidetic-engine` (`src/models/verification_outcomes.rs`)
//! so CLI envelopes, library calls, and portable OS memory consumers agree on
//! exact coverage, source validity, run identity, and verification invariants.

use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

/// Wire schema identifier for typed exit-code-independent evidence outcomes.
pub const EVIDENCE_OUTCOME_SCHEMA_V1: &str = "ee.evidence_outcome.v1";

/// Operational telemetry degradation codes omitted from canonical pack identity.
const NON_CANONICAL_TELEMETRY_CODES: &[&str] = &[
    "pack_assembly_elapsed_over_budget",
    "read_pool_acquire_timeout",
    "read_pool_undersized",
];

/// Workspace-state / build-gap codes excluded from per-response pack outcome
/// reason sets by default (matching `src/pack/mod.rs::category_for_code`).
const WORKSPACE_OR_BUILD_GAP_CODES: &[&str] = &[
    "graph_snapshot_unimplemented",
    "mcp_feature_disabled",
    "mcp_unavailable",
    "diagram_backend_unavailable",
    "search_index_stale",
    "index_stale",
    "index_missing",
    "index_corrupt",
    "index_locked",
    "cass_unavailable",
    "graph_snapshot_missing",
    "graph_snapshot_stale",
    "graph_snapshot_topology_unavailable",
    "graph_snapshot_unusable",
    "graph_unavailable",
    "graph_feature_disabled",
    "agent_detection_unavailable",
    "model_registry_empty",
    "model_registry_no_available_entry",
    "rerank_model_missing",
    "rerank_model_corrupt",
];

/// Whether the inspected evidence surface achieved complete coverage.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceCoverageState {
    Complete,
    Incomplete,
    #[default]
    Unknown,
}

impl EvidenceCoverageState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Incomplete => "incomplete",
            Self::Unknown => "unknown",
        }
    }
}

/// Validity of cited source anchors, provenance pointers, or proof attestations.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SourceValidityState {
    Valid,
    MissingAnchor,
    Stale,
    Invalid,
    NotApplicable,
    #[default]
    Unknown,
}

impl SourceValidityState {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::MissingAnchor => "missing_anchor",
            Self::Stale => "stale",
            Self::Invalid => "invalid",
            Self::NotApplicable => "not_applicable",
            Self::Unknown => "unknown",
        }
    }
}

/// Canonical, exit-code-independent semantic outcome across memory and proof reads/writes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TypedOutcomeStatus {
    Verified,
    Observed,
    Empty,
    MissingStore,
    NotFound,
    Abstained,
    Conflicting,
    AlreadyRecorded,
    StaleSource,
    Failed,
    InFlight,
    Unknown,
}

impl TypedOutcomeStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Observed => "observed",
            Self::Empty => "empty",
            Self::MissingStore => "missing_store",
            Self::NotFound => "not_found",
            Self::Abstained => "abstained",
            Self::Conflicting => "conflicting",
            Self::AlreadyRecorded => "already_recorded",
            Self::StaleSource => "stale_source",
            Self::Failed => "failed",
            Self::InFlight => "in_flight",
            Self::Unknown => "unknown",
        }
    }
}

/// Stable identifiers linking an outcome to its workspace, entity, proof run,
/// or idempotency key independent of process exit status.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeRunIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
}

/// Exit-code-independent typed outcome exported across library and CLI calls.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TypedEvidenceOutcome {
    pub schema: String,
    pub surface: String,
    pub status: TypedOutcomeStatus,
    pub coverage: EvidenceCoverageState,
    pub source_validity: SourceValidityState,
    pub run_identity: OutcomeRunIdentity,
    pub verified: bool,
    pub passive_read_only: bool,
    #[serde(default)]
    pub reason_codes: Vec<String>,
    #[serde(default)]
    pub incomplete_coverage_reasons: Vec<String>,
}

impl TypedEvidenceOutcome {
    #[must_use]
    pub fn new(
        surface: impl Into<String>,
        status: TypedOutcomeStatus,
        coverage: EvidenceCoverageState,
        source_validity: SourceValidityState,
        passive_read_only: bool,
    ) -> Self {
        let mut outcome = Self {
            schema: EVIDENCE_OUTCOME_SCHEMA_V1.to_owned(),
            surface: surface.into(),
            status,
            coverage,
            source_validity,
            run_identity: OutcomeRunIdentity::default(),
            verified: status == TypedOutcomeStatus::Verified
                && coverage == EvidenceCoverageState::Complete
                && source_validity == SourceValidityState::Valid,
            passive_read_only,
            reason_codes: Vec::new(),
            incomplete_coverage_reasons: Vec::new(),
        };
        outcome.canonicalize();
        outcome
    }

    #[must_use]
    pub fn with_run_identity(mut self, run_identity: OutcomeRunIdentity) -> Self {
        self.run_identity = run_identity;
        self
    }

    #[must_use]
    pub fn with_reason_codes<I, S>(mut self, codes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.reason_codes.extend(codes.into_iter().map(Into::into));
        self.canonicalize();
        self
    }

    #[must_use]
    pub fn with_incomplete_coverage_reasons<I, S>(mut self, reasons: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.incomplete_coverage_reasons
            .extend(reasons.into_iter().map(Into::into));
        self.canonicalize();
        self
    }

    /// Enforce canonical ordering and epistemic invariants:
    /// - Non-empty `incomplete_coverage_reasons` prevents `coverage == Complete`.
    /// - `verified` is true ONLY when `status == Verified`, `coverage == Complete`,
    ///   `source_validity == Valid`, and `incomplete_coverage_reasons` is empty.
    pub fn canonicalize(&mut self) {
        self.reason_codes.retain(|code| !code.trim().is_empty());
        self.reason_codes.sort();
        self.reason_codes.dedup();
        self.incomplete_coverage_reasons
            .retain(|reason| !reason.trim().is_empty());
        self.incomplete_coverage_reasons.sort();
        self.incomplete_coverage_reasons.dedup();
        if !self.incomplete_coverage_reasons.is_empty()
            && self.coverage == EvidenceCoverageState::Complete
        {
            self.coverage = EvidenceCoverageState::Incomplete;
        }
        self.verified = self.status == TypedOutcomeStatus::Verified
            && self.coverage == EvidenceCoverageState::Complete
            && self.source_validity == SourceValidityState::Valid
            && self.incomplete_coverage_reasons.is_empty();
    }

    /// Classify a canonical error code into a structured outcome independent of exit code.
    #[must_use]
    pub fn from_error_code(
        surface: impl Into<String>,
        code: &str,
        entity_id: Option<String>,
        passive_read_only: bool,
    ) -> Self {
        let (status, coverage, source_validity, incomplete_reasons) = match code {
            "workspace_store_missing" => (
                TypedOutcomeStatus::MissingStore,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                vec!["workspace_store_missing".to_owned()],
            ),
            "not_found" => (
                TypedOutcomeStatus::NotFound,
                EvidenceCoverageState::Complete,
                SourceValidityState::NotApplicable,
                Vec::new(),
            ),
            "remember_idempotency_conflict" => (
                TypedOutcomeStatus::Conflicting,
                EvidenceCoverageState::Complete,
                SourceValidityState::Invalid,
                Vec::new(),
            ),
            "unsatisfied_degraded_mode" => (
                TypedOutcomeStatus::Abstained,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                vec!["unsatisfied_degraded_mode".to_owned()],
            ),
            "migration_required" => (
                TypedOutcomeStatus::Unknown,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                vec!["migration_required".to_owned()],
            ),
            "policy_denied" => (
                TypedOutcomeStatus::Failed,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Invalid,
                vec!["policy_denied".to_owned()],
            ),
            _ => (
                TypedOutcomeStatus::Failed,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                vec![code.to_owned()],
            ),
        };
        let mut outcome = Self::new(
            surface,
            status,
            coverage,
            source_validity,
            passive_read_only,
        )
        .with_reason_codes([code])
        .with_incomplete_coverage_reasons(incomplete_reasons);
        if let Some(id) = entity_id {
            outcome.run_identity.entity_id = Some(id);
        }
        outcome
    }

    /// Decode a CLI JSON response (`ee.response.v2` or `ee.error.v2`) into the
    /// canonical [`TypedEvidenceOutcome`] for differential CLI-vs-library parity.
    #[must_use]
    pub fn from_cli_json(surface: &str, envelope: &JsonValue) -> Option<Self> {
        let schema = envelope.get("schema").and_then(JsonValue::as_str)?;
        if schema == "ee.error.v2" {
            let code = envelope
                .pointer("/error/code")
                .and_then(JsonValue::as_str)?;
            let passive_read_only = matches!(
                surface,
                "resume" | "orient" | "pack" | "ask" | "why" | "proof_admit" | "proof_status"
            );
            return Some(Self::from_error_code(
                surface,
                code,
                None,
                passive_read_only,
            ));
        }

        for pointer in ["/data/evidenceOutcome", "/data/outcome"] {
            if let Some(raw) = envelope.pointer(pointer)
                && let Ok(mut parsed) = serde_json::from_value::<Self>(raw.clone())
            {
                parsed.canonicalize();
                return Some(parsed);
            }
        }

        match surface {
            "resume" => decode_resume_cli_outcome(envelope),
            "pack" => decode_pack_cli_outcome(envelope),
            "remember" => decode_remember_cli_outcome(envelope),
            "orient" => decode_orient_cli_outcome(envelope),
            _ => None,
        }
    }
}

fn collect_degraded_codes(envelope: &JsonValue) -> Vec<String> {
    let mut codes = Vec::new();
    for pointer in ["/degraded", "/data/degraded"] {
        if let Some(items) = envelope.pointer(pointer).and_then(JsonValue::as_array) {
            for item in items {
                if let Some(code) = item.get("code").and_then(JsonValue::as_str) {
                    codes.push(code.to_owned());
                } else if let Some(code) = item.as_str() {
                    codes.push(code.to_owned());
                }
            }
        }
    }
    codes.sort();
    codes.dedup();
    codes
}

fn decode_resume_cli_outcome(envelope: &JsonValue) -> Option<TypedEvidenceOutcome> {
    let report = envelope.pointer("/data/report")?;
    let continuity = report.get("continuityState").and_then(JsonValue::as_str)?;
    let workspace_id = report
        .get("workspaceId")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let mut reasons = collect_degraded_codes(envelope);
    let mut incomplete = Vec::new();
    if let Some(missing_entries) = report
        .pointer("/evidenceLedger/missing")
        .and_then(JsonValue::as_array)
    {
        for entry in missing_entries {
            if let Some(code) = entry.get("code").and_then(JsonValue::as_str) {
                reasons.push(code.to_owned());
            }
        }
    }
    if let Some(nearby_outcome) = report
        .pointer("/nearbyStores/outcome")
        .and_then(JsonValue::as_str)
        && matches!(
            nearby_outcome,
            "truncated" | "truncated_registry_unavailable" | "unavailable"
        )
    {
        incomplete.push(format!("nearby_store_discovery_{nearby_outcome}"));
    }
    let (status, coverage, source_validity) = match continuity {
        "missing" => {
            incomplete.push("workspace_store_uninitialized".to_owned());
            (
                TypedOutcomeStatus::MissingStore,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
            )
        }
        "empty" => (
            TypedOutcomeStatus::Empty,
            EvidenceCoverageState::Complete,
            SourceValidityState::NotApplicable,
        ),
        "stale" => (
            TypedOutcomeStatus::StaleSource,
            EvidenceCoverageState::Complete,
            SourceValidityState::Stale,
        ),
        "conflicting" => (
            TypedOutcomeStatus::Conflicting,
            EvidenceCoverageState::Complete,
            SourceValidityState::Valid,
        ),
        "observed" => (
            TypedOutcomeStatus::Observed,
            EvidenceCoverageState::Complete,
            SourceValidityState::Valid,
        ),
        "inferred_only" => {
            incomplete.push("heuristic_inferred_only".to_owned());
            (
                TypedOutcomeStatus::Unknown,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
            )
        }
        _ => {
            incomplete.push("resume_continuity_unknown".to_owned());
            (
                TypedOutcomeStatus::Unknown,
                EvidenceCoverageState::Unknown,
                SourceValidityState::Unknown,
            )
        }
    };
    let mut run_identity = OutcomeRunIdentity {
        workspace_id,
        ..OutcomeRunIdentity::default()
    };
    if let Some(scope_hash) = report
        .pointer("/scopeEnforcement/scopeHash")
        .and_then(JsonValue::as_str)
    {
        run_identity.fingerprint_id = Some(scope_hash.to_owned());
    }
    Some(
        TypedEvidenceOutcome::new("resume", status, coverage, source_validity, true)
            .with_run_identity(run_identity)
            .with_reason_codes(reasons)
            .with_incomplete_coverage_reasons(incomplete),
    )
}

fn decode_pack_cli_outcome(envelope: &JsonValue) -> Option<TypedEvidenceOutcome> {
    let data = envelope.get("data")?;
    let pack = data.get("pack")?;
    let item_count = pack
        .get("items")
        .and_then(JsonValue::as_array)
        .map_or(0, Vec::len);
    let reasons: Vec<String> = collect_degraded_codes(envelope)
        .into_iter()
        .filter(|code| {
            !NON_CANONICAL_TELEMETRY_CODES.contains(&code.as_str())
                && !WORKSPACE_OR_BUILD_GAP_CODES.contains(&code.as_str())
        })
        .collect();
    let has_missing_anchor = reasons.iter().any(|c| c == "memory_drift_source_missing");
    let has_changed_anchor = reasons.iter().any(|c| c == "memory_drift_source_changed");
    let has_unverifiable_anchor = reasons
        .iter()
        .any(|c| c == "memory_drift_source_unverifiable");
    let mut incomplete = Vec::new();
    for code in &reasons {
        if matches!(
            code.as_str(),
            "semantic_unavailable"
                | "embed_fallback"
                | "search_lexical_only"
                | "search_timeout"
                | "index_unavailable"
                | "memory_drift_report_partial"
        ) {
            incomplete.push(code.clone());
        }
    }
    let source_validity = if has_missing_anchor {
        SourceValidityState::MissingAnchor
    } else if has_changed_anchor {
        SourceValidityState::Stale
    } else if has_unverifiable_anchor {
        SourceValidityState::Unknown
    } else if item_count == 0 {
        SourceValidityState::NotApplicable
    } else {
        SourceValidityState::Valid
    };
    let coverage = if incomplete.is_empty() {
        EvidenceCoverageState::Complete
    } else {
        EvidenceCoverageState::Incomplete
    };
    let status = if has_missing_anchor || has_changed_anchor {
        TypedOutcomeStatus::StaleSource
    } else if item_count == 0 {
        if coverage == EvidenceCoverageState::Complete {
            TypedOutcomeStatus::Empty
        } else {
            TypedOutcomeStatus::Unknown
        }
    } else {
        TypedOutcomeStatus::Observed
    };
    let run_id = data
        .get("ledgerPackId")
        .and_then(JsonValue::as_str)
        .or_else(|| pack.get("hash").and_then(JsonValue::as_str))
        .map(str::to_owned);
    Some(
        TypedEvidenceOutcome::new("pack", status, coverage, source_validity, true)
            .with_run_identity(OutcomeRunIdentity {
                run_id,
                ..OutcomeRunIdentity::default()
            })
            .with_reason_codes(reasons)
            .with_incomplete_coverage_reasons(incomplete),
    )
}

fn decode_remember_cli_outcome(envelope: &JsonValue) -> Option<TypedEvidenceOutcome> {
    let data = envelope.get("data")?;
    let status_str = data
        .get("status")
        .and_then(JsonValue::as_str)
        .unwrap_or("created");
    let entity_id = data
        .get("memoryId")
        .or_else(|| data.get("id"))
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let workspace_id = data
        .get("workspaceId")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let idempotency_key = data
        .get("idempotencyKey")
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let (status, reason) = match status_str {
        "already_recorded" => (TypedOutcomeStatus::AlreadyRecorded, "already_recorded"),
        "reinforced" => (TypedOutcomeStatus::Observed, "reinforced"),
        _ => (TypedOutcomeStatus::Observed, "created"),
    };
    Some(
        TypedEvidenceOutcome::new(
            "remember",
            status,
            EvidenceCoverageState::Complete,
            SourceValidityState::Valid,
            false,
        )
        .with_run_identity(OutcomeRunIdentity {
            workspace_id,
            entity_id,
            idempotency_key,
            ..OutcomeRunIdentity::default()
        })
        .with_reason_codes([reason]),
    )
}

fn decode_orient_cli_outcome(envelope: &JsonValue) -> Option<TypedEvidenceOutcome> {
    let data = envelope.get("data")?;
    let reasons: Vec<String> = collect_degraded_codes(envelope)
        .into_iter()
        .filter(|code| !NON_CANONICAL_TELEMETRY_CODES.contains(&code.as_str()))
        .collect();
    let has_items = data
        .pointer("/fastContent/recent")
        .and_then(JsonValue::as_array)
        .is_some_and(|items| !items.is_empty())
        || data
            .pointer("/fastContent/relevant")
            .and_then(JsonValue::as_array)
            .is_some_and(|items| !items.is_empty())
        || data
            .pointer("/pack/items")
            .and_then(JsonValue::as_array)
            .is_some_and(|items| !items.is_empty());
    let mut incomplete = Vec::new();
    for code in &reasons {
        if code.contains("unavailable") || code.contains("truncated") || code.contains("missing") {
            incomplete.push(code.clone());
        }
    }
    let coverage = if incomplete.is_empty() {
        EvidenceCoverageState::Complete
    } else {
        EvidenceCoverageState::Incomplete
    };
    let status = if has_items {
        TypedOutcomeStatus::Observed
    } else if coverage == EvidenceCoverageState::Complete {
        TypedOutcomeStatus::Empty
    } else {
        TypedOutcomeStatus::Unknown
    };
    let source_validity = if has_items {
        SourceValidityState::Valid
    } else {
        SourceValidityState::NotApplicable
    };
    Some(
        TypedEvidenceOutcome::new("orient", status, coverage, source_validity, true)
            .with_reason_codes(reasons)
            .with_incomplete_coverage_reasons(incomplete),
    )
}
