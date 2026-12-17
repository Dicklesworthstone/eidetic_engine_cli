//! Typed evidence outcomes and proof admission vs. ledger verification views.
//!
//! Exports structured, exit-code-independent outcomes with explicit coverage,
//! source validity, and run identity across library and CLI calls, while
//! keeping proof-broker admission (`ee.proof_broker.v1`) strictly distinct
//! from the verification ledger's independently validated proof result
//! (`ee.verification.run.v1` / `ee.verification.evidence.v1`).
//!
//! Passive reads in this module are pure data evaluators: no subprocess
//! execution, network access, model download, or store mutation occurs here.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use super::{
    ProofBrokerAdmissionDecision, ProofBrokerAdmissionVerdict, ProofBrokerFingerprint,
    ProofBrokerLedgerRecord, ProofBrokerLedgerState, ProofBrokerOwnerRef,
    VerificationEvidenceRecord, VerificationRunRecord, VerificationStatus,
    run_record_requires_remote_artifact_attestation, verification_run_remote_artifact_rejections,
};
use crate::models::DomainError;

/// Wire schema identifier for typed exit-code-independent evidence outcomes.
pub const EVIDENCE_OUTCOME_SCHEMA_V1: &str = "ee.evidence_outcome.v1";

/// Wire schema identifier for the combined proof admission + ledger verification view.
pub const PROOF_OUTCOME_VIEW_SCHEMA_V1: &str = "ee.proof.outcome_view.v1";

/// Whether the inspected evidence surface achieved complete coverage.
#[derive(
    Clone, Copy, Debug, Default, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize,
)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceCoverageState {
    /// Every required source in the requested scope was inspected without
    /// truncation, fallback omission, or missing stores/ledgers.
    Complete,
    /// One or more required sources were missing, degraded, truncated, or
    /// uninspected; absence of hits does NOT prove absence of evidence.
    Incomplete,
    /// Coverage could not be established from available metadata.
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
    /// Source anchors/provenance verified cleanly against the active cut.
    Valid,
    /// One or more cited source anchors or files are missing (`memory_drift_source_missing`).
    MissingAnchor,
    /// Source anchors, branch, generation, or source hashes drifted since capture.
    Stale,
    /// Source failed integrity, attestation, or policy validation.
    Invalid,
    /// No source anchors apply (e.g., an initialized empty store with zero matches).
    NotApplicable,
    /// Source validity could not be verified.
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
    /// Independently verified proof or evidence passed all validation checks
    /// with complete coverage and valid sources.
    Verified,
    /// Directly observed evidence present in scope (distinct from an
    /// independently validated verification proof).
    Observed,
    /// Initialized store/scope inspected with complete coverage and zero hits.
    Empty,
    /// Addressed workspace store does not exist (`workspace_store_missing`).
    MissingStore,
    /// Initialized store inspected cleanly, requested entity absent.
    NotFound,
    /// Complete coverage, below confidence floor (honest abstention).
    Abstained,
    /// Opposing evidence clusters, contradiction, or idempotency payload conflict.
    Conflicting,
    /// Idempotent replay matched existing key and payload without reinforcement.
    AlreadyRecorded,
    /// Evidence retrieved, but cited source anchor is missing or drifted;
    /// current verification is withheld.
    StaleSource,
    /// Verification run failed, policy rejected, or integrity check failed.
    Failed,
    /// Referenced proof run is still in flight without a terminal result.
    InFlight,
    /// Coverage is incomplete, run record is missing, or provenance cannot be
    /// verified; preserves explicit uncertainty instead of fabricating success.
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
    ///   and `source_validity == Valid`.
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

    /// Classify a [`DomainError`] into a structured outcome independent of exit code.
    #[must_use]
    pub fn from_domain_error(
        surface: impl Into<String>,
        error: &DomainError,
        passive_read_only: bool,
    ) -> Self {
        let surface = surface.into();
        let code = error.code().to_owned();
        let (status, coverage, source_validity, incomplete_reasons) = match error {
            DomainError::WorkspaceStoreMissing { .. } => (
                TypedOutcomeStatus::MissingStore,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                vec!["workspace_store_missing".to_owned()],
            ),
            DomainError::NotFound { .. } => (
                TypedOutcomeStatus::NotFound,
                EvidenceCoverageState::Complete,
                SourceValidityState::NotApplicable,
                Vec::new(),
            ),
            DomainError::UsageCodeWithDetails { code: err_code, .. }
                if *err_code == "remember_idempotency_conflict" =>
            {
                (
                    TypedOutcomeStatus::Conflicting,
                    EvidenceCoverageState::Complete,
                    SourceValidityState::Invalid,
                    Vec::new(),
                )
            }
            DomainError::UnsatisfiedDegradedMode { .. } => (
                TypedOutcomeStatus::Abstained,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                vec!["unsatisfied_degraded_mode".to_owned()],
            ),
            DomainError::PolicyDenied { .. } => (
                TypedOutcomeStatus::Failed,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Invalid,
                vec!["policy_denied".to_owned()],
            ),
            DomainError::MigrationRequired { .. } => (
                TypedOutcomeStatus::Unknown,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                vec!["migration_required".to_owned()],
            ),
            _ => (
                TypedOutcomeStatus::Failed,
                EvidenceCoverageState::Incomplete,
                SourceValidityState::Unknown,
                vec![code.clone()],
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
        if let DomainError::NotFound { id, .. } = error {
            outcome.run_identity.entity_id = Some(id.clone());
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
            return Some(
                Self::new(
                    surface,
                    status,
                    coverage,
                    source_validity,
                    passive_read_only,
                )
                .with_reason_codes([code])
                .with_incomplete_coverage_reasons(incomplete_reasons),
            );
        }

        // Direct embedded outcome object emitted by `ask`, `why`, `proof admit`, `proof status`.
        for pointer in ["/data/evidenceOutcome", "/data/outcome"] {
            if let Some(raw) = envelope.pointer(pointer)
                && let Ok(mut parsed) = serde_json::from_value::<Self>(raw.clone())
            {
                parsed.canonicalize();
                return Some(parsed);
            }
        }

        // Surface-specific projection for envelopes whose wire schema keeps
        // existing fields unchanged (`resume`, `pack`, `remember`, `orient`).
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
        .map(Vec::len)
        .unwrap_or(0);
    let reasons: Vec<String> = collect_degraded_codes(envelope)
        .into_iter()
        .filter(|code| {
            !crate::pack::is_non_canonical_telemetry_degradation_code(code)
                && crate::pack::category_for_code(code).included_by_default()
        })
        .collect();
    let has_missing_anchor = reasons
        .iter()
        .any(|code| code == "memory_drift_source_missing");
    let has_changed_anchor = reasons
        .iter()
        .any(|code| code == "memory_drift_source_changed");
    let has_unverifiable_anchor = reasons
        .iter()
        .any(|code| code == "memory_drift_source_unverifiable");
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
        .filter(|code| !crate::pack::is_non_canonical_telemetry_degradation_code(code))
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

// ============================================================================
// Proof Broker Admission vs. Independent Verification Ledger Validation
// ============================================================================

/// Status of an in-flight proof broker owner lease.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofOwnerStatusKind {
    Historical,
    NoActiveOwner,
    Active,
    Expired,
    MissingOwner,
    MissingExpiry,
    InvalidExpiry,
}

impl ProofOwnerStatusKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Historical => "historical",
            Self::NoActiveOwner => "no_active_owner",
            Self::Active => "active",
            Self::Expired => "expired",
            Self::MissingOwner => "missing_owner",
            Self::MissingExpiry => "missing_expiry",
            Self::InvalidExpiry => "invalid_expiry",
        }
    }
}

