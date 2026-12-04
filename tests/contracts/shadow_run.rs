#![allow(clippy::expect_used)]

//! Gate 14: shadow-run comparison and promotion-guard contracts.

use std::env;
use std::fs;
use std::path::PathBuf;

use ee::models::{DecisionPlane, DecisionRecord};
use ee::output::{ShadowRunReport, render_shadow_run_json};
use ee::shadow::pack::{PackShadowOutput, compare_outputs};
use ee::shadow::{
    PolicyDomain, PolicyInventoryStatus, PolicyMaturity, ResourceAdmissionDecision,
    ResourceAdmissionInput, ResourceBudgetPosture, ResourceCostClass,
    ResourceHostCalibrationPosture, ResourceLanePressurePosture, ResourceLocalCargoPosture,
    ResourceOperatingProfile, ResourceRchPosture, ResourceReplayPosture,
    ResourceWorkloadPressurePosture, ShadowEvidenceKind, ShadowEvidencePosture, ShadowGateConfig,
    ShadowPolicyEvidencePoint, ShadowPolicyPromotionConfig, ShadowPolicyPromotionPosture,
    ShadowPolicyPromotionVerdict, ShadowPolicyScoreReport, ShadowPolicyScoreVerdict,
    ShadowPolicyScoringConfig, ShadowPromotionGuards, ShadowVerdict, candidate_promotion_allowed,
    evaluate_resource_profile_budget_admission, find_shadow_policy_inventory_entry,
    promote_shadow_policy_from_score, render_shadow_policy_promotion_json,
    render_shadow_policy_score_json, score_shadow_policy_cohort, shadow_policy_inventory,
};
use serde_json::Value;

type TestResult = Result<(), String>;

fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn ensure_contains(haystack: &str, needle: &str, context: &str) -> TestResult {
    ensure(
        haystack.contains(needle),
        format!("{context}: expected to contain '{needle}' but got:\n{haystack}"),
    )
}

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("golden")
        .join("shadow")
        .join(format!("{name}.json.golden"))
}

fn schema_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("docs")
        .join("schemas")
        .join(name)
}

fn read_schema(name: &str) -> Result<Value, String> {
    let path = schema_path(name);
    let raw = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    serde_json::from_str(&raw)
        .map_err(|error| format!("failed to parse {}: {error}", path.display()))
}

fn object_field<'a>(value: &'a Value, field: &str, context: &str) -> Result<&'a Value, String> {
    value
        .get(field)
        .ok_or_else(|| format!("{context}: missing object field {field}"))
}

fn nested_object_field<'a>(
    mut value: &'a Value,
    path: &[&str],
    context: &str,
) -> Result<&'a Value, String> {
    for field in path {
        value = object_field(value, field, context)?;
    }
    Ok(value)
}

fn required_contains(schema: &Value, field: &str, context: &str) -> TestResult {
    let required = object_field(schema, "required", context)?
        .as_array()
        .ok_or_else(|| format!("{context}: required is not an array"))?;
    ensure(
        required.iter().any(|value| value.as_str() == Some(field)),
        format!("{context}: required fields do not include {field}"),
    )
}

fn enum_contains(value: &Value, expected: &[&str], context: &str) -> TestResult {
    let values = object_field(value, "enum", context)?
        .as_array()
        .ok_or_else(|| format!("{context}: enum is not an array"))?;
    for expected_value in expected {
        ensure(
            values
                .iter()
                .any(|value| value.as_str() == Some(*expected_value)),
            format!("{context}: enum does not include {expected_value}"),
        )?;
    }
    Ok(())
}

fn redaction_fields_are_default_deny(schema: &Value, context: &str) -> TestResult {
    let required_fields = [
        "rawMemoryBodyPresent",
        "rawMailBodyPresent",
        "rawPolicyPayloadPresent",
        "absoluteHostPathPresent",
        "secretsPresent",
    ];
    let redaction = nested_object_field(schema, &["$defs", "redactionPosture"], context)?;
    for field in required_fields {
        required_contains(redaction, field, context)?;
        let const_value = nested_object_field(redaction, &["properties", field, "const"], context)?;
        ensure(
            const_value.as_bool() == Some(false),
            format!("{context}: {field} must be const false"),
        )?;
    }
    Ok(())
}

fn assert_golden(name: &str, actual: &str) -> TestResult {
    let path = golden_path(name);
    if env::var("UPDATE_GOLDEN").is_ok() {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        fs::write(&path, actual).map_err(|error| error.to_string())?;
        return Ok(());
    }

    let expected = fs::read_to_string(&path)
        .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
    ensure(actual == expected, format!("golden mismatch for {name}"))
}

