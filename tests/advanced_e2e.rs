//! EE-TST-005: Advanced Subsystem End-to-End Tests
//!
//! Tests for recorder, preflight, procedure, economy, learning, and causal subsystems.
//! Each test validates JSON output contracts, dry-run behavior, and stdout/stderr isolation.

use std::fmt::Debug;
use std::fs;
use std::path::Path;
use std::process::Output;

type TestResult = Result<(), String>;

fn run_ee(args: &[&str]) -> Result<Output, String> {
    let named_root = args.windows(2).find_map(|window| {
        (window[0] == "--workspace").then(|| {
            let ws = Path::new(window[1]);
            let name = ws.file_name().and_then(|n| n.to_str()).unwrap_or("ws");
            ws.parent()
                .unwrap_or(ws)
                .join(format!(".ee-isolated-{name}"))
        })
    });
    let output = if let Some(isolated_root) = named_root {
        crate::isolated_ee::isolated_ee_command(&isolated_root)?
            .args(args)
            .output()
    } else {
        // No workspace named, so run from a dir workspace discovery cannot
        // climb out of (bd-uuaa3). Inheriting cargo's cwd resolved every such
        // spawn to the checkout, so they shared its `.ee/`: the bare
        // `preflight run` wrote the run store there that the bare
        // `preflight close` and `preflight show` callers then read.
        let temp = crate::isolated_ee::outside_workspace_tempdir()?;
        crate::isolated_ee::isolated_ee_command(temp.path())?
            .current_dir(temp.path())
            .args(args)
            .output()
    };
    output.map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
}

fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn ensure_equal<T>(actual: &T, expected: &T, context: &str) -> TestResult
where
    T: Debug + PartialEq,
{
    if actual.eq(expected) {
        Ok(())
    } else {
        Err(format!("{context}: expected {expected:?}, got {actual:?}"))
    }
}

fn stdout_is_json(output: &Output) -> bool {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str::<serde_json::Value>(&stdout).is_ok()
}

fn stdout_contains(output: &Output, needle: &str) -> bool {
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout.contains(needle)
}

fn stdout_json(output: &Output) -> Result<serde_json::Value, String> {
    let stdout = String::from_utf8(output.stdout.clone())
        .map_err(|error| format!("stdout was not UTF-8: {error}"))?;
    serde_json::from_str(&stdout).map_err(|error| format!("stdout was not JSON: {error}"))
}

fn stdout_is_clean(output: &Output) -> bool {
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("[INFO]")
            || trimmed.starts_with("[WARN]")
            || trimmed.starts_with("[ERROR]")
            || trimmed.starts_with("warning:")
            || trimmed.starts_with("error:")
        {
            return false;
        }
    }
    true
}

// ============================================================================
// Recorder Tests (EE-401)
// ============================================================================

fn initialized_recorder_workspace() -> Result<(tempfile::TempDir, String), String> {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();
    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    ensure_equal(&init.status.code(), &Some(0), "recorder init exit")?;
    Ok((tempdir, workspace))
}

fn empty_workspace() -> Result<(tempfile::TempDir, String), String> {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();
    Ok((tempdir, workspace))
}

fn initialized_workspace() -> Result<(tempfile::TempDir, String), String> {
    let (tempdir, workspace) = empty_workspace()?;
    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    ensure_equal(&init.status.code(), &Some(0), "workspace init exit")?;
    Ok((tempdir, workspace))
}

#[test]
fn recorder_start_dry_run_reports_without_store_mutation() -> TestResult {
    let output = run_ee(&[
        "recorder",
        "start",
        "--agent-id",
        "test-agent",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(output.stderr.is_empty(), "json dry-run stderr empty")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.recorder.start.v1"),
        "start schema",
    )?;
    ensure_equal(&json["dryRun"], &serde_json::json!(true), "dry run")?;
    ensure(
        json["runId"]
            .as_str()
            .is_some_and(|run_id| run_id.starts_with("run_")),
        "dry-run start reports a syntactically valid run id",
    )
}

#[test]
fn recorder_start_event_finish_persist_and_list_events() -> TestResult {
    let (_tempdir, workspace) = initialized_recorder_workspace()?;

    let start = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "recorder",
        "start",
        "--agent-id",
        "test-agent",
        "--session-id",
        "sess-test",
    ])?;
    ensure_equal(&start.status.code(), &Some(0), "start exit")?;
    ensure(start.stderr.is_empty(), "start stderr empty")?;
    let start_json = stdout_json(&start)?;
    ensure_equal(
        &start_json["schema"],
        &serde_json::json!("ee.recorder.start.v1"),
        "start schema",
    )?;
    let run_id = start_json["runId"]
        .as_str()
        .ok_or_else(|| "start output missing runId".to_owned())?
        .to_owned();

    let event = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "recorder",
        "event",
        &run_id,
        "--event-type",
        "user_message",
        "--payload",
        "password marker token marker",
    ])?;
    ensure_equal(&event.status.code(), &Some(0), "event exit")?;
    ensure(event.stderr.is_empty(), "event stderr empty")?;
    let event_stdout = String::from_utf8_lossy(&event.stdout);
    ensure(
        !event_stdout.contains("password marker token marker"),
        "recorder event output must not echo raw sensitive payload",
    )?;
    let event_json = stdout_json(&event)?;
    ensure_equal(
        &event_json["schema"],
        &serde_json::json!("ee.recorder.event_response.v1"),
        "event schema",
    )?;
    ensure_equal(&event_json["runId"], &serde_json::json!(run_id), "run id")?;
    ensure_equal(&event_json["sequence"], &serde_json::json!(1), "sequence")?;
    ensure_equal(
        &event_json["redactionStatus"],
        &serde_json::json!("full"),
        "redaction status",
    )?;
    let event_hash = event_json["eventHash"]
        .as_str()
        .ok_or_else(|| "event output missing eventHash".to_owned())?
        .to_owned();
    ensure(
        event_hash.starts_with("blake3:"),
        "event hash must be persisted hash-chain value",
    )?;

    let finish = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "recorder",
        "finish",
        &run_id,
        "--status",
        "completed",
    ])?;
    ensure_equal(&finish.status.code(), &Some(0), "finish exit")?;
    ensure(finish.stderr.is_empty(), "finish stderr empty")?;
    let finish_json = stdout_json(&finish)?;
    ensure_equal(
        &finish_json["schema"],
        &serde_json::json!("ee.recorder.finish.v1"),
        "finish schema",
    )?;
    ensure_equal(
        &finish_json["eventCount"],
        &serde_json::json!(1),
        "finish event count",
    )?;

    let listed = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "recorder",
        "events",
        "list",
        "--run-id",
        &run_id,
        "--source",
        "live",
    ])?;
    ensure_equal(&listed.status.code(), &Some(0), "list exit")?;
    ensure(listed.stderr.is_empty(), "list stderr empty")?;
    let listed_json = stdout_json(&listed)?;
    ensure_equal(
        &listed_json["schema"],
        &serde_json::json!("ee.response.v2"),
        "list response schema",
    )?;
    ensure_equal(
        &listed_json["success"],
        &serde_json::json!(true),
        "list response success",
    )?;
    ensure_equal(
        &listed_json["data"]["schema"],
        &serde_json::json!("ee.recorder.events_list.v1"),
        "list data schema",
    )?;
    ensure_equal(
        &listed_json["data"]["totalCount"],
        &serde_json::json!(1),
        "list total count",
    )?;
    ensure_equal(
        &listed_json["data"]["events"][0]["eventHash"],
        &serde_json::json!(event_hash),
        "listed event hash",
    )
}

#[test]
fn recorder_event_missing_run_returns_not_found() -> TestResult {
    let (_tempdir, workspace) = initialized_recorder_workspace()?;
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "recorder",
        "event",
        "run_missing_123",
        "--event-type",
        "tool_call",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "not-found exit")?;
    ensure(output.stderr.is_empty(), "json not-found stderr empty")?;
    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("not_found"),
        "error code",
    )
}

