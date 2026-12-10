//! Public `ee workspace hygiene` degraded-emission coverage.
//!
//! bd-1eq3l.11.1 requires proof that cataloged workspace-hygiene
//! degraded codes are visible through the CLI surface, not just listed
//! in fixtures. This test keeps the scenario intentionally small: an
//! isolated git repo with one dirty file exercises the real binary and
//! asserts the stable JSON and human summaries expose the codes that the
//! current public collector can deterministically emit.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::UNIX_EPOCH;

use serde_json::{Map, Value};

type TestResult = Result<(), String>;

#[derive(Debug, Eq, PartialEq)]
struct FileFingerprint {
    len: u64,
    modified_nanos: Option<u128>,
    blake3: String,
}

const OVERSIZED_BEADS_JSONL_LEN: usize = 8 * 1024 * 1024 + 1024;
const SYNTHETIC_RAW_SECRET: &str = "sk-proj-WORKSPACEHYGIENEPUBLICSYNTHETIC000000000000";
const SYNTHETIC_BENIGN_LOOKALIKE: &str = "sk-proj-example-placeholder";
const WORKSPACE_HYGIENE_PUBLIC_JSON_GOLDEN: &str =
    include_str!("golden/workspace_hygiene_public_json.snap");
const WORKSPACE_HYGIENE_PUBLIC_HUMAN_GOLDEN: &str =
    include_str!("golden/workspace_hygiene_public_human.snap");

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CoverageKind {
    PublicTriggered,
    FixtureOnly { rationale: &'static str },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CoverageEntry {
    code: &'static str,
    kind: CoverageKind,
}

const WORKSPACE_HYGIENE_COVERAGE: &[CoverageEntry] = &[
    CoverageEntry {
        code: "workspace_hygiene_agent_mail_timeout",
        kind: CoverageKind::FixtureOnly {
            rationale: "the current public CLI hardcodes Agent Mail as unavailable; timeout requires an injectable slow Agent Mail provider",
        },
    },
    CoverageEntry {
        code: "workspace_hygiene_agent_mail_unavailable",
        kind: CoverageKind::PublicTriggered,
    },
    CoverageEntry {
        code: "workspace_hygiene_beads_content_not_provided",
        kind: CoverageKind::FixtureOnly {
            rationale: "public triggering requires unreadable .beads/issues.jsonl; permission-sensitive temp files are kept out of this no-cleanup test suite",
        },
    },
    CoverageEntry {
        code: "workspace_hygiene_beads_db_divergence_unknown",
        kind: CoverageKind::PublicTriggered,
    },
    CoverageEntry {
        code: "workspace_hygiene_beads_jsonl_truncated",
        kind: CoverageKind::PublicTriggered,
    },
    CoverageEntry {
        code: "workspace_hygiene_beads_parse_error",
        kind: CoverageKind::PublicTriggered,
    },
    CoverageEntry {
        code: "workspace_hygiene_beads_reserved",
        kind: CoverageKind::PublicTriggered,
    },
    CoverageEntry {
        code: "workspace_hygiene_beads_self_reservation",
        kind: CoverageKind::PublicTriggered,
    },
    CoverageEntry {
        code: "workspace_hygiene_beads_unavailable",
        kind: CoverageKind::PublicTriggered,
    },
    CoverageEntry {
        code: "workspace_hygiene_config_invalid",
        kind: CoverageKind::FixtureOnly {
            rationale: "invalid classifier config is cataloged but the public hygiene command currently returns configuration errors rather than degraded success",
        },
    },
    CoverageEntry {
        code: "workspace_hygiene_output_truncated",
        kind: CoverageKind::FixtureOnly {
            rationale: "the public path exists but needs a giant dirty fixture; deterministic trigger coverage lives in the core workspace-hygiene truncation unit test",
        },
    },
    CoverageEntry {
        code: "workspace_hygiene_partial_metadata",
        kind: CoverageKind::PublicTriggered,
    },
    CoverageEntry {
        code: "workspace_hygiene_secret_scan_skipped",
        kind: CoverageKind::PublicTriggered,
    },
];

fn run_command(command: &mut Command, context: &str) -> Result<Output, String> {
    command
        .output()
        .map_err(|error| format!("{context}: failed to run command: {error}"))
}

fn ensure_success(output: &Output, context: &str) -> TestResult {
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{context}: exit {:?}; stdout: {}; stderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).trim_end(),
            String::from_utf8_lossy(&output.stderr).trim_end()
        ))
    }
}