/// Redaction-safe owner summary for a matched proof-broker row.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofOwnerStatus {
    pub status: ProofOwnerStatusKind,
    pub active: bool,
    pub should_wait: bool,
    pub source: String,
    pub agent_mail_status: String,
    pub agent_mail_required: bool,
    pub owner: Option<ProofBrokerOwnerRef>,
    pub expires_at: Option<String>,
    pub reason_codes: Vec<String>,
    pub recovery_actions: Vec<String>,
}

/// Deterministic freshness evaluation of a matched proof-broker row.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofRecordFreshness {
    pub created_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub expires_at: Option<String>,
    pub expired: bool,
    pub source_state_valid_until: Option<String>,
    pub invalidation_reasons: Vec<String>,
}

/// Non-blocking coordination degradation emitted alongside proof admission.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofCoordinationDegradation {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub repair: String,
}

/// Caller-supplied coordination posture (never blocks local read-only admission).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofCoordinationPosture {
    pub agent_mail_status: String,
    pub agent_mail_required: bool,
    pub admission_depends_on_agent_mail: bool,
    pub degraded: Vec<ProofCoordinationDegradation>,
}

/// Actual verified result of a proof run in the verification ledger,
/// kept strictly distinct from [`ProofBrokerAdmissionVerdict`].
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofLedgerResultStatus {
    /// Referenced run exists in the verification ledger and passed all
    /// independent checks (exit 0, finished, provenance, remote substrate,
    /// matching source/command hashes, and valid remote artifact attestation).
    VerifiedPassed,
    /// Referenced run exists in the verification ledger and failed.
    VerifiedFailed,
    /// Referenced proof run is in flight without a terminal verified result.
    InFlight,
    /// Referenced run exists (even with exit 0) but failed independent
    /// validation (e.g., local Cargo bypass, missing provenance, stale hash,
    /// or invalid remote artifact attestation).
    RejectedUnusable,
    /// Proof broker row claims a reusable or referenced run, but either no
    /// verification ledger was supplied or the run ID is absent from it.
    MissingRunRecord,
    /// Broker admitted dispatch or blocked/unknown without an executed run.
    NotExecuted,
}

impl ProofLedgerResultStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::VerifiedPassed => "verified_passed",
            Self::VerifiedFailed => "verified_failed",
            Self::InFlight => "in_flight",
            Self::RejectedUnusable => "rejected_unusable",
            Self::MissingRunRecord => "missing_run_record",
            Self::NotExecuted => "not_executed",
        }
    }
}

/// Independent validation result against the verification ledger.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofLedgerValidation {
    pub status: ProofLedgerResultStatus,
    /// True ONLY when `status == ProofLedgerResultStatus::VerifiedPassed`.
    pub validated: bool,
    pub ledger_supplied: bool,
    pub referenced_run_id: Option<String>,
    pub matched_run_id: Option<String>,
    pub verification_status: Option<VerificationStatus>,
    pub exit_code: Option<i32>,
    pub execution_substrate: Option<String>,
    pub source_hash: Option<String>,
    pub command_hash: Option<String>,
    pub finished_at: Option<String>,
    pub validation_failures: Vec<String>,
}

/// Pure library input for proof admission + independent ledger verification.
#[derive(Clone, Debug)]
pub struct ProofAdmissionEvalRequest<'a> {
    pub fingerprint: ProofBrokerFingerprint,
    pub command_text: Option<&'a str>,
    pub broker_records: &'a [ProofBrokerLedgerRecord],
    pub broker_ledger_supplied: bool,
    pub verification_runs: Option<&'a [VerificationRunRecord]>,
    pub verification_evidence: Option<&'a [VerificationEvidenceRecord]>,
    pub now: DateTime<Utc>,
    pub agent_mail_status: &'a str,
}

/// Pure library input for proof status + independent ledger verification.
#[derive(Clone, Debug)]
pub struct ProofStatusEvalRequest<'a> {
    pub fingerprint_id: &'a str,
    pub broker_records: &'a [ProofBrokerLedgerRecord],
    pub broker_ledger_supplied: bool,
    pub verification_runs: Option<&'a [VerificationRunRecord]>,
    pub verification_evidence: Option<&'a [VerificationEvidenceRecord]>,
    pub now: DateTime<Utc>,
    pub agent_mail_status: &'a str,
}

/// Combined read-only view preserving strict separation between broker
/// admission (`admission`) and independently validated proof outcome
/// (`ledger_verification`, `proof_succeeded`, `outcome`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofOutcomeView {
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<ProofBrokerFingerprint>,
    pub fingerprint_id: String,
    pub admission: ProofBrokerAdmissionDecision,
    pub broker_ledger_state: Option<ProofBrokerLedgerState>,
    pub matched_row_id: Option<String>,
    pub match_count: usize,
    pub ledger_verification: ProofLedgerValidation,
    pub owner_status: Option<ProofOwnerStatus>,
    pub freshness: Option<ProofRecordFreshness>,
    pub coordination: ProofCoordinationPosture,
    pub next_command: String,
    pub outcome: TypedEvidenceOutcome,
    /// True ONLY when `ledger_verification.validated` is true. A broker
    /// verdict of `dispatch_allowed`, `wait_for_inflight`, or unvalidated
    /// `reuse_existing` ALWAYS leaves `proof_succeeded == false`.
    pub proof_succeeded: bool,
    /// Always `false`: passive proof admission/status reads never execute proofs.
    pub proof_execution_triggered: bool,
    pub read_only: bool,
}

/// Evaluate proof admission and independently validate any referenced run record
/// against the supplied verification ledger without executing any command.
#[must_use]
pub fn evaluate_proof_admission(request: &ProofAdmissionEvalRequest<'_>) -> ProofOutcomeView {
    let matched_record = request
        .broker_records
        .iter()
        .find(|record| record.fingerprint.fingerprint_id == request.fingerprint.fingerprint_id);
    let admission = proof_admission_for_fingerprint(
        &request.fingerprint,
        request.broker_records,
        matched_record,
        request.broker_ledger_supplied,
        request.now,
    );
    let referenced_run_id = matched_record
        .and_then(|record| {
            record
                .run_id
                .as_deref()
                .or(record.admission.reuse_run_id.as_deref())
        })
        .or_else(|| {
            if admission.verdict == ProofBrokerAdmissionVerdict::ReuseExisting {
                admission.reuse_run_id.as_deref()
            } else {
                None
            }
        });
    let ledger_verification = validate_proof_run_record(
        referenced_run_id,
        Some(&request.fingerprint),
        matched_record.map(|record| record.state),
        admission.verdict,
        request.verification_runs,
        request.verification_evidence,
    );
    let owner_status = matched_record
        .map(|record| build_proof_owner_status(record, request.now, request.agent_mail_status));
    let freshness = matched_record.map(|record| build_proof_record_freshness(record, request.now));
    let coordination = build_proof_coordination_posture(request.agent_mail_status);
    let next_command = proof_next_command_with_validation(
        admission.verdict,
        &ledger_verification,
        request.command_text,
        matched_record,
    );
    let outcome = build_proof_typed_outcome(
        "proof_admit",
        Some(&request.fingerprint),
        &request.fingerprint.fingerprint_id,
        &admission,
        &ledger_verification,
        request.broker_ledger_supplied,
    );
    let proof_succeeded = ledger_verification.validated;
    ProofOutcomeView {
        schema: PROOF_OUTCOME_VIEW_SCHEMA_V1.to_owned(),
        fingerprint: Some(request.fingerprint.clone()),
        fingerprint_id: request.fingerprint.fingerprint_id.clone(),
        admission,
        broker_ledger_state: matched_record.map(|record| record.state),
        matched_row_id: matched_record.map(|record| record.row_id.clone()),
        match_count: usize::from(matched_record.is_some()),
        ledger_verification,
        owner_status,
        freshness,
        coordination,
        next_command,
        outcome,
        proof_succeeded,
        proof_execution_triggered: false,
        read_only: true,
    }
}

