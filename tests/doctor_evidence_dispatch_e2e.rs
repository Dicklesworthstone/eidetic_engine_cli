//! Real CLI E2E tests for evidence-backed doctor repair dispatch (#107).
//!
//! Drives each of the four evidence-gated doctor findings (`beads_jsonl_drift`,
//! `workspace_config_atomic_rewrite_needed`, `agent_coordination_stale_lease`,
//! `snapshot_backup_owed`) through Cargo's `ee` binary on disposable
//! workspaces, plus authority/refusal controls and reversible interruption undo.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use ee::core::doctor_runtime::{Op, RunContext, default_blast_radius_roots, mutate};
use ee::db::DbConnection;
use serde_json::{Value, json};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, String>;

fn run_ee(workspace: &Path, home: &Path, args: &[&str]) -> Result<Output, String> {
    crate::isolated_ee::isolated_ee_command(home)?
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .env("EE_NO_COLOR", "1")
        .env_remove("EE_DOCTOR_BLAST_RADIUS")
        .output()
        .map_err(|error| format!("run ee {}: {error}", args.join(" ")))
}

fn parse_stdout_json(output: &Output, label: &str) -> Result<Value, String> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(&stdout).map_err(|error| {
        format!(
            "{label}: invalid JSON ({error})\nstatus={:?}\nstdout:\n{stdout}\nstderr:\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn init_disposable_workspace(name: &str) -> Result<(TempDir, PathBuf, PathBuf), String> {
    let temp = tempfile::tempdir().map_err(|error| format!("tempdir {name}: {error}"))?;
    let ws = temp.path().join(name);
    let home = temp.path().join("home");
    fs::create_dir_all(&ws).map_err(|error| format!("mkdir {}: {error}", ws.display()))?;
    fs::create_dir_all(&home).map_err(|error| format!("mkdir {}: {error}", home.display()))?;
    let init = run_ee(&ws, &home, &["init", "--json"])?;
    if !init.status.success() {
        return Err(format!(
            "ee init failed: status={:?} stdout={} stderr={}",
            init.status.code(),
            String::from_utf8_lossy(&init.stdout),
            String::from_utf8_lossy(&init.stderr)
        ));
    }
    let rebuild = run_ee(&ws, &home, &["index", "rebuild", "--json"])?;
    if !rebuild.status.success() {
        return Err(format!(
            "ee index rebuild failed: status={:?} stdout={} stderr={}",
            rebuild.status.code(),
            String::from_utf8_lossy(&rebuild.stdout),
            String::from_utf8_lossy(&rebuild.stderr)
        ));
    }
    let canonical_ws = ws.canonicalize().map_err(|error| error.to_string())?;
    Ok((temp, canonical_ws, home))
}

fn create_beads_db(
    path: &Path,
    issues: &[(&str, &str, &str)],
    needs_flush: bool,
    dirty_ids: &[&str],
    jsonl_unimported: bool,
) -> TestResult {
    let conn = DbConnection::open_file(path).map_err(|error| error.to_string())?;
    conn.execute_raw(
        "CREATE TABLE issues (id TEXT PRIMARY KEY, status TEXT NOT NULL, updated_at TEXT NOT NULL)",
    )
    .map_err(|error| error.to_string())?;
    conn.execute_raw("CREATE TABLE metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL)")
        .map_err(|error| error.to_string())?;
    conn.execute_raw("CREATE TABLE dirty_issues (issue_id TEXT PRIMARY KEY)")
        .map_err(|error| error.to_string())?;
    for (id, status, updated_at) in issues {
        let sql = format!(
            "INSERT INTO issues (id, status, updated_at) VALUES ('{id}', '{status}', '{updated_at}')"
        );
        conn.execute_raw(&sql).map_err(|error| error.to_string())?;
    }
    conn.execute_raw(&format!(
        "INSERT INTO metadata (key, value) VALUES ('needs_flush', '{}')",
        if needs_flush { "true" } else { "false" }
    ))
    .map_err(|error| error.to_string())?;
    conn.execute_raw(&format!(
        "INSERT INTO metadata (key, value) VALUES ('jsonl_unimported_source', '{}')",
        if jsonl_unimported { "true" } else { "false" }
    ))
    .map_err(|error| error.to_string())?;
    for dirty in dirty_ids {
        conn.execute_raw(&format!(
            "INSERT INTO dirty_issues (issue_id) VALUES ('{dirty}')"
        ))
        .map_err(|error| error.to_string())?;
    }
    conn.close().map_err(|error| error.to_string())
}

#[test]
fn doctor_cli_dispatches_db_authoritative_beads_drift_as_non_mutating_guidance() -> TestResult {
    let (_temp, ws, home) = init_disposable_workspace("beads-db-auth")?;
    let beads_dir = ws.join(".beads");
    fs::create_dir_all(&beads_dir).map_err(|error| error.to_string())?;
    let db_path = beads_dir.join("beads.db");
    let jsonl_path = beads_dir.join("issues.jsonl");

    create_beads_db(
        &db_path,
        &[
            // The export uses Z for this same instant. It must not count
            // as an edit opposing the newer tombstone in the database.
            ("task-1", "open", "2026-01-01T00:00:00+00:00"),
            ("task-2", "tombstone", "2026-01-02T00:00:00Z"),
            ("task-3", "open", "2026-01-03T00:00:00Z"),
        ],
        true,
        &["task-2", "task-3"],
        false,
    )?;
    let original_jsonl = concat!(
        "{\"id\":\"task-1\",\"status\":\"open\",\"updated_at\":\"2026-01-01T00:00:00Z\"}\n",
        "{\"id\":\"task-2\",\"status\":\"open\",\"updated_at\":\"2026-01-01T00:00:00Z\"}\n",
    );
    fs::write(&jsonl_path, original_jsonl).map_err(|error| error.to_string())?;

    let plan_out = run_ee(&ws, &home, &["doctor", "--fix-plan", "--json"])?;
    if !plan_out.status.success() {
        return Err(format!(
            "doctor --fix-plan failed: {}",
            String::from_utf8_lossy(&plan_out.stderr)
        ));
    }
    let plan = parse_stdout_json(&plan_out, "beads fix-plan")?;
    let step = plan["data"]["steps"]
        .as_array()
        .and_then(|steps| {
            steps
                .iter()
                .find(|s| s["subsystem"] == "beads_tracker")
                .cloned()
        })
        .ok_or_else(|| format!("missing beads_tracker step in fix-plan: {plan}"))?;
    assert_eq!(step["errorCode"], "EE-E210");
    assert_eq!(step["fixMode"], "auto_guidance");
    assert_eq!(step["fixFinding"], "beads_jsonl_drift");
    assert_eq!(step["plannedOperation"], "rewrite_jsonl");
    assert_eq!(step["targetPath"], jsonl_path.display().to_string());
    assert_eq!(step["evidence"]["kind"], "beads_jsonl_drift");
    assert_eq!(step["evidence"]["authority"], "database_authoritative");
    assert_eq!(step["evidence"]["expectedRowCount"], 3);
    assert_eq!(step["evidence"]["jsonlRowCount"], 2);

    let fix_out = run_ee(&ws, &home, &["doctor", "--fix", "--json"])?;
    assert_eq!(fix_out.status.code(), Some(0));
    let fix = parse_stdout_json(&fix_out, "beads fix")?;
    let entry = fix["data"]["fixerResults"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["findingCode"] == "beads_jsonl_drift")
                .cloned()
        })
        .ok_or_else(|| format!("missing beads_jsonl_drift fixer result: {fix}"))?;
    assert_eq!(entry["operation"], "rewrite_jsonl");
    assert_eq!(entry["outcome"], "guidance_recorded");
    assert_eq!(entry["path"], jsonl_path.display().to_string());
    assert_eq!(entry["evidence"]["expectedRowCount"], 3);
    assert!(
        fix["data"]["guidanceOnlyFixerCount"].as_u64().unwrap_or(0) >= 1,
        "guidanceOnlyFixerCount must record deferred guidance"
    );
    let applied_count = fix["data"]["fixerResults"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter(|item| item["outcome"] == "applied")
                .count()
        })
        .unwrap_or(0);
    assert_eq!(
        applied_count, 0,
        "deferred guidance earns zero applied credit"
    );
    assert_eq!(
        fs::read_to_string(&jsonl_path).map_err(|error| error.to_string())?,
        original_jsonl,
        "deferred beads guidance must not mutate issues.jsonl"
    );
    let run_dir = PathBuf::from(
        fix["data"]["runDir"]
            .as_str()
            .ok_or_else(|| "missing runDir".to_owned())?,
    );
    let actions =
        fs::read_to_string(run_dir.join("actions.jsonl")).map_err(|error| error.to_string())?;
    assert!(
        actions.contains("rewrite_jsonl rows=3") && actions.contains("br sync --flush-only"),
        "actions.jsonl must record actual row count and concrete next step: {actions}"
    );
    Ok(())
}

