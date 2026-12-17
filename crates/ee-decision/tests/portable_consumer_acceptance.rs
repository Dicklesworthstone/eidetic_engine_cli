//! Standalone integration tests exercising ONLY the public `ee-decision`
//! library interface against its versioned `v0.20.1` wire fixtures, plus a
//! static anti-ambient-I/O source audit of `crates/ee-decision/src/*.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::PathBuf;

use ee_decision::ask::{AskRequest, ask_data_json, validate_ask_wire_json};
use ee_decision::context_delta::{
    ContextDeltaItemSnapshot, ContextDeltaPackSnapshot, decode_context_delta_wire,
};
use ee_decision::memory::{MemoryRecord, RecordEligibility, TrustClass, ValidityWindow};
use ee_decision::outcomes::{EvidenceCoverageState, SourceValidityState, TypedOutcomeStatus};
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
    DECISION_WIRE_SCHEMA_V1, DecisionEngine, DecisionError, DecisionWireEnvelope,
    FIXTURE_MANIFEST_SCHEMA_V1, PINNED_CLI_VERSION, decode_wire_envelope,
};
use serde_json::Value;

fn fixture_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/v0.20.1")
        .join(rel)
}

fn load_fixture(rel: &str) -> Value {
    let raw = fs::read_to_string(fixture_path(rel)).expect("read versioned fixture");
    serde_json::from_str(&raw).expect("parse fixture JSON")
}

#[test]
fn versioned_v0_20_1_fixture_manifest_is_complete_and_valid() {
    let manifest = load_fixture("manifest.json");
    assert_eq!(manifest["schema"], FIXTURE_MANIFEST_SCHEMA_V1);
    assert_eq!(manifest["cliVersion"], PINNED_CLI_VERSION);
    assert_eq!(manifest["wireSchema"], DECISION_WIRE_SCHEMA_V1);
    let fixtures = manifest["fixtures"].as_array().expect("fixtures array");
    assert_eq!(fixtures.len(), 4);
    for entry in fixtures {
        let rel = entry["path"].as_str().expect("fixture path");
        let parsed = load_fixture(rel);
        assert_eq!(parsed["schema"], DECISION_WIRE_SCHEMA_V1);
        assert_eq!(parsed["cliVersion"], PINNED_CLI_VERSION);
    }
}

