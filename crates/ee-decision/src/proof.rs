//! Pure proof-broker admission and independent verification-ledger validation
//! (`ee.proof_broker.v1` / `ee.proof.outcome_view.v1`).
//!
//! Preserves strict separation between:
//! - proof-broker admission (`Wait`, `Reuse`, `DispatchAllowed`, `Blocked`, `FallbackNotAdmissible`), and
//! - independently verified proof outcomes from the verification ledger
//!   (`Verified`, `Failed`, `InFlight`, `Stale`, `Unknown`).
//!
//! Passive evaluation NEVER executes commands, spawns subprocesses, or touches host state.

use serde::{Deserialize, Serialize};

use crate::outcomes::{
    EvidenceCoverageState, OutcomeRunIdentity, SourceValidityState, TypedEvidenceOutcome,
    TypedOutcomeStatus,
};
use crate::ports::{
    ByteAccountant, CancellationToken, DecisionClock, DigestProvider, parse_rfc3339_unix_secs,
};
use crate::wire::DecisionError;

pub const PROOF_BROKER_SCHEMA_V1: &str = "ee.proof_broker.v1";
pub const PROOF_OUTCOME_VIEW_SCHEMA_V1: &str = "ee.proof.outcome_view.v1";

/// Broker admission decision — strictly distinct from verified proof outcome.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofBrokerAdmissionVerdict {
    DispatchAllowed,
    Reuse,
    Wait,
    Blocked,
    FallbackNotAdmissible,
}

impl ProofBrokerAdmissionVerdict {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DispatchAllowed => "dispatch_allowed",
            Self::Reuse => "reuse",
            Self::Wait => "wait",
            Self::Blocked => "blocked",
            Self::FallbackNotAdmissible => "fallback_not_admissible",
        }
    }
}

/// Ledger verification status of a recorded proof run.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofVerificationStatus {
    Passed,
    Failed,
    Blocked,
    Interrupted,
    FallbackDetected,
    InFlight,
    Unknown,
}

/// Freshness state of a ledger proof run against the injected clock and source hash.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofRecordFreshness {
    Fresh,
    Stale,
    Missing,
    Unknown,
}

/// Independently validated ledger proof status (never derived from broker admission alone).
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProofLedgerResultStatus {
    VerifiedPassing,
    Failed,
    InFlight,
    Stale,
    UnusableFallback,
    MissingRecord,
    Unknown,
}

/// Portable verification run record injected from the caller's ledger.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofRunRecord {
    pub run_id: String,
    pub fingerprint_id: String,
    pub command_hash: String,
    pub source_hash: String,
    pub status: ProofVerificationStatus,
    pub required_remote: bool,
    pub fallback_detected: bool,
    pub recorded_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
}

/// Caller request to evaluate proof admission and actual proof validity.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofAdmissionRequest {
    pub workspace_id: String,
    pub command_class: String,
    pub command_hash: String,
    pub source_hash: String,
    pub required_remote: bool,
    /// Optional explicit run ID the caller wants validated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_run_id: Option<String>,
    /// When true, a stale proof returns `Err(DecisionError::StaleProof)` instead
    /// of falling through to `DispatchAllowed`.
    #[serde(default)]
    pub require_fresh_reuse: bool,
}

/// Combined proof admission + independent ledger verification view
/// (`ee.proof.outcome_view.v1`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProofAdmissionEvaluation {
    pub schema: String,
    pub fingerprint_id: String,
    pub evaluated_at: String,
    pub admission_verdict: ProofBrokerAdmissionVerdict,
    pub ledger_status: ProofLedgerResultStatus,
    pub freshness: ProofRecordFreshness,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reuse_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_owner_id: Option<String>,
    pub reason_codes: Vec<String>,
    pub outcome: TypedEvidenceOutcome,
}