#[test]
fn recorder_event_rejects_oversized_payload_with_stable_code() -> TestResult {
    let output = run_ee(&[
        "recorder",
        "event",
        "run_test_123",
        "--event-type",
        "tool_call",
        "--payload",
        "0123456789",
        "--max-payload-bytes",
        "4",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    let value = stdout_json(&output)?;
    ensure_equal(
        &value["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &value["error"]["code"],
        &serde_json::json!("recorder_payload_too_large"),
        "error code",
    )?;
    ensure_equal(
        &value["error"]["details"]["payloadBytes"],
        &serde_json::json!(10),
        "payload bytes",
    )?;
    ensure(
        output.stderr.is_empty(),
        "json rejection diagnostics must not use stderr",
    )
}

#[test]
fn recorder_event_validates_event_type() -> TestResult {
    let output = run_ee(&[
        "recorder",
        "event",
        "run_test_123",
        "--event-type",
        "invalid_type",
        "--json",
    ])?;
    ensure_equal(
        &output.status.code(),
        &Some(1),
        "exit code for invalid event type",
    )
}

#[test]
fn recorder_import_dry_run_maps_cass_view_without_mutation() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let input_path = tempdir.path().join("cass-view.json");
    fs::write(
        &input_path,
        r#"{"lines":[{"line":3,"content":"{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"format release\"}}"},{"line":4,"content":"{\"type\":\"tool_use\",\"name\":\"shell\"}"}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let input = input_path.to_string_lossy().into_owned();

    let output = run_ee(&[
        "recorder",
        "import",
        "--source-type",
        "cass",
        "--source-id",
        "/sessions/cass-a.jsonl",
        "--input",
        input.as_str(),
        "--agent-id",
        "codex",
        "--session-id",
        "cass-a",
        "--dry-run",
        "--json",
    ])?;

    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(output.stderr.is_empty(), "json dry-run stderr empty")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    let value = stdout_json(&output)?;
    ensure_equal(
        &value["schema"],
        &serde_json::json!("ee.response.v2"),
        "response envelope",
    )?;
    ensure_equal(
        &value["data"]["schema"],
        &serde_json::json!("ee.recorder.import_plan.v1"),
        "import plan schema",
    )?;
    ensure_equal(
        &value["data"]["dryRun"],
        &serde_json::json!(true),
        "dry run",
    )?;
    ensure_equal(
        &value["data"]["summary"]["eventsMapped"],
        &serde_json::json!(2),
        "mapped count",
    )?;
    ensure_equal(
        &value["data"]["events"][0]["eventType"],
        &serde_json::json!("user_message"),
        "first event type",
    )?;
    ensure_equal(
        &value["data"]["events"][1]["eventType"],
        &serde_json::json!("tool_call"),
        "second event type",
    )?;
    ensure_equal(
        &value["data"]["mutations"][0]["action"],
        &serde_json::json!("would_create_run"),
        "run mutation is planned only",
    )?;
    ensure(
        !String::from_utf8_lossy(&output.stdout).contains("format release"),
        "raw CASS payload must not be echoed",
    )
}

#[test]
fn recorder_import_requires_source_input_before_opening_store() -> TestResult {
    let output = run_ee(&[
        "recorder",
        "import",
        "--source-type",
        "cass",
        "--source-id",
        "/sessions/cass-a.jsonl",
        "--json",
    ])?;
    ensure_equal(
        &output.status.code(),
        &Some(5),
        "missing source input exit code",
    )?;
    ensure(output.stderr.is_empty(), "json error stderr empty")?;
    let value = stdout_json(&output)?;
    ensure_equal(
        &value["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &value["error"]["code"],
        &serde_json::json!("recorder_import_invalid_source_shape"),
        "stable error code",
    )
}

#[test]
fn recorder_import_persists_auditable_events_and_replays_without_duplicates() -> TestResult {
    let (tempdir, workspace) = initialized_recorder_workspace()?;
    let input_path = tempdir.path().join("cass-import.json");
    fs::write(
        &input_path,
        serde_json::json!({
            "lines": [
                {"line": 1, "content": "password=recorder-import-private-fixture"},
                {"line": 2, "content": "{\"type\":\"tool_use\",\"name\":\"shell\"}"},
            ]
        })
        .to_string(),
    )
    .map_err(|error| error.to_string())?;
    let input = input_path.to_string_lossy().into_owned();
    let import_args = [
        "--workspace",
        workspace.as_str(),
        "--json",
        "recorder",
        "import",
        "--source-type",
        "cass",
        "--source-id",
        "cass://persisted-import-fixture",
        "--input",
        input.as_str(),
        "--agent-id",
        "codex",
        "--session-id",
        "import-session",
    ];
    let first = run_ee(&import_args)?;
    ensure_command_success(&first, "recorder import")?;
    ensure(first.stderr.is_empty(), "import JSON stderr empty")?;
    ensure(
        !String::from_utf8_lossy(&first.stdout).contains("recorder-import-private-fixture"),
        "import must not echo source content",
    )?;
    let first = stdout_json(&first)?;
    ensure_equal(
        &first["data"]["schema"],
        &serde_json::json!("ee.recorder.import_result.v1"),
        "result schema",
    )?;
    ensure_equal(
        &first["data"]["eventsImported"],
        &serde_json::json!(2),
        "new event count",
    )?;
    ensure_equal(
        &first["data"]["replayed"],
        &serde_json::json!(false),
        "first import is new",
    )?;
    let run_id = first["data"]["runId"]
        .as_str()
        .ok_or("import run ID")?
        .to_owned();
    let list = || {
        run_ee(&[
            "--workspace",
            workspace.as_str(),
            "--json",
            "recorder",
            "events",
            "list",
            "--run-id",
            run_id.as_str(),
        ])
    };
    let listed = list()?;
    ensure_command_success(&listed, "fresh-process event list")?;
    let listed = stdout_json(&listed)?;
    ensure_equal(
        &listed["data"]["count"],
        &serde_json::json!(2),
        "durable event count",
    )?;
    let events = listed["data"]["events"].as_array().ok_or("stored events")?;
    let first_event = events
        .iter()
        .find(|event| event["sequence"].as_u64() == Some(1))
        .ok_or("first stored event")?;
    let second_event = events
        .iter()
        .find(|event| event["sequence"].as_u64() == Some(2))
        .ok_or("second stored event")?;
    ensure_equal(
        &first_event["chainStatus"],
        &serde_json::json!("root"),
        "first chain link",
    )?;
    ensure_equal(
        &second_event["chainStatus"],
        &serde_json::json!("linked"),
        "second chain link",
    )?;

    let replay = run_ee(&import_args)?;
    ensure_command_success(&replay, "identical mapped-chain replay")?;
    let replay = stdout_json(&replay)?;
    ensure_equal(
        &replay["data"]["replayed"],
        &serde_json::json!(true),
        "replay receipt",
    )?;
    ensure_equal(
        &replay["data"]["eventsImported"],
        &serde_json::json!(0),
        "replay creates no events",
    )?;
    ensure_equal(
        &replay["data"]["startedAt"],
        &first["data"]["startedAt"],
        "original start timestamp",
    )?;
    ensure_equal(
        &replay["data"]["endedAt"],
        &first["data"]["endedAt"],
        "original end timestamp",
    )?;

    fs::write(
        &input_path,
        r#"{"lines":[{"line":1,"content":"changed source"}]}"#,
    )
    .map_err(|error| error.to_string())?;
    let conflict = run_ee(&import_args)?;
    ensure_equal(
        &conflict.status.code(),
        &Some(5),
        "changed source refuses import",
    )?;
    ensure_equal(
        &stdout_json(&conflict)?["error"]["code"],
        &serde_json::json!("recorder_import_conflict"),
        "changed source conflict",
    )?;
    let after = list()?;
    ensure_command_success(&after, "event list after conflict")?;
    ensure_equal(
        &stdout_json(&after)?["data"]["events"],
        &listed["data"]["events"],
        "replay and refusal preserve accepted chain",
    )
}

#[test]
fn recorder_finish_validates_status() -> TestResult {
    let output = run_ee(&[
        "recorder",
        "finish",
        "run_test_123",
        "--status",
        "invalid_status",
        "--json",
    ])?;
    ensure_equal(
        &output.status.code(),
        &Some(1),
        "exit code for invalid status",
    )?;
    ensure(output.stderr.is_empty(), "json usage stderr empty")?;
    let json = stdout_json(&output)?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("usage"),
        "usage code",
    )
}

#[test]
fn recorder_tail_returns_empty_snapshot_from_initialized_store() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();
    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    ensure_equal(&init.status.code(), &Some(0), "init exit")?;

    let output = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "recorder",
        "tail",
        "run_test_123",
        "--limit",
        "10",
    ])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(
        output.stderr.is_empty(),
        "json command must keep diagnostics off stderr",
    )?;
    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.recorder.tail.v1"),
        "recorder tail response schema",
    )?;
    ensure_equal(
        &json["runId"],
        &serde_json::json!("run_test_123"),
        "recorder tail run id",
    )?;
    ensure_equal(
        &json["events"],
        &serde_json::json!([]),
        "recorder tail empty events",
    )?;
    ensure_equal(
        &json["totalEvents"],
        &serde_json::json!(0),
        "recorder tail total events",
    )
}

// ============================================================================
// Procedure Tests (EE-411 - Persisted lifecycle records)
// ============================================================================

fn assert_procedure_not_found(output: &std::process::Output, procedure_id: &str) -> TestResult {
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "json not-found response must keep stderr empty",
    )?;
    let json = stdout_json(output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("not_found"),
        "error code",
    )?;
    ensure_equal(
        &json["error"]["details"]["resource"],
        &serde_json::json!("procedure"),
        "resource",
    )?;
    ensure_equal(
        &json["error"]["details"]["id"],
        &serde_json::json!(procedure_id),
        "procedure id",
    )
}

#[test]
fn procedure_list_returns_empty_persisted_records() -> TestResult {
    let (_tempdir, workspace) = empty_workspace()?;
    let output = run_ee(&["--workspace", &workspace, "procedure", "list", "--json"])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(output.stderr.is_empty(), "json response stderr empty")?;
    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.procedure.list_report.v1"),
        "list schema",
    )?;
    ensure_equal(&json["total_count"], &serde_json::json!(0), "total count")?;
    ensure_equal(
        &json["procedures"],
        &serde_json::json!([]),
        "empty procedures",
    )
}

#[test]
fn procedure_show_reports_not_found_for_missing_record() -> TestResult {
    let (_tempdir, workspace) = empty_workspace()?;
    let procedure_id = "proc_nonexistent";
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "procedure",
        "show",
        procedure_id,
        "--json",
    ])?;
    assert_procedure_not_found(&output, procedure_id)
}

#[test]
fn procedure_export_reports_not_found_for_missing_record() -> TestResult {
    let (_tempdir, workspace) = empty_workspace()?;
    let procedure_id = "proc_export";
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "procedure",
        "export",
        procedure_id,
        "--export-format",
        "skill-capsule",
        "--json",
    ])?;
    assert_procedure_not_found(&output, procedure_id)
}

fn ensure_command_success(output: &Output, context: &str) -> TestResult {
    let stdout =
        ee::policy::redact_git_capture_text(&String::from_utf8_lossy(&output.stdout)).content;
    let stderr =
        ee::policy::redact_git_capture_text(&String::from_utf8_lossy(&output.stderr)).content;
    ensure(
        output.status.success(),
        format!(
            "{context}: status {} (code {:?}); stdout: {stdout}; stderr: {stderr}",
            output.status,
            output.status.code()
        ),
    )
}

#[test]
fn procedure_export_redacts_persisted_content_in_every_public_format() -> TestResult {
    let (_tempdir, workspace) = initialized_workspace()?;
    let secret = format!("ghp_{}", "c4a7D8e2".repeat(6));
    let command = "/usr/local/bin/ee status --json";
    for (case, title, summary, redaction_status) in [
        (
            "sensitive",
            format!("Release-{secret}"),
            format!("1. Authenticate using bearer {secret}\n2. Run {command}"),
            "standard",
        ),
        (
            "clean",
            "Release validation".to_owned(),
            format!("1. Run {command}\n2. Review the retained evidence"),
            "not_required",
        ),
    ] {
        let proposed = run_ee(&[
            "--workspace",
            &workspace,
            "procedure",
            "propose",
            "--title",
            &title,
            "--summary",
            &summary,
            "--json",
        ])
        .map_err(|error| ee::policy::redact_git_capture_text(&error).content)?;
        ensure_command_success(&proposed, "procedure proposal")?;
        let proposed_json = stdout_json(&proposed)?;
        let procedure_id = proposed_json["procedureId"]
            .as_str()
            .ok_or_else(|| "procedure proposal missing procedureId".to_owned())?;

        for format in ["markdown", "playbook", "json", "skill-capsule"] {
            let path = Path::new(&workspace).join(format!("{case}-{format}.txt"));
            let path_arg = path.to_string_lossy().into_owned();
            let exported = run_ee(&[
                "--workspace",
                &workspace,
                "procedure",
                "export",
                procedure_id,
                "--export-format",
                format,
                "--output",
                &path_arg,
                "--json",
            ])?;
            ensure_command_success(&exported, "procedure export")?;
            ensure(
                exported.stderr.is_empty(),
                "export JSON stderr must be empty",
            )?;
            ensure(
                !String::from_utf8_lossy(&exported.stdout).contains(&secret),
                format!("{case} {format} stdout leaked a credential"),
            )?;
            let exported_json = stdout_json(&exported)?;
            ensure_equal(
                &exported_json["schema"],
                &serde_json::json!("ee.response.v2"),
                "export envelope schema",
            )?;
            let data = &exported_json["data"];
            ensure_equal(
                &data["procedureId"],
                &serde_json::json!(procedure_id),
                "export keeps native procedure identity",
            )?;
            ensure_equal(
                &data["redactionStatus"],
                &serde_json::json!(redaction_status),
                "export redaction status",
            )?;
            let content = data["content"]
                .as_str()
                .ok_or_else(|| "export report missing content".to_owned())?;
            let written = fs::read_to_string(&path).map_err(|error| error.to_string())?;
            ensure(
                written == content && !written.contains(&secret),
                format!("{case} {format} file must match the safe response artifact"),
            )?;
            ensure(
                content.contains(command),
                format!("{case} {format} must preserve nonsecret executable guidance"),
            )?;
            ensure(
                content.contains("[REDACTED") == (case == "sensitive"),
                format!("{case} {format} redaction must match the procedure contents"),
            )?;
            ensure_equal(
                &data["contentLength"],
                &serde_json::json!(written.len()),
                "export length describes the written artifact",
            )?;
            ensure_equal(
                &data["contentHash"],
                &serde_json::json!(format!(
                    "blake3:{}",
                    blake3::hash(written.as_bytes()).to_hex()
                )),
                "export hash describes the written artifact",
            )?;
            if format == "json" {
                let artifact: serde_json::Value =
                    serde_json::from_str(content).map_err(|error| error.to_string())?;
                ensure_equal(
                    &artifact["redactionStatus"],
                    &data["redactionStatus"],
                    "JSON artifact and report agree on redaction status",
                )?;
            }
        }
    }
    Ok(())
}

#[test]
fn procedure_promote_dry_run_reports_not_found_for_missing_record() -> TestResult {
    let (_tempdir, workspace) = empty_workspace()?;
    let procedure_id = "proc_promote";
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "procedure",
        "promote",
        procedure_id,
        "--dry-run",
        "--actor",
        "MistySalmon",
        "--json",
    ])?;
    assert_procedure_not_found(&output, procedure_id)
}