#[test]
fn selection_deduplicates_evidence_hides_ineligible_and_revokes_premise_with_exact_bytes() {
    let fx = load_fixture("eligible_selection_and_revocation.json");
    let clock = FixedClock::parse_rfc3339(fx["evaluatedAt"].as_str().unwrap()).unwrap();
    let records: Vec<MemoryRecord> = serde_json::from_value(fx["records"].clone()).unwrap();
    let eligible_only: Vec<MemoryRecord> = records
        .iter()
        .filter(|r| r.eligibility.is_eligible())
        .cloned()
        .collect();

    let source_with_hidden = InMemoryRecordSource::new(records);
    let source_clean = InMemoryRecordSource::new(eligible_only);
    let search = LexicalSpanSearch;
    let digester = Blake3Digester;
    let cancel = NeverCancelled;

    let req = SelectionRequest {
        query: fx["query"].as_str().unwrap().to_owned(),
        max_items: 10,
        min_score: 0.0,
        generation: 1,
        workspace_id: fx["workspaceId"].as_str().map(ToOwned::to_owned),
        policy_digest: None,
    };

    let mut budget_hidden = FixedByteBudget::default_1mib();
    let mut budget_clean = FixedByteBudget::default_1mib();
    let report_hidden =
        DecisionEngine::new(&source_with_hidden, &clock, &search, &digester, &cancel)
            .select(&req, &mut budget_hidden)
            .unwrap();
    let report_clean = DecisionEngine::new(&source_clean, &clock, &search, &digester, &cancel)
        .select(&req, &mut budget_clean)
        .unwrap();

    // Hidden record MUST NOT alter ranking, scores, counts, digest, explanations, or byte accounting!
    assert_eq!(report_hidden, report_clean);
    assert_eq!(budget_hidden.report(), budget_clean.report());
    assert_eq!(report_hidden.eligible_scanned, 3);
    assert_eq!(report_hidden.duplicate_evidence_collapsed, 1);
    let ids: Vec<String> = report_hidden.items.iter().map(|i| i.id.clone()).collect();
    assert_eq!(
        ids,
        vec![
            "mem_01PORTABLE0000000000000001",
            "mem_01PORTABLE0000000000000003"
        ]
    );
    let serialized = serde_json::to_string(&report_hidden).unwrap();
    for forbidden in fx["expected"]["forbiddenTokens"].as_array().unwrap() {
        assert!(!serialized.contains(forbidden.as_str().unwrap()));
    }

    // Revoke primary evidence group -> explicit invalidation + verified delta + exact byte accounting.
    let rev_req = PremiseRevocationRequest {
        selection_request: req,
        revoked_record_ids: Vec::new(),
        revoked_provenance_uris: Vec::new(),
        revoked_evidence_groups: vec!["grp_cobalt_primary".to_owned()],
        reason: fx["revocation"]["reason"].as_str().unwrap().to_owned(),
    };
    let receipt = DecisionEngine::new(&source_with_hidden, &clock, &search, &digester, &cancel)
        .revoke_premises(&report_hidden, &rev_req, &mut budget_hidden)
        .unwrap();
    assert_eq!(
        receipt.invalidated_record_ids,
        vec!["mem_01PORTABLE0000000000000001"]
    );
    assert_eq!(
        receipt.surviving_record_ids,
        vec!["mem_01PORTABLE0000000000000003"]
    );
    assert_eq!(
        receipt.invalidation_delta.data.items.removed,
        vec!["mem_01PORTABLE0000000000000001"]
    );
    assert_eq!(receipt.prior_pack_hash, report_hidden.snapshot.pack_hash);
    assert_eq!(
        receipt.new_pack_hash,
        receipt.updated_selection.snapshot.pack_hash
    );
    assert_ne!(receipt.prior_pack_hash, receipt.new_pack_hash);
    assert_eq!(
        receipt.byte_accounting.consumed_bytes,
        budget_hidden.consumed_bytes()
    );

    // Apply invalidation delta locally and verify canonical blake3:v1 digest matches.
    let reconstructed =
        DecisionEngine::new(&source_with_hidden, &clock, &search, &digester, &cancel)
            .apply_delta(
                &report_hidden.snapshot,
                &receipt.invalidation_delta,
                &mut budget_hidden,
            )
            .unwrap();
    assert_eq!(reconstructed, receipt.updated_selection.snapshot);
}