fn shadow_lab_proof_event(report: &ee::shadow::ShadowPolicyPromotionReport) -> String {
    let summary = &report.summary;
    let event = serde_json::json!({
        "schema": "ee.test_event.v1",
        "ts": "2026-05-01T00:00:02Z",
        "test_id": "gate14_shadow_lab_policy_proof",
        "kind": "golden_compare",
        "command": "cargo",
        "args": [
            "test",
            "--test",
            "contracts",
            "shadow_run",
            "--",
            "--nocapture"
        ],
        "exit_code": 0,
        "elapsed_ms": 430500,
        "fields": {
            "label": "shadow_lab_policy_proof",
            "workspace_hash": "blake3:1111111111111111111111111111111111111111111111111111111111111111",
            "policy_domain": report.policy_domain,
            "incumbent_policy_id": report.incumbent_policy_id,
            "candidate_policy_id": report.candidate_policy_id,
            "score_verdict": report.score_verdict.as_str(),
            "promotion_verdict": report.verdict.as_str(),
            "confidence": format!("{:.4}", report.confidence),
            "metric_summary": {
                "usable_evidence": summary.usable_evidence,
                "missing_evidence": summary.missing_evidence,
                "utility_delta": format!("{:.4}", summary.utility_delta),
                "output_bytes_delta": summary.output_bytes_delta,
                "p99_latency_ms": summary.p99_latency_ms,
                "resource_bytes_delta": summary.resource_bytes_delta,
                "redaction_safe": summary.redaction_safe
            },
            "redaction_status": "passed",
            "degraded_codes": [],
            "first_failure_diagnosis": null,
            "schema_validation_status": "passed",
            "golden_validation_status": "match",
            "rch_status": "remote_pass"
        }
    });
    serde_json::to_string(&event).expect("shadow lab proof event serializes")
}

#[allow(clippy::too_many_arguments)]
fn evidence_point(
    artifact_id: &str,
    kind: ShadowEvidenceKind,
    posture: ShadowEvidencePosture,
    incumbent_utility: f64,
    candidate_utility: f64,
    incumbent_output_bytes: u64,
    candidate_output_bytes: u64,
    candidate_latency_ms: u64,
) -> ShadowPolicyEvidencePoint {
    ShadowPolicyEvidencePoint {
        artifact_id: artifact_id.to_string(),
        kind,
        cohort: "ci_smoke".to_string(),
        posture,
        incumbent_utility,
        candidate_utility,
        incumbent_output_bytes,
        candidate_output_bytes,
        candidate_latency_ms,
        incumbent_degraded_count: 0,
        candidate_degraded_count: 0,
        dropped_required_evidence_count: 0,
        resource_bytes_delta: 0,
        redaction_safe: true,
    }
}

fn improving_policy_score_report() -> ShadowPolicyScoreReport {
    let mut replay = evidence_point(
        "replay.swarm.pack.ci",
        ShadowEvidenceKind::ReplayTrace,
        ShadowEvidencePosture::Present,
        0.70,
        0.82,
        1000,
        920,
        100,
    );
    replay.resource_bytes_delta = -512;
    let mut golden = evidence_point(
        "golden.shadow.pack",
        ShadowEvidenceKind::GoldenFixture,
        ShadowEvidencePosture::Present,
        0.80,
        0.88,
        800,
        760,
        80,
    );
    golden.resource_bytes_delta = -256;

    score_shadow_policy_cohort(
        PolicyDomain::PackSelection.as_str(),
        "incumbent.pack.mmr_redundancy",
        "candidate.pack.facility_location",
        "ci_smoke",
        vec![replay, golden],
        ShadowPolicyScoringConfig::default(),
    )
}

#[test]
fn gate14_policy_domain_includes_verification_admission() -> TestResult {
    ensure(
        PolicyDomain::all()
            .iter()
            .any(|domain| *domain == PolicyDomain::VerificationAdmission),
        "PolicyDomain::all must include verification_admission",
    )?;
    ensure(
        PolicyDomain::VerificationAdmission.as_str() == "verification_admission",
        "verification admission domain string is stable",
    )
}

#[test]
fn gate14_shadow_policy_inventory_lists_pack_and_cache_incumbents_and_candidates() -> TestResult {
    ensure(
        shadow_policy_inventory().len() >= 9,
        "inventory includes all currently documented shadow surfaces",
    )?;

    let pack_incumbent = find_shadow_policy_inventory_entry("incumbent.pack.mmr_redundancy")
        .ok_or_else(|| "missing pack incumbent".to_string())?;
    ensure(
        pack_incumbent.policy_domain == PolicyDomain::PackSelection.as_str(),
        "pack incumbent domain is stable",
    )?;
    ensure(
        pack_incumbent.status == PolicyInventoryStatus::Incumbent,
        "pack incumbent status is stable",
    )?;
    ensure(
        pack_incumbent.maturity == PolicyMaturity::Stable,
        "pack incumbent maturity is stable",
    )?;
    ensure(
        pack_incumbent.required_inputs.contains(&"token_budget"),
        "pack incumbent records token budget input",
    )?;
    ensure(
        pack_incumbent.shadowable_without_mutation,
        "pack incumbent is shadowable without mutation",
    )?;

    let pack_candidate = find_shadow_policy_inventory_entry("candidate.pack.facility_location")
        .ok_or_else(|| "missing pack candidate".to_string())?;
    ensure(
        pack_candidate.status == PolicyInventoryStatus::Candidate,
        "pack candidate status is stable",
    )?;
    ensure(
        pack_candidate.maturity == PolicyMaturity::Experimental,
        "pack candidate maturity is stable",
    )?;
    ensure(
        pack_candidate.supported_cohorts.contains(&"swarm_heavy"),
        "pack candidate is available for swarm-heavy replay",
    )?;

    let cache_incumbent = find_shadow_policy_inventory_entry("incumbent.cache.no_cache")
        .ok_or_else(|| "missing cache incumbent".to_string())?;
    ensure(
        cache_incumbent.policy_domain == PolicyDomain::CacheAdmission.as_str(),
        "cache incumbent domain is stable",
    )?;
    ensure(
        cache_incumbent.status == PolicyInventoryStatus::Incumbent,
        "cache incumbent status is stable",
    )?;

    let cache_candidate = find_shadow_policy_inventory_entry("candidate.cache.s3_fifo")
        .ok_or_else(|| "missing cache candidate".to_string())?;
    ensure(
        cache_candidate.status == PolicyInventoryStatus::Candidate,
        "cache candidate status is stable",
    )?;
    ensure(
        cache_candidate
            .known_degraded_modes
            .contains(&"cache_admission_unavailable"),
        "cache candidate records known degraded mode",
    )
}

