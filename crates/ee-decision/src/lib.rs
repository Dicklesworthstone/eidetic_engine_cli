#![forbid(unsafe_code)]

//! Portable, dependency-clean Eidetic Engine decision library (`ee-decision`).
//!
//! Extracted for embedded/OS memory services that must evaluate ONLY records
//! already eligible under their caller's policy without host discovery,
//! ambient filesystem/env access, command execution, SQLite, or model fetching.
//!
//! ## Capability Injection
//! Every decision entry point accepts explicit injected ports from [`ports`]:
//! - [`ports::EligibleRecordSource`] — caller-eligible records, contradictions, sentinels, proof records
//! - [`ports::DecisionClock`] — deterministic clock
//! - [`ports::CandidateSearch`] — deterministic span/candidate scoring
//! - [`ports::CancellationToken`] — cooperative cancellation
//! - [`ports::DigestProvider`] — deterministic canonical hashing (`blake3:v1:` / `blake3:`)
//! - [`ports::ByteAccountant`] — deterministic byte-budget metering and enforcement
//!
//! ## Domains Covered
//! - [`memory`] — portable memory types, trust classes, validity windows, strict eligibility admission
//! - [`selection`] — deterministic selection, duplicate-evidence collapse, explanations, explicit premise revocation
//! - [`ask`] — extractive answer composition, extractiveness validation, exact `ee.ask.v1` JSON serialization
//! - [`context_delta`] — `ee.context.delta.v2` wire codec and canonical `blake3:v1:` snapshot reconstruction
//! - [`sentinel`] — verifiable memory sentinel specs and injected-observation evaluation
//! - [`outcomes`] — exit-code-independent typed evidence outcomes (`ee.evidence_outcome.v1`)
//! - [`proof`] — proof-broker admission strictly separated from verification ledger proof validity
//! - [`wire`] — versioned wire envelope (`ee.decision.v1`), strict version guard, privacy-safe errors

pub mod ask;
pub mod context_delta;
pub mod memory;
pub mod outcomes;
pub mod ports;
pub mod proof;
pub mod selection;
pub mod sentinel;
pub mod wire;

pub use wire::{
    DECISION_LIBRARY_VERSION, DECISION_WIRE_SCHEMA_V1, DecisionError, DecisionWireEnvelope,
    FIXTURE_MANIFEST_SCHEMA_V1, PINNED_CLI_VERSION, PREMISE_INVALIDATION_SCHEMA_V1,
    SELECTION_REPORT_SCHEMA_V1, SUPPORTED_WIRE_SCHEMAS, decode_wire_envelope,
    validate_known_wire_schema, validate_wire_version,
};

use std::collections::BTreeSet;

use crate::ask::{AskReport, AskRequest, evaluate_ask_with_ports};
use crate::context_delta::{
    ContextDeltaEnvelope, ContextDeltaPackSnapshot, apply_context_delta, compute_context_delta,
};
use crate::memory::admit_eligible_records;
use crate::ports::{
    ByteAccountant, CancellationToken, CandidateSearch, DecisionClock, DigestProvider,
    EligibleRecordSource,
};
use crate::proof::{ProofAdmissionEvaluation, ProofAdmissionRequest, evaluate_proof_admission};
use crate::selection::{
    PremiseInvalidationReceipt, PremiseRevocationRequest, SelectionReport, SelectionRequest,
    revoke_premises, select_and_explain,
};
use crate::sentinel::{SentinelEvaluation, SentinelObservation, evaluate_sentinels};

/// Stateless portable decision facade binding the six injected capability ports.
pub struct DecisionEngine<'a> {
    pub records: &'a dyn EligibleRecordSource,
    pub clock: &'a dyn DecisionClock,
    pub search: &'a dyn CandidateSearch,
    pub digester: &'a dyn DigestProvider,
    pub cancel: &'a dyn CancellationToken,
}

impl<'a> DecisionEngine<'a> {
    #[must_use]
    pub fn new(
        records: &'a dyn EligibleRecordSource,
        clock: &'a dyn DecisionClock,
        search: &'a dyn CandidateSearch,
        digester: &'a dyn DigestProvider,
        cancel: &'a dyn CancellationToken,
    ) -> Self {
        Self {
            records,
            clock,
            search,
            digester,
            cancel,
        }
    }

    /// Deterministically select, deduplicate, and explain eligible records.
    pub fn select(
        &self,
        request: &SelectionRequest,
        accountant: &mut dyn ByteAccountant,
    ) -> Result<SelectionReport, DecisionError> {
        select_and_explain(
            request,
            self.records,
            self.clock,
            self.search,
            self.digester,
            self.cancel,
            accountant,
        )
    }

    /// Explicitly revoke premises from a prior selection and emit a verified
    /// invalidation delta with exact byte accounting.
    pub fn revoke_premises(
        &self,
        prior: &SelectionReport,
        request: &PremiseRevocationRequest,
        accountant: &mut dyn ByteAccountant,
    ) -> Result<PremiseInvalidationReceipt, DecisionError> {
        revoke_premises(
            prior,
            request,
            self.records,
            self.clock,
            self.search,
            self.digester,
            self.cancel,
            accountant,
        )
    }

    /// Compose and validate an extractive answer matching `ee.ask.v1`.
    pub fn ask(
        &self,
        request: &AskRequest,
        accountant: &mut dyn ByteAccountant,
    ) -> Result<AskReport, DecisionError> {
        evaluate_ask_with_ports(
            request,
            self.records,
            self.clock,
            self.search,
            self.cancel,
            accountant,
        )
    }

    /// Compute a verified `ee.context.delta.v2` delta between canonical snapshots.
    pub fn compute_delta(
        &self,
        prior: &ContextDeltaPackSnapshot,
        new: &ContextDeltaPackSnapshot,
        workspace_id: Option<&str>,
        accountant: &mut dyn ByteAccountant,
    ) -> Result<ContextDeltaEnvelope, DecisionError> {
        compute_context_delta(
            prior,
            new,
            workspace_id,
            self.digester,
            self.cancel,
            accountant,
        )
    }

    /// Apply and verify an `ee.context.delta.v2` envelope against a canonical baseline.
    pub fn apply_delta(
        &self,
        prior: &ContextDeltaPackSnapshot,
        envelope: &ContextDeltaEnvelope,
        accountant: &mut dyn ByteAccountant,
    ) -> Result<ContextDeltaPackSnapshot, DecisionError> {
        apply_context_delta(prior, envelope, self.digester, self.cancel, accountant)
    }

    /// Evaluate sentinels attached to eligible records from injected observations.
    pub fn evaluate_sentinels(
        &self,
        observations: &[SentinelObservation],
        accountant: &mut dyn ByteAccountant,
    ) -> Result<Vec<SentinelEvaluation>, DecisionError> {
        let admitted = admit_eligible_records(self.records.records(), self.clock, self.cancel)?;
        let eligible_ids: BTreeSet<String> = admitted.records.into_iter().map(|r| r.id).collect();
        evaluate_sentinels(
            self.records.sentinels(),
            observations,
            &eligible_ids,
            self.clock,
            self.cancel,
            accountant,
        )
    }

    /// Evaluate proof-broker admission and independent ledger verification status.
    pub fn evaluate_proof_admission(
        &self,
        request: &ProofAdmissionRequest,
        accountant: &mut dyn ByteAccountant,
    ) -> Result<ProofAdmissionEvaluation, DecisionError> {
        evaluate_proof_admission(
            request,
            self.records.proof_records(),
            self.clock,
            self.digester,
            self.cancel,
            accountant,
        )
    }
}