/// Evaluate proof status for a fingerprint ID and independently validate any
/// referenced run record against the supplied verification ledger without
/// executing any command.
#[must_use]
pub fn evaluate_proof_status(request: &ProofStatusEvalRequest<'_>) -> ProofOutcomeView {
    let matches: Vec<&ProofBrokerLedgerRecord> = request
        .broker_records
        .iter()
        .filter(|record| record.fingerprint.fingerprint_id == request.fingerprint_id)
        .collect();
    let first_record = matches.first().copied();
    let admission = if let Some(record) = first_record {
        proof_adjusted_admission_for_record(record, request.now)
    } else if !request.broker_ledger_supplied {
        proof_admission_decision(
            ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence,
            vec!["ledger_missing"],
            "provide_proof_broker_ledger",
            None,
            None,
        )
    } else {
        proof_admission_decision(
            ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence,
            vec!["fingerprint_not_found"],
            "collect_or_dispatch_fresh_proof",
            None,
            None,
        )
    };
    let expected_fingerprint = first_record.map(|record| &record.fingerprint);
    let referenced_run_id = first_record.and_then(|record| {
        record
            .run_id
            .as_deref()
            .or(record.admission.reuse_run_id.as_deref())
    });
    let ledger_verification = validate_proof_run_record(
        referenced_run_id,
        expected_fingerprint,
        first_record.map(|record| record.state),
        admission.verdict,
        request.verification_runs,
        request.verification_evidence,
    );
    let owner_status = first_record
        .map(|record| build_proof_owner_status(record, request.now, request.agent_mail_status));
    let freshness = first_record.map(|record| build_proof_record_freshness(record, request.now));
    let coordination = build_proof_coordination_posture(request.agent_mail_status);
    let next_command = proof_next_command_with_validation(
        admission.verdict,
        &ledger_verification,
        None,
        first_record,
    );
    let outcome = build_proof_typed_outcome(
        "proof_status",
        expected_fingerprint,
        request.fingerprint_id,
        &admission,
        &ledger_verification,
        request.broker_ledger_supplied,
    );
    let proof_succeeded = ledger_verification.validated;
    ProofOutcomeView {
        schema: PROOF_OUTCOME_VIEW_SCHEMA_V1.to_owned(),
        fingerprint: expected_fingerprint.cloned(),
        fingerprint_id: request.fingerprint_id.to_owned(),
        admission,
        broker_ledger_state: first_record.map(|record| record.state),
        matched_row_id: first_record.map(|record| record.row_id.clone()),
        match_count: matches.len(),
        ledger_verification,
        owner_status,
        freshness,
        coordination,
        next_command,
        outcome,
        proof_succeeded,
        proof_execution_triggered: false,
        read_only: true,
    }
}

/// Independently validate a proof run record against the verification ledger.
///
/// A broker admission verdict (`dispatch_allowed`, `wait_for_inflight`, or even
/// `reuse_existing`) never establishes proof success on its own.
#[must_use]
pub fn validate_proof_run_record(
    referenced_run_id: Option<&str>,
    expected_fingerprint: Option<&ProofBrokerFingerprint>,
    broker_state: Option<ProofBrokerLedgerState>,
    admission_verdict: ProofBrokerAdmissionVerdict,
    verification_runs: Option<&[VerificationRunRecord]>,
    verification_evidence: Option<&[VerificationEvidenceRecord]>,
) -> ProofLedgerValidation {
    let ledger_supplied = verification_runs.is_some() || verification_evidence.is_some();
    let referenced_run_id = referenced_run_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    match admission_verdict {
        ProofBrokerAdmissionVerdict::DispatchAllowed => {
            return ProofLedgerValidation {
                status: ProofLedgerResultStatus::NotExecuted,
                validated: false,
                ledger_supplied,
                referenced_run_id,
                matched_run_id: None,
                verification_status: None,
                exit_code: None,
                execution_substrate: None,
                source_hash: None,
                command_hash: None,
                finished_at: None,
                validation_failures: vec!["proof_not_yet_executed".to_owned()],
            };
        }
        ProofBrokerAdmissionVerdict::WaitForInflight => {
            // If the caller also supplied a verification ledger and the run
            // already terminated in failure, surface that failure instead of
            // masking it behind wait_for_inflight.
            if let Some(ref_id) = referenced_run_id.as_deref()
                && let Some(run) = verification_runs
                    .and_then(|runs| runs.iter().find(|record| record.run_id == ref_id))
                && run.exit_code.is_some_and(|code| code != 0)
            {
                return ProofLedgerValidation {
                    status: ProofLedgerResultStatus::VerifiedFailed,
                    validated: false,
                    ledger_supplied,
                    referenced_run_id: Some(ref_id.to_owned()),
                    matched_run_id: Some(run.run_id.clone()),
                    verification_status: Some(VerificationStatus::Failed),
                    exit_code: run.exit_code,
                    execution_substrate: Some(run.execution_substrate.clone()),
                    source_hash: run.source_hash.clone(),
                    command_hash: Some(run.command_hash.clone()),
                    finished_at: run.finished_at.clone(),
                    validation_failures: vec![
                        "broker_inflight_ledger_failed".to_owned(),
                        "verification_run_nonzero_exit".to_owned(),
                    ],
                };
            }
            return ProofLedgerValidation {
                status: ProofLedgerResultStatus::InFlight,
                validated: false,
                ledger_supplied,
                referenced_run_id,
                matched_run_id: None,
                verification_status: None,
                exit_code: None,
                execution_substrate: None,
                source_hash: None,
                command_hash: None,
                finished_at: None,
                validation_failures: vec!["proof_run_in_flight".to_owned()],
            };
        }
        ProofBrokerAdmissionVerdict::EnvironmentBlocked
        | ProofBrokerAdmissionVerdict::SourceStateMismatch
        | ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence => {
            return ProofLedgerValidation {
                status: ProofLedgerResultStatus::NotExecuted,
                validated: false,
                ledger_supplied,
                referenced_run_id,
                matched_run_id: None,
                verification_status: None,
                exit_code: None,
                execution_substrate: None,
                source_hash: None,
                command_hash: None,
                finished_at: None,
                validation_failures: vec![format!("broker_{}", admission_verdict.as_str())],
            };
        }
        ProofBrokerAdmissionVerdict::ProofUnusable => {
            let mut failures = vec!["broker_proof_unusable".to_owned()];
            if let Some(ref_id) = referenced_run_id.as_deref()
                && let Some(run) = verification_runs
                    .and_then(|runs| runs.iter().find(|record| record.run_id == ref_id))
            {
                if run.exit_code.is_some_and(|code| code != 0) {
                    failures.push("verification_run_nonzero_exit".to_owned());
                }
                if run.execution_substrate == "local_cargo" {
                    failures.push("local_cargo_disallowed".to_owned());
                }
                failures.sort();
                failures.dedup();
                return ProofLedgerValidation {
                    status: if run.exit_code.is_some_and(|code| code != 0) {
                        ProofLedgerResultStatus::VerifiedFailed
                    } else {
                        ProofLedgerResultStatus::RejectedUnusable
                    },
                    validated: false,
                    ledger_supplied,
                    referenced_run_id: Some(ref_id.to_owned()),
                    matched_run_id: Some(run.run_id.clone()),
                    verification_status: Some(if run.execution_substrate == "local_cargo" {
                        VerificationStatus::FallbackDetected
                    } else if run.exit_code.is_some_and(|code| code != 0) {
                        VerificationStatus::Failed
                    } else {
                        VerificationStatus::Blocked
                    }),
                    exit_code: run.exit_code,
                    execution_substrate: Some(run.execution_substrate.clone()),
                    source_hash: run.source_hash.clone(),
                    command_hash: Some(run.command_hash.clone()),
                    finished_at: run.finished_at.clone(),
                    validation_failures: failures,
                };
            }
            return ProofLedgerValidation {
                status: ProofLedgerResultStatus::RejectedUnusable,
                validated: false,
                ledger_supplied,
                referenced_run_id,
                matched_run_id: None,
                verification_status: Some(VerificationStatus::Blocked),
                exit_code: None,
                execution_substrate: None,
                source_hash: None,
                command_hash: None,
                finished_at: None,
                validation_failures: failures,
            };
        }
        ProofBrokerAdmissionVerdict::ReuseExisting => {}
    }

    // `ReuseExisting`: require independent verification against the ledger!
    let Some(ref_id) = referenced_run_id.as_deref() else {
        return ProofLedgerValidation {
            status: ProofLedgerResultStatus::MissingRunRecord,
            validated: false,
            ledger_supplied,
            referenced_run_id: None,
            matched_run_id: None,
            verification_status: None,
            exit_code: None,
            execution_substrate: None,
            source_hash: None,
            command_hash: None,
            finished_at: None,
            validation_failures: vec!["proof_run_id_missing".to_owned()],
        };
    };

    if !ledger_supplied {
        return ProofLedgerValidation {
            status: ProofLedgerResultStatus::MissingRunRecord,
            validated: false,
            ledger_supplied: false,
            referenced_run_id: Some(ref_id.to_owned()),
            matched_run_id: None,
            verification_status: None,
            exit_code: None,
            execution_substrate: None,
            source_hash: None,
            command_hash: None,
            finished_at: None,
            validation_failures: vec!["verification_ledger_not_supplied".to_owned()],
        };
    }

    if let Some(run) =
        verification_runs.and_then(|runs| runs.iter().find(|record| record.run_id == ref_id))
    {
        return validate_matched_run_record(ref_id, run, expected_fingerprint, broker_state);
    }

    if let Some(evidence) = verification_evidence.and_then(|records| {
        records.iter().find(|record| {
            record.verification_id == ref_id
                || record.producer.run.run_id.as_deref() == Some(ref_id)
        })
    }) {
        return validate_matched_evidence_record(
            ref_id,
            evidence,
            expected_fingerprint,
            broker_state,
        );
    }

    ProofLedgerValidation {
        status: ProofLedgerResultStatus::MissingRunRecord,
        validated: false,
        ledger_supplied: true,
        referenced_run_id: Some(ref_id.to_owned()),
        matched_run_id: None,
        verification_status: None,
        exit_code: None,
        execution_substrate: None,
        source_hash: None,
        command_hash: None,
        finished_at: None,
        validation_failures: vec!["proof_run_record_missing".to_owned()],
    }
}