fn workspace_dir() -> Result<PathBuf, String> {
    let mut root = std::env::var("EE_E2E_TMPDIR")
        .or_else(|_| std::env::var("TMPDIR"))
        .unwrap_or_else(|_| "/tmp".to_owned());
    if root.starts_with("/Volumes/") {
        root = "/tmp".to_owned();
    }
    let temp = tempfile::Builder::new()
        .prefix("ee-workspace-hygiene-public-")
        .tempdir_in(root)
        .map_err(|error| format!("tempdir: {error}"))?;
    Ok(temp.keep())
}

fn init_dirty_git_workspace() -> Result<PathBuf, String> {
    let workspace = workspace_dir()?;
    fs::write(workspace.join("notes.md"), "workspace hygiene fixture\n")
        .map_err(|error| format!("write fixture file: {error}"))?;
    ensure_success(
        &run_command(
            Command::new("git")
                .arg("init")
                .arg("-b")
                .arg("main")
                .current_dir(&workspace),
            "git init",
        )?,
        "git init",
    )?;
    Ok(workspace)
}

fn write_oversized_beads_jsonl(workspace: &Path) -> TestResult {
    let beads_dir = workspace.join(".beads");
    fs::create_dir_all(&beads_dir).map_err(|error| format!("create .beads dir: {error}"))?;
    let mut body = Vec::with_capacity(OVERSIZED_BEADS_JSONL_LEN);
    body.extend_from_slice(b"{\"id\":\"bd-public\",\"title\":\"public emission fixture\"}\n");
    body.resize(OVERSIZED_BEADS_JSONL_LEN, b'\n');
    fs::write(beads_dir.join("issues.jsonl"), body)
        .map_err(|error| format!("write .beads/issues.jsonl: {error}"))?;
    Ok(())
}

fn write_invalid_beads_jsonl(workspace: &Path) -> TestResult {
    let beads_dir = workspace.join(".beads");
    fs::create_dir_all(&beads_dir).map_err(|error| format!("create .beads dir: {error}"))?;
    fs::write(
        beads_dir.join("issues.jsonl"),
        "{\"id\":\"bd-public\"}\n{not valid json\n",
    )
    .map_err(|error| format!("write invalid .beads/issues.jsonl: {error}"))?;
    Ok(())
}

fn write_synthetic_secret_fixture(workspace: &Path) -> TestResult {
    fs::write(
        workspace.join(".env.local"),
        format!(
            "OPENAI_API_KEY={SYNTHETIC_RAW_SECRET}\n# benign lookalike: {SYNTHETIC_BENIGN_LOOKALIKE}\n"
        ),
    )
    .map_err(|error| format!("write synthetic secret fixture: {error}"))?;
    Ok(())
}

fn run_ee(args: &[&str], workspace: &Path, context: &str) -> Result<Output, String> {
    let temp = tempfile::tempdir().map_err(|error| format!("isolated tempdir: {error}"))?;
    let mut command = crate::isolated_ee::isolated_ee_command(temp.path())?;
    run_command(
        command.args(args).arg("--workspace").arg(workspace),
        context,
    )
}

