//! Deterministic record selection, duplicate-evidence deduplication,
//! structured explanations, and explicit premise-revocation invalidation.
//!
//! Guarantees:
//! - Ineligible / hidden records are stripped at admission BEFORE scoring,
//!   counting, ranking, explanations, or error formatting.
//! - Duplicate evidence (matching content digest or shared `evidence_group_key`)
//!   collapses deterministically without inflating scores or doubling counts.
//! - Revoking a premise emits an explicit `ee.premise_invalidation.v1` receipt
//!   carrying an `ee.context.delta.v2` invalidation delta, updated canonical
//!   snapshot digest, and exact byte accounting — with ZERO host discovery.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ask::{answer_spans, tokenize_for_ask};
use crate::context_delta::{
    ContextDeltaEnvelope, ContextDeltaItemSnapshot, ContextDeltaPackSnapshot, compute_context_delta,
};
use crate::memory::{MemoryRecord, TrustClass, admit_eligible_records};
use crate::outcomes::{
    EvidenceCoverageState, OutcomeRunIdentity, SourceValidityState, TypedEvidenceOutcome,
    TypedOutcomeStatus,
};
use crate::ports::{
    ByteAccountant, ByteAccountingReport, CancellationToken, CandidateSearch, DecisionClock,
    DigestProvider, EligibleRecordSource,
};
use crate::wire::{DecisionError, PREMISE_INVALIDATION_SCHEMA_V1, SELECTION_REPORT_SCHEMA_V1};

/// Request for deterministic candidate selection and explanation.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionRequest {
    pub query: String,
    pub max_items: usize,
    #[serde(default)]
    pub min_score: f32,
    #[serde(default = "default_generation")]
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_digest: Option<String>,
}

const fn default_generation() -> u64 {
    1
}

/// Structured explanation for why a record was selected (or collapsed as duplicate).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionExplanation {
    pub record_id: String,
    pub rank: usize,
    pub score: f32,
    pub trust_class: TrustClass,
    pub confidence: f32,
    pub duplicate_evidence_collapsed: usize,
    pub why: String,
}

/// One deterministically selected eligible record.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectedRecord {
    pub rank: usize,
    pub id: String,
    pub content: String,
    pub score: f32,
    pub confidence: f32,
    pub trust_class: TrustClass,
    pub level: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_uri: Option<String>,
    pub content_digest: String,
    pub duplicate_evidence_count: usize,
    pub explanation: SelectionExplanation,
}

/// Deterministic selection + explanation output bound to a canonical snapshot
/// digest and exact byte accounting (`ee.decision.selection.v1`).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionReport {
    pub schema: String,
    pub query: String,
    pub evaluated_at: String,
    pub generation: u64,
    pub eligible_scanned: usize,
    pub duplicate_evidence_collapsed: usize,
    pub items: Vec<SelectedRecord>,
    pub snapshot: ContextDeltaPackSnapshot,
    pub byte_accounting: ByteAccountingReport,
    pub outcome: TypedEvidenceOutcome,
}

/// Request to revoke one or more premises (by record ID, provenance URI, or
/// evidence group key) and produce an explicit invalidation receipt.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PremiseRevocationRequest {
    pub selection_request: SelectionRequest,
    #[serde(default)]
    pub revoked_record_ids: Vec<String>,
    #[serde(default)]
    pub revoked_provenance_uris: Vec<String>,
    #[serde(default)]
    pub revoked_evidence_groups: Vec<String>,
    pub reason: String,
}

/// Explicit invalidation receipt proving which premises were revoked, which
/// survived, the exact `ee.context.delta.v2` invalidation delta, and exact
/// deterministic byte accounting (`ee.premise_invalidation.v1`).
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PremiseInvalidationReceipt {
    pub schema: String,
    pub evaluated_at: String,
    pub reason: String,
    pub invalidated_record_ids: Vec<String>,
    pub surviving_record_ids: Vec<String>,
    pub prior_pack_hash: String,
    pub new_pack_hash: String,
    pub invalidation_delta: ContextDeltaEnvelope,
    pub updated_selection: SelectionReport,
    pub byte_accounting: ByteAccountingReport,
    pub outcome: TypedEvidenceOutcome,
}