#[test]
fn ineligible_record_never_affects_ask_ranking_counts_explanations_or_error_text() {
    let fx = load_fixture("ask_and_explanation_parity.json");
    let clock = FixedClock::parse_rfc3339(fx["evaluatedAt"].as_str().unwrap()).unwrap();
    let records: Vec<MemoryRecord> = serde_json::from_value(fx["records"].clone()).unwrap();
    let eligible_only: Vec<MemoryRecord> = records
        .iter()
        .filter(|r| r.eligibility.is_eligible())
        .cloned()
        .collect();

    // Also inject a malformed hidden record (NaN confidence, same ID as eligible, expired window)
    // to prove even malformed hidden records NEVER alter error paths or error text!
    let mut records_with_hostile_hidden = records.clone();
    records_with_hostile_hidden.push(
        MemoryRecord::eligible(
            "mem_01XENON0000000000000000001",
            "HOSTILE_HIDDEN_COLLISION_SECRET_666",
            f32::NAN,
            TrustClass::HumanExplicit,
        )
        .with_eligibility(RecordEligibility::Hidden),
    );
    records_with_hostile_hidden.push(
        MemoryRecord::eligible(
            "mem_01XENON_EXPIRED_0000000001",
            "EXPIRED_RECORD_SECRET_555 verifies xenon artifact integrity before deployment.",
            1.0,
            TrustClass::HumanExplicit,
        )
        .with_validity(ValidityWindow {
            valid_from: None,
            valid_to: Some("2026-01-01T00:00:00Z".to_owned()),
        }),
    );

    let search = LexicalSpanSearch;
    let digester = Blake3Digester;
    let cancel = NeverCancelled;
    let req = AskRequest {
        question: fx["question"].as_str().unwrap().to_owned(),
        min_confidence: fx["minConfidence"].as_f64().unwrap() as f32,
        max_evidence: fx["maxEvidence"].as_u64().unwrap() as usize,
        require_confidence: None,
        workspace_id: None,
    };

    let mut b_clean = FixedByteBudget::default_1mib();
    let mut b_hostile = FixedByteBudget::default_1mib();
    let clean_report = DecisionEngine::new(
        &InMemoryRecordSource::new(eligible_only),
        &clock,
        &search,
        &digester,
        &cancel,
    )
    .ask(&req, &mut b_clean)
    .unwrap();
    let hostile_report = DecisionEngine::new(
        &InMemoryRecordSource::new(records_with_hostile_hidden.clone()),
        &clock,
        &search,
        &digester,
        &cancel,
    )
    .ask(&req, &mut b_hostile)
    .unwrap();

    let clean_json = ask_data_json(&clean_report);
    let hostile_json = ask_data_json(&hostile_report);
    assert_eq!(clean_json, hostile_json);
    assert_eq!(b_clean.report(), b_hostile.report());
    assert!(validate_ask_wire_json(&hostile_json).is_ok());
    assert!(hostile_report.validate_extractiveness(&records).is_ok());
    assert_eq!(hostile_report.candidates_scanned, 2);

    // Even on error (insufficient byte budget), error text MUST be identical and leak nothing!
    let mut tiny_clean = FixedByteBudget::new(16);
    let mut tiny_hostile = FixedByteBudget::new(16);
    let err_clean = DecisionEngine::new(
        &InMemoryRecordSource::new(
            records
                .iter()
                .filter(|r| r.eligibility.is_eligible())
                .cloned()
                .collect(),
        ),
        &clock,
        &search,
        &digester,
        &cancel,
    )
    .ask(&req, &mut tiny_clean)
    .unwrap_err();
    let err_hostile = DecisionEngine::new(
        &InMemoryRecordSource::new(records_with_hostile_hidden),
        &clock,
        &search,
        &digester,
        &cancel,
    )
    .ask(&req, &mut tiny_hostile)
    .unwrap_err();
    assert_eq!(err_clean, err_hostile);
    assert_eq!(err_clean.to_string(), err_hostile.to_string());
    assert!(!err_hostile.to_string().contains("HOSTILE_HIDDEN"));
    assert!(!err_hostile.to_string().contains("INELIGIBLE_XENON"));
}