#[test]
fn gate14_shadow_policy_inventory_lists_resource_budget_candidate_and_legacy_abstention()
-> TestResult {
    let candidate =
        find_shadow_policy_inventory_entry("candidate.resource_profile_budget_admission")
            .ok_or_else(|| "missing resource-budget candidate".to_string())?;

    ensure(
        candidate.policy_domain == "resource_profile_budget_admission",
        "resource-budget candidate domain is stable",
    )?;
    ensure(
        candidate.status == PolicyInventoryStatus::Candidate,
        "resource-budget candidate status is stable",
    )?;
    ensure(
        candidate.maturity == PolicyMaturity::Experimental,
        "resource-budget candidate maturity is stable",
    )?;
    ensure(
        candidate.required_inputs.contains(&"local_cargo_tripwire")
            && candidate.required_inputs.contains(&"rch_posture"),
        "resource-budget candidate records required normalized inputs",
    )?;
    ensure(
        candidate.shadowable_without_mutation,
        "resource-budget candidate is shadowable without mutation",
    )?;
    ensure(
        candidate.abstention_reason.is_none(),
        "resource-budget candidate does not pre-abstain",
    )?;

    let unsupported =
        find_shadow_policy_inventory_entry("unsupported.resource_profile_budget_admission")
            .ok_or_else(|| "missing unsupported resource-budget policy".to_string())?;

    ensure(
        unsupported.policy_domain == "resource_profile_budget_admission",
        "unsupported domain is still inventoried",
    )?;
    ensure(
        unsupported.status == PolicyInventoryStatus::Unsupported,
        "unsupported status is stable",
    )?;
    ensure(
        unsupported.maturity == PolicyMaturity::Unsupported,
        "unsupported maturity is stable",
    )?;
    ensure(
        !unsupported.shadowable_without_mutation,
        "unsupported domain cannot be shadowed",
    )?;
    ensure(
        unsupported.abstention_reason == Some("unsupported_policy_domain"),
        "unsupported domain abstains instead of promoting or rejecting",
    )
}

#[test]
fn gate14_resource_admission_candidate_admits_clear_budget() -> TestResult {
    let report = evaluate_resource_profile_budget_admission(ResourceAdmissionInput {
        requested_profile: Some(ResourceOperatingProfile::Swarm),
        effective_profile: ResourceOperatingProfile::Swarm,
        estimated_cost_class: ResourceCostClass::SwarmHeavy,
        rch: ResourceRchPosture::RemoteReady,
        local_cargo: ResourceLocalCargoPosture::Refused,
        ..ResourceAdmissionInput::default()
    });

    ensure(
        report.decision == ResourceAdmissionDecision::Admit,
        "remote-ready swarm-heavy workload should be admitted without local Cargo",
    )?;
    ensure(
        report.side_effect_free,
        "resource admission is side-effect-free",
    )?;
    ensure(report.advisory_only, "resource admission is advisory-only")?;
    ensure(
        report.reason_codes
            == vec![
                "host_calibration_fresh".to_string(),
                "budget_within_profile".to_string(),
                "rch_remote_ready".to_string(),
                "local_cargo_refused".to_string(),
                "lane_pressure_clear".to_string(),
                "daemon_available".to_string(),
                "replay_slo_healthy".to_string(),
                "redaction_posture_verified".to_string(),
            ],
        "admit reason order is deterministic",
    )?;
    ensure(
        report.abstention_reasons.is_empty() && report.next_commands.is_empty(),
        "admit does not invent repair commands",
    )
}

#[test]
fn gate14_resource_admission_candidate_degrades_to_lean_under_pressure() -> TestResult {
    let report = evaluate_resource_profile_budget_admission(ResourceAdmissionInput {
        resource_budget: ResourceBudgetPosture::RecommendDecrease,
        workload_pressure: ResourceWorkloadPressurePosture::PackSloPressure,
        ..ResourceAdmissionInput::default()
    });

    ensure(
        report.decision == ResourceAdmissionDecision::DegradeToLean,
        "budget pressure should degrade to a constrained profile",
    )?;
    ensure(
        report.recommended_profile == ResourceOperatingProfile::Constrained,
        "degrade_to_lean recommends the constrained profile",
    )?;
    ensure(
        report
            .reason_codes
            .iter()
            .any(|code| code == "budget_delta_recommends_decrease"),
        "budget decrease reason is retained",
    )?;
    ensure(
        report
            .next_commands
            .iter()
            .any(|command| command.contains("--resource-profile lean")),
        "degrade_to_lean tells callers how to rerun with the lean pack profile",
    )
}