#[test]
fn doctor_cli_withholds_beads_export_for_conflicting_or_invalid_rows() -> TestResult {
    let (_temp, ws, home) = init_disposable_workspace("beads-divergence")?;
    let beads = ws.join(".beads");
    fs::create_dir_all(&beads).map_err(|error| error.to_string())?;
    create_beads_db(
        &beads.join("beads.db"),
        &[
            ("a", "open", "2026-01-01T00:00:00+00:00"),
            ("b", "tombstone", "2026-01-02T00:00:00+00:00"),
        ],
        false,
        &[],
        false,
    )?;
    let path = beads.join("issues.jsonl");
    let deleted = r#"{"id":"b","status":"open","updated_at":"2026-01-01T00:00:00Z"}"#;
    for row in [
        // Earlier calendar date, but a later instant than the DB row.
        r#"{"id":"a","status":"open","updated_at":"2025-12-31T20:00:00-05:00"}"#,
        r#"{"id":"a","status":"open","updated_at":"!"}"#,
        r#"{"id":"a","status":"closed","updated_at":"2026-01-01T00:00:00Z"}"#,
        deleted,
    ] {
        let export = format!("{row}\n{deleted}\n");
        fs::write(&path, &export).map_err(|error| error.to_string())?;
        let out = run_ee(&ws, &home, &["doctor", "--fix-plan", "--json"])?;
        assert!(out.status.success());
        let plan = parse_stdout_json(&out, "ambiguous Beads update")?;
        let step = plan["data"]["steps"]
            .as_array()
            .and_then(|steps| {
                steps
                    .iter()
                    .find(|step| step["subsystem"] == "beads_tracker")
            })
            .ok_or_else(|| format!("missing Beads warning for {row}: {plan}"))?;
        assert_eq!(step["fixMode"], "manual", "{plan}");
        assert!(step["fixFinding"].is_null(), "{plan}");
        assert_eq!(
            fs::read_to_string(&path).map_err(|e| e.to_string())?,
            export
        );
    }
    Ok(())
}