fn parse_json(output: &Output, context: &str) -> Result<Value, String> {
    serde_json::from_slice(&output.stdout).map_err(|error| {
        format!(
            "{context}: stdout must be JSON: {error}; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn workspace_file_fingerprints(
    workspace: &Path,
) -> Result<BTreeMap<String, FileFingerprint>, String> {
    let mut fingerprints = BTreeMap::new();
    collect_file_fingerprints(workspace, workspace, &mut fingerprints)?;
    Ok(fingerprints)
}

fn collect_file_fingerprints(
    workspace: &Path,
    dir: &Path,
    fingerprints: &mut BTreeMap<String, FileFingerprint>,
) -> TestResult {
    let mut entries = fs::read_dir(dir)
        .map_err(|error| format!("read directory {}: {error}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("read directory entry in {}: {error}", dir.display()))?;
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let relative = path
            .strip_prefix(workspace)
            .map_err(|error| format!("strip workspace prefix for {}: {error}", path.display()))?;
        if relative.starts_with(".git") {
            continue;
        }

        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("stat {}: {error}", path.display()))?;
        if metadata.is_dir() {
            collect_file_fingerprints(workspace, &path, fingerprints)?;
        } else if metadata.is_file() {
            let bytes =
                fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
            let modified_nanos = metadata
                .modified()
                .map_err(|error| format!("read mtime for {}: {error}", path.display()))?
                .duration_since(UNIX_EPOCH)
                .ok()
                .map(|duration| duration.as_nanos());
            fingerprints.insert(
                relative_workspace_path(relative)?,
                FileFingerprint {
                    len: metadata.len(),
                    modified_nanos,
                    blake3: blake3::hash(&bytes).to_hex().to_string(),
                },
            );
        }
    }

    Ok(())
}

fn relative_workspace_path(path: &Path) -> Result<String, String> {
    path.iter()
        .map(|component| {
            component
                .to_str()
                .ok_or_else(|| format!("workspace path is not UTF-8: {}", path.display()))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|components| components.join("/"))
}

fn degraded_codes(value: &Value) -> Vec<&str> {
    value
        .pointer("/data/degraded")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn string_array_at<'a>(value: &'a Value, pointer: &str) -> Vec<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn canonicalize_json(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(canonicalize_json).collect()),
        Value::Object(map) => {
            let mut entries = map.into_iter().collect::<Vec<_>>();
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            let mut sorted = Map::new();
            for (key, value) in entries {
                sorted.insert(key, canonicalize_json(value));
            }
            Value::Object(sorted)
        }
        other => other,
    }
}

fn scrub_workspace_path(value: Value, workspace: &Path) -> Value {
    let marker = workspace.display().to_string();
    scrub_workspace_path_string(value, &marker)
}

fn scrub_workspace_path_string(value: Value, marker: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace(marker, "<workspace>")),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| scrub_workspace_path_string(item, marker))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, scrub_workspace_path_string(value, marker)))
                .collect(),
        ),
        other => other,
    }
}

fn normalized_json_snapshot(value: &Value, workspace: &Path) -> Result<String, String> {
    let normalized = canonicalize_json(scrub_workspace_path(value.clone(), workspace));
    serde_json::to_string_pretty(&normalized)
        .map(|mut rendered| {
            rendered.push('\n');
            rendered
        })
        .map_err(|error| format!("serialize normalized workspace hygiene JSON: {error}"))
}

fn normalized_human_snapshot(stdout: &str, workspace: &Path) -> String {
    stdout.replace(&workspace.display().to_string(), "<workspace>")
}

fn assert_golden(actual: &str, expected: &str, context: &str) -> TestResult {
    if actual == expected {
        Ok(())
    } else {
        Err(format!(
            "{context} golden mismatch\n--- expected\n{expected}+++ actual\n{actual}"
        ))
    }
}

#[test]
fn workspace_hygiene_degraded_code_coverage_matrix_is_explicit() -> TestResult {
    let mut matrix_codes = std::collections::BTreeSet::new();
    for entry in WORKSPACE_HYGIENE_COVERAGE {
        if !matrix_codes.insert(entry.code) {
            return Err(format!(
                "duplicate workspace hygiene coverage row: {}",
                entry.code
            ));
        }
        if let CoverageKind::FixtureOnly { rationale } = entry.kind {
            if rationale.trim().is_empty() {
                return Err(format!(
                    "fixture-only row for {} needs rationale",
                    entry.code
                ));
            }
        }

        let fixture = workspace_hygiene_fixture(entry.code)?;
        if fixture.pointer("/code").and_then(Value::as_str) != Some(entry.code) {
            return Err(format!(
                "fixture code mismatch for {}; fixture: {fixture}",
                entry.code
            ));
        }
        if fixture
            .pointer("/trigger/invocation")
            .and_then(Value::as_str)
            != Some("ee workspace hygiene --workspace . --json")
        {
            return Err(format!(
                "fixture for {} must pin the public workspace hygiene invocation",
                entry.code
            ));
        }
    }

    let fixture_codes = workspace_hygiene_fixture_codes()?;
    if matrix_codes != fixture_codes {
        return Err(format!(
            "workspace hygiene coverage matrix mismatch; matrix={matrix_codes:?}; fixtures={fixture_codes:?}"
        ));
    }
    Ok(())
}