#[test]
fn procedure_promote_without_dry_run_reports_not_found_for_missing_record() -> TestResult {
    let (_tempdir, workspace) = initialized_recorder_workspace()?;
    let procedure_id = "proc_promote";
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "procedure",
        "promote",
        procedure_id,
        "--json",
    ])?;
    assert_procedure_not_found(&output, procedure_id)
}

// ============================================================================
// Economy Tests (EE-431 - Degraded until DB-backed metrics exist)
// ============================================================================

/// An exit-code check whose failure carries the status and both streams.
fn ensure_exit_code(output: &Output, expected: i32, context: &str) -> TestResult {
    ensure(
        output.status.code() == Some(expected),
        format!(
            "{context}: expected exit {expected}, got {} (code {:?})\nstdout={}\nstderr={}",
            output.status,
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )
}

/// The tripwire in a preflight `tripwires` array whose `source_id` matches.
fn tripwire_by_source<'a>(
    tripwires: &'a serde_json::Value,
    source_id: &str,
) -> Result<&'a serde_json::Value, String> {
    tripwires
        .as_array()
        .and_then(|items| items.iter().find(|item| item["source_id"] == source_id))
        .ok_or_else(|| format!("no tripwire with source_id {source_id} in {tripwires}"))
}

/// The economy payloads serialize `degraded` as aggregated entries with a `code`.
fn ensure_economy_degraded_code(payload: &serde_json::Value, code: &str) -> TestResult {
    let codes: Vec<&str> = payload["degraded"]
        .as_array()
        .ok_or_else(|| format!("economy payload has no degraded array: {payload}"))?
        .iter()
        .filter_map(|entry| entry["code"].as_str())
        .collect();
    ensure(
        codes.contains(&code),
        format!("economy degraded codes {codes:?} must include {code}"),
    )
}

// The four economy rows below run against an initialised store holding no
// memory rows. There the economy surfaces abstain: success, `status: abstain`,
// nothing scored, and a payload degradation naming why. That is the contract
// core::economy pins (economy_report_empty_db_abstains_without_seed_artifacts,
// since 827b2db55). These rows asserted exit 6 instead. That code is reachable
// only when the store cannot be opened or read, so they never passed: first
// against a missing store (10 since 91cf7bcbd), then, from c51165089, against
// this abstention (bd-23nel).

#[test]
fn economy_report_degrades_until_db_backed_metrics_exist() -> TestResult {
    let (_tempdir, workspace) = initialized_workspace()?;
    let output = run_ee(&["--workspace", &workspace, "economy", "report", "--json"])?;
    ensure_exit_code(&output, 0, "economy report on an empty store")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.response.v2"),
        "response schema",
    )?;
    let report = &json["data"]["report"];
    ensure_equal(
        &report["status"],
        &serde_json::json!("abstain"),
        "report status",
    )?;
    ensure_equal(
        &report["totalArtifacts"],
        &serde_json::json!(0),
        "total artifacts",
    )?;
    ensure_equal(
        &report["scoredArtifactIds"],
        &serde_json::json!([]),
        "scored artifact ids",
    )?;
    ensure_economy_degraded_code(report, "economy_metrics_empty")
}

#[test]
fn economy_score_degrades_instead_of_scoring_seed_artifacts() -> TestResult {
    // With no memory rows there is nothing to score, so the id is not_found
    // (exit 1) rather than scored from seed data.
    let (_tempdir, workspace) = initialized_workspace()?;
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "economy",
        "score",
        "mem_nonexistent",
        "--json",
    ])?;
    ensure_exit_code(&output, 1, "economy score of an unknown id")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("not_found"),
        "error code",
    )
}

#[test]
fn economy_simulate_degrades_instead_of_ranking_seed_artifacts() -> TestResult {
    let (_tempdir, workspace) = initialized_workspace()?;
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "economy",
        "simulate",
        "--baseline-budget",
        "4000",
        "--budget",
        "2000",
        "--budget",
        "8000",
        "--json",
    ])?;
    ensure_exit_code(&output, 0, "economy simulate on an empty store")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "json command must keep diagnostics off stderr",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.response.v2"),
        "response schema",
    )?;
    let simulation = &json["data"]["simulation"];
    ensure_equal(
        &simulation["status"],
        &serde_json::json!("abstain"),
        "simulation status",
    )?;
    ensure_equal(
        &simulation["scoredArtifactIds"],
        &serde_json::json!([]),
        "scored artifact ids",
    )?;
    ensure_equal(
        &simulation["rankingStateUnchanged"],
        &serde_json::json!(true),
        "ranking state unchanged",
    )?;
    ensure_economy_degraded_code(simulation, "economy_metrics_empty")
}

#[test]
fn economy_simulate_rejects_zero_budget() -> TestResult {
    let output = run_ee(&["economy", "simulate", "--budget", "0", "--json"])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(
        output.stderr.is_empty(),
        "json rejection diagnostics must not use stderr",
    )?;
    let json = stdout_json(&output)?;
    ensure_equal(
        json.get("schema").unwrap_or(&serde_json::Value::Null),
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        json.pointer("/error/code")
            .unwrap_or(&serde_json::Value::Null),
        &serde_json::json!("usage"),
        "error code",
    )
}

#[test]
fn economy_prune_plan_dry_run_degrades_until_db_backed_metrics_exist() -> TestResult {
    let (_tempdir, workspace) = initialized_workspace()?;
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "economy",
        "prune-plan",
        "--dry-run",
        "--max-recommendations",
        "5",
        "--json",
    ])?;
    ensure_exit_code(&output, 0, "economy prune-plan on an empty store")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.response.v2"),
        "response schema",
    )?;
    let plan = &json["data"]["prunePlan"];
    ensure_equal(
        &plan["status"],
        &serde_json::json!("abstain"),
        "plan status",
    )?;
    ensure_equal(
        &plan["recommendations"],
        &serde_json::json!([]),
        "recommendations",
    )?;
    ensure_economy_degraded_code(plan, "economy_no_prune_candidates")
}