fn validate_matched_run_record(
    referenced_run_id: &str,
    run: &VerificationRunRecord,
    expected_fingerprint: Option<&ProofBrokerFingerprint>,
    broker_state: Option<ProofBrokerLedgerState>,
) -> ProofLedgerValidation {
    let mut failures = BTreeSet::new();
    if broker_state == Some(ProofBrokerLedgerState::Rejected) {
        failures.insert("broker_row_rejected".to_owned());
    }
    if run.execution_substrate == "local_cargo" {
        failures.insert("local_cargo_disallowed".to_owned());
    }
    if let Some(fp) = expected_fingerprint {
        if !fp.source_tree_fingerprint.starts_with("class:unknown")
            && run.source_hash.as_deref() != Some(fp.source_tree_fingerprint.as_str())
        {
            failures.insert("source_hash_mismatch".to_owned());
        }
        if !fp.command_hash.starts_with("class:unknown") && run.command_hash != fp.command_hash {
            failures.insert("command_hash_mismatch".to_owned());
        }
        if substrate_requires_remote(&fp.execution_substrate)
            && !substrate_requires_remote(&run.execution_substrate)
        {
            failures.insert("execution_substrate_not_remote".to_owned());
        }
    }
    if run.finished_at.is_none() {
        failures.insert("verification_run_unfinished".to_owned());
    }
    if run.provenance.is_empty() {
        failures.insert("verification_run_provenance_missing".to_owned());
    }
    if run_record_requires_remote_artifact_attestation(run) {
        for rejection in verification_run_remote_artifact_rejections(run) {
            failures.insert(rejection);
        }
    }

    let (status, verification_status) = match run.exit_code {
        None => {
            failures.insert("verification_run_exit_code_missing".to_owned());
            (ProofLedgerResultStatus::InFlight, None)
        }
        Some(code) if code != 0 => {
            failures.insert("verification_run_nonzero_exit".to_owned());
            (
                ProofLedgerResultStatus::VerifiedFailed,
                Some(VerificationStatus::Failed),
            )
        }
        Some(0) => {
            if failures.is_empty() {
                (
                    ProofLedgerResultStatus::VerifiedPassed,
                    Some(VerificationStatus::Passed),
                )
            } else {
                let vstatus = if run.execution_substrate == "local_cargo" {
                    VerificationStatus::FallbackDetected
                } else {
                    VerificationStatus::Blocked
                };
                (ProofLedgerResultStatus::RejectedUnusable, Some(vstatus))
            }
        }
        Some(_) => unreachable!(),
    };

    let validated = status == ProofLedgerResultStatus::VerifiedPassed && failures.is_empty();
    ProofLedgerValidation {
        status,
        validated,
        ledger_supplied: true,
        referenced_run_id: Some(referenced_run_id.to_owned()),
        matched_run_id: Some(run.run_id.clone()),
        verification_status,
        exit_code: run.exit_code,
        execution_substrate: Some(run.execution_substrate.clone()),
        source_hash: run.source_hash.clone(),
        command_hash: Some(run.command_hash.clone()),
        finished_at: run.finished_at.clone(),
        validation_failures: failures.into_iter().collect(),
    }
}

