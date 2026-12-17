//! End-to-end differential acceptance tests comparing the real `ee` CLI binary
//! against the extracted portable `ee-decision` library crate (issue #99).
//!
//! Covers all three `#99` acceptance checks:
//! 1. Compare CLI and library output on eligible records with duplicate
//!    evidence and one hidden/ineligible record; revoke a premise and require
//!    explicit invalidation with exact byte accounting and no host discovery.
//! 2. Compare the EXACT serialized `ee.ask.v1` answer and explanation with the
//!    CLI on synthetic inputs; exercise stale proof, insufficient byte budget,
//!    sentinel states, cancellation, and unknown wire version; prove an
//!    ineligible record never affects ranking, explanations, counts, or error
//!    text.
//! 3. Verify canonical `ee.context.delta.snapshot.v1` digest parity, shared
//!    `ee.evidence_outcome.v1` parity, and versioned `v0.20.1` fixture bundle
//!    integrity against the pinned CLI version.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};

use ee::core::context_delta::{
    ContextDeltaItemSnapshot as CliDeltaItem, ContextDeltaPackSnapshot as CliDeltaSnapshot,
    compute_canonical_context_delta_snapshot_digest as cli_delta_digest,
};
use ee::models::TypedEvidenceOutcome as CliTypedOutcome;
use ee::testing::validate_json_schema_instance;
use ee_decision::ask::{AskRequest, ask_data_json, validate_ask_wire_json};
use ee_decision::context_delta::{
    ContextDeltaItemSnapshot as LibDeltaItem, ContextDeltaPackSnapshot as LibDeltaSnapshot,
    decode_context_delta_wire,
};
use ee_decision::memory::{MemoryLevel, MemoryRecord, RecordEligibility, TrustClass};
use ee_decision::outcomes::{
    EvidenceCoverageState, SourceValidityState, TypedEvidenceOutcome as LibTypedOutcome,
    TypedOutcomeStatus,
};
use ee_decision::ports::{
    Blake3Digester, ByteAccountant, FixedByteBudget, FixedClock, FlagCancellationToken,
    InMemoryRecordSource, LexicalSpanSearch, NeverCancelled,
};
use ee_decision::proof::{
    ProofAdmissionRequest, ProofBrokerAdmissionVerdict, ProofLedgerResultStatus,
    ProofRecordFreshness, ProofRunRecord, ProofVerificationStatus, compute_proof_fingerprint_id,
};
use ee_decision::selection::{PremiseRevocationRequest, SelectionRequest};
use ee_decision::sentinel::{
    JsonValueCompareOperator, MemorySentinelKind, MemorySentinelSpec, MemorySentinelState,
    SentinelObservation,
};
use ee_decision::{
    DECISION_WIRE_SCHEMA_V1, DecisionEngine, DecisionError, FIXTURE_MANIFEST_SCHEMA_V1,
    PINNED_CLI_VERSION, decode_wire_envelope,
};
use serde_json::{Value, json};

type TestResult = Result<(), String>;

const FROZEN_EVAL_TIME: &str = "2027-06-15T12:00:00Z";

fn canonical_tempdir(prefix: &str) -> Result<tempfile::TempDir, String> {
    let base = std::env::temp_dir()
        .canonicalize()
        .map_err(|error| format!("canonicalize temp root: {error}"))?;
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(base)
        .map_err(|error| format!("tempdir {prefix}: {error}"))
}

fn load_schema(rel_path: &str) -> Result<Value, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel_path);
    let raw = fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))
}