#[test]
fn economy_prune_plan_requires_dry_run() -> TestResult {
    let output = run_ee(&["economy", "prune-plan", "--json"])?;
    ensure_equal(&output.status.code(), &Some(7), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(
        output.stderr.is_empty(),
        "stderr must stay clean for JSON errors",
    )
}

// ============================================================================
// Learning Experiment Tests (EE-444)
// ============================================================================

#[test]
fn learn_experiment_run_dry_run_reports_missing_registered_proposal() -> TestResult {
    let (_tempdir, workspace) = initialized_workspace()?;
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "learn",
        "experiment",
        "run",
        "--id",
        "exp_database_contract_fixture",
        "--max-attention-tokens",
        "600",
        "--max-runtime-seconds",
        "90",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(output.stderr.is_empty(), "stderr must be empty")?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("not_found"),
        "error code",
    )?;
    ensure(
        json["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("learning experiment")),
        "dry-run experiment must identify the missing learning experiment",
    )?;
    ensure(
        json["error"]["repair"]
            .as_str()
            .is_some_and(|repair| repair.contains("learn experiment propose")),
        "dry-run experiment repair must point to registered proposals",
    )
}

#[test]
fn learn_experiment_run_rejects_non_dry_run() -> TestResult {
    let output = run_ee(&[
        "learn",
        "experiment",
        "run",
        "--id",
        "exp_database_contract_fixture",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(7), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(
        output.stderr.is_empty(),
        "stderr must stay clean for JSON errors",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("policy_denied"),
        "error code",
    )
}

#[test]
fn learn_experiment_run_shadow_budget_probe_reports_missing_registered_proposal() -> TestResult {
    let (_tempdir, workspace) = initialized_workspace()?;
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "learn",
        "experiment",
        "run",
        "--id",
        "exp_shadow_budget_probe",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(output.stderr.is_empty(), "stderr must be empty")?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("not_found"),
        "error code",
    )?;
    ensure(
        json["error"]["repair"]
            .as_str()
            .is_some_and(|repair| repair.contains("learn experiment propose")),
        "shadow budget probe repair must point to registered proposals",
    )
}

#[test]
fn learn_observe_dry_run_records_evidence_shape() -> TestResult {
    let output = run_ee(&[
        "learn",
        "observe",
        "exp_fixture_001",
        "--measurement-name",
        "fixture_replay",
        "--measurement-value",
        "1.0",
        "--signal",
        "positive",
        "--evidence-id",
        "ev_b",
        "--evidence-id",
        "ev_a",
        "--evidence-id",
        "ev_a",
        "--note",
        "Replay matched expected output.",
        "--redaction-status",
        "redacted",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(output.stderr.is_empty(), "stderr must be empty")?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.learn.observe.v1"),
        "observe schema",
    )?;
    ensure_equal(
        &json["dryRun"],
        &serde_json::json!(true),
        "observe dry-run flag",
    )?;
    ensure_equal(
        &json["status"],
        &serde_json::json!("dry_run"),
        "observe status",
    )?;
    ensure_equal(
        &json["observation"]["signal"],
        &serde_json::json!("positive"),
        "observation signal",
    )?;
    ensure_equal(
        &json["observation"]["measurementValue"],
        &serde_json::json!(1.0),
        "measurement value",
    )?;
    ensure_equal(
        &json["observation"]["evidenceIds"],
        &serde_json::json!(["ev_a", "ev_b"]),
        "deduplicated evidence ids",
    )
}

#[test]
fn learn_close_dry_run_records_outcome_shape() -> TestResult {
    let output = run_ee(&[
        "learn",
        "close",
        "exp_fixture_001",
        "--status",
        "confirmed",
        "--decision-impact",
        "Promote fixture-backed rule",
        "--confidence-delta",
        "0.25",
        "--priority-delta",
        "3",
        "--promote-artifact",
        "mem_rule_001",
        "--promote-artifact",
        "proc_release_001",
        "--promote-artifact",
        "sit_release_001",
        "--demote-artifact",
        "mem_old_001",
        "--demote-artifact",
        "tw_noisy_001",
        "--safety-note",
        "Dry-run only.",
        "--audit-id",
        "audit_001",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(output.stderr.is_empty(), "stderr must be empty")?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.learn.close.v1"),
        "close schema",
    )?;
    ensure_equal(
        &json["dryRun"],
        &serde_json::json!(true),
        "close dry-run flag",
    )?;
    ensure_equal(
        &json["status"],
        &serde_json::json!("dry_run"),
        "close status",
    )?;
    ensure_equal(
        &json["outcome"]["status"],
        &serde_json::json!("confirmed"),
        "outcome status",
    )?;
    ensure_equal(
        &json["outcome"]["confidenceDelta"],
        &serde_json::json!(0.25),
        "confidence delta",
    )?;
    ensure_equal(
        &json["outcome"]["promotedArtifactIds"],
        &serde_json::json!(["mem_rule_001", "proc_release_001", "sit_release_001"]),
        "promoted artifacts",
    )?;
    ensure_equal(
        &json["outcome"]["demotedArtifactIds"],
        &serde_json::json!(["mem_old_001", "tw_noisy_001"]),
        "demoted artifacts",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["schema"],
        &serde_json::json!("ee.learn.downstream_effects.v1"),
        "downstream effects schema",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["mutationMode"],
        &serde_json::json!("dry_run_projection"),
        "downstream mutation mode",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["economyScore"]["priorityDelta"],
        &serde_json::json!(3),
        "economy priority delta",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["procedureDrift"]["procedureArtifactIds"],
        &serde_json::json!(["proc_release_001"]),
        "procedure artifacts",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["procedureDrift"]["driftSignal"],
        &serde_json::json!("validated_by_experiment"),
        "procedure drift signal",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["tripwireFalseAlarm"]["falseAlarmCostDelta"],
        &serde_json::json!(0),
        "tripwire false alarm delta",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["situationConfidence"]["situationArtifactIds"],
        &serde_json::json!(["sit_release_001"]),
        "situation artifacts",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["situationConfidence"]["confidenceDelta"],
        &serde_json::json!(0.25),
        "situation confidence delta",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["audit"]["durableFeedbackRecorded"],
        &serde_json::json!(false),
        "dry-run durable feedback",
    )?;
    ensure_equal(
        &json["downstreamEffects"]["audit"]["silentMutation"],
        &serde_json::json!(false),
        "silent mutation guard",
    )
}

#[test]
fn learn_close_rejects_invalid_confidence_delta() -> TestResult {
    let output = run_ee(&[
        "learn",
        "close",
        "exp_fixture_001",
        "--status",
        "confirmed",
        "--decision-impact",
        "Promote fixture-backed rule",
        "--confidence-delta",
        "2.0",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(
        output.stderr.is_empty(),
        "stderr must stay clean for JSON errors",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("usage"),
        "error code",
    )
}

// ============================================================================
// Rule Tests (EE-086)
// ============================================================================

#[test]
fn rule_add_dry_run_returns_response_envelope() -> TestResult {
    let output = run_ee(&[
        "rule",
        "add",
        "Run cargo fmt --check before release.",
        "--tag",
        "Rust,CI",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(output.stderr.is_empty(), "stderr must be empty")?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.response.v2"),
        "response schema",
    )?;
    ensure_equal(
        &json["data"]["schema"],
        &serde_json::json!("ee.rule.add.v1"),
        "rule add schema",
    )?;
    ensure_equal(
        &json["data"]["dryRun"],
        &serde_json::json!(true),
        "dry-run flag",
    )?;
    ensure_equal(
        &json["data"]["persisted"],
        &serde_json::json!(false),
        "persisted flag",
    )?;
    ensure_equal(
        &json["data"]["tags"],
        &serde_json::json!(["ci", "rust"]),
        "canonical tags",
    )?;
    ensure_equal(
        &json["data"]["evidence"]["status"],
        &serde_json::json!("missing"),
        "evidence status",
    )?;
    ensure_equal(
        &json["data"]["indexStatus"],
        &serde_json::json!("dry_run_not_queued"),
        "dry-run index status",
    )
}

#[test]
fn rule_add_rejects_validated_rule_without_evidence() -> TestResult {
    let output = run_ee(&[
        "rule",
        "add",
        "Validated rules need evidence.",
        "--maturity",
        "validated",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(
        output.stderr.is_empty(),
        "stderr must stay clean for JSON errors",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("usage"),
        "error code",
    )
}

#[test]
fn rule_show_rejects_invalid_rule_id_as_json_error() -> TestResult {
    let output = run_ee(&["rule", "show", "not-a-rule-id", "--json"])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(
        output.stderr.is_empty(),
        "stderr must stay clean for JSON errors",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("usage"),
        "error code",
    )
}

#[test]
fn rule_add_persists_rule_with_source_memory() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    ensure_equal(&init.status.code(), &Some(0), "init exit")?;
    ensure(init.stderr.is_empty(), "init stderr must be empty")?;

    let remember = run_ee(&[
        "--workspace",
        &workspace,
        "remember",
        "Release evidence: cargo fmt caught a formatting regression.",
        "--level",
        "episodic",
        "--kind",
        "fact",
        "--json",
    ])?;
    ensure_equal(&remember.status.code(), &Some(0), "remember exit")?;
    ensure(remember.stderr.is_empty(), "remember stderr must be empty")?;
    let remember_json = stdout_json(&remember)?;
    let source_memory_id = remember_json["data"]["memory_id"]
        .as_str()
        .ok_or_else(|| "remember memory_id must be a string".to_string())?;

    let output = run_ee(&[
        "--workspace",
        &workspace,
        "rule",
        "add",
        "Run cargo fmt --check before release.",
        "--maturity",
        "validated",
        "--confidence",
        "0.86",
        "--source-memory",
        source_memory_id,
        "--tag",
        "release",
        "--json",
    ])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure_equal(&output.status.code(), &Some(0), "rule add exit")?;
    ensure(
        output.stderr.is_empty(),
        format!("rule add stderr must be empty: {stderr}"),
    )?;
    let json = stdout_json(&output)?;
    ensure_equal(
        &json["data"]["persisted"],
        &serde_json::json!(true),
        "persisted flag",
    )?;
    ensure_equal(
        &json["data"]["maturity"],
        &serde_json::json!("validated"),
        "maturity",
    )?;
    ensure_equal(
        &json["data"]["sourceMemoryIds"],
        &serde_json::json!([source_memory_id]),
        "source memory IDs",
    )?;
    ensure_equal(
        &json["data"]["evidence"]["status"],
        &serde_json::json!("verified"),
        "evidence status",
    )?;
    ensure(
        json["data"]["auditId"]
            .as_str()
            .is_some_and(|id| id.starts_with("audit_")),
        "audit ID must be present",
    )?;
    ensure(
        json["data"]["indexJobId"]
            .as_str()
            .is_some_and(|id| id.starts_with("sidx_")),
        "index job ID must be present",
    )?;
    let rule_id = json["data"]["ruleId"]
        .as_str()
        .ok_or_else(|| "ruleId must be a string".to_string())?;

    let list = run_ee(&[
        "--workspace",
        &workspace,
        "rule",
        "list",
        "--maturity",
        "validated",
        "--tag",
        "release",
        "--json",
    ])?;
    let list_stderr = String::from_utf8_lossy(&list.stderr);
    ensure_equal(&list.status.code(), &Some(0), "rule list exit")?;
    ensure(
        list.stderr.is_empty(),
        format!("rule list stderr must be empty: {list_stderr}"),
    )?;
    ensure(stdout_is_json(&list), "rule list stdout must be valid JSON")?;
    ensure(stdout_is_clean(&list), "rule list stdout must be clean")?;
    let list_json = stdout_json(&list)?;
    ensure_equal(
        &list_json["data"]["schema"],
        &serde_json::json!("ee.rule.list.v1"),
        "rule list schema",
    )?;
    ensure_equal(
        &list_json["data"]["totalCount"],
        &serde_json::json!(1),
        "rule list total count",
    )?;
    ensure_equal(
        &list_json["data"]["rules"][0]["id"],
        &serde_json::json!(rule_id),
        "rule list id",
    )?;
    ensure_equal(
        &list_json["data"]["rules"][0]["evidence"]["sourceMemoryCount"],
        &serde_json::json!(1),
        "rule list evidence count",
    )?;

    let show = run_ee(&["--workspace", &workspace, "rule", "show", rule_id, "--json"])?;
    let show_stderr = String::from_utf8_lossy(&show.stderr);
    ensure_equal(&show.status.code(), &Some(0), "rule show exit")?;
    ensure(
        show.stderr.is_empty(),
        format!("rule show stderr must be empty: {show_stderr}"),
    )?;
    ensure(stdout_is_json(&show), "rule show stdout must be valid JSON")?;
    ensure(stdout_is_clean(&show), "rule show stdout must be clean")?;
    let show_json = stdout_json(&show)?;
    ensure_equal(
        &show_json["data"]["schema"],
        &serde_json::json!("ee.rule.show.v1"),
        "rule show schema",
    )?;
    ensure_equal(
        &show_json["data"]["rule"]["id"],
        &serde_json::json!(rule_id),
        "rule show id",
    )?;
    ensure_equal(
        &show_json["data"]["rule"]["sourceMemoryIds"],
        &serde_json::json!([source_memory_id]),
        "rule show source memory IDs",
    )
}

#[test]
fn release_brief_search_context_why_and_doctor_fix_plan_are_machine_clean() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    let init_stderr = String::from_utf8_lossy(&init.stderr);
    ensure_equal(&init.status.code(), &Some(0), "init exit")?;
    ensure(
        init.stderr.is_empty(),
        format!("init stderr must be empty: {init_stderr}"),
    )?;
    ensure(stdout_is_json(&init), "init stdout must be valid JSON")?;
    ensure(stdout_is_clean(&init), "init stdout must be clean")?;

    let rule = run_ee(&[
        "--workspace",
        &workspace,
        "remember",
        "Before release, run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, and `cargo test`; verify GitHub release assets before pushing to main.",
        "--level",
        "procedural",
        "--kind",
        "rule",
        "--tags",
        "release,cargo,verification",
        "--source",
        "file://tests/fixtures/eval/release_failure/source_memory.json#L1",
        "--json",
    ])?;
    let rule_stderr = String::from_utf8_lossy(&rule.stderr);
    ensure_equal(&rule.status.code(), &Some(0), "rule remember exit")?;
    ensure(
        rule.stderr.is_empty(),
        format!("rule remember stderr must be empty: {rule_stderr}"),
    )?;
    ensure(
        stdout_is_json(&rule),
        "rule remember stdout must be valid JSON",
    )?;
    ensure(stdout_is_clean(&rule), "rule remember stdout must be clean")?;
    let rule_json = stdout_json(&rule)?;
    let rule_id = rule_json["data"]["memory_id"]
        .as_str()
        .ok_or_else(|| "rule memory_id must be a string".to_string())?;

    let failure = run_ee(&[
        "--workspace",
        &workspace,
        "remember",
        "A previous release attempt failed because clippy was skipped after a formatting-only change; the release workflow rejected `cargo clippy --all-targets -- -D warnings` with an unused import before artifacts could be published.",
        "--level",
        "episodic",
        "--kind",
        "failure",
        "--tags",
        "release,clippy,workflow",
        "--source",
        "file://tests/fixtures/eval/release_failure/source_memory.json#L10",
        "--json",
    ])?;
    let failure_stderr = String::from_utf8_lossy(&failure.stderr);
    ensure_equal(&failure.status.code(), &Some(0), "failure remember exit")?;
    ensure(
        failure.stderr.is_empty(),
        format!("failure remember stderr must be empty: {failure_stderr}"),
    )?;
    ensure(
        stdout_is_json(&failure),
        "failure remember stdout must be valid JSON",
    )?;
    ensure(
        stdout_is_clean(&failure),
        "failure remember stdout must be clean",
    )?;
    let failure_json = stdout_json(&failure)?;
    let failure_id = failure_json["data"]["memory_id"]
        .as_str()
        .ok_or_else(|| "failure memory_id must be a string".to_string())?;

    let rebuild = run_ee(&["--workspace", &workspace, "index", "rebuild", "--json"])?;
    let rebuild_stderr = String::from_utf8_lossy(&rebuild.stderr);
    ensure_equal(&rebuild.status.code(), &Some(0), "index rebuild exit")?;
    ensure(
        rebuild.stderr.is_empty(),
        format!("index rebuild stderr must be empty: {rebuild_stderr}"),
    )?;
    ensure(
        stdout_is_json(&rebuild),
        "index rebuild stdout must be valid JSON",
    )?;
    ensure(
        stdout_is_clean(&rebuild),
        "index rebuild stdout must be clean",
    )?;
    let rebuild_json = stdout_json(&rebuild)?;
    ensure_equal(
        &rebuild_json["data"]["memories_indexed"],
        &serde_json::json!(2),
        "indexed memory count",
    )?;

    let search = run_ee(&[
        "--workspace",
        &workspace,
        "search",
        "clippy release",
        "--explain",
        "--json",
    ])?;
    let search_stderr = String::from_utf8_lossy(&search.stderr);
    ensure_equal(&search.status.code(), &Some(0), "search exit")?;
    ensure(
        search.stderr.is_empty(),
        format!("search stderr must be empty: {search_stderr}"),
    )?;
    ensure(stdout_is_json(&search), "search stdout must be valid JSON")?;
    ensure(stdout_is_clean(&search), "search stdout must be clean")?;
    let search_json = stdout_json(&search)?;
    let search_results = search_json["data"]["results"]
        .as_array()
        .ok_or_else(|| "search results must be an array".to_string())?;
    ensure(
        search_results
            .iter()
            .any(|hit| hit["docId"].as_str() == Some(rule_id)),
        "search results must include the release rule memory",
    )?;
    ensure(
        search_results
            .iter()
            .any(|hit| hit["docId"].as_str() == Some(failure_id)),
        "search results must include the release failure memory",
    )?;
    let rule_search_hit = search_results
        .iter()
        .find(|hit| hit["docId"].as_str() == Some(rule_id))
        .ok_or_else(|| "search result for release rule must be present".to_string())?;
    ensure(
        rule_search_hit["score"].as_f64().is_some(),
        "search hit must expose a numeric score",
    )?;
    ensure(
        rule_search_hit["explanation"]["factors"]
            .as_array()
            .is_some_and(|factors| !factors.is_empty()),
        "search --explain must expose score factors",
    )?;
    ensure(
        search_json["data"]["metrics"]["fieldCoverage"]["explanationCount"]
            .as_u64()
            .is_some_and(|count| count >= 2),
        "search metrics must count explanation coverage",
    )?;

    let context = run_ee(&[
        "--workspace",
        &workspace,
        "pack",
        "prepare release",
        "--max-tokens",
        "4000",
        "--json",
    ])?;
    let context_stderr = String::from_utf8_lossy(&context.stderr);
    ensure_equal(&context.status.code(), &Some(0), "context exit")?;
    ensure(
        context.stderr.is_empty(),
        format!("context stderr must be empty: {context_stderr}"),
    )?;
    ensure(
        stdout_is_json(&context),
        "context stdout must be valid JSON",
    )?;
    ensure(stdout_is_clean(&context), "context stdout must be clean")?;
    let context_json = stdout_json(&context)?;
    ensure_equal(
        &context_json["schema"],
        &serde_json::json!("ee.response.v2"),
        "context response schema",
    )?;
    let pack_items = context_json["data"]["pack"]["items"]
        .as_array()
        .ok_or_else(|| "context pack items must be an array".to_string())?;
    ensure(
        pack_items
            .iter()
            .any(|item| item["memoryId"].as_str() == Some(rule_id)),
        "context pack must include the release rule memory",
    )?;
    ensure(
        context_json["data"]["pack"]["hash"]
            .as_str()
            .is_some_and(|hash| hash.starts_with("blake3:")),
        "context pack must persist a blake3 hash",
    )?;
    let context_pack_hash = context_json["data"]["pack"]["hash"]
        .as_str()
        .ok_or_else(|| "context pack hash must be a string".to_string())?;
    for item in pack_items {
        ensure(
            item["scores"]["relevance"].as_f64().is_some()
                && item["scores"]["utility"].as_f64().is_some(),
            "context pack item must expose numeric score components",
        )?;
        ensure(
            item["provenance"]
                .as_array()
                .is_some_and(|provenance| !provenance.is_empty()),
            "context pack item must carry provenance",
        )?;
        ensure(
            item["why"].as_str().is_some_and(|why| !why.is_empty()),
            "context pack item must include a selection explanation",
        )?;
    }
    ensure(
        context_json["data"]["pack"]["quality"]["provenanceComplete"] == serde_json::json!(true),
        "context pack quality must report complete provenance",
    )?;
    ensure(
        context_json["data"]["pack"]["meta"]["algorithm"]["algorithmId"]
            .as_str()
            .is_some_and(|algorithm_id| !algorithm_id.is_empty()),
        "context pack metadata must name the deterministic algorithm",
    )?;
    // Bead bd-2pe1z (A1 phase 2): selectionAudit.selectedItems and
    // selectionAudit.steps were collapsed into the canonical items[]
    // array. Each items[] entry now carries tokenCost, feasible,
    // scores.marginalGain, scores.objectiveValue, coveredFeatures inline,
    // so the same checks read from items[] instead of two parallel arrays.
    ensure(
        pack_items
            .iter()
            .any(|item| item["memoryId"].as_str() == Some(rule_id)),
        "canonical items[] must include the release rule memory",
    )?;
    ensure(
        pack_items.iter().all(|item| {
            item["scores"]["marginalGain"].as_f64().is_some()
                && item["scores"]["objectiveValue"].as_f64().is_some()
                && item["tokenCost"].as_u64().is_some()
        }),
        "canonical items[] must expose formulaic objective components inline",
    )?;

    let why = run_ee(&["--workspace", &workspace, "why", rule_id, "--json"])?;
    let why_stderr = String::from_utf8_lossy(&why.stderr);
    ensure_equal(&why.status.code(), &Some(0), "why exit")?;
    ensure(
        why.stderr.is_empty(),
        format!("why stderr must be empty: {why_stderr}"),
    )?;
    ensure(stdout_is_json(&why), "why stdout must be valid JSON")?;
    ensure(stdout_is_clean(&why), "why stdout must be clean")?;
    let why_json = stdout_json(&why)?;
    ensure_equal(
        &why_json["schema"],
        &serde_json::json!("ee.response.v2"),
        "why response schema",
    )?;
    ensure_equal(
        &why_json["data"]["selection"]["latestPackSelection"]["query"],
        &serde_json::json!("prepare release"),
        "why latest pack query",
    )?;
    ensure(
        why_json["data"]["selection"]["latestPackSelection"]["packId"]
            .as_str()
            .is_some_and(|pack_id| pack_id.starts_with("pack_")),
        "why latest pack selection must include a persisted pack id",
    )?;
    // why redacts stored provenance URIs (ad157643a). The redactor reads
    // `file://tests/...` as host `tests`, a UNC-style reference (1754c43a7),
    // so the path is withheld and the line anchor survives.
    ensure_equal(
        &why_json["data"]["storage"]["provenanceUri"],
        &serde_json::json!("[REDACTED_PATH]#L1"),
        "why storage provenance",
    )?;
    ensure(
        why_json["data"]["retrieval"]["confidence"]
            .as_f64()
            .is_some()
            && why_json["data"]["retrieval"]["utility"].as_f64().is_some()
            && why_json["data"]["retrieval"]["importance"]
                .as_f64()
                .is_some(),
        "why retrieval explanation must expose numeric score inputs",
    )?;
    ensure(
        why_json["data"]["retrieval"]["tags"]
            .as_array()
            .is_some_and(|tags| tags.iter().any(|tag| tag.as_str() == Some("release"))),
        "why retrieval explanation must preserve tags",
    )?;
    ensure(
        why_json["data"]["selection"]["selectionScore"]
            .as_f64()
            .is_some(),
        "why selection must expose a numeric score",
    )?;
    ensure(
        why_json["data"]["selection"]["scoreBreakdown"]
            .as_str()
            .is_some_and(|breakdown| breakdown.contains("selection_score = 0.5 * confidence")),
        "why selection must expose the deterministic score formula",
    )?;
    ensure_equal(
        &why_json["data"]["selection"]["latestPackSelection"]["packHash"],
        &serde_json::json!(context_pack_hash),
        "why latest pack selection must reference the persisted context pack hash",
    )?;
    ensure(
        why_json["data"]["selection"]["latestPackSelection"]["relevance"]
            .as_f64()
            .is_some()
            && why_json["data"]["selection"]["latestPackSelection"]["utility"]
                .as_f64()
                .is_some(),
        "why latest pack selection must expose recorded relevance and utility",
    )?;

    let doctor = run_ee(&["--workspace", &workspace, "doctor", "--fix-plan", "--json"])?;
    let doctor_stderr = String::from_utf8_lossy(&doctor.stderr);
    ensure_equal(&doctor.status.code(), &Some(0), "doctor exit")?;
    ensure(
        doctor.stderr.is_empty(),
        format!("doctor stderr must be empty: {doctor_stderr}"),
    )?;
    ensure(stdout_is_json(&doctor), "doctor stdout must be valid JSON")?;
    ensure(stdout_is_clean(&doctor), "doctor stdout must be clean")?;
    let doctor_json = stdout_json(&doctor)?;
    ensure_equal(
        &doctor_json["schema"],
        &serde_json::json!("ee.response.v2"),
        "doctor response schema",
    )?;
    ensure_equal(
        &doctor_json["data"]["mode"],
        &serde_json::json!("fix-plan"),
        "doctor mode",
    )?;
    ensure(
        doctor_json["data"]["steps"].is_array(),
        "doctor fix-plan must include steps",
    )?;
    ensure(
        doctor_json["data"]["suggestedCommands"].is_array(),
        "doctor fix-plan must include suggested commands",
    )
}

// ============================================================================
// Preflight Tests (EE-391)
// ============================================================================

#[test]
fn preflight_run_blocks_high_risk_deploy_task() -> TestResult {
    let output = run_ee(&[
        "preflight",
        "run",
        "deploy production database migration",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "json command must keep diagnostics off stderr",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.response.v2"),
        "preflight run response schema",
    )?;
    ensure_equal(
        &json["success"],
        &serde_json::json!(true),
        "preflight run success flag",
    )?;
    ensure_equal(
        &json["data"]["degraded"][0]["code"],
        &serde_json::json!("preflight_evidence_unavailable"),
        "preflight run degraded code",
    )?;
    ensure_equal(
        &json["data"]["next_action"],
        &serde_json::json!("collect_preflight_evidence_or_use_risk_review_skill"),
        "preflight run next action",
    )
}

#[test]
fn preflight_run_show_close_persists_guard_tripwire_lifecycle() -> TestResult {
    let (_tempdir, workspace) = empty_workspace()?;
    let run = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "preflight",
        "run",
        "rm -rf /",
    ])?;
    ensure_equal(&run.status.code(), &Some(0), "preflight run exit")?;
    ensure(stdout_is_json(&run), "preflight run stdout must be JSON")?;
    ensure(stdout_is_clean(&run), "preflight run stdout must be clean")?;
    ensure(
        run.stderr.is_empty(),
        "preflight run JSON stderr must be empty",
    )?;

    let run_json = stdout_json(&run)?;
    ensure_equal(
        &run_json["schema"],
        &serde_json::json!("ee.response.v2"),
        "preflight run response schema",
    )?;
    ensure_equal(
        &run_json["success"],
        &serde_json::json!(true),
        "preflight run response success",
    )?;
    // Command-risk memory is advisory only (AGENTS.md): stops_execution() is
    // false even for a builtin Halt rule, so the match is High evidence, not
    // Critical enforcement. The lib test
    // preflight_run_guard_match_generates_evidence_tripwire pins the same.
    ensure_equal(
        &run_json["data"]["risk_level"],
        &serde_json::json!("high"),
        "guard-backed run risk level",
    )?;
    // `rm -rf /` matches two builtin rules: rm_rf_root and file_deletion, the
    // RULE 1 matcher (3fd402e5d) that fires on any rm with a target. Both are
    // advisory High at score 0.75, so generate_tripwires_from_sources breaks
    // the tie on source_id and file_deletion sorts first. Look rm_rf_root up
    // by source_id below rather than by position.
    let expected_sources = serde_json::json!([
        "preflight_guard:builtin:file_deletion",
        "preflight_guard:builtin:rm_rf_root"
    ]);
    let source_ids = |tripwires: &serde_json::Value| -> serde_json::Value {
        tripwires
            .as_array()
            .map(|items| items.iter().map(|item| item["source_id"].clone()).collect())
            .unwrap_or_default()
    };
    ensure_equal(
        &run_json["data"]["tripwires_set"],
        &serde_json::json!(2),
        "guard-backed run tripwire count",
    )?;
    ensure_equal(
        &run_json["data"]["degraded"],
        &serde_json::json!([]),
        "guard-backed run must not report degraded mode",
    )?;
    ensure_equal(
        &run_json["data"]["evidence_ids"],
        &expected_sources,
        "guard-backed run evidence ids",
    )?;
    ensure_equal(
        &source_ids(&run_json["data"]["tripwires"]),
        &expected_sources,
        "guard-backed run tripwire provenance",
    )?;
    let rm_root_tripwire = tripwire_by_source(
        &run_json["data"]["tripwires"],
        "preflight_guard:builtin:rm_rf_root",
    )?;
    ensure_equal(
        &rm_root_tripwire["source_kind"],
        &serde_json::json!("dependency_contract"),
        "guard-backed run tripwire source kind",
    )?;
    let run_id = run_json["data"]["run_id"]
        .as_str()
        .ok_or_else(|| "preflight run_id should be a string".to_owned())?;
    ensure(
        run_id.starts_with("pf_"),
        format!("preflight run_id should use pf_ prefix: {run_id}"),
    )?;
    // build_generated_tripwire records three provenance facts, the format
    // generate_tripwires_filters_orders_and_stabilizes_ids pins. An advisory
    // guard match scores 0.75 (guard_rule_tripwire_source). This test used to
    // expect a `preflight://{run_id}/tripwire-source/...` URI, which no
    // version of the product has emitted: 281fcaacc added it with the test,
    // unexecuted.
    let expected_tripwire_provenance = serde_json::json!([
        "source_kind=dependency_contract",
        "source_id=preflight_guard:builtin:rm_rf_root",
        "source_score=0.750"
    ]);
    ensure_equal(
        &rm_root_tripwire["provenance"],
        &expected_tripwire_provenance,
        "guard-backed run tripwire provenance facts",
    )?;

    let store_path = Path::new(&workspace)
        .join(".ee")
        .join("preflight_runs.json");
    ensure(
        store_path.is_file(),
        format!(
            "preflight run store should exist at {}",
            store_path.display()
        ),
    )?;
    let store_text = fs::read_to_string(&store_path)
        .map_err(|error| format!("preflight run store reads: {error}"))?;
    let store_json: serde_json::Value = serde_json::from_str(&store_text)
        .map_err(|error| format!("preflight run store JSON parses: {error}"))?;
    ensure_equal(
        &store_json["schema"],
        &serde_json::json!("ee.preflight_run_store.v1"),
        "preflight run store schema",
    )?;
    ensure_equal(
        &store_json["runs"][0]["report"]["run_id"],
        &serde_json::json!(run_id),
        "preflight run store captures dynamic run id",
    )?;
    ensure_equal(
        &source_ids(&store_json["runs"][0]["report"]["tripwires"]),
        &expected_sources,
        "preflight run store captures guard tripwire provenance",
    )?;
    ensure_equal(
        &store_json["runs"][0]["close_report"],
        &serde_json::Value::Null,
        "preflight run store starts without a close report",
    )?;

    let show = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "preflight",
        "show",
        run_id,
    ])?;
    ensure_equal(&show.status.code(), &Some(0), "preflight show exit")?;
    ensure(stdout_is_json(&show), "preflight show stdout must be JSON")?;
    ensure(
        stdout_is_clean(&show),
        "preflight show stdout must be clean",
    )?;
    ensure(
        show.stderr.is_empty(),
        "preflight show JSON stderr must be empty",
    )?;
    let show_json = stdout_json(&show)?;
    ensure_equal(
        &show_json["schema"],
        &serde_json::json!("ee.response.v2"),
        "preflight show response schema",
    )?;
    ensure_equal(
        &show_json["success"],
        &serde_json::json!(true),
        "preflight show response success",
    )?;
    ensure_equal(
        &show_json["data"]["run"]["id"],
        &serde_json::json!(run_id),
        "preflight show reads persisted run id",
    )?;
    ensure_equal(
        &source_ids(&show_json["data"]["tripwires"]),
        &expected_sources,
        "preflight show reads persisted tripwire provenance",
    )?;
    ensure_equal(
        &tripwire_by_source(
            &show_json["data"]["tripwires"],
            "preflight_guard:builtin:rm_rf_root",
        )?["provenance"],
        &expected_tripwire_provenance,
        "preflight show reads persisted tripwire provenance facts",
    )?;

    let close = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "preflight",
        "close",
        run_id,
        "--cleared",
        "--reason",
        "advanced e2e lifecycle cleared",
        "--task-outcome",
        "success",
        "--feedback",
        "helped",
    ])?;
    ensure_equal(&close.status.code(), &Some(0), "preflight close exit")?;
    ensure(
        stdout_is_json(&close),
        "preflight close stdout must be JSON",
    )?;
    ensure(
        stdout_is_clean(&close),
        "preflight close stdout must be clean",
    )?;
    ensure(
        close.stderr.is_empty(),
        "preflight close JSON stderr must be empty",
    )?;
    let close_json = stdout_json(&close)?;
    ensure_equal(
        &close_json["schema"],
        &serde_json::json!("ee.response.v2"),
        "preflight close response schema",
    )?;
    ensure_equal(
        &close_json["success"],
        &serde_json::json!(true),
        "preflight close response success",
    )?;
    ensure_equal(
        &close_json["data"]["run_id"],
        &serde_json::json!(run_id),
        "preflight close run id",
    )?;
    ensure_equal(
        &close_json["data"]["new_status"],
        &serde_json::json!("completed"),
        "preflight close completed status",
    )?;
    ensure_equal(
        &close_json["data"]["cleared"],
        &serde_json::json!(true),
        "preflight close cleared flag",
    )?;
    ensure_equal(
        &close_json["data"]["reason"],
        &serde_json::json!("advanced e2e lifecycle cleared"),
        "preflight close reason",
    )?;
    ensure_equal(
        &close_json["data"]["task_outcome"],
        &serde_json::json!("success"),
        "preflight close task outcome",
    )?;

    let show_after_close = run_ee(&[
        "--workspace",
        &workspace,
        "--json",
        "preflight",
        "show",
        run_id,
    ])?;
    ensure_equal(
        &show_after_close.status.code(),
        &Some(0),
        "preflight show after close exit",
    )?;
    ensure(
        show_after_close.stderr.is_empty(),
        "preflight show after close JSON stderr must be empty",
    )?;
    ensure(
        stdout_is_json(&show_after_close),
        "preflight show after close stdout must be JSON",
    )?;
    ensure(
        stdout_is_clean(&show_after_close),
        "preflight show after close stdout must be clean",
    )?;
    let show_after_close_json = stdout_json(&show_after_close)?;
    ensure_equal(
        &show_after_close_json["data"]["run"]["status"],
        &serde_json::json!("completed"),
        "preflight show reflects completed status after close",
    )?;
    ensure_equal(
        &show_after_close_json["data"]["run"]["cleared"],
        &serde_json::json!(true),
        "preflight show reflects closed cleared state",
    )?;
    ensure_equal(
        &show_after_close_json["data"]["run"]["block_reason"],
        &serde_json::Value::Null,
        "preflight show clears block reason after cleared close",
    )?;

    let store_after_close_text = fs::read_to_string(&store_path)
        .map_err(|error| format!("preflight run store after close reads: {error}"))?;
    let store_after_close_json: serde_json::Value =
        serde_json::from_str(&store_after_close_text)
            .map_err(|error| format!("preflight run store after close JSON parses: {error}"))?;
    ensure_equal(
        &store_after_close_json["runs"][0]["close_report"]["run_id"],
        &serde_json::json!(run_id),
        "preflight run store records close report",
    )?;
    ensure_equal(
        &store_after_close_json["runs"][0]["close_report"]["new_status"],
        &serde_json::json!("completed"),
        "preflight run store records completed close status",
    )?;
    ensure_equal(
        &store_after_close_json["runs"][0]["close_report"]["cleared"],
        &serde_json::json!(true),
        "preflight run store records cleared close state",
    )
}

#[test]
fn preflight_show_returns_stubbed_storage_details() -> TestResult {
    let (_tempdir, workspace) = empty_workspace()?;
    let output = run_ee(&[
        "--workspace",
        &workspace,
        "preflight",
        "show",
        "pf_gate16_contract",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "json command must keep diagnostics off stderr",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "preflight show error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("not_found"),
        "preflight show error code",
    )?;
    ensure_equal(
        &json["error"]["details"]["id"],
        &serde_json::json!("pf_gate16_contract"),
        "preflight show error id",
    )
}

#[test]
fn preflight_close_dry_run_records_feedback_shape() -> TestResult {
    let output = run_ee(&[
        "preflight",
        "close",
        "pf_gate16_contract",
        "--cleared",
        "--reason",
        "advanced e2e preflight closure",
        "--task-outcome",
        "success",
        "--feedback",
        "helped",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "json command must keep diagnostics off stderr",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "preflight close error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("not_found"),
        "preflight close error code",
    )
}

#[test]
fn preflight_close_without_cleared_infers_false_alarm_for_success() -> TestResult {
    let output = run_ee(&[
        "preflight",
        "close",
        "pf_gate16_contract",
        "--reason",
        "advanced e2e inferred feedback check",
        "--task-outcome",
        "success",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "json command must keep diagnostics off stderr",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "preflight close error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("not_found"),
        "uncleared preflight close error code",
    )
}

#[test]
fn preflight_show_rejects_invalid_run_id_with_usage_error() -> TestResult {
    let output = run_ee(&["preflight", "show", "invalid", "--json"])?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "json errors must keep diagnostics off stderr",
    )?;

    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("usage"),
        "error code",
    )?;
    ensure_equal(&output.status.code(), &Some(1), "usage exit code")?;
    ensure(
        json["error"]["repair"]
            .as_str()
            .is_some_and(|repair| repair.contains("pf_<uuid>")),
        "usage error should include repair guidance",
    )
}

// ============================================================================
// Output Contract Tests
// ============================================================================

#[test]
fn all_recorder_commands_produce_stdout_only_data() -> TestResult {
    let commands = [
        vec![
            "recorder",
            "start",
            "--agent-id",
            "test",
            "--dry-run",
            "--json",
        ],
        vec![
            "recorder",
            "event",
            "run_1",
            "--event-type",
            "tool_call",
            "--json",
        ],
        vec!["recorder", "finish", "run_1", "--dry-run", "--json"],
        vec!["recorder", "tail", "run_1", "--json"],
        vec![
            "recorder",
            "import",
            "--source-id",
            "cass://empty",
            "--dry-run",
            "--json",
        ],
    ];

    for args in &commands {
        let output = run_ee(args)?;
        if output.status.code() == Some(0) {
            ensure(
                stdout_is_clean(&output),
                format!("ee {} must have clean stdout", args.join(" ")),
            )?;
        }
    }
    Ok(())
}

#[test]
fn recorder_commands_support_human_dry_run_output() -> TestResult {
    let output = run_ee(&["recorder", "start", "--agent-id", "test", "--dry-run"])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(
        !output.stdout.is_empty(),
        "human dry-run stdout must describe the planned recording",
    )?;
    ensure(output.stderr.is_empty(), "human dry-run stderr empty")?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    ensure(
        stdout.contains("Recording Session [DRY RUN]"),
        "human dry-run output must identify dry-run mode",
    )?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        !stderr.contains("Recorder start, event, and finish are unavailable"),
        "human dry-run output must not report recorder store unavailability",
    )
}

// ============================================================================
// Causal Command Tests (EE-451..EE-454)
// ============================================================================

fn initialized_causal_workspace() -> Result<(tempfile::TempDir, String), String> {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().join("workspace");
    fs::create_dir_all(&workspace)
        .map_err(|error| format!("failed to create causal workspace: {error}"))?;
    let workspace_arg = workspace.display().to_string();
    let output = run_ee(&["init", "--workspace", &workspace_arg, "--json"])?;
    ensure_equal(
        &output.status.code(),
        &Some(0),
        "causal workspace init exit code",
    )?;
    Ok((tempdir, workspace_arg))
}

fn assert_causal_success(output: &std::process::Output, command: &str, schema: &str) -> TestResult {
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "json response must keep stderr empty",
    )?;
    let json = stdout_json(output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.response.v2"),
        "response schema",
    )?;
    ensure_equal(&json["success"], &serde_json::json!(true), "success")?;
    ensure_equal(
        &json["data"]["schema"],
        &serde_json::json!(schema),
        "causal data schema",
    )?;
    ensure_equal(
        &json["data"]["command"],
        &serde_json::json!(command),
        "command",
    )
}

#[test]
fn causal_trace_dry_run_reports_schema() -> TestResult {
    let (_tempdir, workspace_arg) = initialized_causal_workspace()?;
    let output = run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "causal",
        "trace",
        "--run-id",
        "run-test-001",
        "--dry-run",
    ])?;
    assert_causal_success(&output, "causal trace", "ee.causal.trace.v1")
}