fn validate_matched_evidence_record(
    referenced_run_id: &str,
    evidence: &VerificationEvidenceRecord,
    expected_fingerprint: Option<&ProofBrokerFingerprint>,
    broker_state: Option<ProofBrokerLedgerState>,
) -> ProofLedgerValidation {
    let mut failures = BTreeSet::new();
    if broker_state == Some(ProofBrokerLedgerState::Rejected) {
        failures.insert("broker_row_rejected".to_owned());
    }
    if evidence.offload.fallback_detected || evidence.status == VerificationStatus::FallbackDetected
    {
        failures.insert("fallback_detected".to_owned());
    }
    if evidence.offload.required_remote && evidence.offload.worker.is_none() {
        failures.insert("remote_worker_unattested".to_owned());
    }
    if evidence.finished_at.is_none() {
        failures.insert("verification_run_unfinished".to_owned());
    }
    if let Some(fp) = expected_fingerprint
        && !fp.command_hash.starts_with("class:unknown")
        && evidence.command_hash != fp.command_hash
    {
        failures.insert("command_hash_mismatch".to_owned());
    }

    let status = match evidence.status {
        VerificationStatus::Passed => {
            if evidence.exit_code != Some(0) {
                failures.insert("verification_run_nonzero_exit".to_owned());
            }
            if failures.is_empty() {
                ProofLedgerResultStatus::VerifiedPassed
            } else {
                ProofLedgerResultStatus::RejectedUnusable
            }
        }
        VerificationStatus::Failed
        | VerificationStatus::Blocked
        | VerificationStatus::Interrupted
        | VerificationStatus::FallbackDetected => {
            failures.insert(format!("verification_status_{}", evidence.status.as_str()));
            ProofLedgerResultStatus::VerifiedFailed
        }
        VerificationStatus::Unknown => {
            failures.insert("verification_status_unknown".to_owned());
            ProofLedgerResultStatus::RejectedUnusable
        }
    };
    let validated = status == ProofLedgerResultStatus::VerifiedPassed && failures.is_empty();
    ProofLedgerValidation {
        status,
        validated,
        ledger_supplied: true,
        referenced_run_id: Some(referenced_run_id.to_owned()),
        matched_run_id: Some(evidence.verification_id.clone()),
        verification_status: Some(evidence.status),
        exit_code: evidence.exit_code,
        execution_substrate: evidence.offload.offload_tool.clone(),
        source_hash: evidence.environment.workspace_fingerprint.clone(),
        command_hash: Some(evidence.command_hash.clone()),
        finished_at: evidence.finished_at.clone(),
        validation_failures: failures.into_iter().collect(),
    }
}

fn substrate_requires_remote(substrate: &str) -> bool {
    matches!(
        substrate,
        "rch"
            | "remote_rch"
            | "rch_remote"
            | "remote_artifact"
            | "github_actions_artifact"
            | "remote_build_artifact"
    )
}

fn build_proof_typed_outcome(
    surface: &str,
    fingerprint: Option<&ProofBrokerFingerprint>,
    fingerprint_id: &str,
    admission: &ProofBrokerAdmissionDecision,
    ledger_verification: &ProofLedgerValidation,
    broker_ledger_supplied: bool,
) -> TypedEvidenceOutcome {
    let mut reasons = admission.reason_codes.clone();
    reasons.push(format!("admission:{}", admission.verdict.as_str()));
    reasons.push(format!("ledger:{}", ledger_verification.status.as_str()));
    reasons.extend(ledger_verification.validation_failures.iter().cloned());

    let mut incomplete = Vec::new();
    if !broker_ledger_supplied {
        incomplete.push("proof_broker_ledger_missing".to_owned());
    }
    if admission.verdict == ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence {
        incomplete.push("proof_admission_insufficient_evidence".to_owned());
    }
    if matches!(
        ledger_verification.status,
        ProofLedgerResultStatus::MissingRunRecord
            | ProofLedgerResultStatus::NotExecuted
            | ProofLedgerResultStatus::InFlight
    ) {
        incomplete.push(ledger_verification.status.as_str().to_owned());
    }

    let source_validity = if admission.verdict == ProofBrokerAdmissionVerdict::SourceStateMismatch
        || ledger_verification
            .validation_failures
            .iter()
            .any(|code| code == "source_hash_mismatch")
    {
        SourceValidityState::Stale
    } else if ledger_verification.status == ProofLedgerResultStatus::VerifiedPassed {
        SourceValidityState::Valid
    } else if matches!(
        ledger_verification.status,
        ProofLedgerResultStatus::VerifiedFailed | ProofLedgerResultStatus::RejectedUnusable
    ) {
        SourceValidityState::Invalid
    } else {
        SourceValidityState::Unknown
    };

    let (status, coverage) = match ledger_verification.status {
        ProofLedgerResultStatus::VerifiedPassed => (
            TypedOutcomeStatus::Verified,
            EvidenceCoverageState::Complete,
        ),
        ProofLedgerResultStatus::VerifiedFailed => (
            TypedOutcomeStatus::Failed,
            if incomplete.is_empty() {
                EvidenceCoverageState::Complete
            } else {
                EvidenceCoverageState::Incomplete
            },
        ),
        ProofLedgerResultStatus::RejectedUnusable => (
            if source_validity == SourceValidityState::Stale {
                TypedOutcomeStatus::StaleSource
            } else {
                TypedOutcomeStatus::Failed
            },
            if incomplete.is_empty() {
                EvidenceCoverageState::Complete
            } else {
                EvidenceCoverageState::Incomplete
            },
        ),
        ProofLedgerResultStatus::InFlight => (
            TypedOutcomeStatus::InFlight,
            EvidenceCoverageState::Incomplete,
        ),
        ProofLedgerResultStatus::MissingRunRecord | ProofLedgerResultStatus::NotExecuted => (
            if admission.verdict == ProofBrokerAdmissionVerdict::SourceStateMismatch {
                TypedOutcomeStatus::StaleSource
            } else {
                TypedOutcomeStatus::Unknown
            },
            EvidenceCoverageState::Incomplete,
        ),
    };

    let run_identity = OutcomeRunIdentity {
        run_id: ledger_verification
            .matched_run_id
            .clone()
            .or_else(|| ledger_verification.referenced_run_id.clone()),
        fingerprint_id: Some(fingerprint_id.to_owned()),
        workspace_id: None,
        entity_id: fingerprint.and_then(|fp| fp.bead_id.clone()),
        source_hash: ledger_verification.source_hash.clone().or_else(|| {
            fingerprint
                .filter(|fp| !fp.source_tree_fingerprint.starts_with("class:unknown"))
                .map(|fp| fp.source_tree_fingerprint.clone())
        }),
        command_hash: ledger_verification.command_hash.clone().or_else(|| {
            fingerprint
                .filter(|fp| !fp.command_hash.starts_with("class:unknown"))
                .map(|fp| fp.command_hash.clone())
        }),
        idempotency_key: None,
    };

    TypedEvidenceOutcome::new(surface, status, coverage, source_validity, true)
        .with_run_identity(run_identity)
        .with_reason_codes(reasons)
        .with_incomplete_coverage_reasons(incomplete)
}

fn proof_admission_for_fingerprint(
    fingerprint: &ProofBrokerFingerprint,
    records: &[ProofBrokerLedgerRecord],
    matched_record: Option<&ProofBrokerLedgerRecord>,
    ledger_was_supplied: bool,
    now: DateTime<Utc>,
) -> ProofBrokerAdmissionDecision {
    if let Some(record) = matched_record {
        return proof_adjusted_admission_for_record(record, now);
    }
    if !ledger_was_supplied {
        return proof_admission_decision(
            ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence,
            vec!["ledger_missing"],
            "provide_proof_broker_ledger",
            None,
            None,
        );
    }
    if records.iter().any(|record| {
        record.fingerprint.command_hash == fingerprint.command_hash
            && record.fingerprint.command_class == fingerprint.command_class
            && record.fingerprint.execution_substrate == fingerprint.execution_substrate
    }) {
        return proof_admission_decision(
            ProofBrokerAdmissionVerdict::DispatchAllowed,
            vec!["command_match", "fingerprint_mismatch", "prior_proof_stale"],
            "dispatch_fresh_proof_for_current_source",
            records
                .iter()
                .find_map(|record| record.admission.reuse_run_id.as_deref()),
            None,
        );
    }
    if proof_fingerprint_is_unknown(fingerprint) {
        return proof_admission_decision(
            ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence,
            proof_unknown_reason_codes(fingerprint),
            "collect_source_and_environment_evidence",
            None,
            None,
        );
    }
    if fingerprint.rch_runtime_class.contains("mismatch")
        || fingerprint.worker_requirement.contains("no_worker")
        || fingerprint.build_admission_posture.contains("blocked")
    {
        return proof_admission_decision(
            ProofBrokerAdmissionVerdict::EnvironmentBlocked,
            vec!["environment_or_worker_blocked"],
            "repair_remote_runtime_before_dispatch",
            None,
            None,
        );
    }
    if fingerprint.local_cargo_tripwire_class.contains("bypass")
        || fingerprint.local_cargo_tripwire_class.contains("blocked")
    {
        return proof_admission_decision(
            ProofBrokerAdmissionVerdict::ProofUnusable,
            vec!["local_cargo_tripwire_blocked", "remote_required"],
            "discard_local_cargo_evidence_and_rerun_remote",
            None,
            None,
        );
    }
    proof_admission_decision(
        ProofBrokerAdmissionVerdict::DispatchAllowed,
        vec!["no_equivalent_record", "read_only_admission"],
        "launch_single_rch_proof",
        None,
        None,
    )
}

