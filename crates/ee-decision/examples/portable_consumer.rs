//! Reproducible standalone consumer example for `ee-decision` (issue #99).
//!
//! Uses ONLY the public `ee_decision` crate interface with zero ambient I/O,
//! zero filesystem reads (fixtures are embedded at compile time), zero env
//! lookups, zero subprocesses, and zero network/model fetches.
//!
//! Run reproducibly with:
//! `cargo run --manifest-path crates/ee-decision/Cargo.toml --locked --example portable_consumer`

#![allow(clippy::unwrap_used, clippy::expect_used)]

use ee_decision::ask::{AskRequest, ask_data_json, validate_ask_wire_json};
use ee_decision::context_delta::{
    ContextDeltaItemSnapshot, ContextDeltaPackSnapshot, decode_context_delta_wire,
};
use ee_decision::memory::{MemoryRecord, RecordEligibility, TrustClass};
use ee_decision::ports::{
    Blake3Digester, ByteAccountant, DecisionClock, FixedByteBudget, FixedClock,
    FlagCancellationToken, InMemoryRecordSource, LexicalSpanSearch, NeverCancelled,
};
use ee_decision::proof::{
    ProofAdmissionRequest, ProofBrokerAdmissionVerdict, ProofLedgerResultStatus,
    ProofRecordFreshness, ProofRunRecord, ProofVerificationStatus, compute_proof_fingerprint_id,
};
use ee_decision::selection::{PremiseRevocationRequest, SelectionRequest};
use ee_decision::sentinel::{MemorySentinelSpec, MemorySentinelState, SentinelObservation};
use ee_decision::{
    DECISION_LIBRARY_VERSION, DECISION_WIRE_SCHEMA_V1, DecisionEngine, DecisionError,
    DecisionWireEnvelope, PINNED_CLI_VERSION, decode_wire_envelope,
};
use serde_json::{Value, json};

const FIXTURE_MANIFEST: &str = include_str!("../fixtures/v0.20.1/manifest.json");
const FIXTURE_SELECTION: &str =
    include_str!("../fixtures/v0.20.1/eligible_selection_and_revocation.json");
const FIXTURE_ASK: &str = include_str!("../fixtures/v0.20.1/ask_and_explanation_parity.json");
const FIXTURE_DELTA: &str = include_str!("../fixtures/v0.20.1/context_delta_wire_v2.json");
const FIXTURE_PROOF_SENTINEL: &str =
    include_str!("../fixtures/v0.20.1/proof_admission_and_sentinels.json");

struct CheckOutcome {
    name: &'static str,
    passed: bool,
    expected: String,
    observed: String,
}