fn workspace_hygiene_fixture(code: &str) -> Result<Value, String> {
    let path = workspace_hygiene_fixture_dir().join(format!("{code}.json"));
    let bytes = fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("parse {}: {error}", path.display()))
}

fn workspace_hygiene_fixture_codes() -> Result<std::collections::BTreeSet<&'static str>, String> {
    let mut codes = std::collections::BTreeSet::new();
    for entry in WORKSPACE_HYGIENE_COVERAGE {
        codes.insert(entry.code);
    }

    let mut fixture_codes = std::collections::BTreeSet::new();
    for entry in fs::read_dir(workspace_hygiene_fixture_dir())
        .map_err(|error| format!("read failure-mode fixtures: {error}"))?
    {
        let path = entry
            .map_err(|error| format!("read failure-mode fixture entry: {error}"))?
            .path();
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(code) = file_name.strip_suffix(".json") else {
            continue;
        };
        if !code.starts_with("workspace_hygiene_") {
            continue;
        }
        let Some(matrix_code) = codes.get(code) else {
            return Err(format!(
                "workspace hygiene fixture {file_name} needs a coverage matrix row"
            ));
        };
        fixture_codes.insert(*matrix_code);
    }
    Ok(fixture_codes)
}

fn workspace_hygiene_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("failure_modes")
}

#[test]
fn workspace_hygiene_json_public_surface_emits_degraded_codes() -> TestResult {
    let workspace = init_dirty_git_workspace()?;
    let output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--agent-name",
            "IvoryCondor",
        ],
        &workspace,
        "workspace hygiene json",
    )?;
    ensure_success(&output, "workspace hygiene json")?;
    let value = parse_json(&output, "workspace hygiene json")?;
    let normalized = normalized_json_snapshot(&value, &workspace)?;
    assert_golden(
        &normalized,
        WORKSPACE_HYGIENE_PUBLIC_JSON_GOLDEN,
        "workspace hygiene public JSON",
    )?;

    if value["schema"] != "ee.response.v2" {
        return Err(format!("unexpected response schema: {}", value["schema"]));
    }
    if value["success"] != true {
        return Err(format!(
            "workspace hygiene response was not success: {value}"
        ));
    }
    if value.pointer("/data/schema").and_then(Value::as_str) != Some("ee.workspace_hygiene.v1") {
        return Err(format!("missing workspace hygiene schema in data: {value}"));
    }
    if value.pointer("/data/command").and_then(Value::as_str) != Some("workspace hygiene") {
        return Err(format!(
            "missing command in workspace hygiene data: {value}"
        ));
    }

    let codes = degraded_codes(&value);
    for expected in [
        "workspace_hygiene_agent_mail_unavailable",
        "workspace_hygiene_partial_metadata",
    ] {
        if !codes.contains(&expected) {
            return Err(format!(
                "workspace hygiene JSON missing degraded code {expected}; got {codes:?}"
            ));
        }
    }

    let coordination_codes = string_array_at(&value, "/data/coordinationState/degradedCodes");
    if !coordination_codes.contains(&"workspace_hygiene_agent_mail_unavailable") {
        return Err(format!(
            "coordinationState missing Agent Mail degraded code; got {coordination_codes:?}; response: {value}"
        ));
    }
    if value
        .pointer("/data/coordinationState/agentMailAvailable")
        .and_then(Value::as_bool)
        != Some(false)
    {
        return Err(format!(
            "coordinationState must report Agent Mail unavailable: {value}"
        ));
    }

    let next_actions = string_array_at(&value, "/data/nextActions");
    if !next_actions
        .iter()
        .any(|action| action.contains("Refresh Agent Mail reservations"))
    {
        return Err(format!(
            "workspace hygiene JSON missing Agent Mail recovery next action; got {next_actions:?}"
        ));
    }
    Ok(())
}