fn proof_fingerprint_is_unknown(fingerprint: &ProofBrokerFingerprint) -> bool {
    fingerprint.source_tree_fingerprint == "class:unknown_source"
        || fingerprint.env_fingerprint_class == "class:unknown_env"
        || fingerprint.rch_runtime_class == "class:unknown_rch_runtime"
        || fingerprint.local_cargo_tripwire_class == "class:tripwire_unknown"
        || fingerprint.build_admission_posture == "class:admission_unknown"
}

fn proof_unknown_reason_codes(fingerprint: &ProofBrokerFingerprint) -> Vec<&'static str> {
    let mut reasons = Vec::new();
    if fingerprint.source_tree_fingerprint == "class:unknown_source" {
        reasons.push("source_fingerprint_missing");
    }
    if fingerprint.env_fingerprint_class == "class:unknown_env" {
        reasons.push("env_class_missing");
    }
    if fingerprint.rch_runtime_class == "class:unknown_rch_runtime" {
        reasons.push("rch_runtime_unknown");
    }
    if fingerprint.local_cargo_tripwire_class == "class:tripwire_unknown" {
        reasons.push("tripwire_unknown");
    }
    if fingerprint.build_admission_posture == "class:admission_unknown" {
        reasons.push("build_admission_unknown");
    }
    reasons
}

fn proof_admission_decision(
    verdict: ProofBrokerAdmissionVerdict,
    reason_codes: Vec<&str>,
    next_action: &str,
    reuse_run_id: Option<&str>,
    wait_owner: Option<ProofBrokerOwnerRef>,
) -> ProofBrokerAdmissionDecision {
    ProofBrokerAdmissionDecision {
        verdict,
        reason_codes: reason_codes.into_iter().map(str::to_owned).collect(),
        next_action: next_action.to_owned(),
        reuse_run_id: reuse_run_id.map(str::to_owned),
        wait_owner,
    }
}

fn proof_adjusted_admission_for_record(
    record: &ProofBrokerLedgerRecord,
    now: DateTime<Utc>,
) -> ProofBrokerAdmissionDecision {
    match proof_owner_status_kind(record, now) {
        ProofOwnerStatusKind::Expired => proof_admission_decision(
            ProofBrokerAdmissionVerdict::DispatchAllowed,
            vec!["equivalent_inflight_expired", "owner_expired"],
            "dispatch_fresh_proof_or_refresh_owner",
            None,
            None,
        ),
        ProofOwnerStatusKind::MissingOwner => proof_admission_decision(
            ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence,
            vec!["equivalent_inflight_owner_missing"],
            "inspect_ledger_or_refresh_owner_before_dispatch",
            None,
            None,
        ),
        ProofOwnerStatusKind::MissingExpiry => proof_admission_decision(
            ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence,
            vec!["equivalent_inflight_expiry_missing"],
            "refresh_owner_expiry_or_coordinate",
            None,
            proof_owner_ref(record).cloned(),
        ),
        ProofOwnerStatusKind::InvalidExpiry => proof_admission_decision(
            ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence,
            vec!["equivalent_inflight_expiry_invalid"],
            "repair_owner_expiry_timestamp",
            None,
            proof_owner_ref(record).cloned(),
        ),
        ProofOwnerStatusKind::Historical
        | ProofOwnerStatusKind::NoActiveOwner
        | ProofOwnerStatusKind::Active => record.admission.clone(),
    }
}

fn proof_owner_status_kind(
    record: &ProofBrokerLedgerRecord,
    now: DateTime<Utc>,
) -> ProofOwnerStatusKind {
    if record.state != ProofBrokerLedgerState::InFlight {
        return if proof_owner_ref(record).is_some() {
            ProofOwnerStatusKind::Historical
        } else {
            ProofOwnerStatusKind::NoActiveOwner
        };
    }
    if proof_owner_ref(record).is_none() {
        return ProofOwnerStatusKind::MissingOwner;
    }
    let Some(expires_at) = record.expires_at.as_deref() else {
        return ProofOwnerStatusKind::MissingExpiry;
    };
    match DateTime::parse_from_rfc3339(expires_at) {
        Ok(expires_at) if expires_at.with_timezone(&Utc) <= now => ProofOwnerStatusKind::Expired,
        Ok(_) => ProofOwnerStatusKind::Active,
        Err(_) => ProofOwnerStatusKind::InvalidExpiry,
    }
}

fn proof_owner_ref(record: &ProofBrokerLedgerRecord) -> Option<&ProofBrokerOwnerRef> {
    record
        .owner
        .as_ref()
        .or(record.admission.wait_owner.as_ref())
}

fn build_proof_owner_status(
    record: &ProofBrokerLedgerRecord,
    now: DateTime<Utc>,
    agent_mail_status: &str,
) -> ProofOwnerStatus {
    let kind = proof_owner_status_kind(record, now);
    let (reason_codes, recovery_actions): (Vec<&str>, Vec<&str>) = match kind {
        ProofOwnerStatusKind::Historical => (
            vec!["owner_metadata_historical"],
            vec!["cite_or_ignore_historical_owner"],
        ),
        ProofOwnerStatusKind::NoActiveOwner => {
            (vec!["no_active_owner"], vec!["use_admission_verdict"])
        }
        ProofOwnerStatusKind::Active => (
            vec!["equivalent_inflight", "owner_active"],
            vec!["wait_for_owner_or_watch_job"],
        ),
        ProofOwnerStatusKind::Expired => (
            vec!["equivalent_inflight_expired", "owner_expired"],
            vec!["dispatch_fresh_proof_or_refresh_owner"],
        ),
        ProofOwnerStatusKind::MissingOwner => (
            vec!["equivalent_inflight_owner_missing"],
            vec!["inspect_ledger_or_refresh_owner_before_dispatch"],
        ),
        ProofOwnerStatusKind::MissingExpiry => (
            vec!["equivalent_inflight_expiry_missing"],
            vec!["refresh_owner_expiry_or_coordinate"],
        ),
        ProofOwnerStatusKind::InvalidExpiry => (
            vec!["equivalent_inflight_expiry_invalid"],
            vec!["repair_owner_expiry_timestamp"],
        ),
    };
    ProofOwnerStatus {
        status: kind,
        active: kind == ProofOwnerStatusKind::Active,
        should_wait: kind == ProofOwnerStatusKind::Active,
        source: "proof_broker_ledger".to_owned(),
        agent_mail_status: proof_normalized_coordination_status(agent_mail_status),
        agent_mail_required: false,
        owner: proof_owner_ref(record).cloned(),
        expires_at: record.expires_at.clone(),
        reason_codes: reason_codes.into_iter().map(str::to_owned).collect(),
        recovery_actions: recovery_actions.into_iter().map(str::to_owned).collect(),
    }
}