#[test]
fn gate14_resource_admission_candidate_waits_for_rch_without_local_fallback() -> TestResult {
    let report = evaluate_resource_profile_budget_admission(ResourceAdmissionInput {
        estimated_cost_class: ResourceCostClass::SwarmHeavy,
        rch: ResourceRchPosture::ActiveProjectExclusion,
        local_cargo: ResourceLocalCargoPosture::Refused,
        lane_pressure: ResourceLanePressurePosture::VerificationPressure,
        ..ResourceAdmissionInput::default()
    });

    ensure(
        report.decision == ResourceAdmissionDecision::WaitForRch,
        "active project exclusion should wait for the remote lane",
    )?;
    ensure(
        report
            .reason_codes
            .iter()
            .any(|code| code == "rch_active_project_exclusion"),
        "wait_for_rch records the active-project exclusion",
    )?;
    ensure(
        report
            .next_commands
            .iter()
            .any(|command| command == "rch status --json"),
        "wait_for_rch suggests a read-only RCH status check",
    )
}

#[test]
fn gate14_resource_admission_candidate_refuses_unsafe_local_cargo() -> TestResult {
    let report = evaluate_resource_profile_budget_admission(ResourceAdmissionInput {
        rch: ResourceRchPosture::RemoteReady,
        local_cargo: ResourceLocalCargoPosture::Unsafe,
        ..ResourceAdmissionInput::default()
    });

    ensure(
        report.decision == ResourceAdmissionDecision::RefuseLocalCargo,
        "unsafe local Cargo posture must be refused",
    )?;
    ensure(
        report
            .reason_codes
            .iter()
            .any(|code| code == "local_cargo_refused"),
        "refuse_local_cargo records the refusal reason",
    )?;
    ensure(
        report
            .next_commands
            .iter()
            .any(|command| command.contains("check-local-cargo-tripwire")),
        "refuse_local_cargo points at the tripwire probe",
    )
}

#[test]
fn gate14_resource_admission_candidate_abstains_on_stale_or_unsafe_evidence() -> TestResult {
    let report = evaluate_resource_profile_budget_admission(ResourceAdmissionInput {
        host_calibration: ResourceHostCalibrationPosture::Stale,
        resource_budget: ResourceBudgetPosture::Contradictory,
        replay: ResourceReplayPosture::Stale,
        redaction_posture_verified: false,
        ..ResourceAdmissionInput::default()
    });

    ensure(
        report.decision == ResourceAdmissionDecision::Abstain,
        "stale, contradictory, or redaction-unsafe evidence must abstain",
    )?;
    for reason in [
        "stale_source_authority",
        "contradictory_evidence",
        "redaction_posture_unknown",
    ] {
        ensure(
            report.abstention_reasons.iter().any(|item| item == reason),
            format!("abstain includes {reason}"),
        )?;
    }
    ensure(
        report
            .next_commands
            .iter()
            .any(|command| command.contains("support bundle")),
        "abstain gives a support-bundle-safe evidence refresh command",
    )
}

#[test]
fn gate14_shadow_policy_score_improving_fixture_cohort_matches_golden() -> TestResult {
    let report = improving_policy_score_report();

    ensure(
        report.verdict == ShadowPolicyScoreVerdict::Improves,
        "candidate should improve over replay/golden cohort",
    )?;
    ensure(
        (report.summary.utility_delta - 0.10).abs() < 0.0001,
        "utility delta is averaged across usable evidence",
    )?;
    ensure(
        report.summary.output_bytes_delta == -120,
        "output byte delta is summed",
    )?;
    ensure(
        report.summary.p50_latency_ms == 80
            && report.summary.p95_latency_ms == 100
            && report.summary.p99_latency_ms == 100,
        "latency percentiles are deterministic",
    )?;

    let json = render_shadow_policy_score_json(&report);
    serde_json::from_str::<Value>(&json)
        .map_err(|error| format!("policy score JSON should parse: {error}"))?;
    assert_golden("policy_replay_score", &(json + "\n"))
}

#[test]
fn gate14_shadow_policy_promotion_promotes_only_current_rch_clean_evidence() -> TestResult {
    let score = improving_policy_score_report();
    let report = promote_shadow_policy_from_score(
        &score,
        ShadowPolicyPromotionConfig::default(),
        ShadowPolicyPromotionPosture::default(),
    );

    ensure(
        report.verdict == ShadowPolicyPromotionVerdict::Promote,
        "improving current evidence should promote",
    )?;
    ensure(
        report.reason_codes
            == vec![
                "score_improves".to_string(),
                "promotion_thresholds_satisfied".to_string(),
            ],
        "promotion records deterministic reason codes",
    )?;
    ensure(
        report.operator_warning == "shadow_verdict_is_advisory_only_no_policy_mutation",
        "promotion report warns that no policy was mutated",
    )?;
    ensure(
        (report.confidence - 0.91).abs() < 0.0001,
        "promotion confidence is deterministic",
    )?;

    let json = render_shadow_policy_promotion_json(&report);
    serde_json::from_str::<Value>(&json)
        .map_err(|error| format!("policy promotion JSON should parse: {error}"))?;
    assert_golden("policy_promotion_verdict", &(json + "\n"))
}