#[test]
fn causal_estimate_dry_run_reports_schema() -> TestResult {
    let (_tempdir, workspace_arg) = initialized_causal_workspace()?;
    let output = run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "causal",
        "estimate",
        "--artifact-id",
        "art-001",
        "--dry-run",
    ])?;
    assert_causal_success(&output, "causal estimate", "ee.causal.estimate.v1")
}

#[test]
fn causal_compare_dry_run_reports_schema() -> TestResult {
    let output = run_ee(&[
        "--json",
        "causal",
        "compare",
        "--fixture-replay-id",
        "fixture-001",
        "--dry-run",
    ])?;
    assert_causal_success(&output, "causal compare", "ee.causal.compare.v1")
}

#[test]
fn causal_promote_plan_dry_run_reports_schema() -> TestResult {
    let output = run_ee(&[
        "--json",
        "causal",
        "promote-plan",
        "--artifact-id",
        "art-001",
        "--dry-run",
    ])?;
    assert_causal_success(&output, "causal promote-plan", "ee.causal.promote_plan.v1")
}

#[test]
fn causal_promote_plan_invalid_action_still_returns_usage_error() -> TestResult {
    let output = run_ee(&[
        "causal",
        "promote-plan",
        "--artifact-id",
        "art-001",
        "--action",
        "not-a-real-action",
        "--dry-run",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(1), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    let json = stdout_json(&output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.error.v2"),
        "error schema",
    )?;
    ensure_equal(
        &json["error"]["code"],
        &serde_json::json!("usage"),
        "error code",
    )
}

// ============================================================================
// Counterfactual Lab Tests (EE-382 - Evidence-only reports)
// ============================================================================

fn assert_lab_report_common(output: &std::process::Output) -> Result<serde_json::Value, String> {
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "json response must keep stderr empty",
    )?;
    let json = stdout_json(output)?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!("ee.response.v2"),
        "response schema",
    )?;
    ensure_equal(&json["success"], &serde_json::json!(true), "success")?;
    Ok(json)
}