fn main() {
    let manifest: Value = serde_json::from_str(FIXTURE_MANIFEST).expect("manifest JSON");
    let sel_fx: Value = serde_json::from_str(FIXTURE_SELECTION).expect("selection fixture JSON");
    let ask_fx: Value = serde_json::from_str(FIXTURE_ASK).expect("ask fixture JSON");
    let delta_fx: Value = serde_json::from_str(FIXTURE_DELTA).expect("delta fixture JSON");
    let ps_fx: Value = serde_json::from_str(FIXTURE_PROOF_SENTINEL).expect("proof/sentinel JSON");

    let mut checks: Vec<CheckOutcome> = Vec::new();

    // 1. Eligible selection + duplicate evidence collapse + hidden record isolation + revocation.
    {
        let clock = FixedClock::parse_rfc3339(sel_fx["evaluatedAt"].as_str().unwrap()).unwrap();
        let records: Vec<MemoryRecord> =
            serde_json::from_value(sel_fx["records"].clone()).expect("records");
        let source = InMemoryRecordSource::new(records);
        let search = LexicalSpanSearch;
        let digester = Blake3Digester;
        let cancel = NeverCancelled;
        let engine = DecisionEngine::new(&source, &clock, &search, &digester, &cancel);
        let mut budget = FixedByteBudget::default_1mib();

        let sel_req = SelectionRequest {
            query: sel_fx["query"].as_str().unwrap().to_owned(),
            max_items: 10,
            min_score: 0.0,
            generation: 1,
            workspace_id: sel_fx["workspaceId"].as_str().map(ToOwned::to_owned),
            policy_digest: None,
        };
        let report = engine.select(&sel_req, &mut budget).expect("select");
        let selected_ids: Vec<String> = report.items.iter().map(|i| i.id.clone()).collect();
        let expected_ids: Vec<String> =
            serde_json::from_value(sel_fx["expected"]["initialSelectedIds"].clone()).unwrap();
        let report_json = serde_json::to_string(&report).unwrap();
        let hidden_absent = !report_json.contains("HIDDEN_SECRET_COBALT")
            && !report_json.contains("mem_01PORTABLE0000000000000099");

        checks.push(CheckOutcome {
            name: "eligible_selection_duplicate_collapse_and_hidden_isolation",
            passed: selected_ids == expected_ids
                && report.eligible_scanned == 3
                && report.duplicate_evidence_collapsed == 1
                && hidden_absent
                && budget.consumed_bytes() > 0,
            expected: format!(
                "ids={expected_ids:?}, eligible_scanned=3, duplicate_collapsed=1, hidden_absent=true"
            ),
            observed: format!(
                "ids={selected_ids:?}, eligible_scanned={}, duplicate_collapsed={}, hidden_absent={hidden_absent}, consumed_bytes={}",
                report.eligible_scanned,
                report.duplicate_evidence_collapsed,
                budget.consumed_bytes()
            ),
        });

        let rev_req = PremiseRevocationRequest {
            selection_request: sel_req,
            revoked_record_ids: Vec::new(),
            revoked_provenance_uris: Vec::new(),
            revoked_evidence_groups: vec!["grp_cobalt_primary".to_owned()],
            reason: sel_fx["revocation"]["reason"].as_str().unwrap().to_owned(),
        };
        let receipt = engine
            .revoke_premises(&report, &rev_req, &mut budget)
            .expect("revoke_premises");
        let post_revoke_consumed = budget.consumed_bytes();
        let reconstructed = engine
            .apply_delta(&report.snapshot, &receipt.invalidation_delta, &mut budget)
            .expect("apply invalidation delta");
        let post_apply_consumed = budget.consumed_bytes();
        checks.push(CheckOutcome {
            name: "premise_revocation_explicit_invalidation_and_byte_accounting",
            passed: receipt.invalidated_record_ids == vec!["mem_01PORTABLE0000000000000001"]
                && receipt.surviving_record_ids == vec!["mem_01PORTABLE0000000000000003"]
                && reconstructed.pack_hash == receipt.new_pack_hash
                && receipt.byte_accounting.consumed_bytes == post_revoke_consumed
                && receipt.byte_accounting.consumed_bytes + receipt.byte_accounting.remaining_bytes
                    == receipt.byte_accounting.budget_bytes
                && post_apply_consumed > post_revoke_consumed,
            expected:
                "invalidated=[mem_01..0001], surviving=[mem_01..0003], reconstructed digest matches, exact byte accounting across revoke + apply"
                    .to_owned(),
            observed: format!(
                "invalidated={:?}, surviving={:?}, digest_match={}, revoke_consumed_bytes={}, post_apply_consumed_bytes={}",
                receipt.invalidated_record_ids,
                receipt.surviving_record_ids,
                reconstructed.pack_hash == receipt.new_pack_hash,
                receipt.byte_accounting.consumed_bytes,
                post_apply_consumed
            ),
        });
    }

    // 2. Extractive ask answer + hidden record non-interference.
    {
        let clock = FixedClock::parse_rfc3339(ask_fx["evaluatedAt"].as_str().unwrap()).unwrap();
        let records: Vec<MemoryRecord> =
            serde_json::from_value(ask_fx["records"].clone()).expect("ask records");
        let source_with_hidden = InMemoryRecordSource::new(records.clone());
        let source_without_hidden = InMemoryRecordSource::new(
            records
                .into_iter()
                .filter(|r| r.eligibility == RecordEligibility::Eligible)
                .collect(),
        );
        let search = LexicalSpanSearch;
        let digester = Blake3Digester;
        let cancel = NeverCancelled;
        let ask_req = AskRequest {
            question: ask_fx["question"].as_str().unwrap().to_owned(),
            min_confidence: ask_fx["minConfidence"].as_f64().unwrap() as f32,
            max_evidence: ask_fx["maxEvidence"].as_u64().unwrap() as usize,
            require_confidence: None,
            workspace_id: None,
        };
        let mut b1 = FixedByteBudget::default_1mib();
        let mut b2 = FixedByteBudget::default_1mib();
        let r1 = DecisionEngine::new(&source_with_hidden, &clock, &search, &digester, &cancel)
            .ask(&ask_req, &mut b1)
            .expect("ask with hidden");
        let r2 = DecisionEngine::new(&source_without_hidden, &clock, &search, &digester, &cancel)
            .ask(&ask_req, &mut b2)
            .expect("ask without hidden");
        let j1 = ask_data_json(&r1);
        let j2 = ask_data_json(&r2);
        let wire_ok = validate_ask_wire_json(&j1).is_ok();
        checks.push(CheckOutcome {
            name: "ask_extractiveness_and_ineligible_non_interference",
            passed: j1 == j2
                && wire_ok
                && !r1.abstained
                && r1.candidates_scanned == 2
                && b1.consumed_bytes() == b2.consumed_bytes()
                && !j1
                    .to_string()
                    .contains("INELIGIBLE_XENON_SENTINEL_SECRET_777"),
            expected:
                "byte-identical ee.ask.v1 JSON with or without hidden record, candidatesScanned=2"
                    .to_owned(),
            observed: format!(
                "json_equal={}, abstained={}, candidatesScanned={}, consumed_equal={}",
                j1 == j2,
                r1.abstained,
                r1.candidates_scanned,
                b1.consumed_bytes() == b2.consumed_bytes()
            ),
        });
    }

    // 3. Stale proof, sentinel state, insufficient byte budget, cancellation, unknown wire version.
    {
        let clock = FixedClock::parse_rfc3339(ps_fx["evaluatedAt"].as_str().unwrap()).unwrap();
        let search = LexicalSpanSearch;
        let digester = Blake3Digester;
        let cancel = NeverCancelled;
        let ws_id = ps_fx["workspaceId"].as_str().unwrap();
        let cmd_class = ps_fx["commandClass"].as_str().unwrap();
        let cmd_hash = ps_fx["commandHash"].as_str().unwrap();
        let cur_src = ps_fx["currentSourceHash"].as_str().unwrap();
        let stale_src = ps_fx["staleSourceHash"].as_str().unwrap();
        let fp = compute_proof_fingerprint_id(ws_id, cmd_class, cmd_hash, cur_src, true, &digester);
        let stale_proof = ProofRunRecord {
            run_id: "run_stale_01".to_owned(),
            fingerprint_id: fp,
            command_hash: cmd_hash.to_owned(),
            source_hash: stale_src.to_owned(),
            status: ProofVerificationStatus::Passed,
            required_remote: true,
            fallback_detected: false,
            recorded_at: "2027-06-15T10:00:00Z".to_owned(),
            valid_until: Some("2027-06-15T11:00:00Z".to_owned()),
            owner_id: None,
        };
        let sentinels: Vec<MemorySentinelSpec> =
            serde_json::from_value(ps_fx["sentinels"].clone()).unwrap();
        let observations: Vec<SentinelObservation> =
            serde_json::from_value(ps_fx["observations"].clone()).unwrap();
        let source = InMemoryRecordSource::new(vec![
            MemoryRecord::eligible(
                "mem_01SENT00000000000000000001",
                "Policy sentinel record",
                0.9,
                TrustClass::HumanExplicit,
            ),
            MemoryRecord::eligible(
                "mem_01SENT00000000000000000099",
                "HIDDEN_SENTINEL_RECORD",
                1.0,
                TrustClass::HumanExplicit,
            )
            .with_eligibility(RecordEligibility::Hidden),
        ])
        .with_sentinels(sentinels)
        .with_proof_records(vec![stale_proof]);

        let engine = DecisionEngine::new(&source, &clock, &search, &digester, &cancel);
        let mut budget = FixedByteBudget::default_1mib();

        let proof_eval = engine
            .evaluate_proof_admission(
                &ProofAdmissionRequest {
                    workspace_id: ws_id.to_owned(),
                    command_class: cmd_class.to_owned(),
                    command_hash: cmd_hash.to_owned(),
                    source_hash: cur_src.to_owned(),
                    required_remote: true,
                    requested_run_id: None,
                    require_fresh_reuse: false,
                },
                &mut budget,
            )
            .expect("stale proof evaluation");
        checks.push(CheckOutcome {
            name: "stale_proof_never_reused_or_verified",
            passed: proof_eval.admission_verdict == ProofBrokerAdmissionVerdict::DispatchAllowed
                && proof_eval.ledger_status == ProofLedgerResultStatus::Stale
                && proof_eval.freshness == ProofRecordFreshness::Stale
                && !proof_eval.outcome.verified,
            expected: "DispatchAllowed + Stale + verified=false".to_owned(),
            observed: format!(
                "{:?} + {:?} + verified={}",
                proof_eval.admission_verdict, proof_eval.ledger_status, proof_eval.outcome.verified
            ),
        });

        let sentinel_evals = engine
            .evaluate_sentinels(&observations, &mut budget)
            .expect("sentinel evaluation");
        let states: Vec<(&str, MemorySentinelState)> = sentinel_evals
            .iter()
            .map(|s| (s.sentinel_id.as_str(), s.state))
            .collect();
        checks.push(CheckOutcome {
            name: "sentinel_states_evaluated_with_hidden_excluded",
            passed: states
                == vec![
                    ("sent_drifted_03", MemorySentinelState::Drifted),
                    ("sent_fresh_01", MemorySentinelState::Fresh),
                    ("sent_stale_02", MemorySentinelState::Stale),
                ],
            expected: "[(\"sent_drifted_03\", Drifted), (\"sent_fresh_01\", Fresh), (\"sent_stale_02\", Stale)] (hidden sentinel omitted)".to_owned(),
            observed: format!("{states:?}"),
        });

        let mut tiny_budget = FixedByteBudget::new(8);
        let budget_err = engine
            .evaluate_sentinels(&observations, &mut tiny_budget)
            .expect_err("tiny budget must fail");
        checks.push(CheckOutcome {
            name: "insufficient_byte_budget_refusal",
            passed: matches!(budget_err, DecisionError::InsufficientByteBudget(_))
                && !budget_err.to_string().contains("HIDDEN_SENTINEL_RECORD"),
            expected: "InsufficientByteBudget without leaking hidden records".to_owned(),
            observed: budget_err.to_string(),
        });

        let cancelled = FlagCancellationToken::new(true, Some("deadline_exceeded".to_owned()));
        let cancelled_engine = DecisionEngine::new(&source, &clock, &search, &digester, &cancelled);
        let cancel_err = cancelled_engine
            .evaluate_sentinels(&observations, &mut budget)
            .expect_err("cancelled evaluation must fail");
        checks.push(CheckOutcome {
            name: "cooperative_cancellation_refusal",
            passed: matches!(cancel_err, DecisionError::Cancelled { .. }),
            expected: "Cancelled".to_owned(),
            observed: cancel_err.to_string(),
        });

        let bad_delta_str = delta_fx["unknownWirePayload"].to_string();
        let unknown_delta_err =
            decode_context_delta_wire(&bad_delta_str).expect_err("unknown delta wire version");
        let unknown_env_err =
            decode_wire_envelope::<Value>(r#"{"schema":"ee.decision.v99","payload":{}}"#)
                .expect_err("unknown envelope wire version");
        checks.push(CheckOutcome {
            name: "unknown_wire_version_refusal",
            passed: matches!(unknown_delta_err, DecisionError::UnknownWireVersion { .. })
                && matches!(unknown_env_err, DecisionError::UnknownWireVersion { .. }),
            expected: "UnknownWireVersion for both context-delta and decision envelope".to_owned(),
            observed: format!("delta={unknown_delta_err}; env={unknown_env_err}"),
        });

        // Wrap a canonical snapshot in ee.decision.v1 wire envelope and roundtrip.
        let prior_items: Vec<ContextDeltaItemSnapshot> =
            serde_json::from_value(delta_fx["priorItems"].clone()).unwrap();
        let snap = ContextDeltaPackSnapshot::new_canonical(
            4,
            128,
            32,
            prior_items,
            delta_fx["policyDigest"].as_str().map(ToOwned::to_owned),
            &digester,
        );
        let wrapped = DecisionWireEnvelope::wrap(clock.now_rfc3339(), snap, &digester, &mut budget)
            .expect("wrap envelope");
        let decoded: DecisionWireEnvelope<ContextDeltaPackSnapshot> =
            decode_wire_envelope(&serde_json::to_string(&wrapped).unwrap())
                .expect("decode envelope");
        checks.push(CheckOutcome {
            name: "decision_wire_v1_envelope_roundtrip",
            passed: decoded == wrapped && decoded.schema == DECISION_WIRE_SCHEMA_V1,
            expected: "exact roundtrip on ee.decision.v1".to_owned(),
            observed: format!("schema={} equal={}", decoded.schema, decoded == wrapped),
        });
    }

    let passed = checks.iter().filter(|c| c.passed).count();
    let failed = checks.iter().filter(|c| !c.passed).count();
    let unrun = 0usize;

    let summary = json!({
        "schema": DECISION_WIRE_SCHEMA_V1,
        "pinnedCliVersion": PINNED_CLI_VERSION,
        "libraryVersion": DECISION_LIBRARY_VERSION,
        "fixtureManifestSchema": manifest["schema"],
        "counts": {
            "passed": passed,
            "failed": failed,
            "unrun": unrun,
        },
        "checks": checks.iter().map(|c| json!({
            "name": c.name,
            "passed": c.passed,
            "expected": c.expected,
            "observed": c.observed,
        })).collect::<Vec<_>>(),
    });
    println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    assert_eq!(failed, 0, "one or more portable consumer checks failed");
}