#[test]
fn gate14_shadow_policy_promotion_holds_flat_or_underpowered_cohorts() -> TestResult {
    let point = evidence_point(
        "manual.fixture.verification.flat",
        ShadowEvidenceKind::ManualFixture,
        ShadowEvidencePosture::Present,
        0.75,
        0.75,
        600,
        600,
        75,
    );
    let flat = score_shadow_policy_cohort(
        PolicyDomain::VerificationAdmission.as_str(),
        "incumbent.verification.rch_only",
        "candidate.verification.environment_attestation",
        "ci_smoke",
        vec![point],
        ShadowPolicyScoringConfig::default(),
    );

    let report = promote_shadow_policy_from_score(
        &flat,
        ShadowPolicyPromotionConfig::default(),
        ShadowPolicyPromotionPosture::default(),
    );

    ensure(
        report.verdict == ShadowPolicyPromotionVerdict::Hold,
        "flat evidence is held instead of promoted",
    )?;
    ensure(
        report.reason_codes == vec!["candidate_flat".to_string()],
        "flat evidence records hold reason",
    )?;
    ensure(
        !report.next_commands.is_empty(),
        "hold verdict supplies next evidence command",
    )
}

#[test]
fn gate14_shadow_policy_promotion_rejects_regressions_with_counter_evidence() -> TestResult {
    let mut point = evidence_point(
        "golden.shadow.cache.regression",
        ShadowEvidenceKind::GoldenFixture,
        ShadowEvidencePosture::Present,
        0.90,
        0.84,
        700,
        760,
        140,
    );
    point.incumbent_degraded_count = 1;
    point.candidate_degraded_count = 2;
    point.dropped_required_evidence_count = 1;

    let score = score_shadow_policy_cohort(
        PolicyDomain::CacheAdmission.as_str(),
        "incumbent.cache.no_cache",
        "candidate.cache.s3_fifo",
        "small",
        vec![point],
        ShadowPolicyScoringConfig::default(),
    );
    let report = promote_shadow_policy_from_score(
        &score,
        ShadowPolicyPromotionConfig::default(),
        ShadowPolicyPromotionPosture::default(),
    );

    ensure(
        report.verdict == ShadowPolicyPromotionVerdict::Reject,
        "regressing score is rejected",
    )?;
    ensure(
        report
            .safety_guards_triggered
            .iter()
            .any(|guard| guard == "dropped_required_evidence"),
        "dropped required evidence is a hard safety guard",
    )?;
    ensure(
        report
            .counter_evidence
            .iter()
            .any(|artifact| artifact == "golden.shadow.cache.regression"),
        "reject verdict carries counter-evidence artifact id",
    )
}

#[test]
fn gate14_shadow_policy_promotion_abstains_on_missing_or_unsafe_evidence() -> TestResult {
    let missing = evidence_point(
        "replay.swarm.pack.missing",
        ShadowEvidenceKind::ReplayTrace,
        ShadowEvidencePosture::Missing,
        0.0,
        0.0,
        0,
        0,
        0,
    );
    let score = score_shadow_policy_cohort(
        PolicyDomain::PackSelection.as_str(),
        "incumbent.pack.mmr_redundancy",
        "candidate.pack.facility_location",
        "swarm_heavy",
        vec![missing],
        ShadowPolicyScoringConfig::default(),
    );
    let posture = ShadowPolicyPromotionPosture {
        source_authority_current: false,
        rch_admitted: false,
        local_cargo_clean: false,
    };
    let report =
        promote_shadow_policy_from_score(&score, ShadowPolicyPromotionConfig::default(), posture);

    ensure(
        report.verdict == ShadowPolicyPromotionVerdict::Abstain,
        "missing evidence and unsafe posture abstain",
    )?;
    for reason in [
        "missing_replay_evidence",
        "stale_source_authority",
        "rch_blocked",
        "unsafe_local_cargo_posture",
    ] {
        ensure(
            report.abstention_reasons.iter().any(|item| item == reason),
            format!("abstain includes {reason}"),
        )?;
    }
    ensure(
        report
            .next_commands
            .iter()
            .any(|command| command.contains("check-local-cargo-tripwire")),
        "abstain includes local cargo tripwire repair command",
    )
}

#[test]
fn gate14_shadow_policy_score_regresses_on_required_evidence_or_degraded_delta() -> TestResult {
    let mut point = evidence_point(
        "golden.shadow.cache.regression",
        ShadowEvidenceKind::GoldenFixture,
        ShadowEvidencePosture::Present,
        0.90,
        0.84,
        700,
        760,
        140,
    );
    point.incumbent_degraded_count = 1;
    point.candidate_degraded_count = 2;
    point.dropped_required_evidence_count = 1;

    let report = score_shadow_policy_cohort(
        PolicyDomain::CacheAdmission.as_str(),
        "incumbent.cache.no_cache",
        "candidate.cache.s3_fifo",
        "small",
        vec![point],
        ShadowPolicyScoringConfig::default(),
    );

    ensure(
        report.verdict == ShadowPolicyScoreVerdict::Regresses,
        "required evidence drops or degraded deltas force regression",
    )?;
    ensure(
        report.summary.dropped_required_evidence_count == 1,
        "dropped required evidence is counted",
    )?;
    ensure(
        report.summary.degraded_delta == 1,
        "degraded delta is counted",
    )
}