#[test]
fn lab_capture_reports_redacted_episode_metadata_without_storage_claim() -> TestResult {
    let output = run_ee(&[
        "lab",
        "capture",
        "--task-input",
        "fix failing release workflow",
        "--dry-run",
        "--json",
    ])?;
    let json = assert_lab_report_common(&output)?;
    ensure_equal(
        &json["data"]["task_input"],
        &serde_json::json!("fix failing release workflow"),
        "task input",
    )?;
    ensure_equal(
        &json["data"]["redactionStatus"],
        &serde_json::json!("redacted"),
        "redaction status",
    )?;
    ensure_equal(
        &json["data"]["stored"],
        &serde_json::json!(false),
        "stored flag",
    )?;
    ensure_equal(
        &json["data"]["episodeHash"],
        &serde_json::Value::Null,
        "episode hash",
    )?;
    ensure(
        json["data"]["evidenceIds"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "capture reports evidence IDs",
    )
}

#[test]
fn lab_replay_reports_missing_frozen_inputs_without_success_claim() -> TestResult {
    let output = run_ee(&[
        "lab",
        "replay",
        "ep_missing_evidence",
        "--dry-run",
        "--json",
    ])?;
    let json = assert_lab_report_common(&output)?;
    ensure_equal(
        &json["data"]["status"],
        &serde_json::json!("episode_not_found"),
        "replay status",
    )?;
    ensure_equal(
        &json["data"]["replayEvidenceAvailable"],
        &serde_json::json!(false),
        "replay evidence availability",
    )?;
    ensure_equal(
        &json["data"]["frozenInputs"],
        &serde_json::json!(false),
        "frozen inputs",
    )?;
    ensure_equal(
        &json["data"]["missingFrozenInputs"],
        &serde_json::json!([
            "frozen episode manifest",
            "frozen memory snapshot",
            "frozen action trace"
        ]),
        "missing frozen inputs",
    )?;
    ensure_equal(
        &json["data"]["mutableCurrentStateAccess"],
        &serde_json::json!([]),
        "mutable current-state access",
    )
}

#[test]
fn lab_counterfactual_reports_hypothesis_only_without_behavior_claims() -> TestResult {
    let output = run_ee(&[
        "lab",
        "counterfactual",
        "ep_missing_evidence",
        "--add-memory",
        "mem_release_rule",
        "--dry-run",
        "--json",
    ])?;
    let json = assert_lab_report_common(&output)?;
    ensure_equal(
        &json["data"]["status"],
        &serde_json::json!("missing_replay_evidence"),
        "counterfactual status",
    )?;
    ensure_equal(
        &json["data"]["replayEvidenceAvailable"],
        &serde_json::json!(false),
        "replay evidence availability",
    )?;
    ensure_equal(
        &json["data"]["behaviorClaims"],
        &serde_json::json!([]),
        "behavior claims",
    )?;
    ensure_equal(
        &json["data"]["durableMutation"],
        &serde_json::json!(false),
        "durable mutation",
    )?;
    ensure(
        json["data"]["degradationCodes"]
            .as_array()
            .is_some_and(|codes| {
                codes
                    .iter()
                    .any(|code| code == &serde_json::json!("lab_replay_unavailable"))
            }),
        "counterfactual reports missing replay evidence degradation",
    )
}

// ============================================================================
// Post-Task Outcome Scenario Tests (EE-USR-004)
// ============================================================================

#[test]
fn post_task_outcome_scenario_commands_emit_machine_data() -> TestResult {
    let commands = [
        vec![
            "outcome",
            "mem_test_001",
            "--signal",
            "helpful",
            "--dry-run",
            "--json",
        ],
        vec!["review", "session", "--propose", "--limit", "5", "--json"],
        vec!["curate", "candidates", "--all", "--limit", "5", "--json"],
        vec![
            "procedure",
            "propose",
            "--title",
            "Release checklist candidate",
            "--source-run",
            "run_test_001",
            "--dry-run",
            "--json",
        ],
        vec![
            "procedure",
            "verify",
            "proc_test_001",
            "--dry-run",
            "--allow-failure",
            "--json",
        ],
        vec!["learn", "agenda", "--json"],
    ];

    for args in &commands {
        let output = run_ee(args)?;
        ensure(
            stdout_is_json(&output),
            format!("ee {} must emit JSON to stdout", args.join(" ")),
        )?;
        let json = stdout_json(&output)?;
        let schema = json.get("schema").and_then(|value| value.as_str());
        ensure(
            schema.is_some_and(|value| !value.trim().is_empty()),
            format!("ee {} must include a schema in JSON mode", args.join(" ")),
        )?;
        ensure(
            output.stderr.is_empty(),
            format!(
                "ee {} must keep diagnostics off stderr in JSON mode",
                args.join(" ")
            ),
        )?;

        if output.status.code() == Some(0) {
            ensure(
                schema != Some("ee.error.v2"),
                format!(
                    "ee {} should not emit ee.error.v2 on success",
                    args.join(" ")
                ),
            )?;
        }
    }
    Ok(())
}

// ============================================================================
// Rehearse Tests (EE-REHEARSE-001)
// ============================================================================

#[test]
fn rehearse_plan_reports_sandbox_ready_contract() -> TestResult {
    let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
    fs::write(workspace.path().join("state.txt"), "source").map_err(|error| error.to_string())?;
    let workspace_arg = workspace.path().to_string_lossy().to_string();
    let output = run_ee(&["--workspace", &workspace_arg, "rehearse", "plan", "--json"])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "rehearse plan JSON response must keep stderr empty",
    )?;
    let value = stdout_json(&output)?;
    ensure_equal(
        &value["schema"],
        &serde_json::json!("ee.response.v2"),
        "schema",
    )?;
    ensure_equal(&value["success"], &serde_json::json!(true), "success")?;
    ensure_equal(
        &value["data"]["schema"],
        &serde_json::json!("ee.rehearse.plan.v1"),
        "plan schema",
    )?;
    ensure_equal(
        &value["data"]["can_proceed"],
        &serde_json::json!(true),
        "can proceed",
    )?;
    ensure(
        value["data"]["estimated_artifacts"]
            .as_array()
            .is_some_and(|artifacts| artifacts.len() >= 3),
        "plan must estimate manifest and snapshot artifacts",
    )
}