#[test]
fn doctor_cli_refuses_beads_export_in_jsonl_authoritative_and_row_count_only_workspaces()
-> TestResult {
    // Subcase A: JSONL-authoritative config (no-db: true).
    let (_temp_a, ws_a, home_a) = init_disposable_workspace("beads-jsonl-auth")?;
    let beads_a = ws_a.join(".beads");
    fs::create_dir_all(&beads_a).map_err(|error| error.to_string())?;
    fs::write(
        beads_a.join("config.yaml"),
        "authority: jsonl\nno-db: true\n",
    )
    .map_err(|error| error.to_string())?;
    create_beads_db(
        &beads_a.join("beads.db"),
        &[
            ("task-1", "open", "2026-01-01T00:00:00Z"),
            ("task-2", "open", "2026-01-02T00:00:00Z"),
        ],
        true,
        &["task-2"],
        false,
    )?;
    let jsonl_a =
        "{\"id\":\"task-1\",\"status\":\"open\",\"updated_at\":\"2026-01-01T00:00:00Z\"}\n";
    fs::write(beads_a.join("issues.jsonl"), jsonl_a).map_err(|error| error.to_string())?;

    let plan_a = parse_stdout_json(
        &run_ee(&ws_a, &home_a, &["doctor", "--fix-plan", "--json"])?,
        "jsonl-auth fix-plan",
    )?;
    let step_a = plan_a["data"]["steps"]
        .as_array()
        .and_then(|steps| steps.iter().find(|s| s["subsystem"] == "beads_tracker"))
        .ok_or_else(|| format!("expected manual beads_tracker step in {plan_a}"))?;
    assert_eq!(step_a["fixMode"], "manual");
    assert!(step_a.get("fixFinding").is_none());
    assert_eq!(step_a["command"], "br sync --import-only");

    let fix_a = parse_stdout_json(
        &run_ee(&ws_a, &home_a, &["doctor", "--fix", "--json"])?,
        "jsonl-auth fix",
    )?;
    assert!(
        fix_a["data"]["fixerResults"]
            .as_array()
            .is_some_and(|items| items
                .iter()
                .all(|i| i["findingCode"] != "beads_jsonl_drift")),
        "JSONL-authoritative workspace must never dispatch beads_jsonl_drift: {fix_a}"
    );
    assert_eq!(
        fs::read_to_string(beads_a.join("issues.jsonl")).map_err(|error| error.to_string())?,
        jsonl_a
    );

    // Subcase B: Bare row-count difference with needs_flush=false and zero dirty_issues.
    let (_temp_b, ws_b, home_b) = init_disposable_workspace("beads-count-only")?;
    let beads_b = ws_b.join(".beads");
    fs::create_dir_all(&beads_b).map_err(|error| error.to_string())?;
    create_beads_db(
        &beads_b.join("beads.db"),
        &[
            ("task-1", "open", "2026-01-01T00:00:00Z"),
            ("task-2", "open", "2026-01-01T00:00:00Z"),
        ],
        false,
        &[],
        false,
    )?;
    fs::write(
        beads_b.join("issues.jsonl"),
        "{\"id\":\"task-1\",\"status\":\"open\",\"updated_at\":\"2026-01-01T00:00:00Z\"}\n",
    )
    .map_err(|error| error.to_string())?;

    let fix_b = parse_stdout_json(
        &run_ee(&ws_b, &home_b, &["doctor", "--fix", "--json"])?,
        "count-only fix",
    )?;
    assert!(
        fix_b["data"]["fixerResults"]
            .as_array()
            .is_some_and(|items| items
                .iter()
                .all(|i| i["findingCode"] != "beads_jsonl_drift")),
        "row-count difference alone must never infer DB export is safe: {fix_b}"
    );
    Ok(())
}