#[test]
fn workspace_hygiene_public_surfaces_do_not_mutate_fixture_files() -> TestResult {
    let workspace = init_dirty_git_workspace()?;
    write_synthetic_secret_fixture(&workspace)?;
    let before = workspace_file_fingerprints(&workspace)?;

    let json_output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--agent-name",
            "IvoryCondor",
        ],
        &workspace,
        "workspace hygiene json read-only guard",
    )?;
    ensure_success(&json_output, "workspace hygiene json read-only guard")?;
    let value = parse_json(&json_output, "workspace hygiene json read-only guard")?;
    if value.pointer("/data/readOnly").and_then(Value::as_bool) != Some(true) {
        return Err(format!(
            "workspace hygiene JSON must report readOnly=true: {value}"
        ));
    }
    let after_json = workspace_file_fingerprints(&workspace)?;
    if before != after_json {
        return Err(format!(
            "workspace hygiene JSON mutated fixture files\nbefore: {before:#?}\nafter: {after_json:#?}"
        ));
    }

    let human_output = run_ee(
        &["workspace", "hygiene", "--agent-name", "IvoryCondor"],
        &workspace,
        "workspace hygiene human read-only guard",
    )?;
    ensure_success(&human_output, "workspace hygiene human read-only guard")?;
    let after_human = workspace_file_fingerprints(&workspace)?;
    if before != after_human {
        return Err(format!(
            "workspace hygiene human output mutated fixture files\nbefore: {before:#?}\nafter: {after_human:#?}"
        ));
    }

    Ok(())
}

#[test]
fn workspace_hygiene_json_public_surface_emits_beads_degraded_codes() -> TestResult {
    let workspace = init_dirty_git_workspace()?;
    write_oversized_beads_jsonl(&workspace)?;
    let output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--agent-name",
            "IvoryCondor",
        ],
        &workspace,
        "workspace hygiene json beads degraded",
    )?;
    ensure_success(&output, "workspace hygiene json beads degraded")?;
    let value = parse_json(&output, "workspace hygiene json beads degraded")?;

    let codes = degraded_codes(&value);
    for expected in [
        "workspace_hygiene_beads_db_divergence_unknown",
        "workspace_hygiene_beads_jsonl_truncated",
        "workspace_hygiene_secret_scan_skipped",
    ] {
        if !codes.contains(&expected) {
            return Err(format!(
                "workspace hygiene JSON missing Beads degraded code {expected}; got {codes:?}; response: {value}"
            ));
        }
    }
    if value
        .pointer("/data/secretScan/skippedContentScanCount")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        == 0
    {
        return Err(format!(
            "secretScan must report skipped content scan count for oversized dirty files: {value}"
        ));
    }
    if value
        .pointer("/data/secretScan/maxFileBytes")
        .and_then(Value::as_u64)
        != Some(64 * 1024)
    {
        return Err(format!(
            "secretScan must expose the default per-file cap: {value}"
        ));
    }

    let beads_codes = string_array_at(&value, "/data/beadsState/degradedCodes");
    for expected in [
        "workspace_hygiene_beads_db_divergence_unknown",
        "workspace_hygiene_beads_jsonl_truncated",
    ] {
        if !beads_codes.contains(&expected) {
            return Err(format!(
                "beadsState missing degraded code {expected}; got {beads_codes:?}; response: {value}"
            ));
        }
    }

    if value
        .pointer("/data/beadsState/jsonlPosture/untracked")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(format!(
            "beadsState must report untracked .beads/issues.jsonl posture: {value}"
        ));
    }
    Ok(())
}

#[test]
fn workspace_hygiene_json_public_surface_emits_beads_parse_error() -> TestResult {
    let workspace = init_dirty_git_workspace()?;
    write_invalid_beads_jsonl(&workspace)?;
    let output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--agent-name",
            "IvoryCondor",
        ],
        &workspace,
        "workspace hygiene json beads parse error",
    )?;
    ensure_success(&output, "workspace hygiene json beads parse error")?;
    let value = parse_json(&output, "workspace hygiene json beads parse error")?;

    let codes = degraded_codes(&value);
    if !codes.contains(&"workspace_hygiene_beads_parse_error") {
        return Err(format!(
            "workspace hygiene JSON missing Beads parse-error degraded code; got {codes:?}; response: {value}"
        ));
    }

    let beads_codes = string_array_at(&value, "/data/beadsState/degradedCodes");
    if !beads_codes.contains(&"workspace_hygiene_beads_parse_error") {
        return Err(format!(
            "beadsState missing parse-error degraded code; got {beads_codes:?}; response: {value}"
        ));
    }
    if value
        .pointer("/data/beadsState/parseErrorLine")
        .and_then(Value::as_u64)
        != Some(2)
    {
        return Err(format!(
            "beadsState must report the invalid JSONL line number: {value}"
        ));
    }
    Ok(())
}