#[test]
fn gate14_shadow_policy_score_flat_when_candidate_matches_incumbent() -> TestResult {
    let point = evidence_point(
        "manual.fixture.verification.flat",
        ShadowEvidenceKind::ManualFixture,
        ShadowEvidencePosture::Present,
        0.75,
        0.75,
        600,
        600,
        75,
    );

    let report = score_shadow_policy_cohort(
        PolicyDomain::VerificationAdmission.as_str(),
        "incumbent.verification.rch_only",
        "candidate.verification.environment_attestation",
        "ci_smoke",
        vec![point],
        ShadowPolicyScoringConfig::default(),
    );

    ensure(
        report.verdict == ShadowPolicyScoreVerdict::Flat,
        "identical usable evidence is flat",
    )?;
    ensure(
        report.summary.divergence_rate == 0.0,
        "flat evidence does not diverge",
    )
}

#[test]
fn gate14_shadow_policy_score_needs_more_evidence_when_replay_is_missing() -> TestResult {
    let missing = evidence_point(
        "replay.swarm.pack.missing",
        ShadowEvidenceKind::ReplayTrace,
        ShadowEvidencePosture::Missing,
        0.0,
        0.0,
        0,
        0,
        0,
    );

    let report = score_shadow_policy_cohort(
        PolicyDomain::PackSelection.as_str(),
        "incumbent.pack.mmr_redundancy",
        "candidate.pack.facility_location",
        "swarm_heavy",
        vec![missing],
        ShadowPolicyScoringConfig::default(),
    );

    ensure(
        report.verdict == ShadowPolicyScoreVerdict::NeedsMoreEvidence,
        "missing replay evidence must not get a fake score",
    )?;
    ensure(
        report.abstention_reasons == vec!["missing_replay_evidence".to_string()],
        "missing replay evidence records abstention reason",
    )?;
    ensure(
        report.summary.usable_evidence == 0 && report.summary.missing_evidence == 1,
        "missing evidence is separated from usable evidence",
    )
}

#[test]
fn gate14_pack_policy_compare_records_incumbent_and_candidate_without_mutation() -> TestResult {
    let incumbent = PackShadowOutput {
        selected_ids: vec!["mem.release_rule".to_string(), "mem.old_note".to_string()],
        tokens_used: 900,
        quality_score: 0.72,
        time_us: 100,
    };
    let candidate = PackShadowOutput {
        selected_ids: vec![
            "mem.release_rule".to_string(),
            "mem.failure_evidence".to_string(),
            "mem.preflight_warning".to_string(),
        ],
        tokens_used: 980,
        quality_score: 0.86,
        time_us: 120,
    };

    let (verdict, metrics) = compare_outputs(&incumbent, &candidate, &ShadowGateConfig::default());

    ensure(
        verdict == ShadowVerdict::CandidateBetter || verdict == ShadowVerdict::Divergent,
        "candidate should be materially different and higher quality",
    )?;
    ensure(
        metrics.candidate_quality > metrics.incumbent_quality,
        "quality improves",
    )?;
    ensure(
        incumbent.selected_ids.len() == 2,
        "incumbent output is unchanged",
    )?;
    ensure(
        candidate.selected_ids.len() == 3,
        "candidate output is unchanged",
    )
}

#[test]
fn gate14_promotion_is_blocked_by_safety_guards_even_when_candidate_wins() -> TestResult {
    let guards = ShadowPromotionGuards {
        dropped_critical_warnings: true,
        redaction_differences: true,
        p99_regression: false,
        tail_risk_regression: true,
        shadow_mismatch_above_tolerance: false,
    };

    ensure(guards.blocks_promotion(), "guards block promotion")?;
    ensure(
        guards.blocker_codes()
            == vec![
                "dropped_critical_warnings",
                "redaction_differences",
                "tail_risk_regression",
            ],
        "blocker codes are stable",
    )?;
    ensure(
        !candidate_promotion_allowed(ShadowVerdict::CandidateBetter, &guards),
        "candidate better verdict is still blocked by guards",
    )
}

