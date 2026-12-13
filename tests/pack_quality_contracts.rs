use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[path = "support/isolated_ee.rs"]
mod isolated_ee;

use insta::assert_snapshot;
use serde_json::Value;

type TestResult = Result<(), String>;

fn run_ee(args: &[&str]) -> Result<std::process::Output, String> {
    let root = tempfile::Builder::new()
        .prefix("ee-pack-quality-contract-")
        .tempdir()
        .map_err(|error| error.to_string())?
        .keep();
    isolated_ee::isolated_ee_command(&root)?
        .args(args)
        .output()
        .map_err(|error| format!("failed to run ee: {error}"))
}

/// Check the retained production output before normalizing run-specific paths.
/// Selection order, quality measurements and degradation verdicts are never
/// scrubbed: identical evaluations must produce those in the same order.
fn scrub_pack_quality_report(value: &mut Value) -> TestResult {
    let comparisons = value
        .pointer("/data/report/comparisons")
        .and_then(Value::as_array)
        .ok_or("missing report comparisons")?
        .clone();
    let artifacts = value
        .pointer_mut("/data/artifactPaths")
        .and_then(Value::as_array_mut)
        .ok_or("missing artifactPaths")?;
    if artifacts.len() != comparisons.len() || artifacts.is_empty() {
        return Err("each evaluated case must retain its production pack artifact".into());
    }
    for (index, artifact) in artifacts.iter_mut().enumerate() {
        let workspace = artifact["workspace"].as_str().ok_or("missing workspace")?;
        let workspace = Path::new(workspace);
        let output = artifact["stdout"].as_str().ok_or("missing stdout path")?;
        if !workspace.is_absolute() || Path::new(output) != workspace.join("pack.json") {
            return Err(format!(
                "artifact must name its actual workspace pack: {artifact}"
            ));
        }
        let expected_workspace = ee::core::workspace::stable_workspace_id(workspace);
        if artifact["workspaceId"] != expected_workspace || !artifact["stderr"].is_null() {
            return Err(format!(
                "invalid retained workspace identity or stderr: {artifact}"
            ));
        }
        let bytes = std::fs::read(output)
            .map_err(|error| format!("read retained pack {output}: {error}"))?;
        let pack: Value = serde_json::from_slice(&bytes)
            .map_err(|error| format!("parse retained pack {output}: {error}"))?;
        let comparison = comparisons
            .iter()
            .find(|case| case["case_id"] == artifact["caseId"])
            .ok_or("artifact has no evaluated case")?;
        let items = pack
            .pointer("/data/pack/items")
            .and_then(Value::as_array)
            .ok_or("retained output has no pack items")?;
        let ids = items
            .iter()
            .map(|item| item["memoryId"].clone())
            .collect::<Vec<_>>();
        if comparison["actual_selected_ids"] != Value::Array(ids)
            || comparison["actual_tokens_used"] != pack["data"]["pack"]["budget"]["usedTokens"]
        {
            return Err(format!(
                "report measurements disagree with retained pack {output}"
            ));
        }
        if !items.iter().all(|item| {
            item["provenance"]
                .as_array()
                .is_some_and(|entries| !entries.is_empty())
        }) || comparison["provenance_density"] != 1.0
        {
            return Err(format!(
                "release fixture must retain provenance for every item: {output}"
            ));
        }
        let placeholder = format!("[PACK_WORKSPACE_{index}]");
        artifact["stdout"] = Value::String(format!("{placeholder}/pack.json"));
        artifact["workspace"] = Value::String(placeholder);
        artifact["workspaceId"] = Value::String(format!("[PACK_WORKSPACE_ID_{index}]"));
    }
    *value
        .pointer_mut("/data/fixtureDir")
        .ok_or("missing fixtureDir")? = Value::String("[FIXTURE_DIR]".into());
    Ok(())
}

#[test]
fn pack_quality_report_schema_is_registered() -> TestResult {
    let output = run_ee(&["--json", "version"])?;
    let stdout = String::from_utf8(output.stdout).map_err(|e| format!("stdout not UTF-8: {e}"))?;
    let value: Value =
        serde_json::from_str(&stdout).map_err(|e| format!("version output not JSON: {e}"))?;

    let schemas = value
        .pointer("/data/schemas")
        .and_then(Value::as_array)
        .ok_or("missing /data/schemas array")?;

    let schema_names: BTreeSet<&str> = schemas
        .iter()
        .filter_map(|s| s.get("name").and_then(Value::as_str))
        .collect();

    if !schema_names.contains("pack_quality_report") {
        return Err(format!(
            "pack_quality_report not in registered schemas: {:?}",
            schema_names
        ));
    }

    Ok(())
}