fn build_proof_record_freshness(
    record: &ProofBrokerLedgerRecord,
    now: DateTime<Utc>,
) -> ProofRecordFreshness {
    let expires_at = record.expires_at.as_deref().and_then(|expires_at| {
        DateTime::parse_from_rfc3339(expires_at)
            .ok()
            .map(|timestamp| timestamp.with_timezone(&Utc))
    });
    ProofRecordFreshness {
        created_at: record.created_at.clone(),
        started_at: record.started_at.clone(),
        completed_at: record.completed_at.clone(),
        expires_at: record.expires_at.clone(),
        expired: expires_at.is_some_and(|expires_at| expires_at <= now),
        source_state_valid_until: record.source_state_valid_until.clone(),
        invalidation_reasons: record.invalidation_reasons.clone(),
    }
}

fn build_proof_coordination_posture(agent_mail_status: &str) -> ProofCoordinationPosture {
    let status = proof_normalized_coordination_status(agent_mail_status);
    let degraded = match status.as_str() {
        "unavailable" | "disabled" | "not_checked" => vec![ProofCoordinationDegradation {
            code: "proof_broker_agent_mail_unavailable".to_owned(),
            severity: "warning".to_owned(),
            message: "Agent Mail was not available as live authority; proof admission used ledger evidence only.".to_owned(),
            repair: "refresh Agent Mail or provide a redacted coordination snapshot before relying on owner contact metadata.".to_owned(),
        }],
        "reservation_conflict" | "conflict" => vec![ProofCoordinationDegradation {
            code: "proof_broker_reservation_conflict".to_owned(),
            severity: "warning".to_owned(),
            message: "A file reservation or build-slot conflict was reported by the caller.".to_owned(),
            repair: "coordinate with the reservation holder before launching a duplicate proof.".to_owned(),
        }],
        "owner_gone" | "stale_owner" => vec![ProofCoordinationDegradation {
            code: "proof_broker_owner_unreachable".to_owned(),
            severity: "warning".to_owned(),
            message: "The caller reported that the proof owner is no longer reachable.".to_owned(),
            repair: "refresh owner metadata, wait only on a live RCH job, or dispatch one fresh remote proof after coordination.".to_owned(),
        }],
        _ => Vec::new(),
    };
    ProofCoordinationPosture {
        agent_mail_status: status,
        agent_mail_required: false,
        admission_depends_on_agent_mail: false,
        degraded,
    }
}

fn proof_normalized_coordination_status(status: &str) -> String {
    let normalized = status
        .trim()
        .to_ascii_lowercase()
        .replace('-', "_")
        .replace(' ', "_");
    if normalized.is_empty() {
        "not_checked".to_owned()
    } else {
        normalized
    }
}

fn proof_next_command_with_validation(
    verdict: ProofBrokerAdmissionVerdict,
    validation: &ProofLedgerValidation,
    command_text: Option<&str>,
    record: Option<&ProofBrokerLedgerRecord>,
) -> String {
    match verdict {
        ProofBrokerAdmissionVerdict::ReuseExisting => {
            if !validation.validated && validation.ledger_supplied {
                match validation.status {
                    ProofLedgerResultStatus::VerifiedFailed => {
                        "inspect failed verification run in ledger before reusing or dispatching"
                            .to_owned()
                    }
                    ProofLedgerResultStatus::MissingRunRecord => {
                        "locate or rerun missing verification run record before claiming success"
                            .to_owned()
                    }
                    ProofLedgerResultStatus::RejectedUnusable => {
                        "discard unverified proof run and collect a remote-required proof"
                            .to_owned()
                    }
                    ProofLedgerResultStatus::InFlight => {
                        "wait for terminal verification run record before claiming success"
                            .to_owned()
                    }
                    _ => "validate referenced verification run before citing".to_owned(),
                }
            } else {
                record
                    .and_then(|record| record.admission.reuse_run_id.as_deref())
                    .map(|run_id| format!("cite proof broker run {run_id}"))
                    .unwrap_or_else(|| "cite matched proof broker row".to_owned())
            }
        }
        ProofBrokerAdmissionVerdict::WaitForInflight => record
            .and_then(|record| record.owner.as_ref())
            .and_then(|owner| owner.rch_job_id.as_deref())
            .map(|job_id| format!("wait for in-flight RCH job {job_id}"))
            .unwrap_or_else(|| "wait for in-flight proof owner".to_owned()),
        ProofBrokerAdmissionVerdict::DispatchAllowed => command_text
            .map(proof_dispatch_command)
            .unwrap_or_else(|| "run one remote proof through scripts/rch_verify.sh".to_owned()),
        ProofBrokerAdmissionVerdict::SourceStateMismatch => {
            "refresh source fingerprint and rerun remote proof for current source".to_owned()
        }
        ProofBrokerAdmissionVerdict::EnvironmentBlocked => {
            "repair RCH runtime or worker admission before dispatch".to_owned()
        }
        ProofBrokerAdmissionVerdict::ProofUnusable => {
            "discard unusable evidence and collect a remote-required proof".to_owned()
        }
        ProofBrokerAdmissionVerdict::UnknownInsufficientEvidence => {
            "collect source, environment, tripwire, and ledger evidence before dispatch".to_owned()
        }
    }
}