/// Deterministically select, deduplicate, rank, and explain eligible records
/// using ONLY the six injected ports (zero host I/O or ambient discovery).
pub fn select_and_explain(
    request: &SelectionRequest,
    source: &dyn EligibleRecordSource,
    clock: &dyn DecisionClock,
    search: &dyn CandidateSearch,
    digester: &dyn DigestProvider,
    cancel: &dyn CancellationToken,
    accountant: &mut dyn ByteAccountant,
) -> Result<SelectionReport, DecisionError> {
    cancel.check("selection.start")?;
    if !request.min_score.is_finite() || !(0.0..=1.0).contains(&request.min_score) {
        return Err(DecisionError::InvalidInput {
            message: "selection min_score must be finite and within 0.0..=1.0".to_owned(),
        });
    }

    let admitted = admit_eligible_records(source.records(), clock, cancel)?;
    let eligible_scanned = admitted.records.len();
    let query_terms = tokenize_for_ask(&request.query);

    struct ScoredCandidate {
        record: MemoryRecord,
        score: f32,
        content_digest: String,
        dedup_key: String,
    }

    let mut scored = Vec::with_capacity(admitted.records.len());
    for record in admitted.records {
        cancel.check("selection.score")?;
        accountant.charge(record.content.len() as u64, "selection_record_scan")?;
        let best_score = answer_spans(&record.content)
            .into_iter()
            .map(|(start, end)| {
                search
                    .score_span(
                        &query_terms,
                        &record.content[start..end],
                        record.confidence,
                        record.trust_class,
                    )
                    .clamp(0.0, 1.0)
            })
            .reduce(f32::max)
            .unwrap_or(0.0);
        if best_score < request.min_score {
            continue;
        }
        let content_digest = digester.digest_raw(record.content.trim().as_bytes());
        let dedup_key = record
            .evidence_group_key
            .clone()
            .unwrap_or_else(|| content_digest.clone());
        scored.push(ScoredCandidate {
            record,
            score: best_score,
            content_digest,
            dedup_key,
        });
    }

    // Deterministic rank order: score desc, confidence desc, record id asc.
    scored.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| b.record.confidence.total_cmp(&a.record.confidence))
            .then_with(|| a.record.id.cmp(&b.record.id))
    });

    // Collapse duplicate evidence deterministically: keep highest-ranked
    // representative per dedup_key without inflating its score.
    let mut kept: Vec<(ScoredCandidate, usize)> = Vec::new();
    let mut index_by_dedup: BTreeMap<String, usize> = BTreeMap::new();
    let mut duplicate_evidence_collapsed = admitted.duplicate_rows_collapsed;

    for candidate in scored {
        cancel.check("selection.dedup")?;
        if let Some(&slot) = index_by_dedup.get(&candidate.dedup_key) {
            kept[slot].1 += 1;
            duplicate_evidence_collapsed += 1;
        } else {
            let slot = kept.len();
            index_by_dedup.insert(candidate.dedup_key.clone(), slot);
            kept.push((candidate, 0));
        }
    }

    let mut items = Vec::new();
    let mut delta_items = Vec::new();
    let mut full_bytes: u64 = 0;

    for (idx, (candidate, dup_count)) in kept.into_iter().take(request.max_items).enumerate() {
        cancel.check("selection.build_items")?;
        let rank = idx + 1;
        let why = if dup_count > 0 {
            format!(
                "Selected at rank {rank} with score {:.4} ({}, confidence {:.2}); collapsed {dup_count} duplicate evidence item(s) without score inflation.",
                candidate.score,
                candidate.record.trust_class.as_str(),
                candidate.record.confidence,
            )
        } else {
            format!(
                "Selected at rank {rank} with score {:.4} ({}, confidence {:.2}).",
                candidate.score,
                candidate.record.trust_class.as_str(),
                candidate.record.confidence,
            )
        };
        let explanation = SelectionExplanation {
            record_id: candidate.record.id.clone(),
            rank,
            score: candidate.score,
            trust_class: candidate.record.trust_class,
            confidence: candidate.record.confidence,
            duplicate_evidence_collapsed: dup_count,
            why: why.clone(),
        };
        let selected = SelectedRecord {
            rank,
            id: candidate.record.id.clone(),
            content: candidate.record.content.clone(),
            score: candidate.score,
            confidence: candidate.record.confidence,
            trust_class: candidate.record.trust_class,
            level: candidate.record.level.as_str().to_owned(),
            kind: candidate.record.kind.clone(),
            provenance_uri: candidate.record.provenance_uri.clone(),
            content_digest: candidate.content_digest.clone(),
            duplicate_evidence_count: dup_count,
            explanation,
        };

        let delta_item = ContextDeltaItemSnapshot::new(&selected.id)
            .with_field("rank", json!(selected.rank))
            .with_field("content", json!(&selected.content))
            .with_field("trustClass", json!(selected.trust_class.as_str()))
            .with_field("confidence", json!(selected.confidence))
            .with_field("contentDigest", json!(&selected.content_digest))
            .with_field("why", json!(&why));
        let item_bytes =
            serde_json::to_vec(&selected).map_err(|err| DecisionError::InvalidInput {
                message: format!("failed to serialize selected record: {err}"),
            })?;
        accountant.charge(item_bytes.len() as u64, "selection_item_output")?;
        full_bytes = full_bytes.saturating_add(item_bytes.len() as u64);

        delta_items.push(delta_item);
        items.push(selected);
    }

    let net_pack_tokens = u32::try_from(full_bytes.div_ceil(4)).unwrap_or(u32::MAX);
    let snapshot = ContextDeltaPackSnapshot::new_canonical(
        request.generation,
        full_bytes,
        net_pack_tokens,
        delta_items,
        request.policy_digest.clone(),
        digester,
    );

    let status = if items.is_empty() {
        TypedOutcomeStatus::Empty
    } else {
        TypedOutcomeStatus::Observed
    };
    let source_validity = if items.is_empty() {
        SourceValidityState::NotApplicable
    } else {
        SourceValidityState::Valid
    };
    let outcome = TypedEvidenceOutcome::new(
        "selection",
        status,
        EvidenceCoverageState::Complete,
        source_validity,
        true,
    )
    .with_run_identity(OutcomeRunIdentity {
        run_id: Some(snapshot.pack_hash.clone()),
        workspace_id: request.workspace_id.clone(),
        ..OutcomeRunIdentity::default()
    });

    Ok(SelectionReport {
        schema: SELECTION_REPORT_SCHEMA_V1.to_owned(),
        query: request.query.clone(),
        evaluated_at: clock.now_rfc3339(),
        generation: request.generation,
        eligible_scanned,
        duplicate_evidence_collapsed,
        items,
        snapshot,
        byte_accounting: accountant.report(),
        outcome,
    })
}

