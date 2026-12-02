//! D5 field-selector contract tests (bd-17c65.4.5).
//!
//! The implementation and docs/schemas field_presets blocks must stay in
//! lock-step. These tests use a compact matrix fixture so every documented
//! surface is checked across all four presets.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use ee::core::ask::{AskCitation, AskConfidenceComponents, AskReport, ask_data_json};
use ee::output::{
    FieldProfile, FieldSelector, apply_field_selector_to_json, error_response_json,
    field_preset_names_for_command,
};
use proptest::prelude::*;
use proptest::test_runner::{Config as ProptestConfig, TestCaseError};
use serde_json::{Map, Value, json};

type TestResult = Result<(), String>;

const PRESETS: &[(&str, FieldProfile)] = &[
    ("minimal", FieldProfile::Minimal),
    ("summary", FieldProfile::Summary),
    ("standard", FieldProfile::Standard),
    ("full", FieldProfile::Full),
];

#[derive(Debug)]
struct Surface {
    surface: String,
    command: String,
    schema_file: String,
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixture_path(relative: &str) -> PathBuf {
    repo_root().join("tests").join("fixtures").join(relative)
}

fn schema_path(file_name: &str) -> PathBuf {
    repo_root().join("docs").join("schemas").join(file_name)
}

fn read_json(path: PathBuf) -> Result<Value, String> {
    let text =
        fs::read_to_string(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    serde_json::from_str(&text).map_err(|error| format!("parse {}: {error}", path.display()))
}

fn matrix_surfaces() -> Result<Vec<Surface>, String> {
    let matrix = read_json(fixture_path("field_presets/matrix.json"))?;
    let surfaces = matrix
        .get("surfaces")
        .and_then(Value::as_array)
        .ok_or("matrix missing surfaces array")?;
    surfaces
        .iter()
        .map(|surface| {
            Ok(Surface {
                surface: required_str(surface, "surface")?.to_string(),
                command: required_str(surface, "command")?.to_string(),
                schema_file: required_str(surface, "schema_file")?.to_string(),
            })
        })
        .collect()
}

fn required_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing string field {key} in {value}"))
}

fn schema_preset_fields(schema: &Value, preset: &str) -> Result<Vec<String>, String> {
    schema
        .pointer(&format!("/field_presets/{preset}"))
        .and_then(Value::as_array)
        .ok_or_else(|| format!("schema missing field_presets.{preset}"))?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| format!("field_presets.{preset} contains non-string {value}"))
        })
        .collect()
}

#[test]
fn schema_field_presets_match_runtime_matrix() -> TestResult {
    let surfaces = matrix_surfaces()?;
    let expected_rows = surfaces.len() * PRESETS.len();
    let mut checked_rows = 0_usize;

    for surface in surfaces {
        let schema = read_json(schema_path(&surface.schema_file))?;
        for (preset_name, profile) in PRESETS {
            let schema_fields = schema_preset_fields(&schema, preset_name)?;
            let runtime_fields = field_preset_names_for_command(&surface.command, *profile)
                .iter()
                .map(|field| (*field).to_string())
                .collect::<Vec<_>>();
            if schema_fields != runtime_fields {
                return Err(format!(
                    "{} {preset_name}: docs/schemas/{} field_presets differ from runtime: schema={schema_fields:?} runtime={runtime_fields:?}",
                    surface.surface, surface.schema_file
                ));
            }
            checked_rows += 1;
        }
    }

    if checked_rows == expected_rows && checked_rows >= 40 {
        Ok(())
    } else {
        Err(format!(
            "field selector matrix checked {checked_rows} rows; expected at least 40"
        ))
    }
}

#[test]
fn deprecated_context_alias_shares_canonical_pack_presets() -> TestResult {
    for (_, profile) in PRESETS {
        let canonical = field_preset_names_for_command("pack", *profile);
        let alias = field_preset_names_for_command("context", *profile);
        if canonical != alias {
            return Err(format!(
                "deprecated context alias diverged from canonical pack {profile:?} fields: \
                 pack={canonical:?} context={alias:?}"
            ));
        }
    }
    Ok(())
}