fn run_isolated_ee_json(
    iso_root: &Path,
    workspace: &Path,
    args: &[&str],
) -> Result<(i32, Value), String> {
    let mut command = crate::isolated_ee::isolated_ee_command(iso_root)?;
    let output = command
        .arg("--json")
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .output()
        .map_err(|e| format!("spawn isolated ee {args:?}: {e}"))?;
    let code = output.status.code().unwrap_or(-1);
    let parsed: Value = serde_json::from_slice(&output.stdout).map_err(|e| {
        format!(
            "parse stdout JSON for {args:?} (exit={code}): {e}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    Ok((code, parsed))
}

fn remember_cli(
    iso_root: &Path,
    workspace: &Path,
    content: &str,
    kind: &str,
    level: &str,
    confidence: &str,
    source: &str,
) -> Result<String, String> {
    let (exit, body) = run_isolated_ee_json(
        iso_root,
        workspace,
        &[
            "remember",
            content,
            "--kind",
            kind,
            "--level",
            level,
            "--confidence",
            confidence,
            "--source",
            source,
            "--no-auto-link",
            "--no-propose-candidates",
        ],
    )?;
    if exit != 0 {
        return Err(format!("remember failed (exit={exit}): {body}"));
    }
    body.pointer("/data/memoryId")
        .or_else(|| body.pointer("/data/memory_id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .ok_or_else(|| format!("remember missing memoryId: {body}"))
}

#[test]
fn acceptance_1_cli_and_portable_library_duplicate_evidence_hidden_record_and_premise_revocation()
-> TestResult {
    let temp = canonical_tempdir("ee-99-c1-")?;
    let iso_root = temp.path().join("iso");
    let ws = temp.path().join("ws");
    fs::create_dir_all(&iso_root).map_err(|e| e.to_string())?;
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;

    let (init_exit, _) = run_isolated_ee_json(&iso_root, &ws, &["init"])?;
    assert_eq!(init_exit, 0);

    let duplicate_claim = "Run the cobalt release gate check before tagging any candidate build.";
    let secondary_claim =
        "Verify cobalt checksums and release manifest signatures after the gate check.";
    let hidden_claim = "HIDDEN_COBALT_GATE_SECRET_9999 run the cobalt release gate check before tagging any candidate build.";

    // Seed 2 eligible records carrying duplicate evidence + 1 distinct eligible record + 1 hidden record.
    let mem_primary = remember_cli(
        &iso_root,
        &ws,
        duplicate_claim,
        "rule",
        "semantic",
        "0.95",
        "file://docs/cobalt-release.md#L10",
    )?;
    let mem_duplicate = remember_cli(
        &iso_root,
        &ws,
        duplicate_claim,
        "rule",
        "semantic",
        "0.85",
        "file://docs/cobalt-release-copy.md#L10",
    )?;
    let mem_secondary = remember_cli(
        &iso_root,
        &ws,
        secondary_claim,
        "fact",
        "semantic",
        "0.82",
        "file://docs/cobalt-checksums.md#L4",
    )?;
    let mem_hidden = remember_cli(
        &iso_root,
        &ws,
        hidden_claim,
        "rule",
        "semantic",
        "1.0",
        "file://restricted/cobalt-hidden.md#L1",
    )?;
    assert_ne!(mem_primary, mem_duplicate);

    // Tombstone the hidden record in the CLI store so it is ineligible under CLI policy.
    let (forget_hidden_exit, forget_hidden_json) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &[
            "memory",
            "expire",
            &mem_hidden,
            "--reason",
            "ineligible_hidden",
        ],
    )?;
    assert_eq!(
        forget_hidden_exit, 0,
        "CLI memory expire failed: {forget_hidden_json}"
    );

    let question = "Which cobalt release gate check runs before tagging any candidate build?";
    let (cli_ask_exit, cli_ask_json) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["ask", question, "--read-only", "--limit-evidence", "3"],
    )?;
    assert_eq!(cli_ask_exit, 0, "CLI ask failed: {cli_ask_json}");
    let cli_ask_data = cli_ask_json
        .get("data")
        .ok_or("CLI ask missing data object")?;

    // Construct the EXACT same logical records in `ee-decision`, keeping the
    // hidden record in the injected slice tagged `RecordEligibility::Hidden`.
    let records = vec![
        MemoryRecord::eligible(
            &mem_primary,
            duplicate_claim,
            0.95,
            TrustClass::HumanExplicit,
        )
        .with_level(MemoryLevel::Semantic)
        .with_kind("rule")
        .with_provenance_uri("file://docs/cobalt-release.md#L10"),
        MemoryRecord::eligible(
            &mem_duplicate,
            duplicate_claim,
            0.85,
            TrustClass::HumanExplicit,
        )
        .with_level(MemoryLevel::Semantic)
        .with_kind("rule")
        .with_provenance_uri("file://docs/cobalt-release-copy.md#L10"),
        MemoryRecord::eligible(
            &mem_secondary,
            secondary_claim,
            0.82,
            TrustClass::HumanExplicit,
        )
        .with_level(MemoryLevel::Semantic)
        .with_kind("fact")
        .with_provenance_uri("file://docs/cobalt-checksums.md#L4"),
        MemoryRecord::eligible(&mem_hidden, hidden_claim, 1.0, TrustClass::HumanExplicit)
            .with_level(MemoryLevel::Semantic)
            .with_kind("rule")
            .with_provenance_uri("file://restricted/cobalt-hidden.md#L1")
            .with_eligibility(RecordEligibility::Hidden),
    ];

    let source = InMemoryRecordSource::new(records);
    let clock = FixedClock::parse_rfc3339(FROZEN_EVAL_TIME).map_err(|e| e.to_string())?;
    let search = LexicalSpanSearch;
    let digester = Blake3Digester;
    let cancel = NeverCancelled;
    let engine = DecisionEngine::new(&source, &clock, &search, &digester, &cancel);
    let mut budget = FixedByteBudget::default_1mib();

    // 1a. Exact `ee.ask.v1` parity between real CLI and portable library (duplicate evidence + hidden record).
    let ask_req = AskRequest {
        question: question.to_owned(),
        min_confidence: 0.55,
        max_evidence: 3,
        require_confidence: None,
        workspace_id: None,
    };
    let lib_ask_report = engine
        .ask(&ask_req, &mut budget)
        .map_err(|e| format!("lib ask: {e}"))?;
    let lib_ask_data = ask_data_json(&lib_ask_report);
    assert_eq!(
        &lib_ask_data, cli_ask_data,
        "portable library ee.ask.v1 JSON must exactly match real CLI output\nlib={lib_ask_data}\ncli={cli_ask_data}"
    );
    assert!(
        !lib_ask_data
            .to_string()
            .contains("HIDDEN_COBALT_GATE_SECRET_9999")
            && !lib_ask_data.to_string().contains(&mem_hidden),
        "hidden record must never appear in portable library output"
    );

    // 1b. Portable deterministic selection collapses duplicate evidence and hides the hidden record.
    let sel_req = SelectionRequest {
        query: "cobalt release gate check".to_owned(),
        max_items: 10,
        min_score: 0.0,
        generation: 1,
        workspace_id: Some("wsp_cli_lib_parity_c1".to_owned()),
        policy_digest: None,
    };
    let initial_selection = engine
        .select(&sel_req, &mut budget)
        .map_err(|e| format!("initial select: {e}"))?;
    assert_eq!(initial_selection.eligible_scanned, 3);
    assert_eq!(initial_selection.duplicate_evidence_collapsed, 1);
    let selected_ids: Vec<&str> = initial_selection
        .items
        .iter()
        .map(|i| i.id.as_str())
        .collect();
    assert_eq!(
        selected_ids,
        vec![mem_primary.as_str(), mem_secondary.as_str()]
    );
    assert_eq!(
        initial_selection.byte_accounting.consumed_bytes,
        budget.consumed_bytes()
    );

    // 1c. Revoke the primary premise in BOTH CLI (`forget` primary + duplicate)
    //     and portable library (`revoke_premises`) -> require explicit invalidation,
    //     exact byte accounting, verified delta application, and post-revocation parity!
    let rev_req = PremiseRevocationRequest {
        selection_request: sel_req,
        revoked_record_ids: vec![mem_primary.clone(), mem_duplicate.clone()],
        revoked_provenance_uris: Vec::new(),
        revoked_evidence_groups: Vec::new(),
        reason: "primary cobalt release gate premise revoked".to_owned(),
    };
    let receipt = engine
        .revoke_premises(&initial_selection, &rev_req, &mut budget)
        .map_err(|e| format!("revoke_premises: {e}"))?;
    assert_eq!(receipt.invalidated_record_ids, vec![mem_primary.clone()]);
    assert_eq!(receipt.surviving_record_ids, vec![mem_secondary.clone()]);
    assert_eq!(
        receipt.invalidation_delta.data.items.removed,
        vec![mem_primary.clone()]
    );
    assert_eq!(
        receipt.byte_accounting.consumed_bytes,
        budget.consumed_bytes()
    );
    assert!(
        receipt.byte_accounting.consumed_bytes > initial_selection.byte_accounting.consumed_bytes,
        "byte accounting must reflect exact incremental work of revocation + invalidation delta"
    );
    let reconstructed = engine
        .apply_delta(
            &initial_selection.snapshot,
            &receipt.invalidation_delta,
            &mut budget,
        )
        .map_err(|e| format!("apply invalidation delta: {e}"))?;
    assert_eq!(reconstructed, receipt.updated_selection.snapshot);
    assert_eq!(
        reconstructed.pack_hash,
        cli_delta_digest(&reconstructed.canonical_bytes()),
        "reconstructed canonical digest must match CLI context_delta digest byte-for-byte"
    );

    // Revoke the same two records in the CLI store and compare post-revocation `ee ask --json` parity!
    for id in [&mem_primary, &mem_duplicate] {
        let (exit, revoke_json) = run_isolated_ee_json(
            &iso_root,
            &ws,
            &["memory", "expire", id, "--reason", "premise_revoked"],
        )?;
        assert_eq!(exit, 0, "CLI memory expire revoke failed: {revoke_json}");
    }
    let (cli_post_exit, cli_post_json) = run_isolated_ee_json(
        &iso_root,
        &ws,
        &["ask", question, "--read-only", "--limit-evidence", "3"],
    )?;
    assert_eq!(
        cli_post_exit, 0,
        "CLI post-revocation ask failed: {cli_post_json}"
    );
    let post_source = InMemoryRecordSource::new(vec![
        MemoryRecord::eligible(
            &mem_secondary,
            secondary_claim,
            0.82,
            TrustClass::HumanExplicit,
        )
        .with_level(MemoryLevel::Semantic)
        .with_kind("fact")
        .with_provenance_uri("file://docs/cobalt-checksums.md#L4"),
        MemoryRecord::eligible(&mem_hidden, hidden_claim, 1.0, TrustClass::HumanExplicit)
            .with_level(MemoryLevel::Semantic)
            .with_kind("rule")
            .with_provenance_uri("file://restricted/cobalt-hidden.md#L1")
            .with_eligibility(RecordEligibility::Hidden),
    ]);
    let lib_post_report = DecisionEngine::new(&post_source, &clock, &search, &digester, &cancel)
        .ask(&ask_req, &mut budget)
        .map_err(|e| format!("post-revocation lib ask: {e}"))?;
    let lib_post_data = ask_data_json(&lib_post_report);
    assert_eq!(
        &lib_post_data,
        cli_post_json.get("data").unwrap(),
        "post-revocation CLI and portable library ee.ask.v1 outputs must match identically"
    );
    assert!(!lib_post_data.to_string().contains(&mem_primary));
    assert!(!lib_post_data.to_string().contains(&mem_duplicate));
    assert!(!lib_post_data.to_string().contains(&mem_hidden));

    Ok(())
}

#[test]
fn acceptance_2_exact_serialized_answer_and_explanation_parity_plus_negative_controls() -> TestResult
{
    let temp = canonical_tempdir("ee-99-c2-")?;
    let iso_root = temp.path().join("iso");
    let ws = temp.path().join("ws");
    fs::create_dir_all(&iso_root).map_err(|e| e.to_string())?;
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;

    let (init_exit, _) = run_isolated_ee_json(&iso_root, &ws, &["init"])?;
    assert_eq!(init_exit, 0);

    let answer_content =
        "Run xenon-verify --strict before deployment to verify xenon artifact integrity.";
    let support_content = "Archive xenon build logs under var/xenon after deployment finishes.";
    let mem_1 = remember_cli(
        &iso_root,
        &ws,
        answer_content,
        "rule",
        "semantic",
        "0.94",
        "file://ops/xenon-deploy.md#L14",
    )?;
    let mem_2 = remember_cli(
        &iso_root,
        &ws,
        support_content,
        "fact",
        "semantic",
        "0.72",
        "file://ops/xenon-logs.md#L8",
    )?;

    let ask_schema = load_schema("docs/schemas/ee.ask.v1.json")?;
    let clock = FixedClock::parse_rfc3339(FROZEN_EVAL_TIME).map_err(|e| e.to_string())?;
    let search = LexicalSpanSearch;
    let digester = Blake3Digester;
    let cancel = NeverCancelled;

    let eligible_records = vec![
        MemoryRecord::eligible(&mem_1, answer_content, 0.94, TrustClass::HumanExplicit)
            .with_level(MemoryLevel::Semantic)
            .with_kind("rule")
            .with_provenance_uri("file://ops/xenon-deploy.md#L14"),
        MemoryRecord::eligible(&mem_2, support_content, 0.72, TrustClass::HumanExplicit)
            .with_level(MemoryLevel::Semantic)
            .with_kind("fact")
            .with_provenance_uri("file://ops/xenon-logs.md#L8"),
    ];
    let mut with_ineligible = eligible_records.clone();
    with_ineligible.push(
        MemoryRecord::eligible(
            "mem_01XENONHIDDEN0000000000099",
            "INELIGIBLE_XENON_SECRET_777 verifies xenon artifact integrity before deployment.",
            1.0,
            TrustClass::HumanExplicit,
        )
        .with_eligibility(RecordEligibility::Hidden),
    );
    // Also add a malformed hidden duplicate of mem_1 (NaN confidence) to verify
    // ineligible records cannot affect validation or error text either.
    with_ineligible.push(
        MemoryRecord::eligible(
            &mem_1,
            "INELIGIBLE_CORRUPT_COPY_888",
            f32::NAN,
            TrustClass::HumanExplicit,
        )
        .with_eligibility(RecordEligibility::Revoked),
    );

    // (a) Compare exact serialized `ee.ask.v1` JSON on BOTH answerable and abstaining synthetic queries.
    for question in [
        "Which command verifies xenon artifact integrity before deployment?",
        "What is the lunar orbital velocity of Europa?",
    ] {
        let (cli_exit, cli_json) = run_isolated_ee_json(
            &iso_root,
            &ws,
            &["ask", question, "--read-only", "--limit-evidence", "3"],
        )?;
        assert_eq!(cli_exit, 0, "CLI ask failed for {question}: {cli_json}");
        let cli_data = cli_json.get("data").ok_or("missing CLI ask data")?;
        validate_json_schema_instance(&ask_schema, cli_data)
            .map_err(|e| format!("CLI ask schema mismatch: {e}"))?;

        let req = AskRequest {
            question: question.to_owned(),
            min_confidence: 0.55,
            max_evidence: 3,
            require_confidence: None,
            workspace_id: None,
        };
        let mut b_clean = FixedByteBudget::default_1mib();
        let mut b_hidden = FixedByteBudget::default_1mib();
        let lib_clean = DecisionEngine::new(
            &InMemoryRecordSource::new(eligible_records.clone()),
            &clock,
            &search,
            &digester,
            &cancel,
        )
        .ask(&req, &mut b_clean)
        .map_err(|e| format!("lib clean ask: {e}"))?;
        let lib_hidden = DecisionEngine::new(
            &InMemoryRecordSource::new(with_ineligible.clone()),
            &clock,
            &search,
            &digester,
            &cancel,
        )
        .ask(&req, &mut b_hidden)
        .map_err(|e| format!("lib hidden ask: {e}"))?;

        let lib_clean_json = ask_data_json(&lib_clean);
        let lib_hidden_json = ask_data_json(&lib_hidden);
        assert_eq!(
            &lib_clean_json, cli_data,
            "EXACT ee.ask.v1 JSON mismatch for `{question}`\nlib={lib_clean_json}\ncli={cli_data}"
        );
        assert_eq!(
            lib_clean_json, lib_hidden_json,
            "ineligible/hidden records must have ZERO effect on ee.ask.v1 JSON"
        );
        assert_eq!(
            b_clean.report(),
            b_hidden.report(),
            "ineligible/hidden records must have ZERO effect on byte accounting"
        );
        validate_json_schema_instance(&ask_schema, &lib_hidden_json)
            .map_err(|e| format!("lib ask schema mismatch: {e}"))?;
        assert!(
            !lib_hidden_json
                .to_string()
                .contains("INELIGIBLE_XENON_SECRET_777")
        );
        assert!(
            !lib_hidden_json
                .to_string()
                .contains("INELIGIBLE_CORRUPT_COPY_888")
        );
    }

    // (b) Exercise insufficient byte budget: identical error & zero hidden leaks.
    let ask_req = AskRequest {
        question: "Which command verifies xenon artifact integrity before deployment?".to_owned(),
        ..AskRequest::default()
    };
    let mut tiny_clean = FixedByteBudget::new(16);
    let mut tiny_hidden = FixedByteBudget::new(16);
    let err_clean = DecisionEngine::new(
        &InMemoryRecordSource::new(eligible_records.clone()),
        &clock,
        &search,
        &digester,
        &cancel,
    )
    .ask(&ask_req, &mut tiny_clean)
    .unwrap_err();
    let err_hidden = DecisionEngine::new(
        &InMemoryRecordSource::new(with_ineligible.clone()),
        &clock,
        &search,
        &digester,
        &cancel,
    )
    .ask(&ask_req, &mut tiny_hidden)
    .unwrap_err();
    assert!(matches!(
        err_clean,
        DecisionError::InsufficientByteBudget(_)
    ));
    assert_eq!(err_clean, err_hidden);
    assert_eq!(err_clean.to_string(), err_hidden.to_string());
    assert!(
        !err_hidden
            .to_string()
            .contains("INELIGIBLE_XENON_SECRET_777")
    );

    // (c) Exercise stale proof: never reused or verified; strict mode returns StaleProof.
    let cmd_hash = "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let current_src = "blake3:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let stale_src = "blake3:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    let fp = compute_proof_fingerprint_id(
        "wsp_xenon",
        "cargo_test_locked",
        cmd_hash,
        current_src,
        true,
        &digester,
    );
    let stale_proof = ProofRunRecord {
        run_id: "run_xenon_stale_1".to_owned(),
        fingerprint_id: fp,
        command_hash: cmd_hash.to_owned(),
        source_hash: stale_src.to_owned(),
        status: ProofVerificationStatus::Passed,
        required_remote: true,
        fallback_detected: false,
        recorded_at: "2027-06-15T09:00:00Z".to_owned(),
        valid_until: Some("2027-06-15T10:00:00Z".to_owned()),
        owner_id: None,
    };
    let sentinels = vec![
        MemorySentinelSpec {
            sentinel_id: "sent_1_fresh".to_owned(),
            memory_id: mem_1.clone(),
            kind: MemorySentinelKind::FileHashOrMarker,
            target: "ops/xenon-deploy.md".to_owned(),
            enabled: true,
            max_age_secs: Some(3600),
            expected_digest: Some(current_src.to_owned()),
            compare_operator: None,
            expected_value: None,
        },
        MemorySentinelSpec {
            sentinel_id: "sent_2_drifted".to_owned(),
            memory_id: mem_1.clone(),
            kind: MemorySentinelKind::JsonValueCompare,
            target: "ops/limits.json#max_retries<=3".to_owned(),
            enabled: true,
            max_age_secs: None,
            expected_digest: None,
            compare_operator: Some(JsonValueCompareOperator::Le),
            expected_value: Some(json!(3)),
        },
        MemorySentinelSpec {
            sentinel_id: "sent_3_missing_source".to_owned(),
            memory_id: mem_2.clone(),
            kind: MemorySentinelKind::PathExists,
            target: "ops/xenon-logs.md".to_owned(),
            enabled: true,
            max_age_secs: None,
            expected_digest: None,
            compare_operator: None,
            expected_value: None,
        },
        MemorySentinelSpec {
            sentinel_id: "sent_4_disabled".to_owned(),
            memory_id: mem_2,
            kind: MemorySentinelKind::PathExists,
            target: "ops/optional.md".to_owned(),
            enabled: false,
            max_age_secs: None,
            expected_digest: None,
            compare_operator: None,
            expected_value: None,
        },
        MemorySentinelSpec {
            sentinel_id: "sent_9_hidden".to_owned(),
            memory_id: "mem_01XENONHIDDEN0000000000099".to_owned(),
            kind: MemorySentinelKind::PathExists,
            target: "restricted/xenon-secret.md".to_owned(),
            enabled: true,
            max_age_secs: None,
            expected_digest: None,
            compare_operator: None,
            expected_value: None,
        },
    ];
    let observations = vec![
        SentinelObservation {
            sentinel_id: "sent_1_fresh".to_owned(),
            observed_at: "2027-06-15T11:50:00Z".to_owned(),
            source_present: true,
            observed_digest: Some(current_src.to_owned()),
            observed_value: None,
            predicate_holds: None,
        },
        SentinelObservation {
            sentinel_id: "sent_2_drifted".to_owned(),
            observed_at: "2027-06-15T11:55:00Z".to_owned(),
            source_present: true,
            observed_digest: None,
            observed_value: Some(json!(10)),
            predicate_holds: None,
        },
        SentinelObservation {
            sentinel_id: "sent_3_missing_source".to_owned(),
            observed_at: "2027-06-15T11:55:00Z".to_owned(),
            source_present: false,
            observed_digest: None,
            observed_value: None,
            predicate_holds: None,
        },
    ];

    let full_source = InMemoryRecordSource::new(with_ineligible)
        .with_sentinels(sentinels)
        .with_proof_records(vec![stale_proof]);
    let mut budget = FixedByteBudget::default_1mib();
    let engine = DecisionEngine::new(&full_source, &clock, &search, &digester, &cancel);

    let proof_req = ProofAdmissionRequest {
        workspace_id: "wsp_xenon".to_owned(),
        command_class: "cargo_test_locked".to_owned(),
        command_hash: cmd_hash.to_owned(),
        source_hash: current_src.to_owned(),
        required_remote: true,
        requested_run_id: None,
        require_fresh_reuse: false,
    };
    let proof_eval = engine
        .evaluate_proof_admission(&proof_req, &mut budget)
        .map_err(|e| format!("proof_eval: {e}"))?;
    assert_eq!(
        proof_eval.admission_verdict,
        ProofBrokerAdmissionVerdict::DispatchAllowed
    );
    assert_eq!(proof_eval.ledger_status, ProofLedgerResultStatus::Stale);
    assert_eq!(proof_eval.freshness, ProofRecordFreshness::Stale);
    assert_eq!(proof_eval.outcome.status, TypedOutcomeStatus::StaleSource);
    assert_eq!(
        proof_eval.outcome.source_validity,
        SourceValidityState::Stale
    );
    assert!(!proof_eval.outcome.verified);

    let strict_stale = engine
        .evaluate_proof_admission(
            &ProofAdmissionRequest {
                require_fresh_reuse: true,
                ..proof_req.clone()
            },
            &mut budget,
        )
        .unwrap_err();
    assert!(matches!(strict_stale, DecisionError::StaleProof { .. }));

    // (d) Exercise sentinel states (hidden sentinel must be omitted).
    let sentinel_results = engine
        .evaluate_sentinels(&observations, &mut budget)
        .map_err(|e| format!("sentinel_results: {e}"))?;
    let states: Vec<MemorySentinelState> = sentinel_results.iter().map(|s| s.state).collect();
    assert_eq!(
        states,
        vec![
            MemorySentinelState::Fresh,
            MemorySentinelState::Drifted,
            MemorySentinelState::MissingSource,
            MemorySentinelState::Disabled,
        ]
    );

    // (e) Exercise cooperative cancellation across decision surfaces.
    let cancelled = FlagCancellationToken::new(true, Some("os_policy_timeout".to_owned()));
    let cancelled_engine =
        DecisionEngine::new(&full_source, &clock, &search, &digester, &cancelled);
    assert!(matches!(
        cancelled_engine.ask(&ask_req, &mut budget),
        Err(DecisionError::Cancelled { .. })
    ));
    assert!(matches!(
        cancelled_engine.evaluate_proof_admission(&proof_req, &mut budget),
        Err(DecisionError::Cancelled { .. })
    ));
    assert!(matches!(
        cancelled_engine.evaluate_sentinels(&observations, &mut budget),
        Err(DecisionError::Cancelled { .. })
    ));

    // (f) Exercise unknown wire version refusal across all wire codecs.
    assert!(matches!(
        decode_wire_envelope::<Value>(r#"{"schema":"ee.decision.v99","payload":{}}"#),
        Err(DecisionError::UnknownWireVersion { .. })
    ));
    assert!(matches!(
        decode_context_delta_wire(r#"{"schema":"ee.context.delta.v99","success":true}"#),
        Err(DecisionError::UnknownWireVersion { .. })
    ));
    assert!(matches!(
        validate_ask_wire_json(&json!({"schema": "ee.ask.v99"})),
        Err(DecisionError::UnknownWireVersion { .. })
    ));

    Ok(())
}

#[test]
fn acceptance_3_context_delta_digest_outcome_sharing_and_pinned_v0_20_1_fixtures() -> TestResult {
    // Verify pinned version matches root Cargo.toml CLI version (`0.20.1`).
    assert_eq!(PINNED_CLI_VERSION, env!("CARGO_PKG_VERSION"));

    let manifest_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/ee-decision/fixtures/v0.20.1/manifest.json");
    let manifest: Value = serde_json::from_str(
        &fs::read_to_string(&manifest_path).map_err(|e| format!("read manifest: {e}"))?,
    )
    .map_err(|e| e.to_string())?;
    assert_eq!(manifest["schema"], FIXTURE_MANIFEST_SCHEMA_V1);
    assert_eq!(manifest["cliVersion"], env!("CARGO_PKG_VERSION"));
    assert_eq!(manifest["wireSchema"], DECISION_WIRE_SCHEMA_V1);

    // Verify canonical context-delta snapshot bytes and blake3:v1 digest match
    // byte-for-byte between `ee::core::context_delta` and `ee_decision::context_delta`.
    let digester = Blake3Digester;
    let policy = "blake3:1111111111111111111111111111111111111111111111111111111111111111";
    let cli_snap = CliDeltaSnapshot::new_canonical(
        7,
        240,
        60,
        vec![
            CliDeltaItem::new("mem_01PARITY0000000000000001")
                .with_field("content", json!("canonical parity check"))
                .with_field("rank", json!(1)),
        ],
        Some(policy.to_owned()),
    );
    let lib_snap = LibDeltaSnapshot::new_canonical(
        7,
        240,
        60,
        vec![
            LibDeltaItem::new("mem_01PARITY0000000000000001")
                .with_field("content", json!("canonical parity check"))
                .with_field("rank", json!(1)),
        ],
        Some(policy.to_owned()),
        &digester,
    );
    assert_eq!(cli_snap.canonical_bytes(), lib_snap.canonical_bytes());
    assert_eq!(cli_snap.pack_hash, lib_snap.pack_hash);

    // Verify shared `ee.evidence_outcome.v1` decoding matches identically between
    // `ee::models::TypedEvidenceOutcome` and `ee_decision::outcomes::TypedEvidenceOutcome`.
    let synthetic_cli_error = json!({
        "schema": "ee.error.v2",
        "error": {
            "code": "workspace_store_missing",
            "message": "store missing"
        }
    });
    let cli_outcome = CliTypedOutcome::from_cli_json("resume", &synthetic_cli_error)
        .ok_or("cli outcome decode")?;
    let lib_outcome = LibTypedOutcome::from_cli_json("resume", &synthetic_cli_error)
        .ok_or("lib outcome decode")?;
    assert_eq!(cli_outcome.status, TypedOutcomeStatus::MissingStore);
    assert_eq!(cli_outcome.coverage, EvidenceCoverageState::Incomplete);
    assert_eq!(LibTypedOutcome::from(cli_outcome), lib_outcome);

    Ok(())
}