#[test]
fn exercises_stale_proof_sentinels_budget_cancellation_and_unknown_wire_version() {
    let ps_fx = load_fixture("proof_admission_and_sentinels.json");
    let delta_fx = load_fixture("context_delta_wire_v2.json");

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

    let stale_record = ProofRunRecord {
        run_id: "run_stale_01".to_owned(),
        fingerprint_id: fp.clone(),
        command_hash: cmd_hash.to_owned(),
        source_hash: stale_src.to_owned(),
        status: ProofVerificationStatus::Passed,
        required_remote: true,
        fallback_detected: false,
        recorded_at: "2027-06-15T10:00:00Z".to_owned(),
        valid_until: Some("2027-06-15T11:00:00Z".to_owned()),
        owner_id: None,
    };
    let fresh_passing = ProofRunRecord {
        run_id: "run_fresh_02".to_owned(),
        fingerprint_id: fp.clone(),
        command_hash: cmd_hash.to_owned(),
        source_hash: cur_src.to_owned(),
        status: ProofVerificationStatus::Passed,
        required_remote: true,
        fallback_detected: false,
        recorded_at: "2027-06-15T11:50:00Z".to_owned(),
        valid_until: Some("2027-06-15T13:00:00Z".to_owned()),
        owner_id: None,
    };
    let fallback_record = ProofRunRecord {
        run_id: "run_fallback_03".to_owned(),
        fingerprint_id: fp,
        command_hash: cmd_hash.to_owned(),
        source_hash: cur_src.to_owned(),
        status: ProofVerificationStatus::FallbackDetected,
        required_remote: true,
        fallback_detected: true,
        recorded_at: "2027-06-15T11:55:00Z".to_owned(),
        valid_until: Some("2027-06-15T13:00:00Z".to_owned()),
        owner_id: None,
    };

    let mut budget = FixedByteBudget::default_1mib();
    let req = ProofAdmissionRequest {
        workspace_id: ws_id.to_owned(),
        command_class: cmd_class.to_owned(),
        command_hash: cmd_hash.to_owned(),
        source_hash: cur_src.to_owned(),
        required_remote: true,
        requested_run_id: None,
        require_fresh_reuse: false,
    };

    // Stale proof -> DispatchAllowed + Stale + verified=false (and StaleProof error under require_fresh_reuse).
    let stale_src_store = InMemoryRecordSource::default().with_proof_records(vec![stale_record]);
    let stale_eval = DecisionEngine::new(&stale_src_store, &clock, &search, &digester, &cancel)
        .evaluate_proof_admission(&req, &mut budget)
        .unwrap();
    assert_eq!(
        stale_eval.admission_verdict,
        ProofBrokerAdmissionVerdict::DispatchAllowed
    );
    assert_eq!(stale_eval.ledger_status, ProofLedgerResultStatus::Stale);
    assert_eq!(stale_eval.freshness, ProofRecordFreshness::Stale);
    assert_eq!(stale_eval.outcome.status, TypedOutcomeStatus::StaleSource);
    assert_eq!(
        stale_eval.outcome.source_validity,
        SourceValidityState::Stale
    );
    assert!(!stale_eval.outcome.verified);

    let strict_stale_err =
        DecisionEngine::new(&stale_src_store, &clock, &search, &digester, &cancel)
            .evaluate_proof_admission(
                &ProofAdmissionRequest {
                    require_fresh_reuse: true,
                    ..req.clone()
                },
                &mut budget,
            )
            .unwrap_err();
    assert!(matches!(strict_stale_err, DecisionError::StaleProof { .. }));

    // Fresh passing proof -> Reuse + VerifiedPassing + verified=true.
    let fresh_store = InMemoryRecordSource::default().with_proof_records(vec![fresh_passing]);
    let fresh_eval = DecisionEngine::new(&fresh_store, &clock, &search, &digester, &cancel)
        .evaluate_proof_admission(&req, &mut budget)
        .unwrap();
    assert_eq!(
        fresh_eval.admission_verdict,
        ProofBrokerAdmissionVerdict::Reuse
    );
    assert_eq!(
        fresh_eval.ledger_status,
        ProofLedgerResultStatus::VerifiedPassing
    );
    assert_eq!(fresh_eval.outcome.status, TypedOutcomeStatus::Verified);
    assert_eq!(fresh_eval.outcome.coverage, EvidenceCoverageState::Complete);
    assert!(fresh_eval.outcome.verified);

    // Local fallback on remote-required gate -> FallbackNotAdmissible + UnusableFallback + verified=false.
    let fb_store = InMemoryRecordSource::default().with_proof_records(vec![fallback_record]);
    let fb_eval = DecisionEngine::new(&fb_store, &clock, &search, &digester, &cancel)
        .evaluate_proof_admission(&req, &mut budget)
        .unwrap();
    assert_eq!(
        fb_eval.admission_verdict,
        ProofBrokerAdmissionVerdict::FallbackNotAdmissible
    );
    assert_eq!(
        fb_eval.ledger_status,
        ProofLedgerResultStatus::UnusableFallback
    );
    assert!(!fb_eval.outcome.verified);

    // Sentinels: Fresh, Stale, Drifted evaluated; hidden memory's sentinel excluded.
    let sentinels: Vec<MemorySentinelSpec> =
        serde_json::from_value(ps_fx["sentinels"].clone()).unwrap();
    let observations: Vec<SentinelObservation> =
        serde_json::from_value(ps_fx["observations"].clone()).unwrap();
    let sentinel_store = InMemoryRecordSource::new(vec![
        MemoryRecord::eligible(
            "mem_01SENT00000000000000000001",
            "Active sentinel target",
            0.9,
            TrustClass::HumanExplicit,
        ),
        MemoryRecord::eligible(
            "mem_01SENT00000000000000000099",
            "Hidden sentinel target",
            1.0,
            TrustClass::HumanExplicit,
        )
        .with_eligibility(RecordEligibility::Hidden),
    ])
    .with_sentinels(sentinels);
    let s_evals = DecisionEngine::new(&sentinel_store, &clock, &search, &digester, &cancel)
        .evaluate_sentinels(&observations, &mut budget)
        .unwrap();
    let observed_sentinels: Vec<(&str, MemorySentinelState)> = s_evals
        .iter()
        .map(|s| (s.sentinel_id.as_str(), s.state))
        .collect();
    assert_eq!(
        observed_sentinels,
        vec![
            ("sent_drifted_03", MemorySentinelState::Drifted),
            ("sent_fresh_01", MemorySentinelState::Fresh),
            ("sent_stale_02", MemorySentinelState::Stale),
        ]
    );

    // Insufficient byte budget -> fails closed cleanly.
    let mut tiny = FixedByteBudget::new(4);
    let budget_err = DecisionEngine::new(&fresh_store, &clock, &search, &digester, &cancel)
        .evaluate_proof_admission(&req, &mut tiny)
        .unwrap_err();
    assert!(matches!(
        budget_err,
        DecisionError::InsufficientByteBudget(_)
    ));

    // Cancellation -> fails closed before performing work.
    let cancelled = FlagCancellationToken::new(true, Some("caller_aborted".to_owned()));
    let cancel_err = DecisionEngine::new(&fresh_store, &clock, &search, &digester, &cancelled)
        .evaluate_proof_admission(&req, &mut budget)
        .unwrap_err();
    assert!(matches!(cancel_err, DecisionError::Cancelled { .. }));

    // Unknown wire versions -> rejected cleanly across delta, ask, and decision envelope.
    let unknown_delta =
        decode_context_delta_wire(&delta_fx["unknownWirePayload"].to_string()).unwrap_err();
    assert!(matches!(
        unknown_delta,
        DecisionError::UnknownWireVersion { .. }
    ));
    let unknown_ask =
        validate_ask_wire_json(&serde_json::json!({"schema": "ee.ask.v99"})).unwrap_err();
    assert!(matches!(
        unknown_ask,
        DecisionError::UnknownWireVersion { .. }
    ));
    let unknown_env =
        decode_wire_envelope::<Value>(r#"{"schema":"ee.decision.v42","payload":{}}"#).unwrap_err();
    assert!(matches!(
        unknown_env,
        DecisionError::UnknownWireVersion { .. }
    ));

    // Context-delta v2 compute + wire encode + decode + apply roundtrip.
    let prior_items: Vec<ContextDeltaItemSnapshot> =
        serde_json::from_value(delta_fx["priorItems"].clone()).unwrap();
    let new_items: Vec<ContextDeltaItemSnapshot> =
        serde_json::from_value(delta_fx["newItems"].clone()).unwrap();
    let policy = delta_fx["policyDigest"].as_str().map(ToOwned::to_owned);
    let prior_snap =
        ContextDeltaPackSnapshot::new_canonical(4, 180, 45, prior_items, policy.clone(), &digester);
    let new_snap =
        ContextDeltaPackSnapshot::new_canonical(5, 190, 48, new_items, policy, &digester);
    let engine = DecisionEngine::new(&fresh_store, &clock, &search, &digester, &cancel);
    let delta_env = engine
        .compute_delta(
            &prior_snap,
            &new_snap,
            Some("wsp_portable_delta_v2"),
            &mut budget,
        )
        .unwrap();
    let wire_json = serde_json::to_string(&delta_env).unwrap();
    let decoded_delta = decode_context_delta_wire(&wire_json).unwrap();
    let applied = engine
        .apply_delta(&prior_snap, &decoded_delta, &mut budget)
        .unwrap();
    assert_eq!(applied, new_snap);

    let wrapped =
        DecisionWireEnvelope::wrap(clock.now_rfc3339(), decoded_delta, &digester, &mut budget)
            .unwrap();
    assert_eq!(wrapped.schema, DECISION_WIRE_SCHEMA_V1);
}

#[test]
fn decision_library_source_tree_contains_zero_ambient_io_or_host_discovery() {
    let src_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let forbidden_tokens = [
        "std::fs",
        "std::env",
        "std::process",
        "std::net",
        "SystemTime::now",
        "Instant::now",
        "Utc::now",
        "Command::new",
        "reqwest",
        "fsqlite",
        "rusqlite",
        "frankensearch",
        "tokio",
    ];
    let mut scanned_files = 0usize;
    for entry in fs::read_dir(&src_dir).expect("read crates/ee-decision/src") {
        let path = entry.expect("dir entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("rs") {
            continue;
        }
        scanned_files += 1;
        let text = fs::read_to_string(&path).expect("read rs file");
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("//") {
                continue;
            }
            for token in forbidden_tokens {
                assert!(
                    !trimmed.contains(token),
                    "forbidden ambient I/O or host dependency token `{token}` found in {}: {trimmed}",
                    path.display()
                );
            }
        }
    }
    assert!(
        scanned_files >= 9,
        "expected all decision library source modules to be audited; scanned {scanned_files}"
    );
}