#[test]
fn pack_quality_report_has_stable_field_names() -> TestResult {
    let output = run_ee(&[
        "--json",
        "eval",
        "run",
        "release_failure",
        "--pack-quality",
        "--scenario",
        "usr_pre_task_brief",
    ])?;

    if !output.status.success() {
        return Err(format!(
            "eval run --pack-quality failed (status {}, code {:?}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }

    let stdout = String::from_utf8(output.stdout).map_err(|e| format!("stdout not UTF-8: {e}"))?;
    let stderr = String::from_utf8(output.stderr).map_err(|e| format!("stderr not UTF-8: {e}"))?;

    if !stderr.is_empty() {
        return Err(format!(
            "pack-quality JSON mode must keep diagnostics off stdout, got stderr: {stderr}"
        ));
    }

    let mut value: Value =
        serde_json::from_str(&stdout).map_err(|e| format!("pack-quality output not JSON: {e}"))?;

    let schema = value
        .pointer("/schema")
        .and_then(Value::as_str)
        .ok_or("missing /schema")?;
    if schema != "ee.response.v2" {
        return Err(format!("expected ee.response.v2, got {schema}"));
    }

    let report_schema = value
        .pointer("/data/report/schema")
        .and_then(Value::as_str)
        .ok_or("missing /data/report/schema")?;
    if report_schema != "ee.eval.pack_quality_report.v1" {
        return Err(format!(
            "expected ee.eval.pack_quality_report.v1, got {report_schema}"
        ));
    }

    let required_fields = [
        "/data/command",
        "/data/mode",
        "/data/report/fixture_id",
        "/data/report/aggregate_verdict",
        "/data/report/cases_total",
        "/data/report/cases_within",
        "/data/report/cases_drift",
        "/data/report/cases_regression",
        "/data/report/cases_inconclusive",
        "/data/report/comparisons",
    ];

    for field in &required_fields {
        if value.pointer(field).is_none() {
            return Err(format!("missing required field: {field}"));
        }
    }

    scrub_pack_quality_report(&mut value)?;
    let value = serde_json::to_string_pretty(&value).map_err(|error| error.to_string())?;
    assert_snapshot!("pack_quality_report_stable_fields", value);

    Ok(())
}

#[test]
fn pack_quality_report_arrays_are_deterministically_sorted() -> TestResult {
    let output1 = run_ee(&[
        "--json",
        "eval",
        "run",
        "release_failure",
        "--pack-quality",
        "--scenario",
        "usr_pre_task_brief",
    ])?;
    let output2 = run_ee(&[
        "--json",
        "eval",
        "run",
        "release_failure",
        "--pack-quality",
        "--scenario",
        "usr_pre_task_brief",
    ])?;

    for (label, output) in [("first", &output1), ("second", &output2)] {
        if !output.status.success() {
            return Err(format!(
                "{label} evaluation failed before deterministic comparison (status {}, code {:?}):\nstdout:\n{}\nstderr:\n{}",
                output.status,
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            ));
        }
    }

    let stdout1 =
        String::from_utf8(output1.stdout).map_err(|e| format!("stdout1 not UTF-8: {e}"))?;
    let stdout2 =
        String::from_utf8(output2.stdout).map_err(|e| format!("stdout2 not UTF-8: {e}"))?;

    let mut v1: Value =
        serde_json::from_str(&stdout1).map_err(|e| format!("output1 not JSON: {e}"))?;
    let mut v2: Value =
        serde_json::from_str(&stdout2).map_err(|e| format!("output2 not JSON: {e}"))?;

    scrub_pack_quality_report(&mut v1)?;
    scrub_pack_quality_report(&mut v2)?;

    if v1 != v2 {
        return Err(format!(
            "pack-quality reports differ between identical runs:\nfirst:\n{v1}\nsecond:\n{v2}"
        ));
    }

    Ok(())
}

#[test]
fn pack_quality_lexical_only_branch_is_reported() -> TestResult {
    let output = run_ee(&[
        "--json",
        "eval",
        "run",
        "release_failure",
        "--pack-quality",
        "--scenario",
        "usr_pre_task_brief",
    ])?;

    if !output.status.success() {
        return Err(format!(
            "eval run --pack-quality failed (status {}, code {:?}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }

    let stdout = String::from_utf8(output.stdout).map_err(|e| format!("stdout not UTF-8: {e}"))?;
    let value: Value =
        serde_json::from_str(&stdout).map_err(|e| format!("output not JSON: {e}"))?;

    let degraded_branches = value
        .pointer("/data/degradedBranches")
        .and_then(Value::as_array)
        .ok_or("missing /data/degradedBranches")?;

    let has_lexical_only = degraded_branches.iter().any(|branch| {
        branch["code"] == "embed_model_unavailable"
            && branch["executed"] == true
            && branch["mode"] == "observed_pack_output"
            && branch["observedCaseIds"] == serde_json::json!(["pq.release_failure.context.v1"])
    });

    if !has_lexical_only {
        return Err(format!(
            "expected observed hash-fallback degraded branch, got: {:?}",
            degraded_branches
        ));
    }

    Ok(())
}

#[test]
fn pack_quality_artifact_paths_are_reported() -> TestResult {
    let output = run_ee(&[
        "--json",
        "eval",
        "run",
        "release_failure",
        "--pack-quality",
        "--scenario",
        "usr_pre_task_brief",
    ])?;

    if !output.status.success() {
        return Err(format!(
            "eval run --pack-quality failed (status {}, code {:?}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }

    let stdout = String::from_utf8(output.stdout).map_err(|e| format!("stdout not UTF-8: {e}"))?;
    let mut value: Value =
        serde_json::from_str(&stdout).map_err(|e| format!("output not JSON: {e}"))?;

    let artifact_paths = value
        .pointer("/data/artifactPaths")
        .and_then(Value::as_array)
        .ok_or("missing /data/artifactPaths")?;

    if artifact_paths.is_empty() {
        return Err("artifactPaths should not be empty for pack-quality run".to_string());
    }

    scrub_pack_quality_report(&mut value)
}

#[test]
fn pack_quality_ignores_unrelated_global_writes_without_a_model() -> TestResult {
    let root = tempfile::Builder::new()
        .prefix("ee-pack-quality-global-")
        .tempdir()
        .map_err(|error| error.to_string())?
        .keep();
    let evaluate = || -> Result<Value, String> {
        let output = isolated_ee::isolated_ee_command(&root)?
            .args(["--json", "eval", "run", "release_failure", "--pack-quality"])
            .output()
            .map_err(|error| error.to_string())?;
        let mut value: Value =
            serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
        if !output.status.success() || value["success"] != true {
            return Err(format!("release control failed: {value}"));
        }
        scrub_pack_quality_report(&mut value)?;
        let comparison = &value["data"]["report"]["comparisons"][0];
        assert_eq!(
            comparison["actual_selected_ids"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(
            comparison["actual_degradation_codes"],
            serde_json::json!(["embed_model_unavailable"])
        );
        Ok(value)
    };
    let empty = evaluate()?;
    write_unrelated_global(&root)?;
    assert_eq!(empty, evaluate()?);
    Ok(())
}

fn write_unrelated_global(root: &Path) -> TestResult {
    let write = isolated_ee::isolated_ee_command(root)?
        .current_dir(root)
        .args([
            "remember",
            "--global",
            "Before release verify the unrelated global workflow.",
            "--level",
            "semantic",
            "--kind",
            "rule",
            "--json",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    if !write.status.success() || !root.join("xdg-data/ee/global/ee.db").is_file() {
        return Err(format!(
            "failed to seed the isolated global store: {write:?}"
        ));
    }
    Ok(())
}

#[test]
fn pack_quality_batch_reports_every_case_and_propagates_regressions() -> TestResult {
    let root = &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/eval");
    let mut expected = BTreeSet::new();
    for fixture in ee::eval::discover_fixtures(root).map_err(|error| error.to_string())? {
        let scenario =
            ee::eval::load_scenario(&fixture.scenario_path).map_err(|error| error.to_string())?;
        if let Some(quality) = scenario.pack_quality_expectations {
            for case in quality.cases {
                assert!(expected.insert((fixture.fixture_id.clone(), case.case_id)));
            }
        }
    }
    assert_eq!(expected.len(), 13, "review changes to the evaluated corpus");
    let mut binary = std::fs::File::open(env!("CARGO_BIN_EXE_ee")).map_err(|e| e.to_string())?;
    let mut digest = blake3::Hasher::new();
    std::io::copy(&mut binary, &mut digest).map_err(|e| e.to_string())?;
    let binary_hash = digest.finalize().to_hex().to_string();
    let mut baseline: Option<BTreeMap<String, Value>> = None;
    for populated in [false, true] {
        let home = isolated_ee::outside_workspace_tempdir()?.keep();
        let global = home.join("xdg-data/ee/global/ee.db");
        if populated {
            write_unrelated_global(&home)?;
        }
        for attempt in 1..=2 {
            assert_eq!(global.is_file(), populated);
            let started = std::time::Instant::now();
            let output = isolated_ee::isolated_ee_command(&home)?
                .current_dir(&home)
                .args(["--json", "eval", "run", "--pack-quality", "--fixture-dir"])
                .arg(root)
                .output()
                .map_err(|error| format!("run quality matrix: {error}"))?;
            let elapsed = started.elapsed().as_millis();
            let (cases, artifacts) = checked_batch(&output, expected.clone())?;
            let receipt = serde_json::json!({
                "binaryBlake3": binary_hash, "populated": populated, "attempt": attempt,
                "elapsedMs": elapsed, "exit": output.status.code(), "artifacts": artifacts,
                "cases": cases.len(), "stderrBytes": output.stderr.len()
            });
            eprintln!("EE_QUALITY_BATCH={receipt}");
            assert_eq!(global.is_file(), populated);
            if let Some(original) = &baseline {
                for (id, case) in &cases {
                    assert_eq!(original.get(id), Some(case), "judgment changed for {id}");
                }
            } else {
                baseline = Some(cases);
            }
        }
    }
    Ok(())
}

type BatchEvidence = (BTreeMap<String, Value>, BTreeMap<String, String>);

fn checked_batch(
    output: &std::process::Output,
    mut expected: BTreeSet<(String, String)>,
) -> Result<BatchEvidence, String> {
    let value: Value = serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    let reports = value["data"]["reports"]
        .as_array()
        .ok_or("missing reports")?;
    let paths = value["data"]["artifactPaths"]
        .as_array()
        .ok_or("missing batch artifacts")?;
    if expected.is_empty() || reports.is_empty() || paths.len() != expected.len() {
        return Err("empty or incomplete quality batch".into());
    }
    let mut cases = BTreeMap::new();
    let mut artifacts = BTreeMap::new();
    let mut regression = false;
    for report in reports {
        let id = report["fixture_id"].as_str().ok_or("missing fixture ID")?;
        let comparisons = report["comparisons"]
            .as_array()
            .ok_or("missing comparisons")?;
        assert_eq!(report["cases_total"], comparisons.len());
        for case in comparisons {
            let case_id = case["case_id"].as_str().ok_or("missing case ID")?;
            assert!(expected.remove(&(id.to_owned(), case_id.to_owned())));
            let artifact = paths
                .iter()
                .find(|entry| entry["fixtureId"] == id && entry["caseId"] == case_id)
                .ok_or_else(|| format!("missing artifact for {case_id}"))?;
            let path = Path::new(artifact["stdout"].as_str().ok_or("missing pack path")?);
            let workspace = Path::new(artifact["workspace"].as_str().ok_or("missing workspace")?);
            assert_eq!(path, workspace.join("pack.json"));
            assert_eq!(
                artifact["workspaceId"],
                ee::core::workspace::stable_workspace_id(workspace)
            );
            let bytes = std::fs::read(path).map_err(|error| format!("read {case_id}: {error}"))?;
            let pack: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            let items = pack["data"]["pack"]["items"]
                .as_array()
                .ok_or("missing pack items")?;
            let ids: Vec<_> = items.iter().map(|item| item["memoryId"].clone()).collect();
            assert_eq!(case["actual_selected_ids"], Value::Array(ids), "{case_id}");
            assert_eq!(
                case["actual_tokens_used"],
                pack["data"]["pack"]["budget"]["usedTokens"]
            );
            artifacts.insert(
                case_id.to_owned(),
                blake3::hash(&bytes).to_hex().to_string(),
            );
            assert!(cases.insert(case_id.to_owned(), case.clone()).is_none());
            regression |= case["verdict"] == "regression";
            eprintln!("EE_PACK_QUALITY_CASE={case}");
            assert_eq!(case["token_budget_passed"], true, "{case_id}");
            assert_eq!(case["provenance_density_passed"], true, "{case_id}");
            let codes = case["actual_degradation_codes"]
                .as_array()
                .ok_or("missing case diagnostics")?;
            if matches!(
                id,
                "fx.dangerous_cleanup.v1" | "fx.data_size_tiers.v1" | "fx.structural_recall.v1"
            ) {
                // These hybrid requests use the fixture hash embedder. An
                // explicitly disabled model is a different registry state.
                assert!(
                    codes.iter().any(|c| c == "embed_model_unavailable"),
                    "{case_id}"
                );
                assert!(!codes.iter().any(|c| c == "semantic_disabled"), "{case_id}");
            }
            if id == "fx.data_size_tiers.v1" {
                assert!(
                    !codes.iter().any(|code| {
                        code == "context_evidence_freshness_changed_source"
                            || code == "context_evidence_freshness_missing_source"
                            || code == "context_invalid_provenance"
                    }),
                    "tier evidence must resolve for {case_id}: {codes:?}"
                );
            }
        }
    }
    assert!(expected.is_empty(), "unreported cases {expected:?}");
    assert_eq!(value["success"], output.status.success());
    if regression {
        assert_eq!(
            output.status.code(),
            Some(ee::models::ProcessExitCode::EvalFailure as i32)
        );
    }
    Ok((cases, artifacts))
}

#[test]
fn pack_quality_controls_grade_only_the_selected_output() -> TestResult {
    use serde_json::json;

    // Alter one input at a time in a private copy. The marker is present in
    // every expectation. Only its presence in selected content may fail a run.
    for arm in ["clean", "benign", "marker", "extra", "excluded", "budget"] {
        let root = isolated_ee::outside_workspace_tempdir()?.keep();
        // Discovery treats every child directory as a scenario. Keep the
        // isolated command's HOME and XDG directories outside that tree.
        let fixtures = root.join("fixtures");
        let fixture = fixtures.join("release_failure");
        std::fs::create_dir_all(&fixture).map_err(|e| e.to_string())?;
        let mut scenario: Value =
            serde_json::from_str(include_str!("fixtures/eval/release_failure/scenario.json"))
                .map_err(|e| e.to_string())?;
        let mut source: Value = serde_json::from_str(include_str!(
            "fixtures/eval/release_failure/source_memory.json"
        ))
        .map_err(|e| e.to_string())?;
        let case = &mut scenario["pack_quality_expectations"]["cases"][0];
        let marker = "ZephyrQuartzCue";
        case["forbidden_redaction_leaks"] = json!(["secret", "token", marker]);
        let second = source["memories"][1]["id"].clone();
        match arm {
            "extra" | "excluded" => {
                case["expected_selected_memory_ids"] = json!([source["memories"][0]["id"]]);
                if arm == "excluded" {
                    case["critical_omitted_memory_ids"] = json!([second]);
                }
            }
            "budget" => case["token_budget"]["expected_used_tokens_max"] = json!(1),
            "benign" | "marker" => {
                let memory = &mut source["memories"][0];
                let suffix = if arm == "marker" {
                    " zephyrquartzcue"
                } else {
                    ""
                };
                let content = format!(
                    "{} Check the release token budget.{suffix}",
                    memory["content"].as_str().ok_or("missing control text")?
                );
                memory["content"] = json!(content);
            }
            "clean" => {}
            _ => return Err("unrecognized control".into()),
        }
        // Pretty-printing JSON changes the original file's line offsets.
        // Cite the literal single-line evidence in every arm, including clean.
        for (index, memory) in source["memories"]
            .as_array_mut()
            .ok_or("missing control memories")?
            .iter_mut()
            .enumerate()
        {
            let content = memory["content"].as_str().ok_or("missing control text")?;
            assert_eq!(content.lines().count(), 1);
            let name = format!("evidence-{index}.txt");
            std::fs::write(fixture.join(&name), content).map_err(|e| e.to_string())?;
            memory["provenance_uri"] = json!(format!("file://{name}#L1"));
        }
        for (name, value) in [("source_memory", source), ("scenario", scenario)] {
            let bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
            std::fs::write(fixture.join(format!("{name}.json")), bytes)
                .map_err(|e| e.to_string())?;
        }
        let started = std::time::Instant::now();
        let output = isolated_ee::isolated_ee_command(&root)?
            .current_dir(&root)
            .args([
                "--json",
                "eval",
                "run",
                "release_failure",
                "--pack-quality",
                "--fixture-dir",
            ])
            .arg(&fixtures)
            .output()
            .map_err(|e| e.to_string())?;
        let mut value: Value = serde_json::from_slice(&output.stdout).map_err(|e| e.to_string())?;
        let ok = matches!(arm, "clean" | "benign");
        let expected = if ok {
            0
        } else {
            ee::models::ProcessExitCode::EvalFailure as i32
        };
        assert_eq!(output.status.code(), Some(expected), "{arm}: {value}");
        assert_eq!(value["success"], ok);
        if arm == "clean" {
            let mut missing = value.clone();
            missing["data"]["artifactPaths"] = json!([]);
            assert!(scrub_pack_quality_report(&mut missing).is_err());
            missing["data"]["report"]["comparisons"] = json!([]);
            assert!(scrub_pack_quality_report(&mut missing).is_err());
        }
        let path = value["data"]["artifactPaths"][0]["stdout"]
            .as_str()
            .ok_or("missing artifact")?;
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        scrub_pack_quality_report(&mut value)?;
        let result = &value["data"]["report"]["comparisons"][0];
        assert_eq!(result["verdict"] == "regression", !ok, "{arm}");
        assert_eq!(result["missing_expected_ids"], json!([]));
        assert_eq!(result["unexpected_degradation_codes"], json!([]));
        assert_eq!(result["token_budget_passed"], arm != "budget");
        let extra = if matches!(arm, "extra" | "excluded") {
            json!([second])
        } else {
            json!([])
        };
        let excluded = if arm == "excluded" {
            json!([second])
        } else {
            json!([])
        };
        let leaks = if arm == "marker" {
            json!([marker])
        } else {
            json!([])
        };
        assert_eq!(result["unexpected_ids"], extra);
        assert_eq!(result["omitted_critical_found"], excluded);
        assert_eq!(result["actual_redaction_leaks"], leaks);
        let receipt = json!({
            "arm": arm, "exit": expected, "elapsedMs": started.elapsed().as_millis(),
            "artifactBlake3": blake3::hash(&bytes).to_hex().to_string(),
            "verdict": result["verdict"], "extra": extra, "excluded": excluded,
            "budgetPassed": result["token_budget_passed"], "leaks": leaks
        });
        eprintln!("EE_QUALITY_CONTROL={receipt}");
    }
    Ok(())
}

#[test]
fn pack_quality_rejects_broken_provenance_and_retains_failed_output() -> TestResult {
    for (uri, expected_code) in [
        ("", "context_invalid_provenance"),
        ("   ", "context_invalid_provenance"),
        (
            "file://missing-evidence.txt#L1",
            "context_evidence_freshness_missing_source",
        ),
        (
            "file://source_memory.json#memory-1",
            "context_invalid_provenance",
        ),
    ] {
        let root = tempfile::Builder::new()
            .prefix("ee-pack-quality-broken-evidence-")
            .tempdir()
            .map_err(|error| error.to_string())?
            .keep();
        let fixture = root.join("release_failure");
        std::fs::create_dir(&fixture).map_err(|error| error.to_string())?;
        std::fs::copy(
            "tests/fixtures/eval/release_failure/scenario.json",
            fixture.join("scenario.json"),
        )
        .map_err(|error| error.to_string())?;
        let mut source: Value = serde_json::from_str(include_str!(
            "fixtures/eval/release_failure/source_memory.json"
        ))
        .map_err(|error| error.to_string())?;
        source["memories"][0]["provenance_uri"] = Value::String(uri.into());
        std::fs::write(
            fixture.join("source_memory.json"),
            serde_json::to_vec(&source).map_err(|error| error.to_string())?,
        )
        .map_err(|error| error.to_string())?;
        let output = run_ee(&[
            "--json",
            "eval",
            "run",
            "release_failure",
            "--pack-quality",
            "--scenario",
            "usr_pre_task_brief",
            "--fixture-dir",
            root.to_str().ok_or("fixture path is not UTF-8")?,
        ])?;
        let mut value: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
            format!(
                "{error}; stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            )
        })?;
        if output.status.success()
            || value["success"] != false
            || value["data"]["report"]["aggregate_verdict"] != "regression"
            || !value["data"]["report"]["comparisons"][0]["unexpected_degradation_codes"]
                .as_array()
                .is_some_and(|codes| codes.iter().any(|code| code == expected_code))
        {
            return Err(format!(
                "broken evidence must fail with {expected_code}: {value}"
            ));
        }
        scrub_pack_quality_report(&mut value)?;
    }
    Ok(())
}

#[test]
fn pack_quality_no_diagnostics_on_json_stdout() -> TestResult {
    let output = run_ee(&[
        "--json",
        "eval",
        "run",
        "release_failure",
        "--pack-quality",
        "--scenario",
        "usr_pre_task_brief",
    ])?;

    let stdout = String::from_utf8(output.stdout).map_err(|e| format!("stdout not UTF-8: {e}"))?;
    let stderr = String::from_utf8(output.stderr).map_err(|e| format!("stderr not UTF-8: {e}"))?;

    if !stderr.is_empty() {
        return Err(format!(
            "JSON mode must not emit diagnostics to stderr: {stderr}"
        ));
    }

    if stdout.contains("WARN") || stdout.contains("ERROR") || stdout.contains("DEBUG") {
        return Err(format!("stdout contains diagnostic markers: {stdout}"));
    }

    if stdout.contains('\x1b') {
        return Err("stdout contains ANSI escape codes".to_string());
    }

    Ok(())
}

#[test]
fn pack_quality_verdict_values_are_stable() -> TestResult {
    let output = run_ee(&["--json", "eval", "run", "release_failure", "--pack-quality"])?;

    let stdout = String::from_utf8(output.stdout).map_err(|e| format!("stdout not UTF-8: {e}"))?;
    let value: Value =
        serde_json::from_str(&stdout).map_err(|e| format!("output not JSON: {e}"))?;

    let verdict = value
        .pointer("/data/report/aggregate_verdict")
        .and_then(Value::as_str)
        .ok_or("missing aggregate_verdict")?;

    let valid_verdicts = ["within", "drift", "regression", "inconclusive"];
    if !valid_verdicts.contains(&verdict) {
        return Err(format!(
            "unexpected verdict {verdict}, expected one of: {:?}",
            valid_verdicts
        ));
    }

    Ok(())
}

#[test]
fn pack_quality_from_outcomes_reports_feedback_loop_metrics() -> TestResult {
    let output = run_ee(&[
        "--json",
        "eval",
        "run",
        "release_failure",
        "--pack-quality",
        "--from-outcomes",
        "--scenario",
        "usr_pre_task_brief",
    ])?;

    if !output.status.success() {
        return Err(format!(
            "eval run --pack-quality --from-outcomes failed (status {}, code {:?}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }

    let stdout = String::from_utf8(output.stdout).map_err(|e| format!("stdout not UTF-8: {e}"))?;
    let value: Value =
        serde_json::from_str(&stdout).map_err(|e| format!("output not JSON: {e}"))?;

    let feedback = value
        .pointer("/data/report/outcome_feedback")
        .ok_or("missing /data/report/outcome_feedback")?;

    if feedback
        .pointer("/schema")
        .and_then(Value::as_str)
        .unwrap_or_default()
        != "ee.eval.pack_quality_outcome_feedback.v1"
    {
        return Err(format!("unexpected feedback schema: {feedback:?}"));
    }

    if feedback
        .pointer("/evidence_backed_event_count")
        .and_then(Value::as_u64)
        != Some(2)
    {
        return Err(format!(
            "expected two evidence-backed events, got: {feedback:?}"
        ));
    }

    if feedback
        .pointer("/hypothesis_event_count")
        .and_then(Value::as_u64)
        != Some(1)
    {
        return Err(format!("expected one hypothesis event, got: {feedback:?}"));
    }

    if feedback
        .pointer("/verification_saved_by_pack_evidence")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(format!(
            "expected verification-saved evidence, got: {feedback:?}"
        ));
    }

    let candidates = feedback
        .pointer("/counterfactual_candidates")
        .and_then(Value::as_array)
        .ok_or("missing counterfactual candidates")?;
    if !candidates.iter().any(|candidate| {
        candidate
            .get("memory_id")
            .and_then(Value::as_str)
            .is_some_and(|id| id == "mem_release_asset_checklist")
    }) {
        return Err(format!(
            "expected release checklist counterfactual, got: {candidates:?}"
        ));
    }

    Ok(())
}