#[test]
fn doctor_cli_dispatches_config_atomic_rewrite_as_non_mutating_guidance() -> TestResult {
    let (_temp, ws, home) = init_disposable_workspace("config-rewrite")?;
    let config_path = ws.join(".ee/config.toml");
    let original_toml = "# keep my comment\n[storage]\njsonl_export = true\n";
    fs::write(&config_path, original_toml).map_err(|error| error.to_string())?;

    let plan = parse_stdout_json(
        &run_ee(&ws, &home, &["doctor", "--fix-plan", "--json"])?,
        "config fix-plan",
    )?;
    let step = plan["data"]["steps"]
        .as_array()
        .and_then(|steps| steps.iter().find(|s| s["subsystem"] == "workspace"))
        .ok_or_else(|| format!("missing workspace step in fix-plan: {plan}"))?;
    assert_eq!(step["errorCode"], "EE-E105");
    assert_eq!(step["fixMode"], "auto_guidance");
    assert_eq!(step["fixFinding"], "workspace_config_atomic_rewrite_needed");
    assert_eq!(step["plannedOperation"], "atomic_rewrite_toml");
    assert_eq!(step["targetPath"], config_path.display().to_string());
    assert_eq!(step["evidence"]["retiredKey"], "storage.jsonl_export");

    let fix_out = run_ee(&ws, &home, &["doctor", "--fix", "--json"])?;
    // Workspace is a core check and atomic_rewrite_toml is guidance-only, so exit 6 / completed_partial.
    assert_eq!(fix_out.status.code(), Some(6));
    let fix = parse_stdout_json(&fix_out, "config fix")?;
    assert_eq!(fix["data"]["status"], "completed_partial");
    assert_eq!(fix["data"]["fixerDispatchPending"], true);
    let entry = fix["data"]["fixerResults"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["findingCode"] == "workspace_config_atomic_rewrite_needed")
        })
        .ok_or_else(|| format!("missing workspace_config_atomic_rewrite_needed result: {fix}"))?;
    assert_eq!(entry["operation"], "atomic_rewrite_toml");
    assert_eq!(entry["outcome"], "guidance_recorded");
    assert_eq!(entry["path"], config_path.display().to_string());
    assert_eq!(
        fs::read_to_string(&config_path).map_err(|error| error.to_string())?,
        original_toml,
        "guidance-only config rewrite must leave config.toml untouched"
    );
    Ok(())
}