#[test]
fn workspace_hygiene_public_surfaces_do_not_leak_secret_file_content() -> TestResult {
    let workspace = init_dirty_git_workspace()?;
    write_synthetic_secret_fixture(&workspace)?;

    let json_output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--agent-name",
            "IvoryCondor",
        ],
        &workspace,
        "workspace hygiene json secret no-leak",
    )?;
    ensure_success(&json_output, "workspace hygiene json secret no-leak")?;
    let json_stdout = String::from_utf8(json_output.stdout)
        .map_err(|error| format!("workspace hygiene JSON stdout UTF-8: {error}"))?;
    assert_no_synthetic_secret("workspace hygiene JSON", &json_stdout)?;
    let value: Value = serde_json::from_str(&json_stdout)
        .map_err(|error| format!("workspace hygiene JSON parse: {error}"))?;

    let secret_row = value
        .pointer("/data/pathClassifications")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|row| row.pointer("/path").and_then(Value::as_str) == Some(".env.local"))
        })
        .ok_or_else(|| "workspace hygiene JSON missing .env.local classification row".to_owned())?;
    if secret_row.pointer("/kind").and_then(Value::as_str) != Some("secret_risk") {
        return Err(format!(
            ".env.local should be classified as secret_risk: {secret_row}"
        ));
    }
    if secret_row.pointer("/bucket").and_then(Value::as_str) != Some("do_not_commit") {
        return Err(format!(
            ".env.local should be do_not_commit while untracked: {secret_row}"
        ));
    }
    if !string_array_at(secret_row, "/reasons").contains(&"secret_path_pattern") {
        return Err(format!(
            ".env.local should include secret_path_pattern reason: {secret_row}"
        ));
    }

    let human_output = run_ee(
        &["workspace", "hygiene", "--agent-name", "IvoryCondor"],
        &workspace,
        "workspace hygiene human secret no-leak",
    )?;
    ensure_success(&human_output, "workspace hygiene human secret no-leak")?;
    let human_stdout = String::from_utf8(human_output.stdout)
        .map_err(|error| format!("workspace hygiene human stdout UTF-8: {error}"))?;
    assert_no_synthetic_secret("workspace hygiene human", &human_stdout)
}

#[test]
fn workspace_hygiene_precommit_advisory_reports_strict_reasons() -> TestResult {
    let workspace = init_dirty_git_workspace()?;
    write_synthetic_secret_fixture(&workspace)?;
    fs::write(workspace.join("scratch.tmp"), "scratch output\n")
        .map_err(|error| format!("write scratch fixture: {error}"))?;

    let advisory_output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--mode",
            "precommit",
            "--agent-name",
            "IvoryCondor",
        ],
        &workspace,
        "workspace hygiene precommit advisory",
    )?;
    ensure_success(&advisory_output, "workspace hygiene precommit advisory")?;
    let advisory_value = parse_json(&advisory_output, "workspace hygiene precommit advisory")?;
    assert_eq!(
        advisory_value
            .pointer("/data/agentHarnessAdvisory/status")
            .and_then(Value::as_str),
        Some("would_fail_strict")
    );
    assert_eq!(
        advisory_value
            .pointer("/data/agentHarnessAdvisory/recommendedExitCode")
            .and_then(Value::as_u64),
        Some(0)
    );
    if !advisory_value
        .pointer("/data/pathClassifications")
        .and_then(Value::as_array)
        .is_some_and(|rows| {
            rows.iter().any(|row| {
                row.pointer("/path").and_then(Value::as_str) == Some("scratch.tmp")
                    && row.pointer("/kind").and_then(Value::as_str) == Some("scratch")
            })
        })
    {
        return Err(format!(
            "precommit advisory fixture did not classify scratch.tmp as scratch; response={advisory_value}"
        ));
    }

    let strict_output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--mode",
            "precommit",
            "--strict-advisory",
            "--agent-name",
            "IvoryCondor",
        ],
        &workspace,
        "workspace hygiene precommit strict advisory",
    )?;
    if strict_output.status.code() != Some(6) {
        return Err(format!(
            "strict advisory should exit 6; got {:?}; stdout: {}; stderr: {}",
            strict_output.status.code(),
            String::from_utf8_lossy(&strict_output.stdout).trim_end(),
            String::from_utf8_lossy(&strict_output.stderr).trim_end()
        ));
    }
    let strict_stdout = String::from_utf8(strict_output.stdout)
        .map_err(|error| format!("workspace hygiene strict stdout UTF-8: {error}"))?;
    assert_no_synthetic_secret("workspace hygiene strict advisory", &strict_stdout)?;
    let strict_value: Value = serde_json::from_str(&strict_stdout)
        .map_err(|error| format!("workspace hygiene strict JSON parse: {error}"))?;

    assert_eq!(
        strict_value.pointer("/data/schema").and_then(Value::as_str),
        Some("ee.workspace_hygiene.v1")
    );
    assert_eq!(
        strict_value
            .pointer("/data/agentHarnessAdvisory/schema")
            .and_then(Value::as_str),
        Some("ee.workspace_hygiene.v1")
    );
    assert_eq!(
        strict_value
            .pointer("/data/agentHarnessAdvisory/strict")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        strict_value
            .pointer("/data/agentHarnessAdvisory/status")
            .and_then(Value::as_str),
        Some("strict_failed")
    );
    assert_eq!(
        strict_value
            .pointer("/data/agentHarnessAdvisory/recommendedExitCode")
            .and_then(Value::as_u64),
        Some(6)
    );
    if !strict_value
        .pointer("/data/agentHarnessAdvisory/reasons")
        .and_then(Value::as_array)
        .is_some_and(|reasons| {
            reasons.iter().any(|reason| {
                reason.pointer("/code").and_then(Value::as_str) == Some("secret_risk")
            })
        })
    {
        return Err(format!(
            "strict advisory missing secret_risk reason; response={strict_value}"
        ));
    }
    Ok(())
}