#[test]
fn gate14_shadow_run_report_matches_golden() -> TestResult {
    let mut report = ShadowRunReport::new("candidate.pack.facility_location", "incumbent.pack.mmr")
        .with_command("shadow compare");

    let divergent = DecisionRecord::builder()
        .plane(DecisionPlane::Packing)
        .policy_id("candidate.pack.facility_location")
        .decision_id("decision_pack_001")
        .trace_id("trace_gate14_001")
        .decided_at("2026-05-01T00:00:00Z")
        .outcome("include:mem.failure_evidence")
        .incumbent_outcome("exclude:mem.failure_evidence")
        .reason("candidate surfaced high-severity failure evidence")
        .confidence(0.91)
        .shadow(true)
        .build();

    let matched = DecisionRecord::builder()
        .plane(DecisionPlane::CacheAdmission)
        .policy_id("candidate.cache.s3_fifo")
        .decision_id("decision_cache_001")
        .trace_id("trace_gate14_001")
        .decided_at("2026-05-01T00:00:01Z")
        .outcome("admit")
        .incumbent_outcome("admit")
        .reason("both policies admit repeated key")
        .confidence(0.83)
        .shadow(true)
        .build();

    report.add_from_record(&divergent);
    report.add_from_record(&matched);
    report.compute_avg_confidence();

    let json = render_shadow_run_json(&report);
    ensure_contains(&json, "\"divergenceRate\":0.5000", "divergence rate")?;
    ensure_contains(&json, "\"traceId\":\"trace_gate14_001\"", "trace linkage")?;
    assert_golden("pack_policy_compare", &(json + "\n"))
}

#[test]
fn gate14_shadow_lab_test_event_matches_golden() -> TestResult {
    let score = improving_policy_score_report();
    let report = promote_shadow_policy_from_score(
        &score,
        ShadowPolicyPromotionConfig::default(),
        ShadowPolicyPromotionPosture::default(),
    );
    let json = shadow_lab_proof_event(&report);
    let parsed = serde_json::from_str::<Value>(&json)
        .map_err(|error| format!("shadow lab proof event should parse: {error}"))?;
    ensure(
        parsed.get("schema").and_then(Value::as_str) == Some("ee.test_event.v1"),
        "proof event uses ee.test_event.v1 schema",
    )?;
    ensure(
        parsed.get("kind").and_then(Value::as_str) == Some("golden_compare"),
        "proof event records a golden comparison",
    )?;
    let fields = object_field(&parsed, "fields", "proof event")?;
    for field in [
        "workspace_hash",
        "policy_domain",
        "incumbent_policy_id",
        "candidate_policy_id",
        "promotion_verdict",
        "metric_summary",
        "redaction_status",
        "degraded_codes",
        "first_failure_diagnosis",
        "schema_validation_status",
        "golden_validation_status",
        "rch_status",
    ] {
        object_field(fields, field, "proof event fields")?;
    }
    ensure(
        nested_object_field(fields, &["metric_summary"], "metric summary")?
            .get("redaction_safe")
            .and_then(Value::as_bool)
            == Some(true),
        "proof event metric summary carries redaction status",
    )?;
    assert_golden("shadow_lab_test_event", &(json + "\n"))
}

#[test]
fn gate14_shadow_policy_experiment_schema_pins_admission_contract() -> TestResult {
    let schema = read_schema("ee.shadow_policy_experiment.v1.json")?;
    for field in [
        "schema",
        "experimentId",
        "shadowRunId",
        "sideEffectFree",
        "decisionPlane",
        "policyDomain",
        "incumbentPolicyId",
        "candidatePolicyId",
        "traceInput",
        "admission",
        "redactionPosture",
        "evidence",
        "degraded",
    ] {
        required_contains(&schema, field, "shadow policy experiment schema")?;
    }

    let policy_domain = nested_object_field(&schema, &["$defs", "policyDomain"], "policy domain")?;
    enum_contains(
        policy_domain,
        &[
            "pack_selection",
            "cache_admission",
            "verification_admission",
            "curation_filter",
        ],
        "policy domain",
    )?;

    let admission = nested_object_field(&schema, &["$defs", "admission"], "admission")?;
    for field in [
        "status",
        "sourceAuthority",
        "replayEvidencePosture",
        "localCargoPosture",
        "rchPosture",
        "supportedDomain",
        "abstentionReasons",
    ] {
        required_contains(admission, field, "admission")?;
    }
    let abstention_reasons = nested_object_field(
        admission,
        &["properties", "abstentionReasons", "items"],
        "admission",
    )?;
    enum_contains(
        abstention_reasons,
        &[
            "missing_replay_evidence",
            "stale_source_authority",
            "unsafe_local_cargo_posture",
            "unsupported_policy_domain",
            "rch_blocked",
        ],
        "admission abstention reasons",
    )?;
    redaction_fields_are_default_deny(&schema, "shadow policy experiment schema")
}