/// Compute a deterministic proof fingerprint ID using the injected [`DigestProvider`].
#[must_use]
pub fn compute_proof_fingerprint_id(
    workspace_id: &str,
    command_class: &str,
    command_hash: &str,
    source_hash: &str,
    required_remote: bool,
    digester: &dyn DigestProvider,
) -> String {
    let payload = format!(
        "{PROOF_BROKER_SCHEMA_V1}\0ws={workspace_id}\0cls={command_class}\0cmd={command_hash}\0src={source_hash}\0remote={required_remote}"
    );
    digester.digest_v1(payload.as_bytes())
}

/// Evaluate proof admission and independently validate matching verification
/// ledger records against the injected clock, source hash, cancellation token,
/// and byte budget.
pub fn evaluate_proof_admission(
    request: &ProofAdmissionRequest,
    ledger_records: &[ProofRunRecord],
    clock: &dyn DecisionClock,
    digester: &dyn DigestProvider,
    cancel: &dyn CancellationToken,
    accountant: &mut dyn ByteAccountant,
) -> Result<ProofAdmissionEvaluation, DecisionError> {
    cancel.check("proof_admission.start")?;
    let evaluated_at = clock.now_rfc3339();
    let now_secs = clock.now_unix_secs();

    let fingerprint_id = compute_proof_fingerprint_id(
        &request.workspace_id,
        &request.command_class,
        &request.command_hash,
        &request.source_hash,
        request.required_remote,
        digester,
    );

    // Filter candidate ledger records by requested_run_id (if supplied) or exact
    // command_hash / fingerprint_id, keeping deterministic newest-first order.
    let mut matching: Vec<&ProofRunRecord> = ledger_records
        .iter()
        .filter(|rec| match request.requested_run_id.as_deref() {
            Some(run_id) => rec.run_id == run_id,
            None => {
                rec.fingerprint_id == fingerprint_id || rec.command_hash == request.command_hash
            }
        })
        .collect();
    matching.sort_by(|a, b| {
        b.recorded_at
            .cmp(&a.recorded_at)
            .then_with(|| a.run_id.cmp(&b.run_id))
    });

    cancel.check("proof_admission.inspect_ledger")?;

    let (
        admission_verdict,
        ledger_status,
        freshness,
        reuse_run_id,
        wait_owner_id,
        mut reason_codes,
        outcome,
    ) = if let Some(record) = matching.first().copied() {
        let mut reasons = Vec::new();
        let source_matches = record.source_hash == request.source_hash;
        let expired = match record.valid_until.as_deref() {
            Some(until) => match parse_rfc3339_unix_secs(until) {
                Ok(until_secs) => now_secs > until_secs,
                Err(_) => true,
            },
            None => false,
        };
        let remote_bypass = (request.required_remote || record.required_remote)
            && (record.fallback_detected
                || record.status == ProofVerificationStatus::FallbackDetected);

        if remote_bypass {
            reasons.push("remote_offload_fallback_detected".to_owned());
            let outcome = TypedEvidenceOutcome::new(
                "proof_admit",
                TypedOutcomeStatus::Failed,
                EvidenceCoverageState::Complete,
                SourceValidityState::Invalid,
                true,
            )
            .with_run_identity(OutcomeRunIdentity {
                run_id: Some(record.run_id.clone()),
                fingerprint_id: Some(fingerprint_id.clone()),
                workspace_id: Some(request.workspace_id.clone()),
                source_hash: Some(record.source_hash.clone()),
                command_hash: Some(record.command_hash.clone()),
                ..OutcomeRunIdentity::default()
            })
            .with_reason_codes(reasons.clone());
            (
                ProofBrokerAdmissionVerdict::FallbackNotAdmissible,
                ProofLedgerResultStatus::UnusableFallback,
                if source_matches && !expired {
                    ProofRecordFreshness::Fresh
                } else {
                    ProofRecordFreshness::Stale
                },
                None,
                None,
                reasons,
                outcome,
            )
        } else if !source_matches || expired {
            if !source_matches {
                reasons.push("proof_source_hash_drifted".to_owned());
            }
            if expired {
                reasons.push("proof_record_expired".to_owned());
            }
            if request.require_fresh_reuse {
                return Err(DecisionError::StaleProof {
                    reason: reasons.join(", "),
                });
            }
            let outcome = TypedEvidenceOutcome::new(
                "proof_admit",
                TypedOutcomeStatus::StaleSource,
                EvidenceCoverageState::Complete,
                SourceValidityState::Stale,
                true,
            )
            .with_run_identity(OutcomeRunIdentity {
                run_id: Some(record.run_id.clone()),
                fingerprint_id: Some(fingerprint_id.clone()),
                workspace_id: Some(request.workspace_id.clone()),
                source_hash: Some(record.source_hash.clone()),
                command_hash: Some(record.command_hash.clone()),
                ..OutcomeRunIdentity::default()
            })
            .with_reason_codes(reasons.clone());
            (
                ProofBrokerAdmissionVerdict::DispatchAllowed,
                ProofLedgerResultStatus::Stale,
                ProofRecordFreshness::Stale,
                None,
                None,
                reasons,
                outcome,
            )
        } else {
            match record.status {
                ProofVerificationStatus::Passed => {
                    reasons.push("verified_passing_proof_reusable".to_owned());
                    let outcome = TypedEvidenceOutcome::new(
                        "proof_admit",
                        TypedOutcomeStatus::Verified,
                        EvidenceCoverageState::Complete,
                        SourceValidityState::Valid,
                        true,
                    )
                    .with_run_identity(OutcomeRunIdentity {
                        run_id: Some(record.run_id.clone()),
                        fingerprint_id: Some(fingerprint_id.clone()),
                        workspace_id: Some(request.workspace_id.clone()),
                        source_hash: Some(record.source_hash.clone()),
                        command_hash: Some(record.command_hash.clone()),
                        ..OutcomeRunIdentity::default()
                    })
                    .with_reason_codes(reasons.clone());
                    (
                        ProofBrokerAdmissionVerdict::Reuse,
                        ProofLedgerResultStatus::VerifiedPassing,
                        ProofRecordFreshness::Fresh,
                        Some(record.run_id.clone()),
                        None,
                        reasons,
                        outcome,
                    )
                }
                ProofVerificationStatus::InFlight => {
                    reasons.push("matching_proof_in_flight".to_owned());
                    let outcome = TypedEvidenceOutcome::new(
                        "proof_admit",
                        TypedOutcomeStatus::InFlight,
                        EvidenceCoverageState::Incomplete,
                        SourceValidityState::Unknown,
                        true,
                    )
                    .with_run_identity(OutcomeRunIdentity {
                        run_id: Some(record.run_id.clone()),
                        fingerprint_id: Some(fingerprint_id.clone()),
                        workspace_id: Some(request.workspace_id.clone()),
                        source_hash: Some(record.source_hash.clone()),
                        command_hash: Some(record.command_hash.clone()),
                        ..OutcomeRunIdentity::default()
                    })
                    .with_reason_codes(reasons.clone())
                    .with_incomplete_coverage_reasons(["proof_run_in_flight"]);
                    (
                        ProofBrokerAdmissionVerdict::Wait,
                        ProofLedgerResultStatus::InFlight,
                        ProofRecordFreshness::Fresh,
                        None,
                        record.owner_id.clone(),
                        reasons,
                        outcome,
                    )
                }
                ProofVerificationStatus::Failed
                | ProofVerificationStatus::Blocked
                | ProofVerificationStatus::Interrupted
                | ProofVerificationStatus::FallbackDetected => {
                    reasons.push("prior_proof_failed".to_owned());
                    let outcome = TypedEvidenceOutcome::new(
                        "proof_admit",
                        TypedOutcomeStatus::Failed,
                        EvidenceCoverageState::Complete,
                        SourceValidityState::Invalid,
                        true,
                    )
                    .with_run_identity(OutcomeRunIdentity {
                        run_id: Some(record.run_id.clone()),
                        fingerprint_id: Some(fingerprint_id.clone()),
                        workspace_id: Some(request.workspace_id.clone()),
                        source_hash: Some(record.source_hash.clone()),
                        command_hash: Some(record.command_hash.clone()),
                        ..OutcomeRunIdentity::default()
                    })
                    .with_reason_codes(reasons.clone());
                    (
                        ProofBrokerAdmissionVerdict::DispatchAllowed,
                        ProofLedgerResultStatus::Failed,
                        ProofRecordFreshness::Fresh,
                        None,
                        None,
                        reasons,
                        outcome,
                    )
                }
                ProofVerificationStatus::Unknown => {
                    reasons.push("proof_status_unknown".to_owned());
                    let outcome = TypedEvidenceOutcome::new(
                        "proof_admit",
                        TypedOutcomeStatus::Unknown,
                        EvidenceCoverageState::Incomplete,
                        SourceValidityState::Unknown,
                        true,
                    )
                    .with_run_identity(OutcomeRunIdentity {
                        run_id: Some(record.run_id.clone()),
                        fingerprint_id: Some(fingerprint_id.clone()),
                        workspace_id: Some(request.workspace_id.clone()),
                        source_hash: Some(record.source_hash.clone()),
                        command_hash: Some(record.command_hash.clone()),
                        ..OutcomeRunIdentity::default()
                    })
                    .with_reason_codes(reasons.clone())
                    .with_incomplete_coverage_reasons(["proof_status_unknown"]);
                    (
                        ProofBrokerAdmissionVerdict::DispatchAllowed,
                        ProofLedgerResultStatus::Unknown,
                        ProofRecordFreshness::Unknown,
                        None,
                        None,
                        reasons,
                        outcome,
                    )
                }
            }
        }
    } else {
        let reasons = vec!["proof_run_record_missing".to_owned()];
        if request.require_fresh_reuse {
            return Err(DecisionError::StaleProof {
                reason: "proof_run_record_missing".to_owned(),
            });
        }
        let outcome = TypedEvidenceOutcome::new(
            "proof_admit",
            TypedOutcomeStatus::Unknown,
            EvidenceCoverageState::Incomplete,
            SourceValidityState::Unknown,
            true,
        )
        .with_run_identity(OutcomeRunIdentity {
            run_id: request.requested_run_id.clone(),
            fingerprint_id: Some(fingerprint_id.clone()),
            workspace_id: Some(request.workspace_id.clone()),
            source_hash: Some(request.source_hash.clone()),
            command_hash: Some(request.command_hash.clone()),
            ..OutcomeRunIdentity::default()
        })
        .with_reason_codes(reasons.clone())
        .with_incomplete_coverage_reasons(["proof_run_record_missing"]);
        (
            ProofBrokerAdmissionVerdict::DispatchAllowed,
            ProofLedgerResultStatus::MissingRecord,
            ProofRecordFreshness::Missing,
            None,
            None,
            reasons,
            outcome,
        )
    };

    reason_codes.sort();
    reason_codes.dedup();
    let evaluation = ProofAdmissionEvaluation {
        schema: PROOF_OUTCOME_VIEW_SCHEMA_V1.to_owned(),
        fingerprint_id,
        evaluated_at,
        admission_verdict,
        ledger_status,
        freshness,
        reuse_run_id,
        wait_owner_id,
        reason_codes,
        outcome,
    };
    let encoded_len = serde_json::to_vec(&evaluation)
        .map_err(|err| DecisionError::InvalidInput {
            message: format!("failed to serialize proof admission evaluation: {err}"),
        })?
        .len() as u64;
    accountant.charge(encoded_len, "proof_admission_evaluation")?;
    Ok(evaluation)
}