fn proof_dispatch_command(command_text: &str) -> String {
    if command_text.contains("scripts/rch_verify.sh") || command_text.starts_with("rch ") {
        command_text.to_owned()
    } else {
        format!("RCH_REQUIRE_REMOTE=1 scripts/rch_verify.sh -- {command_text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        ProofBrokerFingerprintInput, VerificationRunInput, VerificationRunProvenance,
        proof_broker_fingerprint, sample_proof_broker_ledger_records,
    };

    fn ts(raw: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(raw)
            .expect("valid RFC3339 timestamp")
            .with_timezone(&Utc)
    }

    fn passing_run_for(record: &ProofBrokerLedgerRecord) -> VerificationRunRecord {
        VerificationRunRecord::from_input(VerificationRunInput {
            run_id: record.run_id.as_deref(),
            bead_id: record.fingerprint.bead_id.as_deref(),
            agent_name: Some("agent-verifier"),
            source_hash: Some(&record.fingerprint.source_tree_fingerprint),
            command_argv: &["cargo", "test", "--lib"],
            command_hash: Some(&record.fingerprint.command_hash),
            cargo_target_dir: Some("/var/tmp/target"),
            execution_substrate: &record.fingerprint.execution_substrate,
            worker_host: Some("worker-remote-1"),
            started_at: record.started_at.as_deref(),
            finished_at: record.completed_at.as_deref(),
            exit_code: Some(0),
            stdout_hash: Some("sha256:stdout"),
            stderr_excerpt: None,
            artifact_manifest_hash: Some("blake3:artifact-manifest"),
            retained_log_path: None,
            provenance: vec![VerificationRunProvenance {
                source: "rch_verify_ledger".to_owned(),
                event_kind: "command_end".to_owned(),
                line: Some(1),
            }],
        })
    }

    #[test]
    fn broker_reuse_requires_independent_passing_run_record_in_ledger() {
        let records = sample_proof_broker_ledger_records();
        let reuse_row = &records[0];
        let now = ts("2026-06-05T17:30:00Z");

        // 1. No verification ledger supplied -> admission stays ReuseExisting,
        //    but proof_succeeded is FALSE and status is Unknown / MissingRunRecord.
        let no_ledger = evaluate_proof_admission(&ProofAdmissionEvalRequest {
            fingerprint: reuse_row.fingerprint.clone(),
            command_text: Some("cargo test --lib"),
            broker_records: &records,
            broker_ledger_supplied: true,
            verification_runs: None,
            verification_evidence: None,
            now,
            agent_mail_status: "fresh",
        });
        assert_eq!(
            no_ledger.admission.verdict,
            ProofBrokerAdmissionVerdict::ReuseExisting
        );
        assert_eq!(
            no_ledger.ledger_verification.status,
            ProofLedgerResultStatus::MissingRunRecord
        );
        assert!(!no_ledger.proof_succeeded);
        assert!(!no_ledger.outcome.verified);
        assert_eq!(no_ledger.outcome.status, TypedOutcomeStatus::Unknown);
        assert_eq!(
            no_ledger.outcome.coverage,
            EvidenceCoverageState::Incomplete
        );
        assert!(!no_ledger.proof_execution_triggered);

        // 2. Empty verification ledger -> missing run record -> NOT verified.
        let missing_run = evaluate_proof_admission(&ProofAdmissionEvalRequest {
            fingerprint: reuse_row.fingerprint.clone(),
            command_text: Some("cargo test --lib"),
            broker_records: &records,
            broker_ledger_supplied: true,
            verification_runs: Some(&[]),
            verification_evidence: None,
            now,
            agent_mail_status: "fresh",
        });
        assert_eq!(
            missing_run.admission.verdict,
            ProofBrokerAdmissionVerdict::ReuseExisting
        );
        assert_eq!(
            missing_run.ledger_verification.status,
            ProofLedgerResultStatus::MissingRunRecord
        );
        assert!(
            missing_run
                .ledger_verification
                .validation_failures
                .iter()
                .any(|f| f == "proof_run_record_missing")
        );
        assert!(!missing_run.proof_succeeded);
        assert_eq!(missing_run.outcome.status, TypedOutcomeStatus::Unknown);

        // 3. Matching FAILED run record -> admission stays ReuseExisting,
        //    ledger verification reports VerifiedFailed, proof_succeeded == false.
        let mut failed_run = passing_run_for(reuse_row);
        failed_run.exit_code = Some(101);
        let failed = evaluate_proof_admission(&ProofAdmissionEvalRequest {
            fingerprint: reuse_row.fingerprint.clone(),
            command_text: Some("cargo test --lib"),
            broker_records: &records,
            broker_ledger_supplied: true,
            verification_runs: Some(std::slice::from_ref(&failed_run)),
            verification_evidence: None,
            now,
            agent_mail_status: "fresh",
        });
        assert_eq!(
            failed.admission.verdict,
            ProofBrokerAdmissionVerdict::ReuseExisting
        );
        assert_eq!(
            failed.ledger_verification.status,
            ProofLedgerResultStatus::VerifiedFailed
        );
        assert_eq!(failed.ledger_verification.exit_code, Some(101));
        assert!(!failed.proof_succeeded);
        assert_eq!(failed.outcome.status, TypedOutcomeStatus::Failed);

        // 4. Matching exit-0 local_cargo run -> RejectedUnusable, NOT verified.
        let mut local_run = passing_run_for(reuse_row);
        local_run.execution_substrate = "local_cargo".to_owned();
        let rejected = evaluate_proof_admission(&ProofAdmissionEvalRequest {
            fingerprint: reuse_row.fingerprint.clone(),
            command_text: Some("cargo test --lib"),
            broker_records: &records,
            broker_ledger_supplied: true,
            verification_runs: Some(std::slice::from_ref(&local_run)),
            verification_evidence: None,
            now,
            agent_mail_status: "fresh",
        });
        assert_eq!(
            rejected.ledger_verification.status,
            ProofLedgerResultStatus::RejectedUnusable
        );
        assert!(!rejected.proof_succeeded);
        assert!(!rejected.outcome.verified);

        // 5. Matching passing remote run -> independently validated -> VerifiedPassed.
        let passing = passing_run_for(reuse_row);
        let verified = evaluate_proof_admission(&ProofAdmissionEvalRequest {
            fingerprint: reuse_row.fingerprint.clone(),
            command_text: Some("cargo test --lib"),
            broker_records: &records,
            broker_ledger_supplied: true,
            verification_runs: Some(std::slice::from_ref(&passing)),
            verification_evidence: None,
            now,
            agent_mail_status: "fresh",
        });
        assert_eq!(
            verified.admission.verdict,
            ProofBrokerAdmissionVerdict::ReuseExisting
        );
        assert_eq!(
            verified.ledger_verification.status,
            ProofLedgerResultStatus::VerifiedPassed
        );
        assert!(verified.ledger_verification.validated);
        assert!(verified.proof_succeeded);
        assert!(verified.outcome.verified);
        assert_eq!(verified.outcome.status, TypedOutcomeStatus::Verified);
        assert_eq!(verified.outcome.coverage, EvidenceCoverageState::Complete);
        assert_eq!(verified.outcome.source_validity, SourceValidityState::Valid);
        assert_eq!(verified.outcome.run_identity.run_id, reuse_row.run_id);
        assert!(!verified.proof_execution_triggered);
    }

    #[test]
    fn wait_and_dispatch_allowed_never_claim_proof_success() {
        let records = sample_proof_broker_ledger_records();
        let inflight_row = &records[1];
        let now = ts("2026-06-05T17:30:00Z");

        let wait_view = evaluate_proof_status(&ProofStatusEvalRequest {
            fingerprint_id: &inflight_row.fingerprint.fingerprint_id,
            broker_records: &records,
            broker_ledger_supplied: true,
            verification_runs: Some(&[]),
            verification_evidence: None,
            now,
            agent_mail_status: "fresh",
        });
        assert_eq!(
            wait_view.admission.verdict,
            ProofBrokerAdmissionVerdict::WaitForInflight
        );
        assert_eq!(
            wait_view.ledger_verification.status,
            ProofLedgerResultStatus::InFlight
        );
        assert!(!wait_view.proof_succeeded);
        assert_eq!(wait_view.outcome.status, TypedOutcomeStatus::InFlight);
        assert!(!wait_view.proof_execution_triggered);

        let fresh_fp = proof_broker_fingerprint(ProofBrokerFingerprintInput {
            bead_id: Some("task-fresh"),
            command_class: "cargo_test",
            command_hash: "blake3:brand-new-command",
            normalized_argv_hash: "blake3:brand-new-argv",
            source_tree_fingerprint: Some("blake3:fresh-tree"),
            source_materialization: Some("git_worktree"),
            dirty_status_hash: Some("blake3:clean"),
            env_fingerprint_class: Some("class:external_cargo_target"),
            target_profile: Some("debug"),
            execution_substrate: "rch",
            rch_runtime_class: Some("class:rch_ok"),
            worker_requirement: Some("required_runtime:rust"),
            local_cargo_tripwire_class: Some("class:tripwire_clean"),
            build_admission_posture: Some("remote_required_no_local_fallback"),
        });
        let dispatch_view = evaluate_proof_admission(&ProofAdmissionEvalRequest {
            fingerprint: fresh_fp,
            command_text: Some("cargo test --lib fresh"),
            broker_records: &records,
            broker_ledger_supplied: true,
            verification_runs: Some(&[]),
            verification_evidence: None,
            now,
            agent_mail_status: "fresh",
        });
        assert_eq!(
            dispatch_view.admission.verdict,
            ProofBrokerAdmissionVerdict::DispatchAllowed
        );
        assert_eq!(
            dispatch_view.ledger_verification.status,
            ProofLedgerResultStatus::NotExecuted
        );
        assert!(!dispatch_view.proof_succeeded);
        assert!(!dispatch_view.outcome.verified);
        assert_eq!(dispatch_view.outcome.status, TypedOutcomeStatus::Unknown);
        assert!(!dispatch_view.proof_execution_triggered);
    }
}