#[test]
fn rehearse_plan_with_command_spec_reports_unsupported_commands() -> TestResult {
    let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace_arg = workspace.path().to_string_lossy().to_string();
    let command_spec = r#"[{
      "id":"cmd_non_rehearsable",
      "command":"serve",
      "args":["--json"],
      "expected_effect":"external_io",
      "stop_on_failure":true,
      "idempotency_key":null
    }]"#;
    let output = run_ee(&[
        "--workspace",
        &workspace_arg,
        "rehearse",
        "plan",
        "--commands-json",
        command_spec,
        "--profile",
        "full",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    ensure(stdout_is_clean(&output), "stdout must be clean")?;
    ensure(
        output.stderr.is_empty(),
        "rehearse plan JSON response must keep stderr empty",
    )?;
    let value = stdout_json(&output)?;
    ensure_equal(
        &value["schema"],
        &serde_json::json!("ee.response.v2"),
        "schema",
    )?;
    ensure_equal(&value["success"], &serde_json::json!(true), "success")?;
    ensure_equal(
        &value["data"]["can_proceed"],
        &serde_json::json!(false),
        "can proceed",
    )?;
    ensure_equal(
        &value["data"]["non_rehearsable"][0]["reason_code"],
        &serde_json::json!("external_io"),
        "unsupported reason",
    )?;
    ensure(
        value["data"]["estimated_artifacts"]
            .as_array()
            .is_some_and(|artifacts| artifacts.iter().any(|artifact| artifact == "manifest.json")),
        "plan should still describe artifact contract",
    )
}

#[test]
fn rehearse_run_creates_sandbox_manifest_without_mutating_source() -> TestResult {
    let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
    let out = tempfile::tempdir().map_err(|error| error.to_string())?;
    fs::write(workspace.path().join("state.txt"), "source").map_err(|error| error.to_string())?;
    let workspace_arg = workspace.path().to_string_lossy().to_string();
    let out_arg = out.path().to_string_lossy().to_string();
    let command_spec = r#"[{
      "id":"cmd_status",
      "command":"status",
      "args":["--json"],
      "expected_effect":"read_only",
      "stop_on_failure":false,
      "idempotency_key":"idem-status-001"
    }]"#;
    let output = run_ee(&[
        "--workspace",
        &workspace_arg,
        "rehearse",
        "run",
        "--commands-json",
        command_spec,
        "--out",
        &out_arg,
        "--profile",
        "quick",
        "--json",
    ])?;
    ensure_equal(&output.status.code(), &Some(0), "exit code")?;
    ensure(stdout_is_json(&output), "stdout must be valid JSON")?;
    let value = stdout_json(&output)?;
    ensure_equal(
        &value["schema"],
        &serde_json::json!("ee.response.v2"),
        "schema",
    )?;
    ensure_equal(&value["success"], &serde_json::json!(true), "success")?;
    ensure_equal(
        &value["data"]["schema"],
        &serde_json::json!("ee.rehearse.run.v1"),
        "run schema",
    )?;
    ensure_equal(
        &value["data"]["overall_result"],
        &serde_json::json!("passed"),
        "overall result",
    )?;
    ensure(
        value["data"]["sandbox_path"]
            .as_str()
            .is_some_and(|path| Path::new(path).join("state.txt").is_file()),
        "sandbox should contain copied workspace file",
    )?;
    ensure(
        value["data"]["artifact_paths"]["manifest"]
            .as_str()
            .is_some_and(|path| Path::new(path).is_file()),
        "manifest artifact should exist",
    )?;
    ensure_equal(
        &fs::read_to_string(workspace.path().join("state.txt"))
            .map_err(|error| error.to_string())?,
        &"source".to_string(),
        "source workspace remains unchanged",
    )?;
    ensure(stdout_is_clean(&output), "stdout must be clean")
}