/// Revoke one or more premises from a prior [`SelectionReport`], recompute the
/// surviving eligible selection, emit an explicit `ee.context.delta.v2`
/// invalidation delta, and account for every byte consumed — with ZERO host
/// I/O or ambient discovery.
#[allow(clippy::too_many_arguments)]
pub fn revoke_premises(
    prior: &SelectionReport,
    request: &PremiseRevocationRequest,
    source: &dyn EligibleRecordSource,
    clock: &dyn DecisionClock,
    search: &dyn CandidateSearch,
    digester: &dyn DigestProvider,
    cancel: &dyn CancellationToken,
    accountant: &mut dyn ByteAccountant,
) -> Result<PremiseInvalidationReceipt, DecisionError> {
    cancel.check("premise_revocation.start")?;
    if request.reason.trim().is_empty() {
        return Err(DecisionError::InvalidInput {
            message: "premise revocation reason must not be empty".to_owned(),
        });
    }
    prior.snapshot.verify_canonical_identity(digester)?;

    let revoked_ids: BTreeSet<&str> = request
        .revoked_record_ids
        .iter()
        .map(String::as_str)
        .collect();
    let revoked_uris: BTreeSet<&str> = request
        .revoked_provenance_uris
        .iter()
        .map(String::as_str)
        .collect();
    let revoked_groups: BTreeSet<&str> = request
        .revoked_evidence_groups
        .iter()
        .map(String::as_str)
        .collect();

    // Filter out revoked premises cleanly without exposing any originally
    // hidden/ineligible records.
    let mut surviving_records = Vec::new();
    let mut revoked_from_corpus = BTreeSet::new();
    for record in source.records() {
        cancel.check("premise_revocation.filter")?;
        if !record.eligibility.is_eligible() {
            continue;
        }
        let matches_revocation = revoked_ids.contains(record.id.as_str())
            || record
                .provenance_uri
                .as_deref()
                .is_some_and(|uri| revoked_uris.contains(uri))
            || record
                .evidence_group_key
                .as_deref()
                .is_some_and(|group| revoked_groups.contains(group));
        if matches_revocation {
            revoked_from_corpus.insert(record.id.clone());
        } else {
            surviving_records.push(record.clone());
        }
    }

    let prior_ids: BTreeSet<String> = prior.items.iter().map(|item| item.id.clone()).collect();
    let mut invalidated_record_ids: Vec<String> = prior_ids
        .iter()
        .filter(|id| revoked_from_corpus.contains(*id) || revoked_ids.contains(id.as_str()))
        .cloned()
        .collect();
    invalidated_record_ids.sort();
    invalidated_record_ids.dedup();

    let mut next_request = request.selection_request.clone();
    next_request.generation = prior.generation.saturating_add(1);
    let filtered_source = crate::ports::InMemoryRecordSource::new(surviving_records);
    let updated_selection = select_and_explain(
        &next_request,
        &filtered_source,
        clock,
        search,
        digester,
        cancel,
        accountant,
    )?;

    let invalidation_delta = compute_context_delta(
        &prior.snapshot,
        &updated_selection.snapshot,
        next_request.workspace_id.as_deref(),
        digester,
        cancel,
        accountant,
    )?;

    let surviving_record_ids: Vec<String> = updated_selection
        .items
        .iter()
        .map(|item| item.id.clone())
        .collect();

    let mut outcome = TypedEvidenceOutcome::new(
        "premise_invalidation",
        if surviving_record_ids.is_empty() {
            TypedOutcomeStatus::Empty
        } else {
            TypedOutcomeStatus::Observed
        },
        EvidenceCoverageState::Complete,
        if invalidated_record_ids.is_empty() {
            SourceValidityState::Valid
        } else {
            SourceValidityState::Stale
        },
        true,
    )
    .with_run_identity(OutcomeRunIdentity {
        run_id: Some(updated_selection.snapshot.pack_hash.clone()),
        workspace_id: next_request.workspace_id.clone(),
        ..OutcomeRunIdentity::default()
    });
    if !invalidated_record_ids.is_empty() {
        outcome = outcome.with_reason_codes(["premise_revoked_explicit_invalidation"]);
    }

    let receipt = PremiseInvalidationReceipt {
        schema: PREMISE_INVALIDATION_SCHEMA_V1.to_owned(),
        evaluated_at: clock.now_rfc3339(),
        reason: request.reason.clone(),
        invalidated_record_ids,
        surviving_record_ids,
        prior_pack_hash: prior.snapshot.pack_hash.clone(),
        new_pack_hash: updated_selection.snapshot.pack_hash.clone(),
        invalidation_delta,
        updated_selection,
        byte_accounting: accountant.report(),
        outcome,
    };

    let receipt_bytes =
        serde_json::to_vec(&receipt).map_err(|err| DecisionError::InvalidInput {
            message: format!("failed to serialize premise invalidation receipt: {err}"),
        })?;
    accountant.charge(receipt_bytes.len() as u64, "premise_invalidation_receipt")?;
    let mut final_receipt = receipt;
    final_receipt.byte_accounting = accountant.report();
    Ok(final_receipt)
}