fn assert_no_synthetic_secret(surface: &str, rendered: &str) -> TestResult {
    if rendered.contains(SYNTHETIC_RAW_SECRET) {
        return Err(format!("{surface} leaked the raw synthetic secret"));
    }
    if rendered.contains(SYNTHETIC_BENIGN_LOOKALIKE) {
        return Err(format!("{surface} leaked benign lookalike fixture content"));
    }
    Ok(())
}

#[test]
fn workspace_hygiene_human_public_surface_summarizes_degraded_state() -> TestResult {
    let workspace = init_dirty_git_workspace()?;
    let output = run_ee(
        &["workspace", "hygiene", "--agent-name", "IvoryCondor"],
        &workspace,
        "workspace hygiene human",
    )?;
    ensure_success(&output, "workspace hygiene human")?;
    let stdout = String::from_utf8(output.stdout)
        .map_err(|error| format!("workspace hygiene human stdout UTF-8: {error}"))?;
    let normalized = normalized_human_snapshot(&stdout, &workspace);
    assert_golden(
        &normalized,
        WORKSPACE_HYGIENE_PUBLIC_HUMAN_GOLDEN,
        "workspace hygiene public human",
    )?;

    for expected in [
        "Workspace hygiene:",
        "Degraded:",
        "workspace_hygiene_agent_mail_unavailable",
        "workspace_hygiene_partial_metadata",
    ] {
        if !stdout.contains(expected) {
            return Err(format!(
                "workspace hygiene human output missing {expected:?}; stdout:\n{stdout}"
            ));
        }
    }
    Ok(())
}