#[test]
fn retrieval_presets_never_strip_embedding_backend_attribution() -> TestResult {
    for command in ["search", "pack", "context", "orient"] {
        for profile in [
            FieldProfile::Minimal,
            FieldProfile::Summary,
            FieldProfile::Standard,
        ] {
            let fields = field_preset_names_for_command(command, profile);
            if !fields.contains(&"embed_backend") {
                return Err(format!(
                    "{command} {profile:?} must preserve embed_backend attribution: {fields:?}"
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn ask_presets_preserve_confidence_calibration_after_projection() -> TestResult {
    let expected = json!({
        "status": "heuristic_uncalibrated",
        "calibrated": false,
        "scoreKind": "ask_span_heuristic_v1",
        "calibrationId": null,
    });
    let mut failures = Vec::new();
    for abstained in [false, true] {
        let report = AskReport {
            native_sources: BTreeMap::new(),
            question: "Run cargo fmt before release".into(),
            abstained,
            answer_text: (!abstained).then(|| "[1] Run cargo fmt before release.".into()),
            confidence: if abstained { 0.0 } else { 0.8 },
            confidence_components: AskConfidenceComponents {
                top_span_score: if abstained { 0.0 } else { 0.8 },
                corroboration: 1.0,
                contradiction_penalty: 0.0,
            },
            citations: if abstained {
                vec![]
            } else {
                vec![AskCitation {
                    index: 1,
                    memory_id: "mem_00000000000000000000000001".into(),
                    byte_start: 0,
                    byte_end: "Run cargo fmt before release.".len(),
                    text: "Run cargo fmt before release.".into(),
                    provenance_uri: None,
                    trust_class: "human_explicit".into(),
                    confidence: 0.9,
                    team_provenance: None,
                }]
            },
            sides: None,
            nearest_evidence: None,
            counterfactual_hint: None,
            semantic_degraded: false,
            conflict_detected: false,
            conflict_link: None,
            extractiveness_violated: false,
            candidates_scanned: usize::from(!abstained),
        };
        let response = json!({
            "schema": "ee.response.v2",
            "success": true,
            "data": ask_data_json(&report),
            "degraded": [],
        })
        .to_string();
        for (preset, _) in PRESETS {
            let selected =
                apply_field_selector_to_json(&response, &FieldSelector::parse(preset))
                    .map_err(|error| format!("ask {preset} abstained={abstained}: {error}"))?;
            let selected: Value =
                serde_json::from_str(&selected).map_err(|error| error.to_string())?;
            // Check after projection, and distinguish an absent block/key from
            // the required, present calibrationId=null value.
            let calibration = selected["data"].get("confidenceCalibration");
            if calibration != Some(&expected) {
                failures.push(format!(
                    "ask {preset} abstained={abstained}: confidenceCalibration after projection \
                     expected={expected}, observed={calibration:?}"
                ));
            }
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(failures.join("\n"))
    }
}

#[test]
fn field_selector_presets_apply_to_every_matrix_row() -> TestResult {
    for surface in matrix_surfaces()? {
        let schema = read_json(schema_path(&surface.schema_file))?;
        let response = match surface.command.as_str() {
            "db status" | "diag contention" | "diag plan-cache" => {
                schema["examples"][0].to_string()
            }
            "workspace hygiene" => {
                read_json(repo_root().join("tests/golden/workspace_hygiene_public_json.snap"))?
                    .to_string()
            }
            command => synthetic_response(&schema, command)?,
        };
        for (preset_name, _) in PRESETS {
            let selector = FieldSelector::parse(preset_name);
            let selected = apply_field_selector_to_json(&response, &selector).map_err(|error| {
                format!("{} {preset_name} selector failed: {error}", surface.surface)
            })?;
            let selected_json: Value = serde_json::from_str(&selected)
                .map_err(|error| format!("{} {preset_name} JSON: {error}", surface.surface))?;
            let declared = schema_preset_fields(&schema, preset_name)?;
            if declared.iter().any(|field| field == "*") {
                if selected_json.get("data")
                    != serde_json::from_str::<Value>(&response)
                        .map_err(|error| error.to_string())?
                        .get("data")
                {
                    return Err(format!(
                        "{} full preset must preserve data",
                        surface.surface
                    ));
                }
            } else {
                let observed = selected_names(&selected_json["data"], &declared);
                let expected = declared.into_iter().collect::<BTreeSet<_>>();
                if observed != expected {
                    return Err(format!(
                        "{} {preset_name}: selected names differ: observed={observed:?} expected={expected:?}",
                        surface.surface
                    ));
                }
            }
            if selected_json.get("schema").and_then(Value::as_str) != Some("ee.response.v2") {
                return Err(format!(
                    "{} {preset_name}: envelope schema missing",
                    surface.surface
                ));
            }
            if selected_json.get("success").and_then(Value::as_bool) != Some(true) {
                return Err(format!(
                    "{} {preset_name}: envelope success missing",
                    surface.surface
                ));
            }
            if selected_json.get("fields").and_then(Value::as_str) != Some(*preset_name) {
                return Err(format!(
                    "{} {preset_name}: fields indicator missing",
                    surface.surface
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn dotted_presets_select_only_the_documented_branches() -> TestResult {
    let cases = [
        (
            "ee.db.inspect.v1.json",
            "summary",
            json!({"command": "db status", "report": {
                "databasePath": "/workspace/.ee/ee.db", "exists": true, "error": null
            }}),
        ),
        (
            "ee.diag.contention.v1.json",
            "minimal",
            json!({"command": "diag contention", "report": {
                "schemaTag": "ee.diag.contention.v1", "overallPosture": "ok"
            }}),
        ),
        (
            "ee.diag.plan_cache.v1.json",
            "minimal",
            json!({"command": "diag plan-cache", "report": {
                "enabled": true, "capacity": 1024, "currentSize": 12
            }}),
        ),
        (
            "ee.workspace_hygiene.v1.json",
            "minimal",
            json!({
                "schema": "ee.workspace_hygiene.v1", "command": "workspace hygiene",
                "readOnly": true, "gitSummary": {"dirtyPathCount": 1},
                "outputTruncation": {"truncated": false},
                "secretScan": {"skippedContentScanCount": 0}
            }),
        ),
    ];
    for (schema_file, preset, expected) in cases {
        let input = if schema_file == "ee.workspace_hygiene.v1.json" {
            read_json(repo_root().join("tests/golden/workspace_hygiene_public_json.snap"))?
        } else {
            read_json(schema_path(schema_file))?["examples"][0].clone()
        };
        let selected =
            apply_field_selector_to_json(&input.to_string(), &FieldSelector::parse(preset))
                .map_err(|error| error.to_string())?;
        let selected: Value = serde_json::from_str(&selected).map_err(|error| error.to_string())?;
        assert_eq!(selected["data"], expected, "{schema_file} {preset}");
        assert_eq!(selected["degraded"], input["degraded"], "{schema_file}");
    }
    Ok(())
}

#[test]
fn explicit_dotted_fields_follow_arrays_and_bare_names_retain_recursive_selection() -> TestResult {
    let response = json!({
        "schema": "ee.response.v2", "success": true, "degraded": [],
        "data": {
            "command": "diag plan-cache",
            "report": {"topKeys": [
                {"key": "one", "count": 2, "secret": "unselected"},
                {"key": "two", "count": 1, "secret": "unselected"}
            ]},
            "other": {"topKeys": [{"key": "other"}]}
        }
    })
    .to_string();

    for (selector, expected) in [
        (
            "report.topKeys.key,report.topKeys.count",
            json!({"report": {"topKeys": [
                {"key": "one", "count": 2}, {"key": "two", "count": 1}
            ]}}),
        ),
        (
            "key",
            json!({
                "report": {"topKeys": [{"key": "one"}, {"key": "two"}]},
                "other": {"topKeys": [{"key": "other"}]}
            }),
        ),
    ] {
        let selected = apply_field_selector_to_json(&response, &FieldSelector::parse(selector))
            .map_err(|error| error.to_string())?;
        let selected: Value = serde_json::from_str(&selected).map_err(|error| error.to_string())?;
        assert_eq!(selected["data"], expected, "{selector}");
    }
    let error = apply_field_selector_to_json(&response, &FieldSelector::parse("report.other.key"))
        .expect_err("a leaf that exists elsewhere cannot validate a wrong parent path");
    let error: Value =
        serde_json::from_str(&error_response_json(&error)).map_err(|error| error.to_string())?;
    assert_eq!(error["error"]["code"], "usage_unknown_field");
    Ok(())
}

#[test]
fn dotted_additions_preserve_selected_roots_and_empty_arrays() -> TestResult {
    let report = json!({"x": 1, "inside": 2, "sibling": 3, "topKeys": []});
    let response = json!({
        "schema": "ee.response.v2", "success": true, "degraded": [],
        "data": {"report": report, "other": {"outside": true}}
    })
    .to_string();
    for (fields, expected) in [
        // The flat selector already retained the entire report.
        (
            "report,outside,report.x",
            json!({"report": report, "other": {"outside": true}}),
        ),
        // Here the flat selector narrowed report; the dotted selection
        // adds x without reviving the excluded sibling.
        (
            "report,inside,report.x",
            json!({"report": {"inside": 2, "x": 1}}),
        ),
        ("report.topKeys.key", json!({"report": {"topKeys": []}})),
    ] {
        let selected = apply_field_selector_to_json(&response, &FieldSelector::parse(fields))
            .map_err(|error| error.to_string())?;
        let selected: Value = serde_json::from_str(&selected).map_err(|error| error.to_string())?;
        assert_eq!(selected["data"], expected, "{fields}");
    }
    Ok(())
}

#[test]
fn claim_gate_summary_preset_uses_gate_safety_fields_bd_kua65_1() -> TestResult {
    let response = json!({
        "schema": "ee.response.v2",
        "success": true,
        "data": {
            "schema": "ee.swarm.work_packet.claim_gate.v1",
            "gateId": "swarm_work_packet_claim_gate_test",
            "packetId": "swarm_work_packet_test",
            "workspace": "[WORKSPACE]",
            "redactionStatus": "counts_ids_statuses_path_patterns_command_templates_no_mail_body_no_file_content",
            "requestedCandidateId": "bd-kua65.1",
            "verdict": "blocked_by_verification",
            "safeToClaim": false,
            "selectedCandidate": null,
            "sourceAuthority": {"trackerAuthoritative": true},
            "actionableQueue": {"queueState": "evaluated", "rowCount": 0},
            "resourceAdmission": {"status": "allowed"},
            "unsafeReasons": ["rch_remote_verification_required"],
            "staleReasons": [],
            "sourceRefs": [],
            "degradedCodes": [],
            "nextCommandActions": [{
                "commandId": "bead_show_candidate",
                "displayCommand": "br show bd-kua65.1 --json",
                "argv": ["br", "show", "bd-kua65.1", "--json"],
                "shellRequired": false,
                "mutatesState": false,
                "copySafety": "safe_structured_argv",
                "requiredSubstrate": "beads",
                "when": "inspect candidate"
            }],
            "claimCommandAction": null,
            "recoveryActions": []
        },
        "degraded": []
    })
    .to_string();

    let selected = apply_field_selector_to_json(&response, &FieldSelector::parse("summary"))
        .map_err(|error| error.to_string())?;
    let selected_json: Value =
        serde_json::from_str(&selected).map_err(|error| error.to_string())?;
    assert_data_keys(
        &selected_json,
        &[
            "schema",
            "workspace",
            "redactionStatus",
            "requestedCandidateId",
            "verdict",
            "safeToClaim",
            "selectedCandidate",
            "sourceAuthority",
            "actionableQueue",
            "resourceAdmission",
            "unsafeReasons",
            "staleReasons",
            "degradedCodes",
            "nextCommandActions",
            "claimCommandAction",
            "recoveryActions",
        ],
        "claim-gate summary",
    )?;
    if selected_json.pointer("/data/command").is_some() {
        return Err("claim-gate summary must not request default command field".to_string());
    }
    if selected_json
        .pointer("/data/safeToClaim")
        .and_then(Value::as_bool)
        != Some(false)
    {
        return Err("claim-gate summary must preserve safeToClaim".to_string());
    }
    if selected_json
        .pointer("/data/verdict")
        .and_then(Value::as_str)
        != Some("blocked_by_verification")
    {
        return Err("claim-gate summary must preserve verdict".to_string());
    }

    let unknown = apply_field_selector_to_json(&response, &FieldSelector::parse("command"))
        .expect_err("explicit command field must remain invalid for claim-gate data");
    let unknown_json: Value =
        serde_json::from_str(&error_response_json(&unknown)).map_err(|error| error.to_string())?;
    if unknown_json.pointer("/error/code").and_then(Value::as_str) != Some("usage_unknown_field") {
        return Err(format!(
            "explicit unknown field code mismatch for claim-gate: {unknown_json}"
        ));
    }
    Ok(())
}

/// The summary renderer inserts these keys when they are present, and an
/// explicit `--fields summary` re-projects through the preset list, so the
/// list must name every one of them (bd-ubvs0). memoryDrift and
/// gitOperationState are standard-only and must still be dropped, which is
/// also what proves the projection ran rather than passing the input through.
#[test]
fn swarm_brief_summary_preset_keeps_optional_summary_keys_bd_ubvs0() -> TestResult {
    let response = json!({
        "schema": "ee.response.v2",
        "success": true,
        "data": {
            "schema": "ee.swarm.brief.v1",
            "workspace": ".",
            "redactionStatus": "paths_counts_subjects_only_no_content",
            "recommendations": [],
            "adaptive": {},
            "delta": {},
            "duplicateWork": {},
            "ownershipSnapshot": {},
            "dirtyFileOwnership": [{}],
            "compileBlockerAttribution": {},
            "knowledgeGaps": [{"queryHash": "h", "missCount": 3, "reasons": []}],
            "memoryDrift": {},
            "gitOperationState": {},
            "degraded": []
        }
    })
    .to_string();

    let selected = apply_field_selector_to_json(&response, &FieldSelector::parse("summary"))
        .map_err(|error| error.to_string())?;
    let selected_json: Value =
        serde_json::from_str(&selected).map_err(|error| error.to_string())?;
    if selected_json.get("fields").and_then(Value::as_str) != Some("summary") {
        return Err(format!(
            "swarm brief summary was not projected: {selected_json}"
        ));
    }
    assert_data_keys(
        &selected_json,
        &[
            "schema",
            "workspace",
            "redactionStatus",
            "recommendations",
            "adaptive",
            "delta",
            "duplicateWork",
            "ownershipSnapshot",
            "dirtyFileOwnership",
            "compileBlockerAttribution",
            "knowledgeGaps",
            "degraded",
        ],
        "swarm brief explicit summary",
    )
}

#[test]
fn status_and_swarm_brief_full_keys_are_preset_reachable() -> TestResult {
    for coverage in [
        FullKeyCoverage {
            surface: "status",
            schema_file: "ee.status.v1.json",
            non_full_presets: &["minimal", "summary", "standard"],
            full_only_fields: &[],
        },
        FullKeyCoverage {
            surface: "swarm_brief",
            schema_file: "swarm/ee.swarm.brief.v1.json",
            non_full_presets: &["minimal", "summary", "standard"],
            full_only_fields: &[],
        },
    ] {
        let schema = read_json(schema_path(coverage.schema_file))?;
        let full_fields = top_level_schema_keys(response_data_schema(&schema)?);
        let reachable_fields = reachable_fields_from_presets(
            &schema,
            coverage.non_full_presets,
            &full_fields,
            coverage.surface,
        )?;
        let full_only_fields = coverage
            .full_only_fields
            .iter()
            .copied()
            .map(str::to_string)
            .collect::<BTreeSet<_>>();

        let stale_full_only = full_only_fields
            .difference(&full_fields)
            .cloned()
            .collect::<BTreeSet<_>>();
        if !stale_full_only.is_empty() {
            return Err(format!(
                "{} full-only classification names fields absent from full schema: {stale_full_only:?}",
                coverage.surface
            ));
        }

        let accounted_for = reachable_fields
            .union(&full_only_fields)
            .cloned()
            .collect::<BTreeSet<_>>();
        let missing = full_fields
            .difference(&accounted_for)
            .cloned()
            .collect::<BTreeSet<_>>();
        if !missing.is_empty() {
            return Err(format!(
                "{} full schema keys are not reachable through non-full presets and are not classified full-only: {missing:?}",
                coverage.surface
            ));
        }
    }
    Ok(())
}

#[test]
fn explicit_list_and_preset_additions_are_precise() -> TestResult {
    let schema = read_json(schema_path("ee.status.v1.json"))?;
    let response = synthetic_response(&schema, "status")?;

    let explicit =
        apply_field_selector_to_json(&response, &FieldSelector::parse("command,version"))
            .map_err(|error| error.to_string())?;
    let explicit_json: Value =
        serde_json::from_str(&explicit).map_err(|error| error.to_string())?;
    assert_data_keys(&explicit_json, &["command", "version"], "explicit list")?;

    let mixed =
        apply_field_selector_to_json(&response, &FieldSelector::parse("preset=summary,runtime"))
            .map_err(|error| error.to_string())?;
    let mixed_json: Value = serde_json::from_str(&mixed).map_err(|error| error.to_string())?;
    assert_data_keys(
        &mixed_json,
        &[
            "command",
            "version",
            "workspace",
            "posture",
            "singleFlight",
            "writeGroupCommit",
            "flightRecorder",
            "qos",
            "rchWorkerPressure",
            "verificationPosture",
            "verificationLedger",
            "hostCalibration",
            "search",
            "capabilities",
            "runtime",
        ],
        "preset plus addition",
    )
}

#[test]
fn unknown_and_conflicting_fields_have_structured_usage_codes() -> TestResult {
    let schema = read_json(schema_path("ee.status.v1.json"))?;
    let response = synthetic_response(&schema, "status")?;

    let unknown = apply_field_selector_to_json(&response, &FieldSelector::parse("missingField"))
        .expect_err("unknown field must fail");
    let unknown_json: Value =
        serde_json::from_str(&error_response_json(&unknown)).map_err(|error| error.to_string())?;
    if unknown_json.pointer("/error/code").and_then(Value::as_str) != Some("usage_unknown_field") {
        return Err(format!("unknown field code mismatch: {unknown_json}"));
    }
    if unknown_json
        .pointer("/error/details/acceptedFields")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        return Err("unknown field error must include acceptedFields".to_string());
    }

    let conflict =
        apply_field_selector_to_json(&response, &FieldSelector::parse("minimal,summary"))
            .expect_err("conflicting presets must fail");
    let conflict_json: Value =
        serde_json::from_str(&error_response_json(&conflict)).map_err(|error| error.to_string())?;
    if conflict_json.pointer("/error/code").and_then(Value::as_str)
        != Some("usage_conflicting_presets")
    {
        return Err(format!("conflicting preset code mismatch: {conflict_json}"));
    }
    Ok(())
}

fn arbitrary_field_selector_text() -> impl Strategy<Value = String> {
    proptest::collection::vec(any::<char>(), 0..96).prop_map(|chars| chars.into_iter().collect())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(96))]

    #[test]
    fn arbitrary_field_selector_strings_are_total_and_enveloped(raw in arbitrary_field_selector_text()) {
        let schema = read_json(schema_path("ee.status.v1.json")).expect("status schema fixture");
        let response = synthetic_response(&schema, "status").expect("synthetic status response");
        let selector = FieldSelector::parse(&raw);

        match apply_field_selector_to_json(&response, &selector) {
            Ok(rendered) => {
                let value: Value = serde_json::from_str(&rendered)
                    .map_err(|error| TestCaseError::fail(format!("success JSON parses: {error}")))?;
                prop_assert_eq!(value.get("schema").and_then(Value::as_str), Some("ee.response.v2"));
                prop_assert_eq!(value.get("success").and_then(Value::as_bool), Some(true));
                prop_assert!(value.get("data").and_then(Value::as_object).is_some());
            }
            Err(error) => {
                let rendered = error_response_json(&error);
                let value: Value = serde_json::from_str(&rendered)
                    .map_err(|parse_error| TestCaseError::fail(format!("error JSON parses: {parse_error}")))?;
                prop_assert_eq!(value.get("schema").and_then(Value::as_str), Some("ee.error.v2"));
                prop_assert!(
                    value.pointer("/error/code")
                        .and_then(Value::as_str)
                        .is_some_and(|code| !code.is_empty())
                );
            }
        }
    }
}

fn assert_data_keys(value: &Value, expected: &[&str], label: &str) -> TestResult {
    let data = value
        .get("data")
        .and_then(Value::as_object)
        .ok_or_else(|| format!("{label}: missing data object"))?;
    let observed = data.keys().map(String::as_str).collect::<BTreeSet<_>>();
    let expected = expected.iter().copied().collect::<BTreeSet<_>>();
    if observed == expected {
        Ok(())
    } else {
        Err(format!(
            "{label}: data keys differ observed={observed:?} expected={expected:?}"
        ))
    }
}

fn selected_names(value: &Value, declared: &[String]) -> BTreeSet<String> {
    let declared = declared.iter().map(String::as_str).collect::<BTreeSet<_>>();
    let mut observed = BTreeSet::new();
    collect_selected_names(value, "", &declared, &mut observed);
    observed
}

fn collect_selected_names(
    value: &Value,
    prefix: &str,
    declared: &BTreeSet<&str>,
    observed: &mut BTreeSet<String>,
) {
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                if declared.contains(key.as_str()) {
                    observed.insert(key.clone());
                }
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                if declared.contains(path.as_str()) {
                    observed.insert(path.clone());
                }
                collect_selected_names(child, &path, declared, observed);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_selected_names(item, prefix, declared, observed);
            }
        }
        _ => {}
    }
}

fn synthetic_response(schema: &Value, command: &str) -> Result<String, String> {
    let data_schema = response_data_schema(schema)?;
    let mut data = sample_object_from_schema(data_schema);
    if data_schema.pointer("/properties/command").is_some() {
        data.insert("command".to_string(), Value::String(command.to_string()));
    }
    enrich_surface_samples(command, &mut data);
    let response = json!({
        "schema": "ee.response.v2",
        "success": true,
        "data": data,
    });
    Ok(response.to_string())
}

#[derive(Debug)]
struct FullKeyCoverage {
    surface: &'static str,
    schema_file: &'static str,
    non_full_presets: &'static [&'static str],
    full_only_fields: &'static [&'static str],
}

fn response_data_schema(schema: &Value) -> Result<&Value, String> {
    if let Some(data_schema) = schema.pointer("/properties/data") {
        return Ok(data_schema);
    }
    if schema
        .pointer("/properties/schema/const")
        .and_then(Value::as_str)
        .is_some()
    {
        return Ok(schema);
    }
    Err("schema missing /properties/data or data payload schema const".to_string())
}

fn top_level_schema_keys(schema: &Value) -> BTreeSet<String> {
    schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().cloned().collect())
        .unwrap_or_default()
}

fn reachable_fields_from_presets(
    schema: &Value,
    presets: &[&str],
    full_fields: &BTreeSet<String>,
    surface: &str,
) -> Result<BTreeSet<String>, String> {
    let mut reachable = BTreeSet::new();
    for preset in presets {
        for field in schema_preset_fields(schema, preset)? {
            if field == "*" {
                reachable.extend(full_fields.iter().cloned());
                continue;
            }
            if !full_fields.contains(&field) {
                return Err(format!(
                    "{surface} {preset} preset references field absent from full schema: {field}"
                ));
            }
            reachable.insert(field);
        }
    }
    Ok(reachable)
}

fn sample_object_from_schema(schema: &Value) -> Map<String, Value> {
    let mut object = Map::new();
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (key, property_schema) in properties {
            object.insert(key.clone(), sample_value_for_schema(key, property_schema));
        }
    }
    object
}

fn sample_value_for_schema(key: &str, schema: &Value) -> Value {
    if let Some(constant) = schema.get("const") {
        return constant.clone();
    }
    match schema.get("type") {
        Some(Value::String(kind)) => sample_value_for_type(key, kind, schema),
        Some(Value::Array(kinds)) => {
            if kinds.iter().any(|kind| kind.as_str() == Some("string")) {
                Value::String(format!("{key}-sample"))
            } else if kinds.iter().any(|kind| kind.as_str() == Some("integer")) {
                json!(1)
            } else if kinds.iter().any(|kind| kind.as_str() == Some("number")) {
                json!(1.0)
            } else if kinds.iter().any(|kind| kind.as_str() == Some("boolean")) {
                json!(true)
            } else {
                Value::Null
            }
        }
        _ => {
            if let Some(one_of) = schema.get("oneOf").and_then(Value::as_array) {
                one_of
                    .first()
                    .map(|schema| sample_value_for_schema(key, schema))
                    .unwrap_or(Value::Null)
            } else {
                Value::String(format!("{key}-sample"))
            }
        }
    }
}

fn sample_value_for_type(key: &str, kind: &str, schema: &Value) -> Value {
    match kind {
        "string" => Value::String(format!("{key}-sample")),
        "integer" => json!(1),
        "number" => json!(1.0),
        "boolean" => json!(true),
        "array" => {
            let item_schema = schema.get("items").unwrap_or(&Value::Null);
            Value::Array(vec![sample_value_for_schema(key, item_schema)])
        }
        "object" => {
            let object = sample_object_from_schema(schema);
            if object.is_empty() {
                json!({"sample": true})
            } else {
                Value::Object(object)
            }
        }
        _ => Value::Null,
    }
}

fn enrich_surface_samples(command: &str, data: &mut Map<String, Value>) {
    match command {
        "memory show" => {
            data.insert(
                "memory".to_string(),
                json!({
                    "id": "mem_00000000000000000000000001",
                    "level": "procedural",
                    "kind": "rule",
                    "content": "Run cargo fmt --check.",
                    "confidence": 0.9
                }),
            );
        }
        "curate candidates" => {
            data.insert(
                "candidates".to_string(),
                json!([{
                    "candidateId": "cand_000000000000000000000001",
                    "content": "Run cargo fmt --check.",
                    "score": 0.9
                }]),
            );
        }
        _ => {}
    }
}