#[test]
fn gate14_shadow_policy_inventory_schema_pins_policy_ids_and_abstention_contract() -> TestResult {
    let schema = read_schema("ee.shadow_policy_inventory.v1.json")?;
    for field in [
        "schema",
        "inventoryId",
        "sideEffectFree",
        "policies",
        "redactionPosture",
        "degraded",
    ] {
        required_contains(&schema, field, "shadow policy inventory schema")?;
    }

    let policy_entry = nested_object_field(
        &schema,
        &["$defs", "policyEntry"],
        "shadow policy inventory entry",
    )?;
    for field in [
        "policyId",
        "policyDomain",
        "status",
        "maturity",
        "requiredInputs",
        "supportedCohorts",
        "knownDegradedModes",
        "sideEffectFree",
        "shadowableWithoutMutation",
        "abstentionReason",
    ] {
        required_contains(policy_entry, field, "shadow policy inventory entry")?;
    }

    let policy_id = nested_object_field(&schema, &["$defs", "policyId"], "policy id")?;
    enum_contains(
        policy_id,
        &[
            "incumbent.pack.mmr_redundancy",
            "candidate.pack.facility_location",
            "incumbent.cache.no_cache",
            "candidate.cache.s3_fifo",
            "candidate.verification.environment_attestation",
            "candidate.resource_profile_budget_admission",
            "unsupported.resource_profile_budget_admission",
        ],
        "policy id",
    )?;

    let policy_domain = nested_object_field(&schema, &["$defs", "policyDomain"], "policy domain")?;
    enum_contains(
        policy_domain,
        &[
            "pack_selection",
            "cache_admission",
            "verification_admission",
            "curation_filter",
            "resource_profile_budget_admission",
        ],
        "policy domain",
    )?;

    let status = nested_object_field(&schema, &["$defs", "policyStatus"], "policy status")?;
    enum_contains(status, &["incumbent", "candidate", "unsupported"], "status")?;

    let maturity = nested_object_field(&schema, &["$defs", "policyMaturity"], "maturity")?;
    enum_contains(
        maturity,
        &["stable", "experimental", "fixture_only", "unsupported"],
        "maturity",
    )?;

    redaction_fields_are_default_deny(&schema, "shadow policy inventory schema")
}

#[test]
fn gate14_shadow_policy_verdict_schema_pins_conservative_promotion_contract() -> TestResult {
    let schema = read_schema("ee.shadow_policy_verdict.v1.json")?;
    for field in [
        "schema",
        "scoreSchema",
        "policyDomain",
        "incumbentPolicyId",
        "candidatePolicyId",
        "cohortProfile",
        "sideEffectFree",
        "operatorWarning",
        "scoreVerdict",
        "verdict",
        "confidence",
        "reasonCodes",
        "abstentionReasons",
        "safetyGuardsTriggered",
        "counterEvidence",
        "nextCommands",
        "summary",
        "redactionPosture",
    ] {
        required_contains(&schema, field, "shadow policy verdict schema")?;
    }

    let verdict = nested_object_field(&schema, &["properties", "verdict"], "verdict")?;
    enum_contains(
        verdict,
        &["promote", "hold", "reject", "abstain"],
        "promotion verdict",
    )?;

    let score_verdict =
        nested_object_field(&schema, &["properties", "scoreVerdict"], "score verdict")?;
    enum_contains(
        score_verdict,
        &["improves", "regresses", "flat", "needs_more_evidence"],
        "score verdict",
    )?;

    let operator_warning = nested_object_field(
        &schema,
        &["properties", "operatorWarning", "const"],
        "operator warning",
    )?;
    ensure(
        operator_warning.as_str() == Some("shadow_verdict_is_advisory_only_no_policy_mutation"),
        "operator warning pins no-mutation posture",
    )?;

    let reason_codes = nested_object_field(&schema, &["$defs", "reasonCode"], "reason codes")?;
    enum_contains(
        reason_codes,
        &[
            "score_improves",
            "promotion_thresholds_satisfied",
            "candidate_flat",
            "required_evidence_dropped",
            "missing_replay_evidence",
            "stale_source_authority",
            "unsafe_local_cargo_posture",
        ],
        "reason codes",
    )?;

    let next_command = nested_object_field(
        &schema,
        &["properties", "nextCommands", "items"],
        "next command",
    )?;
    object_field(next_command, "description", "next command item")?;
    redaction_fields_are_default_deny(&schema, "shadow policy verdict schema")
}

#[test]
fn gate14_shadow_policy_comparison_schema_pins_promotion_contract() -> TestResult {
    let schema = read_schema("ee.shadow_policy_comparison.v1.json")?;
    for field in [
        "schema",
        "experimentId",
        "shadowRunId",
        "sideEffectFree",
        "decisionPlane",
        "policyDomain",
        "summary",
        "decisions",
        "verdict",
        "abstentionReasons",
        "safetyGuardsTriggered",
        "confidence",
        "redactionPosture",
        "evidence",
        "counterEvidence",
        "nextCommands",
        "degraded",
    ] {
        required_contains(&schema, field, "shadow policy comparison schema")?;
    }

    let verdict = nested_object_field(&schema, &["properties", "verdict"], "verdict")?;
    enum_contains(
        verdict,
        &["promote", "hold", "reject", "abstain"],
        "verdict",
    )?;

    let summary = nested_object_field(&schema, &["$defs", "comparisonSummary"], "summary")?;
    for field in [
        "totalDecisions",
        "divergedDecisions",
        "matchedDecisions",
        "p50LatencyMs",
        "p95LatencyMs",
        "p99LatencyMs",
        "outputBytesDelta",
        "memoryBytesDelta",
        "degradedDelta",
        "utilityDelta",
    ] {
        required_contains(summary, field, "summary")?;
    }

    let decision = nested_object_field(&schema, &["$defs", "shadowDecision"], "shadow decision")?;
    for field in [
        "decisionId",
        "traceId",
        "decisionPlane",
        "incumbentOutcomeHash",
        "candidateOutcomeHash",
        "diverged",
        "confidence",
        "evidenceRefs",
    ] {
        required_contains(decision, field, "shadow decision")?;
    }
    redaction_fields_are_default_deny(&schema, "shadow policy comparison schema")
}