#[test]
fn workspace_hygiene_json_public_surface_emits_beads_reserved_and_self_reservation() -> TestResult {
    let workspace = init_dirty_git_workspace()?;
    let beads_dir = workspace.join(".beads");
    fs::create_dir_all(&beads_dir).map_err(|error| format!("create .beads dir: {error}"))?;
    fs::write(beads_dir.join("issues.jsonl"), "{\"id\":\"bd-public\"}\n")
        .map_err(|error| format!("write .beads/issues.jsonl: {error}"))?;

    let snapshot_json = crate::agent_mail_snapshot_v1::declared_snapshot_v1(
        &workspace,
        "BeigeHollow",
        &[crate::agent_mail_snapshot_v1::ReservationFixture {
            path_pattern: ".beads/issues.jsonl",
            holder: "BeigeHollow",
            exclusive: true,
        }],
    )?;

    let snapshot_dir = tempfile::tempdir().map_err(|error| format!("snapshot tempdir: {error}"))?;
    let snapshot_path = snapshot_dir.path().join("agent_mail_snapshot.json");
    fs::write(&snapshot_path, snapshot_json)
        .map_err(|error| format!("write agent mail snapshot: {error}"))?;
    let snapshot_arg = snapshot_path
        .to_str()
        .ok_or_else(|| "snapshot path is not UTF-8".to_owned())?;

    // Other-agent exclusive reservation on .beads/issues.jsonl triggers workspace_hygiene_beads_reserved.
    let reserved_output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--agent-name",
            "IvoryCondor",
            "--agent-mail-snapshot",
            snapshot_arg,
        ],
        &workspace,
        "workspace hygiene json beads reserved",
    )?;
    ensure_success(&reserved_output, "workspace hygiene json beads reserved")?;
    let reserved_value = parse_json(&reserved_output, "workspace hygiene json beads reserved")?;
    if reserved_value
        .pointer("/data/beadsState/classification")
        .and_then(Value::as_str)
        != Some("beads_reserved_by_other_agent")
    {
        return Err(format!(
            "expected beads_reserved_by_other_agent classification; response: {reserved_value}"
        ));
    }
    let reserved_codes = degraded_codes(&reserved_value);
    if !reserved_codes.contains(&"workspace_hygiene_beads_reserved") {
        return Err(format!(
            "workspace hygiene JSON missing workspace_hygiene_beads_reserved; got {reserved_codes:?}; response: {reserved_value}"
        ));
    }
    let reserved_beads_codes = string_array_at(&reserved_value, "/data/beadsState/degradedCodes");
    if !reserved_beads_codes.contains(&"workspace_hygiene_beads_reserved") {
        return Err(format!(
            "beadsState missing workspace_hygiene_beads_reserved; got {reserved_beads_codes:?}; response: {reserved_value}"
        ));
    }

    // Self-agent exclusive reservation triggers workspace_hygiene_beads_self_reservation and NOT beads_reserved.
    let self_output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--agent-name",
            "BeigeHollow",
            "--agent-mail-snapshot",
            snapshot_arg,
        ],
        &workspace,
        "workspace hygiene json beads self reservation",
    )?;
    ensure_success(
        &self_output,
        "workspace hygiene json beads self reservation",
    )?;
    let self_value = parse_json(
        &self_output,
        "workspace hygiene json beads self reservation",
    )?;
    let self_codes = degraded_codes(&self_value);
    if !self_codes.contains(&"workspace_hygiene_beads_self_reservation") {
        return Err(format!(
            "workspace hygiene JSON missing workspace_hygiene_beads_self_reservation; got {self_codes:?}; response: {self_value}"
        ));
    }
    if self_codes.contains(&"workspace_hygiene_beads_reserved") {
        return Err(format!(
            "self-reservation must not emit workspace_hygiene_beads_reserved; got {self_codes:?}; response: {self_value}"
        ));
    }
    Ok(())
}

#[test]
fn workspace_hygiene_json_public_surface_emits_beads_unavailable() -> TestResult {
    let workspace = init_dirty_git_workspace()?;
    fs::create_dir_all(workspace.join(".beads"))
        .map_err(|error| format!("create empty .beads dir: {error}"))?;
    let output = run_ee(
        &[
            "--json",
            "workspace",
            "hygiene",
            "--agent-name",
            "IvoryCondor",
        ],
        &workspace,
        "workspace hygiene json beads unavailable",
    )?;
    ensure_success(&output, "workspace hygiene json beads unavailable")?;
    let value = parse_json(&output, "workspace hygiene json beads unavailable")?;

    let codes = degraded_codes(&value);
    if !codes.contains(&"workspace_hygiene_beads_unavailable") {
        return Err(format!(
            "workspace hygiene JSON missing workspace_hygiene_beads_unavailable; got {codes:?}; response: {value}"
        ));
    }
    let beads_codes = string_array_at(&value, "/data/beadsState/degradedCodes");
    if !beads_codes.contains(&"workspace_hygiene_beads_unavailable") {
        return Err(format!(
            "beadsState missing workspace_hygiene_beads_unavailable; got {beads_codes:?}; response: {value}"
        ));
    }
    Ok(())
}