#[test]
fn doctor_cli_dispatches_snapshot_backup_owed_with_actual_label_and_zero_writes() -> TestResult {
    let (_temp, ws, home) = init_disposable_workspace("backup-owed")?;
    let marker_path = ws.join(".ee/backup-owed.json");
    let marker_body = json!({
        "schema": "ee.doctor.backup_owed.v1",
        "workspace": ws.display().to_string(),
        "label": "pre-schema-cutover-2026",
        "reason": "scheduled schema cutover"
    })
    .to_string();
    fs::write(&marker_path, &marker_body).map_err(|error| error.to_string())?;
    let db_before = fs::read(ws.join(".ee/ee.db")).map_err(|error| error.to_string())?;

    let plan = parse_stdout_json(
        &run_ee(&ws, &home, &["doctor", "--fix-plan", "--json"])?,
        "backup-owed fix-plan",
    )?;
    let step = plan["data"]["steps"]
        .as_array()
        .and_then(|steps| steps.iter().find(|s| s["subsystem"] == "snapshot_backup"))
        .ok_or_else(|| format!("missing snapshot_backup step: {plan}"))?;
    assert_eq!(step["errorCode"], "EE-E211");
    assert_eq!(step["fixMode"], "auto_guidance");
    assert_eq!(step["fixFinding"], "snapshot_backup_owed");
    assert_eq!(step["plannedOperation"], "snapshot_backup");
    assert_eq!(step["evidence"]["label"], "pre-schema-cutover-2026");

    let fix_out = run_ee(&ws, &home, &["doctor", "--fix", "--json"])?;
    assert_eq!(fix_out.status.code(), Some(0));
    let fix = parse_stdout_json(&fix_out, "backup-owed fix")?;
    let entry = fix["data"]["fixerResults"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["findingCode"] == "snapshot_backup_owed")
        })
        .ok_or_else(|| format!("missing snapshot_backup_owed result: {fix}"))?;
    assert_eq!(entry["operation"], "snapshot_backup");
    assert_eq!(entry["outcome"], "guidance_recorded");
    assert_eq!(entry["evidence"]["label"], "pre-schema-cutover-2026");
    let run_dir = PathBuf::from(
        fix["data"]["runDir"]
            .as_str()
            .ok_or_else(|| "missing runDir".to_owned())?,
    );
    let actions =
        fs::read_to_string(run_dir.join("actions.jsonl")).map_err(|error| error.to_string())?;
    assert!(
        actions.contains("pre-schema-cutover-2026")
            && actions.contains(
                "ee backup create --workspace . --label 'pre-schema-cutover-2026' --json"
            ),
        "actions.jsonl must preserve observed label and concrete command: {actions}"
    );
    assert_eq!(
        fs::read_to_string(&marker_path).map_err(|error| error.to_string())?,
        marker_body
    );
    assert_eq!(
        fs::read(ws.join(".ee/ee.db")).map_err(|error| error.to_string())?,
        db_before
    );
    Ok(())
}