#[test]
fn rehearse_inspect_and_promote_plan_read_run_manifest() -> TestResult {
    let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
    let out = tempfile::tempdir().map_err(|error| error.to_string())?;
    fs::write(workspace.path().join("state.txt"), "source").map_err(|error| error.to_string())?;
    let workspace_arg = workspace.path().to_string_lossy().to_string();
    let out_arg = out.path().to_string_lossy().to_string();
    let run_output = run_ee(&[
        "--workspace",
        &workspace_arg,
        "rehearse",
        "run",
        "--out",
        &out_arg,
        "--json",
    ])?;
    ensure_equal(&run_output.status.code(), &Some(0), "run exit code")?;
    let run_json = stdout_json(&run_output)?;
    let manifest = run_json["data"]["artifact_paths"]["manifest"]
        .as_str()
        .ok_or_else(|| "run manifest path missing".to_string())?
        .to_string();

    let inspect_output = run_ee(&[
        "--workspace",
        &workspace_arg,
        "rehearse",
        "inspect",
        &manifest,
        "--json",
    ])?;
    ensure_equal(&inspect_output.status.code(), &Some(0), "inspect exit code")?;
    ensure(
        stdout_is_json(&inspect_output),
        "inspect stdout must be valid JSON",
    )?;
    let inspect_json = stdout_json(&inspect_output)?;
    ensure_equal(
        &inspect_json["schema"],
        &serde_json::json!("ee.response.v2"),
        "inspect schema",
    )?;
    ensure_equal(
        &inspect_json["data"]["integrity_status"],
        &serde_json::json!("valid"),
        "inspect integrity",
    )?;

    let promote_output = run_ee(&[
        "--workspace",
        &workspace_arg,
        "rehearse",
        "promote-plan",
        &manifest,
        "--json",
    ])?;
    ensure_equal(
        &promote_output.status.code(),
        &Some(0),
        "promote-plan exit code",
    )?;
    ensure(
        stdout_is_json(&promote_output),
        "promote stdout must be valid JSON",
    )?;
    let promote_json = stdout_json(&promote_output)?;
    ensure_equal(
        &promote_json["schema"],
        &serde_json::json!("ee.response.v2"),
        "promote schema",
    )?;
    ensure_equal(
        &promote_json["data"]["schema"],
        &serde_json::json!("ee.rehearse.promote_plan.v1"),
        "promote schema",
    )?;
    ensure(
        stdout_is_clean(&promote_output),
        "promote stdout must be clean",
    )
}

#[test]
fn all_rehearse_commands_produce_stdout_only_data() -> TestResult {
    let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
    let out = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace_arg = workspace.path().to_string_lossy().to_string();
    let out_arg = out.path().to_string_lossy().to_string();
    let run_output = run_ee(&[
        "--workspace",
        &workspace_arg,
        "rehearse",
        "run",
        "--out",
        &out_arg,
        "--json",
    ])?;
    let run_json = stdout_json(&run_output)?;
    let manifest = run_json["data"]["artifact_paths"]["manifest"]
        .as_str()
        .ok_or_else(|| "run manifest path missing".to_string())?
        .to_string();
    let commands = [
        vec!["--workspace", &workspace_arg, "rehearse", "plan", "--json"],
        vec![
            "--workspace",
            &workspace_arg,
            "rehearse",
            "run",
            "--out",
            &out_arg,
            "--profile",
            "quick",
            "--json",
        ],
        vec![
            "--workspace",
            &workspace_arg,
            "rehearse",
            "inspect",
            &manifest,
            "--json",
        ],
        vec![
            "--workspace",
            &workspace_arg,
            "rehearse",
            "promote-plan",
            &manifest,
            "--json",
        ],
    ];

    for args in &commands {
        let output = run_ee(args)?;
        if matches!(output.status.code(), Some(0) | Some(1)) {
            ensure(
                stdout_is_clean(&output),
                format!("ee {} must have clean stdout", args.join(" ")),
            )?;
        }
    }
    Ok(())
}

// ============================================================================
// Agent-Native UX Epic (cat-agent-native-ux)
// ============================================================================

#[test]
fn agent_native_ux_surfaces_emit_machine_clean_json() -> TestResult {
    let commands = [
        vec!["capabilities", "--json"],
        vec!["schema", "list", "--json"],
        vec!["introspect", "--json"],
        vec!["agent-docs", "commands", "--json"],
        vec!["diag", "streams", "--json"],
        vec!["analyze", "science-status", "--json"],
    ];

    for args in &commands {
        let output = run_ee(args)?;
        ensure_equal(
            &output.status.code(),
            &Some(0),
            &format!("ee {} exit code", args.join(" ")),
        )?;
        ensure(
            stdout_is_json(&output),
            format!("ee {} must emit JSON to stdout", args.join(" ")),
        )?;
        ensure(
            stdout_is_clean(&output),
            format!("ee {} must keep stdout machine clean", args.join(" ")),
        )?;
        if args.first() == Some(&"diag") {
            ensure(
                stdout_contains(&output, "\"stderrReceivedProbe\":true"),
                "diag streams must report stderr probe capture",
            )?;
            ensure(
                String::from_utf8_lossy(&output.stderr)
                    .contains("stderr probe for stream isolation verification"),
                "diag streams must emit stderr probe",
            )?;
        } else {
            ensure(
                String::from_utf8_lossy(&output.stderr).trim().is_empty(),
                format!(
                    "ee {} must keep diagnostics off stderr in JSON mode",
                    args.join(" ")
                ),
            )?;
        }
    }

    Ok(())
}

// ============================================================================
// Impact Surface Tests (bd-1n0np.3.5) — `ee impact <surface> --json`
// ============================================================================

/// Behavioral contract for `ee impact <path> --json`: a memory anchored to a
/// repo path surfaces as an exact-anchor hit; the response carries the stable
/// `ee.response.v2` envelope and documented phase structure; the graph-neighbors
/// tier degrades honestly (deferred to bd-1n0np.3.4) instead of fabricating
/// neighbors; and a repeated identical query is deterministic.
#[test]
fn ee_impact_path_surface_returns_exact_anchor_hit_with_stable_json() -> TestResult {
    let (_tempdir, workspace) = initialized_workspace()?;

    // Remember a rule whose backtick code spans yield a precision Path anchor on
    // `src/db/mod.rs` (extraction runs at insert time via insert_memory).
    let remember = run_ee(&[
        "--workspace",
        &workspace,
        "remember",
        "Always run `cargo fmt --check` before editing `src/db/mod.rs`.",
        "--level",
        "procedural",
        "--kind",
        "rule",
        "--json",
    ])?;
    ensure_equal(&remember.status.code(), &Some(0), "impact remember exit")?;
    let remember_json = stdout_json(&remember)?;
    let memory_id = remember_json
        .pointer("/data/memory_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "remember response missing /data/memory_id".to_string())?
        .to_owned();

    // Query the path surface. `--limit 1` keeps the exact-anchor result filling
    // the budget so the fallback search arm is skipped (no index dependency).
    let impact_args = [
        "--workspace",
        workspace.as_str(),
        "impact",
        "src/db/mod.rs",
        "--limit",
        "1",
        "--json",
    ];
    let impact = run_ee(&impact_args)?;
    ensure_equal(&impact.status.code(), &Some(0), "impact exit")?;
    let impact_json = stdout_json(&impact)?;

    ensure_equal(
        &impact_json
            .pointer("/schema")
            .and_then(serde_json::Value::as_str),
        &Some("ee.response.v2"),
        "impact envelope schema",
    )?;
    ensure_equal(
        &impact_json
            .pointer("/success")
            .and_then(serde_json::Value::as_bool),
        &Some(true),
        "impact success flag",
    )?;
    ensure_equal(
        &impact_json
            .pointer("/data/command")
            .and_then(serde_json::Value::as_str),
        &Some("impact"),
        "impact data.command",
    )?;
    ensure_equal(
        &impact_json
            .pointer("/data/surface/kind")
            .and_then(serde_json::Value::as_str),
        &Some("path"),
        "impact surface kind",
    )?;
    ensure_equal(
        &impact_json
            .pointer("/data/phases/exactAnchor/status")
            .and_then(serde_json::Value::as_str),
        &Some("ok"),
        "impact exactAnchor phase status",
    )?;
    ensure(
        impact_json
            .pointer("/data/phases/exactAnchor/resultCount")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
            >= 1,
        "impact exactAnchor must find at least one anchor",
    )?;

    // The remembered memory must appear as an exact-anchor result.
    let results = impact_json
        .pointer("/data/results")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "impact response missing /data/results array".to_string())?;
    ensure(!results.is_empty(), "impact results must be non-empty")?;
    let hit = results
        .iter()
        .find(|result| {
            result
                .pointer("/memoryId")
                .and_then(serde_json::Value::as_str)
                == Some(memory_id.as_str())
        })
        .ok_or_else(|| format!("impact results must include remembered memory {memory_id}"))?;
    ensure_equal(
        &hit.pointer("/matchType")
            .and_then(serde_json::Value::as_str),
        &Some("exact_anchor"),
        "impact hit matchType",
    )?;

    // The graph-neighbors tier shipped with bd-1n0np.3.4. It gets
    // `limit - exact hits`, here 0, and reports that before its feature gate,
    // so the status is the same whether or not the graph feature is built.
    ensure_equal(
        &impact_json
            .pointer("/data/phases/graphNeighbors/status")
            .and_then(serde_json::Value::as_str),
        &Some("skipped_limit_filled"),
        "impact graphNeighbors status when exact anchors fill the limit",
    )?;

    // Determinism: a second identical query yields equal JSON once the
    // non-deterministic elapsedMs timing field is dropped.
    let impact_repeat = run_ee(&impact_args)?;
    ensure_equal(&impact_repeat.status.code(), &Some(0), "impact repeat exit")?;
    let mut first = impact_json;
    let mut second = stdout_json(&impact_repeat)?;
    for value in [&mut first, &mut second] {
        if let Some(object) = value
            .pointer_mut("/data")
            .and_then(serde_json::Value::as_object_mut)
        {
            object.remove("elapsedMs");
        }
    }
    ensure_equal(&first, &second, "impact JSON must be deterministic")?;

    Ok(())
}