#[test]
fn doctor_cli_quarantines_stale_lease_reversibly_and_preserves_live_external_and_foreign_markers()
-> TestResult {
    let (_temp, ws, home) = init_disposable_workspace("lease-main")?;
    let (_temp_other, other_ws, _other_home) = init_disposable_workspace("lease-other")?;
    let res_dir = ws.join(".ee/file_reservations");
    let other_res_dir = other_ws.join(".ee/file_reservations");
    fs::create_dir_all(&res_dir).map_err(|error| error.to_string())?;
    fs::create_dir_all(&other_res_dir).map_err(|error| error.to_string())?;

    // 1. Live lease & externally owned lease: must NEVER be quarantined.
    let live_path = res_dir.join("01-live.json");
    let live_body = json!({
        "project_key": ws.display().to_string(),
        "holder_agent": "LiveAgent",
        "path_pattern": "src/live.rs",
        "exclusive": true,
        "expires_at": "2099-01-01T00:00:00Z"
    })
    .to_string();
    fs::write(&live_path, &live_body).map_err(|error| error.to_string())?;

    let external_path = res_dir.join("02-external.json");
    let external_body = json!({
        "project_key": ws.display().to_string(),
        "holder_agent": "ExternalOwner",
        "path_pattern": "src/external.rs",
        "exclusive": true,
        "externally_owned": true,
        "expires_at": "2020-01-01T00:00:00Z"
    })
    .to_string();
    fs::write(&external_path, &external_body).map_err(|error| error.to_string())?;

    // 2. Out-of-scope foreign marker (bound to other workspace) and symlink to other workspace.
    let other_victim = other_res_dir.join("victim.json");
    let victim_body = json!({
        "project_key": other_ws.display().to_string(),
        "holder_agent": "VictimAgent",
        "path_pattern": "src/victim.rs",
        "exclusive": true,
        "expires_at": "2020-01-01T00:00:00Z"
    })
    .to_string();
    fs::write(&other_victim, &victim_body).map_err(|error| error.to_string())?;

    let foreign_bound = res_dir.join("03-foreign.json");
    fs::write(&foreign_bound, &victim_body).map_err(|error| error.to_string())?;

    #[cfg(unix)]
    {
        let symlink_marker = res_dir.join("04-symlink.json");
        std::os::unix::fs::symlink(&other_victim, &symlink_marker)
            .map_err(|error| error.to_string())?;
    }

    // With no eligible local stale marker yet, doctor --fix must touch NOTHING.
    let safe_fix = parse_stdout_json(
        &run_ee(&ws, &home, &["doctor", "--fix", "--json"])?,
        "safe non-stale fix",
    )?;
    assert!(
        safe_fix["data"]["fixerResults"]
            .as_array()
            .is_some_and(|items| items
                .iter()
                .all(|i| i["findingCode"] != "agent_coordination_stale_lease")),
        "live/external/foreign/symlink markers must never dispatch quarantine: {safe_fix}"
    );
    assert_eq!(
        fs::read_to_string(&live_path).map_err(|error| error.to_string())?,
        live_body
    );
    assert_eq!(
        fs::read_to_string(&external_path).map_err(|error| error.to_string())?,
        external_body
    );
    assert_eq!(
        fs::read_to_string(&other_victim).map_err(|error| error.to_string())?,
        victim_body
    );

    // 3. Now add a genuinely stale, workspace-bound local reservation marker.
    let stale_path = res_dir.join("05-stale.json");
    let stale_body = json!({
        "project_key": ws.display().to_string(),
        "holder_agent": "ExpiredAgent",
        "path_pattern": "src/stale.rs",
        "exclusive": true,
        "expires_at": "2020-01-01T00:00:00Z"
    })
    .to_string();
    fs::write(&stale_path, &stale_body).map_err(|error| error.to_string())?;

    let plan = parse_stdout_json(
        &run_ee(&ws, &home, &["doctor", "--fix-plan", "--json"])?,
        "stale lease fix-plan",
    )?;
    let step = plan["data"]["steps"]
        .as_array()
        .and_then(|steps| {
            steps
                .iter()
                .find(|s| s["subsystem"] == "agent_coordination")
        })
        .ok_or_else(|| format!("missing agent_coordination step: {plan}"))?;
    assert_eq!(step["errorCode"], "EE-E509");
    assert_eq!(step["fixMode"], "auto_repair");
    assert_eq!(step["fixFinding"], "agent_coordination_stale_lease");
    assert_eq!(step["plannedOperation"], "quarantine_by_rename");
    assert_eq!(step["targetPath"], stale_path.display().to_string());
    assert_eq!(step["evidence"]["holderAgent"], "ExpiredAgent");

    let fix_out = run_ee(&ws, &home, &["doctor", "--fix", "--json"])?;
    assert_eq!(fix_out.status.code(), Some(0));
    let fix = parse_stdout_json(&fix_out, "stale lease fix")?;
    let entry = fix["data"]["fixerResults"]
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .find(|item| item["findingCode"] == "agent_coordination_stale_lease")
        })
        .ok_or_else(|| format!("missing stale lease fixer result: {fix}"))?;
    assert_eq!(entry["operation"], "quarantine_by_rename");
    assert_eq!(entry["outcome"], "applied");
    assert_eq!(entry["path"], stale_path.display().to_string());
    assert!(!stale_path.exists(), "stale marker must be quarantined");
    assert!(live_path.is_file(), "live lease must remain intact");
    assert!(external_path.is_file(), "external lease must remain intact");
    assert_eq!(
        fs::read_to_string(&other_victim).map_err(|error| error.to_string())?,
        victim_body,
        "other workspace marker must remain untouched"
    );

    // Undo restores exact stale marker bytes.
    let run_id = fix["data"]["runId"]
        .as_str()
        .ok_or_else(|| "missing runId".to_owned())?;
    let undo_out = run_ee(&ws, &home, &["doctor", "--undo", run_id, "--json"])?;
    assert_eq!(undo_out.status.code(), Some(0));
    assert_eq!(
        fs::read_to_string(&stale_path).map_err(|error| error.to_string())?,
        stale_body,
        "undo must restore quarantined marker byte-for-byte"
    );

    // 4. Verify crash/interruption durability: drop RunContext BEFORE finish()
    // and prove CLI `ee doctor --undo <run-id>` still recovers from the flushed prior-state receipt.
    let interrupted_run_id = {
        let roots = default_blast_radius_roots(&ws);
        let mut ctx = RunContext::start(&ws, "interrupted-test", roots, false)
            .map_err(|error| error.to_string())?;
        let rid = ctx.run_id().to_owned();
        mutate(
            &mut ctx,
            &stale_path,
            Op::QuarantineByRename {
                dest_under_quarantine: PathBuf::from(".ee/file_reservations/05-stale.json"),
            },
        )
        .map_err(|error| error.to_string())?;
        // Deliberately drop `ctx` without calling `finish()` to simulate interruption.
        rid
    };
    assert!(!stale_path.exists(), "quarantine took effect before crash");
    let recover_out = run_ee(
        &ws,
        &home,
        &["doctor", "--undo", &interrupted_run_id, "--json"],
    )?;
    assert_eq!(
        recover_out.status.code(),
        Some(0),
        "undo must recover interrupted run: stdout={} stderr={}",
        String::from_utf8_lossy(&recover_out.stdout),
        String::from_utf8_lossy(&recover_out.stderr)
    );
    assert_eq!(
        fs::read_to_string(&stale_path).map_err(|error| error.to_string())?,
        stale_body,
        "interrupted reversible quarantine must restore byte-for-byte via undo receipt"
    );
    Ok(())
}
