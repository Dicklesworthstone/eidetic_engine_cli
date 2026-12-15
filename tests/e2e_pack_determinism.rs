//! EE-u7vb: Pack determinism end-to-end test
//!
//! Validates that context packs are deterministic:
//! same DB + indexes + config + query → identical pack hash and JSON output.
//!
//! NO MOCKS. Real ee binary, real FrankenSQLite, real Frankensearch indexes.

use ee::db::{DbConnection, PACK_REPLAY_LEDGER_SCHEMA_V1, parse_stored_pack_ledger};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

type TestResult = Result<(), String>;

fn isolated_root_for_args(args: &[&str]) -> Result<PathBuf, String> {
    for window in args.windows(2) {
        if window[0] == "--workspace" {
            return Ok(Path::new(window[1]).join(".ee-isolated-env"));
        }
    }
    Err(format!("run_ee requires --workspace in args: {args:?}"))
}

fn run_ee(args: &[&str]) -> Result<Output, String> {
    let isolated_root = isolated_root_for_args(args)?;
    crate::isolated_ee::isolated_ee_command(&isolated_root)?
        .args(args)
        .output()
        .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
}

fn run_ee_pack_query_file(workspace: &str, query_file: &Path) -> Result<Output, String> {
    let query_file_arg = query_file.to_string_lossy().into_owned();
    run_ee(&[
        "--workspace",
        workspace,
        "pack",
        "build",
        "--query-file",
        &query_file_arg,
        "--json",
    ])
}

fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

/// Assert a command succeeded, and on failure say why: the exit code and both
/// streams (under `--json` the error envelope is on stdout). bd-z8mst.
fn ensure_command_success(output: &Output, context: &str) -> TestResult {
    ensure(
        output.status.success(),
        format!(
            "{context}: got exit {:?}; stdout: {}; stderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
    )
}

fn stdout_string(output: &Output) -> Result<String, String> {
    String::from_utf8(output.stdout.clone())
        .map_err(|error| format!("stdout was not UTF-8: {error}"))
}

fn stdout_json(output: &Output) -> Result<serde_json::Value, String> {
    let stdout = stdout_string(output)?;
    serde_json::from_str(&stdout)
        .map_err(|error| format!("stdout was not JSON: {error}\nstdout: {stdout}"))
}

fn ensure_stderr_empty(output: &Output, context: &str) -> TestResult {
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        stderr.trim().is_empty(),
        format!("{context}: stderr should be empty in JSON mode, got: {stderr}"),
    )
}

fn extract_pack_hash(json: &serde_json::Value) -> Option<String> {
    json.pointer("/data/pack/hash")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

fn extract_item_ids(json: &serde_json::Value) -> Vec<String> {
    json.pointer("/data/pack/items")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("memoryId").and_then(|v| v.as_str()))
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn pack_record_ids_for_selection(
    workspace: &Path,
    query: &str,
    pack_hash: &str,
    selected_item_ids: &[String],
) -> Result<Vec<String>, String> {
    let anchor_memory_id = selected_item_ids
        .first()
        .ok_or_else(|| "pack selected no anchor memory".to_owned())?;
    let database_path = workspace.join(".ee").join("ee.db");
    let connection = DbConnection::open_file(&database_path)
        .map_err(|error| format!("open pack ledger database: {error}"))?;
    let history = connection
        .list_pack_records_for_memory(anchor_memory_id, 20)
        .map_err(|error| format!("list persisted pack records: {error}"))?;

    let ids = history
        .iter()
        .filter(|(record, _item)| record.query == query && record.pack_hash == pack_hash)
        .map(|(record, _item)| record.id.clone())
        .collect();

    connection.close().map_err(|error| error.to_string())?;
    Ok(ids)
}

fn assert_pack_ledger_persisted(
    workspace: &Path,
    query: &str,
    pack_hash: &str,
    selected_item_ids: &[String],
) -> TestResult {
    let anchor_memory_id = selected_item_ids
        .first()
        .ok_or_else(|| "pack selected no anchor memory".to_owned())?;
    let database_path = workspace.join(".ee").join("ee.db");
    let connection = DbConnection::open_file(&database_path)
        .map_err(|error| format!("open pack ledger database: {error}"))?;
    let history = connection
        .list_pack_records_for_memory(anchor_memory_id, 10)
        .map_err(|error| format!("list persisted pack records: {error}"))?;

    let (record_metadata, _item) = history
        .iter()
        .find(|(record, _item)| record.query == query && record.pack_hash == pack_hash)
        .ok_or_else(|| {
            format!(
                "no persisted pack record for query {query:?}, hash {pack_hash:?}, anchor {anchor_memory_id}"
            )
        })?;
    let record = connection
        .get_pack_record(&record_metadata.id)
        .map_err(|error| format!("load pack record {}: {error}", record_metadata.id))?
        .ok_or_else(|| format!("pack record {} disappeared", record_metadata.id))?;
    let ledger_hash = record
        .ledger_hash
        .as_ref()
        .ok_or_else(|| format!("pack record {} missing ledger_hash", record.id))?;
    let _ledger_json = record
        .ledger_json
        .as_ref()
        .ok_or_else(|| format!("pack record {} missing ledger_json", record.id))?;
    let parsed_ledger = parse_stored_pack_ledger(&record);
    ensure(
        parsed_ledger.status == ee::db::PackLedgerStatus::Available,
        format!(
            "pack ledger authority status was {:?}",
            parsed_ledger.status
        ),
    )?;
    ensure(
        parsed_ledger.degraded.is_empty(),
        "available pack ledger must not be degraded",
    )?;
    let ledger = parsed_ledger.available_ledger().ok_or_else(|| {
        format!(
            "pack ledger could not be replayed: {:?}",
            parsed_ledger.degraded
        )
    })?;

    ensure(
        ledger_hash.starts_with("blake3:"),
        format!("ledger hash must be blake3-prefixed, got {ledger_hash}"),
    )?;
    ensure(
        ledger.pointer("/schema") == Some(&serde_json::json!(PACK_REPLAY_LEDGER_SCHEMA_V1)),
        "ledger schema must be pinned",
    )?;
    ensure(
        ledger.pointer("/ledgerHash") == Some(&serde_json::json!(ledger_hash.as_str())),
        "ledger hash field must match pack_records.ledger_hash",
    )?;
    ensure(
        ledger.pointer("/request/query/text") == Some(&serde_json::json!(query)),
        "ledger must record safe query text",
    )?;
    let ledger_item_ids = ledger
        .pointer("/selectedItems")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "ledger selectedItems missing".to_owned())?
        .iter()
        .map(|item| {
            item.get("memoryId")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| "ledger selected item missing memoryId".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    ensure(
        ledger_item_ids == selected_item_ids,
        format!(
            "ledger selected item order mismatch: expected {selected_item_ids:?}, got {ledger_item_ids:?}"
        ),
    )?;

    connection.close().map_err(|error| error.to_string())
}

/// Describe where two outputs first diverge, for a non-determinism failure.
///
/// The message this replaces printed the first 200 characters of each run.
/// When two outputs differ, their leading bytes are by definition the
/// IDENTICAL prefix -- otherwise the divergence would already be visible -- so
/// that message reliably spent its space on the one window guaranteed not to
/// contain the defect, and the row could not be diagnosed by anyone reading
/// the log. This prints the first differing byte offset, both lengths, and a
/// window centred on the divergence.
fn describe_first_divergence(left: &str, right: &str) -> String {
    const WINDOW: usize = 160;

    let offset = left
        .as_bytes()
        .iter()
        .zip(right.as_bytes())
        .position(|(a, b)| a != b)
        .unwrap_or_else(|| left.len().min(right.len()));

    // Widen to char boundaries so slicing multi-byte content cannot panic.
    let clip = |text: &str| -> String {
        let mut start = offset.saturating_sub(WINDOW / 2).min(text.len());
        while start > 0 && !text.is_char_boundary(start) {
            start -= 1;
        }
        let mut end = (start + WINDOW).min(text.len());
        while end < text.len() && !text.is_char_boundary(end) {
            end += 1;
        }
        text[start..end].to_owned()
    };

    let note = if offset == left.len().min(right.len()) {
        " (one output is a prefix of the other; they differ in length)"
    } else {
        ""
    };

    format!(
        "first differing byte offset: {offset}{note}\n\
         lengths: run 0 = {} bytes, other run = {} bytes\n\
         run 0    window: {}\n\
         other    window: {}",
        left.len(),
        right.len(),
        clip(left),
        clip(right)
    )
}

fn quantize_pack_score_field(object: &mut serde_json::Map<String, serde_json::Value>, key: &str) {
    if let Some(value) = object.get(key).and_then(serde_json::Value::as_f64) {
        let scaled = (value * 4096.0).round();
        let q = if scaled.is_finite() {
            scaled.clamp(0.0, f64::from(u32::MAX)) / 4096.0
        } else {
            0.0
        };
        if let Some(num) = serde_json::Number::from_f64(q) {
            object.insert(key.to_owned(), serde_json::Value::Number(num));
        }
    }
}

fn normalize_pack_envelope(stdout: &str) -> Result<String, String> {
    let mut envelope: serde_json::Value =
        serde_json::from_str(stdout).map_err(|error| format!("pack envelope not JSON: {error}"))?;
    // Each write is checked against its own row before comparing canonical fields.
    envelope["data"]["ledgerPackId"] = serde_json::json!("[PACK_ID]");
    if !ee::obs::normalize_pack_slo_measurements(&mut envelope)? {
        return Err("pack envelope missing SLO measurements".to_owned());
    }
    let timing = ee::obs::normalize_pack_envelope_timing(&mut envelope)?;
    if timing.timing_entries_dropped != usize::from(timing.timing_entries_present) {
        return Err(format!(
            "pack envelope must carry at most one timing entry and drop exactly it: {timing:?}"
        ));
    }
    if let Some(items) = envelope
        .pointer_mut("/data/pack/items")
        .and_then(serde_json::Value::as_array_mut)
    {
        for item in items {
            if let Some(scores) = item
                .get_mut("scores")
                .and_then(serde_json::Value::as_object_mut)
            {
                for key in ["relevance", "utility", "marginalGain", "objectiveValue"] {
                    quantize_pack_score_field(scores, key);
                }
            }
        }
    }
    if let Some(audit) = envelope
        .pointer_mut("/data/pack/selectionAudit")
        .and_then(serde_json::Value::as_object_mut)
    {
        quantize_pack_score_field(audit, "totalObjectiveValue");
    }
    for pointer in [
        "/data/pack/quality",
        "/data/pack/metrics",
        "/data/pack/qualityMetrics",
    ] {
        if let Some(metrics) = envelope
            .pointer_mut(pointer)
            .and_then(serde_json::Value::as_object_mut)
        {
            quantize_pack_score_field(metrics, "averageRelevance");
            quantize_pack_score_field(metrics, "averageUtility");
        }
    }
    serde_json::to_string(&envelope)
        .map_err(|error| format!("serialize normalized pack envelope: {error}"))
}

#[test]
fn pack_hash_is_deterministic_across_runs() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    // Step 1: Initialize workspace
    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    ensure_command_success(&init, "init")?;

    // Step 2: Add deterministic seed memories
    let memories = [
        "Always run cargo fmt before committing code changes",
        "Unit tests must pass before merging pull requests",
        "The CI pipeline uses GitHub Actions for automation",
        "Database migrations live in the migrations/ directory",
        "Use structured logging with tracing crate",
        "Error handling should use Result types not panics",
        "Configuration is loaded from config.toml",
        "The API follows RESTful conventions",
        "Authentication follows industry best practices",
        "Rate limiting is enforced for API stability",
    ];

    for content in &memories {
        let remember = run_ee(&[
            "--workspace",
            &workspace,
            "remember",
            content,
            "--kind",
            "rule",
            "--json",
        ])?;
        ensure_command_success(&remember, &format!("remember '{content}'"))?;
    }

    // These are repeated decisions over the same inputs. Keep the clock
    // fixed even if the five processes straddle a UTC minute boundary.
    let decision = chrono::Utc::now();
    let as_of = decision.to_rfc3339();
    let query_args = [
        "--workspace",
        &workspace,
        "pack",
        "code review and testing",
        "--as-of",
        &as_of,
        "--max-tokens",
        "2000",
        "--json",
    ];

    let mut hashes = Vec::new();
    let mut outputs = Vec::new();
    let mut ledger_ids = std::collections::BTreeSet::new();

    for i in 0..5 {
        let output = run_ee(&query_args)?;
        ensure_command_success(&output, &format!("context run {i}"))?;

        let stdout = stdout_string(&output)?;
        let json = stdout_json(&output)?;
        ensure(
            json["data"]["request"]["recencyReferenceUnixMinute"]
                == decision.timestamp().div_euclid(60),
            format!("run {i}: pack did not honor the fixed decision minute"),
        )?;
        let hash =
            extract_pack_hash(&json).ok_or_else(|| format!("run {i}: missing pack.hash field"))?;
        let id = json
            .pointer("/data/ledgerPackId")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("run {i}: missing committed ledger ID"))?;
        ensure(
            ledger_ids.insert(id.to_owned()),
            format!("run {i}: repeated a prior call's ledger ID"),
        )?;
        let committed = pack_record_ids_for_selection(
            tempdir.path(),
            "code review and testing",
            &hash,
            &extract_item_ids(&json),
        )?;
        ensure(
            committed.iter().any(|record| record == id),
            format!("run {i}: response ID does not identify the selected items"),
        )?;
        let normalized = normalize_pack_envelope(&stdout)?;

        hashes.push(hash);
        outputs.push(normalized);
    }

    // Step 4: Assert all hashes are identical
    let first_hash = &hashes[0];
    for (i, hash) in hashes.iter().enumerate().skip(1) {
        ensure(
            hash == first_hash,
            format!("pack hash mismatch: run 0 = {first_hash}, run {i} = {hash}"),
        )?;
    }

    // Step 5: Assert all JSON outputs are byte-identical
    let first_output = &outputs[0];
    for (i, output) in outputs.iter().enumerate().skip(1) {
        ensure(
            output == first_output,
            format!(
                "JSON output mismatch between run 0 and run {i}\n{}",
                describe_first_divergence(first_output, output)
            ),
        )?;
    }

    Ok(())
}

#[test]
fn pack_card_profiles_explain_the_same_pack_budget() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().to_string_lossy();
    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    ensure_command_success(&init, "init")?;
    let memory = run_ee(&[
        "--workspace",
        &workspace,
        "remember",
        "Cobalt deployments require rollback notes.",
        "--json",
    ])?;
    ensure_command_success(&memory, "remember")?;

    let as_of = chrono::Utc::now().to_rfc3339();
    let mut hashes = Vec::new();
    for level in ["none", "summary", "math", "full"] {
        let output = run_ee(&[
            "--workspace",
            &workspace,
            "pack",
            "Cobalt deployments",
            "--source-mode",
            "lexical_only",
            "--as-of",
            &as_of,
            "--json",
            "--cards",
            level,
        ])?;
        ensure_command_success(&output, level)?;
        let json = stdout_json(&output)?;
        hashes.push(extract_pack_hash(&json).ok_or("missing pack hash")?);
        let data = &json["data"];
        if level == "none" {
            ensure(data.get("cards").is_none(), "none must omit cards")?;
            continue;
        }
        let card = &data["cards"][0];
        ensure(card["id"] == "card_pack_budget", "missing pack budget card")?;
        let budget = &data["pack"]["budget"];
        let used = budget["usedTokens"].as_u64().ok_or("missing usedTokens")?;
        let max = budget["maxTokens"].as_u64().ok_or("missing maxTokens")?;
        ensure(used > 0 && max > 0, "expected a non-empty pack")?;
        ensure(
            card["summary"]
                .as_str()
                .is_some_and(|summary| summary.contains(&format!("{used}/{max}"))),
            "summary must report the delivered budget",
        )?;
        if level == "summary" {
            ensure(card.get("math").is_none(), "summary must omit math")?;
        } else {
            let percent = card["math"]["value"].as_f64().ok_or("missing percentage")?;
            ensure(
                (percent - 100.0 * used as f64 / max as f64).abs() < 1e-6,
                "budget percentage must agree with the delivered pack",
            )?;
        }
        ensure(
            card.get("provenance").is_some() == (level == "full"),
            "only full cards include provenance",
        )?;
    }
    ensure(
        hashes.windows(2).all(|pair| pair[0] == pair[1]),
        "card detail changed pack hash",
    )
}

#[test]
fn pack_item_ordering_is_deterministic() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    // Initialize
    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    ensure_command_success(&init, "init")?;

    // Add memories with similar relevance to stress tie-breaking
    let memories = [
        "Testing rule alpha: verify inputs",
        "Testing rule beta: validate outputs",
        "Testing rule gamma: check boundaries",
        "Testing rule delta: assert invariants",
        "Testing rule epsilon: confirm idempotency",
    ];

    for content in &memories {
        let remember = run_ee(&[
            "--workspace",
            &workspace,
            "remember",
            content,
            "--kind",
            "rule",
            "--json",
        ])?;
        ensure_command_success(&remember, &format!("remember '{content}'"))?;
    }

    // Run context multiple times and collect item orderings
    let as_of = chrono::Utc::now().to_rfc3339();
    let query_args = [
        "--workspace",
        &workspace,
        "pack",
        "testing rules",
        "--as-of",
        &as_of,
        "--max-tokens",
        "4000",
        "--json",
    ];

    let mut orderings: Vec<Vec<String>> = Vec::new();

    for i in 0..5 {
        let output = run_ee(&query_args)?;
        ensure_command_success(&output, &format!("context run {i}"))?;

        let json = stdout_json(&output)?;
        let item_ids = extract_item_ids(&json);
        ensure(!item_ids.is_empty(), format!("run {i}: no items to order"))?;
        orderings.push(item_ids);
    }

    // Assert all orderings are identical
    let first_ordering = &orderings[0];
    for (i, ordering) in orderings.iter().enumerate().skip(1) {
        ensure(
            ordering == first_ordering,
            format!(
                "item ordering mismatch: run 0 = {:?}, run {i} = {:?}",
                first_ordering, ordering
            ),
        )?;
    }

    Ok(())
}

#[test]
fn pack_query_file_persists_selection_ledger() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    ensure_command_success(&init, "init")?;
    ensure_stderr_empty(&init, "init")?;

    let memories = [
        "Pack ledger release rule: run cargo fmt before tagging",
        "Pack ledger release failure: clippy warning blocked release",
    ];
    for content in &memories {
        let remember = run_ee(&[
            "--workspace",
            &workspace,
            "remember",
            content,
            "--kind",
            "rule",
            "--json",
        ])?;
        ensure_command_success(&remember, &format!("remember '{content}'"))?;
        ensure_stderr_empty(&remember, "remember")?;
    }

    let index = run_ee(&["--workspace", &workspace, "index", "rebuild", "--json"])?;
    ensure_command_success(&index, "index rebuild")?;
    ensure_stderr_empty(&index, "index rebuild")?;

    let query_file = tempdir.path().join("pack-ledger-query.json");
    let query_text = "pack ledger release";
    fs::write(
        &query_file,
        format!(
            r#"{{
  "version": "ee.query.v1",
  "query": {{"text": "{query_text}"}},
  "budget": {{"maxTokens": 2000, "candidatePool": 20}},
  "output": {{"profile": "compact"}}
}}"#
        ),
    )
    .map_err(|error| format!("failed to write query file: {error}"))?;

    let output = run_ee_pack_query_file(&workspace, &query_file)?;
    ensure_command_success(&output, "pack query-file")?;
    ensure_stderr_empty(&output, "pack query-file")?;
    let json = stdout_json(&output)?;
    let pack_hash =
        extract_pack_hash(&json).ok_or_else(|| "pack query-file missing pack hash".to_owned())?;
    let item_ids = extract_item_ids(&json);
    ensure(
        !item_ids.is_empty(),
        "pack query-file should select at least one memory",
    )?;

    assert_pack_ledger_persisted(tempdir.path(), query_text, &pack_hash, &item_ids)
}

#[test]
#[cfg(unix)]
fn task_scoped_rules_stream_and_replay_by_receipt() -> TestResult {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pack_task_paths_cli.py");
    let home = tempfile::tempdir().map_err(|error| error.to_string())?;
    let run = std::process::Command::new("python3")
        .env_clear()
        .envs(crate::isolated_ee::driver_environment())
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .args(["-B", "-I"])
        .arg(script)
        .arg(env!("CARGO_BIN_EXE_ee"))
        .output()
        .map_err(|error| format!("start task path scenario: {error}"))?;
    ensure_command_success(&run, "task path selections, stream and replay")
}

#[test]
fn pack_replay_and_diff_work_for_real_pack_records() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    let init = run_ee(&["--json", "--workspace", &workspace, "init"])?;
    ensure_command_success(&init, "init")?;
    ensure_stderr_empty(&init, "init")?;

    for content in [
        "Pack replay rule: run cargo fmt before release",
        "Pack replay rule: run cargo clippy before release",
    ] {
        let remember = run_ee(&[
            "--json",
            "--workspace",
            &workspace,
            "remember",
            content,
            "--kind",
            "rule",
        ])?;
        ensure_command_success(&remember, &format!("remember '{content}'"))?;
        ensure_stderr_empty(&remember, "remember")?;
    }

    let index = run_ee(&["--json", "--workspace", &workspace, "index", "rebuild"])?;
    ensure_command_success(&index, "index rebuild")?;
    ensure_stderr_empty(&index, "index rebuild")?;

    let query_file = tempdir.path().join("pack-replay-query.json");
    let query_text = "pack replay release";
    // Both packs score recency against this one instant. Without it each pack
    // reads the wall clock, and recency is bucketed by UTC minute
    // (search::scoring::recency_unix_minute), so two packs either side of a
    // minute boundary score every item differently while their content hash
    // still matches. That reads as nondeterminism: red at 73e80cc9a, green at
    // d01adf122, with no pack code changed between the two runs. It is set
    // after the memories exist so the validity window still admits them.
    let as_of = (chrono::Utc::now() + chrono::Duration::minutes(5))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    fs::write(
        &query_file,
        format!(
            r#"{{
  "version": "ee.query.v1",
  "asOf": "{as_of}",
  "query": {{"text": "{query_text}"}},
  "budget": {{"maxTokens": 2000, "candidatePool": 20}},
  "output": {{"profile": "compact"}}
}}"#
        ),
    )
    .map_err(|error| format!("failed to write query file: {error}"))?;

    let first_output = run_ee_pack_query_file(&workspace, &query_file)?;
    ensure_command_success(&first_output, "first pack query-file")?;
    ensure_stderr_empty(&first_output, "first pack query-file")?;
    let first_json = stdout_json(&first_output)?;
    let first_hash =
        extract_pack_hash(&first_json).ok_or_else(|| "first pack missing hash".to_owned())?;
    let first_item_ids = extract_item_ids(&first_json);
    let first_pack_id = first_json
        .pointer("/data/ledgerPackId")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "first pack response missing ledgerPackId".to_owned())?
        .to_owned();
    ensure(
        first_pack_id.parse::<ee::models::PackId>().is_ok() && !first_item_ids.is_empty(),
        "first pack response must identify a nonempty committed selection",
    )?;

    let replay = run_ee(&[
        "--json",
        "--workspace",
        &workspace,
        "pack",
        "replay",
        &first_pack_id,
    ])?;
    ensure_command_success(&replay, "pack replay")?;
    ensure_stderr_empty(&replay, "pack replay")?;
    let replay_json = stdout_json(&replay)?;
    ensure(
        replay_json.pointer("/schema") == Some(&serde_json::json!("ee.pack.replay.v2")),
        "pack replay schema mismatch",
    )?;
    ensure(
        replay_json.pointer("/data/pack/id") == Some(&serde_json::json!(first_pack_id.as_str())),
        "pack replay should identify the requested pack",
    )?;
    ensure(
        replay_json.pointer("/data/replay/status") == Some(&serde_json::json!("available")),
        "pack replay should report an available persisted ledger",
    )?;
    ensure(
        replay_json.pointer("/data/attestationBundle/schema")
            == Some(&serde_json::json!("ee.attestation.surface_manifest.v1")),
        "pack replay should include the shared attestation manifest",
    )?;
    ensure(
        replay_json.pointer("/data/attestationBundle/subject/kind")
            == Some(&serde_json::json!("pack")),
        "pack replay attestation subject should be pack",
    )?;
    ensure(
        replay_json
            .pointer("/data/attestationBundle/bundleHash")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|hash| hash.starts_with("blake3:")),
        "pack replay should expose the pack attestation bundle hash",
    )?;
    let replay_ledger_pack_id = replay_json
        .pointer("/data/replay/ledger/core/packId")
        .or_else(|| replay_json.pointer("/data/replay/ledger/packId"));
    ensure(
        replay_ledger_pack_id == Some(&serde_json::json!(first_pack_id.as_str())),
        "pack replay ledger should match requested pack id",
    )?;

    // bd-1n0np.22.3: the same pack must yield the same bundle hash on the
    // direct `ee attest pack` surface and on `pack replay`, and neither call
    // may perturb the hash the other reports (pack audits are not filtered).
    let replay_hash = replay_json
        .pointer("/data/attestationBundle/bundleHash")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "pack replay attestation bundleHash missing".to_owned())?
        .to_owned();
    let attest = run_ee(&[
        "--json",
        "--workspace",
        &workspace,
        "attest",
        "pack",
        &first_pack_id,
    ])?;
    ensure_command_success(&attest, "attest pack")?;
    ensure_stderr_empty(&attest, "attest pack")?;
    let attest_json = stdout_json(&attest)?;
    ensure(
        attest_json.pointer("/data/subjectKind") == Some(&serde_json::json!("pack")),
        format!("attest subject kind must be pack; got {attest_json}"),
    )?;
    ensure(
        attest_json.pointer("/data/subjectId")
            == replay_json.pointer("/data/attestationBundle/subject/id"),
        format!("attest and pack replay must name the same public subject id; got {attest_json}"),
    )?;
    ensure(
        attest_json.pointer("/data/bundleHash") == Some(&serde_json::json!(replay_hash.as_str())),
        format!(
            "attest pack bundleHash must equal pack replay's ({replay_hash}); got {attest_json}"
        ),
    )?;
    let replay_again = run_ee(&[
        "--json",
        "--workspace",
        &workspace,
        "pack",
        "replay",
        &first_pack_id,
    ])?;
    ensure_command_success(&replay_again, "second pack replay")?;
    let replay_again_json = stdout_json(&replay_again)?;
    ensure(
        replay_again_json.pointer("/data/attestationBundle/bundleHash")
            == Some(&serde_json::json!(replay_hash.as_str())),
        format!(
            "pack replay bundleHash must be stable across replay and attest calls ({replay_hash}); got {:?}",
            replay_again_json.pointer("/data/attestationBundle/bundleHash")
        ),
    )?;

    let second_output = run_ee_pack_query_file(&workspace, &query_file)?;
    ensure_command_success(&second_output, "second pack query-file")?;
    ensure_stderr_empty(&second_output, "second pack query-file")?;
    let second_json = stdout_json(&second_output)?;
    let second_hash =
        extract_pack_hash(&second_json).ok_or_else(|| "second pack missing hash".to_owned())?;
    let second_item_ids = extract_item_ids(&second_json);
    ensure(
        second_hash == first_hash,
        format!("same input should produce same pack hash: {first_hash} vs {second_hash}"),
    )?;
    ensure(
        second_item_ids == first_item_ids,
        "same input should select the same pack item order",
    )?;
    let second_pack_id = second_json
        .pointer("/data/ledgerPackId")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "second pack response missing ledgerPackId".to_owned())?
        .to_owned();
    ensure(
        second_pack_id.parse::<ee::models::PackId>().is_ok() && second_pack_id != first_pack_id,
        "same hash must still return the second call's own committed selection",
    )?;

    let preview = |target: &str| {
        run_ee(&[
            "--json",
            "--workspace",
            &workspace,
            "outcome",
            "--pack",
            target,
            "--item",
            "1",
            "--signal",
            "helpful",
            "--dry-run",
        ])
    };
    let ambiguous = preview(&first_hash)?;
    let refusal = stdout_json(&ambiguous)?;
    ensure(
        !ambiguous.status.success()
            && refusal["error"]["message"] == "Multiple selections share this pack hash."
            && refusal["error"]["repair"]
                .as_str()
                .is_some_and(|repair| repair.contains("data.ledgerPackId")),
        "a shared hash cannot identify the intended outcome record",
    )?;
    for id in [&first_pack_id, &second_pack_id] {
        ensure_command_success(&preview(id)?, "preview by committed ledger ID")?;
    }

    // A later selection with the same hash must not redirect the first handle.
    let original = run_ee(&[
        "--json",
        "--workspace",
        &workspace,
        "pack",
        "replay",
        &first_pack_id,
    ])?;
    ensure_command_success(&original, "replay first selection after second write")?;
    ensure(
        stdout_json(&original)?["data"]["replay"]["ledger"]
            == replay_json["data"]["replay"]["ledger"],
        "the first handle must still replay its original ledger",
    )?;

    // Ask for exactly the same IDs against an empty store and a shared store
    // that has the rows under another workspace. Neither may return evidence.
    let other = tempfile::tempdir().map_err(|e| e.to_string())?;
    let other_root = other.path().to_string_lossy().into_owned();
    ensure_command_success(
        &run_ee(&["--workspace", &other_root, "init", "--json"])?,
        "init second workspace",
    )?;
    let database = tempdir.path().join(".ee/ee.db");
    let database = database.to_str().ok_or("database path is not UTF-8")?;
    let mut grade = vec![
        "--json",
        "--workspace",
        &other_root,
        "outcome",
        "--pack",
        &first_pack_id,
        "--item",
        "1",
        "--signal",
        "helpful",
        "--dry-run",
    ];
    let absent = run_ee(&grade)?;
    grade.extend_from_slice(&["--database", database]);
    let denied = run_ee(&grade)?;
    let absent_json = stdout_json(&absent)?;
    let denied_json = stdout_json(&denied)?;
    ensure(
        !absent.status.success()
            && absent.status.code() == denied.status.code()
            && absent_json["error"]["message"]
                .as_str()
                .is_some_and(|msg| msg.starts_with("pack_ledger_missing:"))
            && denied_json["error"] == absent_json["error"]
            && denied_json["data"].is_null(),
        "feedback preview disclosed a foreign selection",
    )?;
    for lookup in [
        &["pack", "replay", first_pack_id.as_str()][..],
        &["pack", "diff", &first_pack_id, &second_pack_id],
        &["context-show", &first_pack_id],
    ] {
        let mut args = vec!["--json", "--workspace", &other_root];
        args.extend_from_slice(lookup);
        let missing = run_ee(&args)?;
        args.extend_from_slice(&["--database", database]);
        let foreign = run_ee(&args)?;
        let absent = stdout_json(&missing)?;
        let denied = stdout_json(&foreign)?;
        ensure(
            !missing.status.success()
                && missing.status.code() == foreign.status.code()
                && absent["error"]["code"] == "not_found"
                && absent["error"]["repair"]
                    .as_str()
                    .is_some_and(|repair| repair.contains("data.ledgerPackId"))
                && denied["error"] == absent["error"]
                && denied["data"].is_null(),
            format!("missing and out-of-scope lookups must agree for {lookup:?}"),
        )?;
    }

    let diff = run_ee(&[
        "--json",
        "--workspace",
        &workspace,
        "pack",
        "diff",
        &first_pack_id,
        &second_pack_id,
    ])?;
    ensure_command_success(&diff, "pack diff")?;
    ensure_stderr_empty(&diff, "pack diff")?;
    let diff_json = stdout_json(&diff)?;
    ensure(
        diff_json.pointer("/schema") == Some(&serde_json::json!("ee.pack.diff.v3")),
        "pack diff schema mismatch",
    )?;
    ensure(
        diff_json.pointer("/data/diff/summary/replayable") == Some(&serde_json::json!(true)),
        "pack diff should be replayable when both ledgers exist",
    )?;
    ensure(
        diff_json.pointer("/data/diff/summary/hashMatch") == Some(&serde_json::json!(true)),
        "pack diff should report matching pack hashes for repeated input",
    )?;
    ensure(
        diff_json.pointer("/data/diff/summary/changedCount") == Some(&serde_json::json!(0)),
        // Name the fields that moved: identical hashes with a changed item mean a score, why,
        // trust, section, revision or redaction differs between two runs of the same input.
        format!(
            "pack diff should report no changed items for repeated input; changed={}",
            diff_json
                .pointer("/data/diff/changed")
                .unwrap_or(&serde_json::Value::Null)
        ),
    )?;
    ensure(
        diff_json.pointer("/data/diff/likelyCauses") == Some(&serde_json::json!(["no_change"])),
        "pack diff should explain repeated packs as no_change",
    )?;

    // The same rank in each receipt identifies the same original memory.
    // Resolve both after the second write, then replay after scoring changed.
    for (id, signal, count) in [
        (&first_pack_id, "helpful", 1),
        (&second_pack_id, "harmful", 2),
    ] {
        let outcome = run_ee(&[
            "--json",
            "--workspace",
            &workspace,
            "outcome",
            "--pack",
            id,
            "--item",
            "1",
            "--signal",
            signal,
        ])?;
        ensure_command_success(&outcome, signal)?;
        let report = stdout_json(&outcome)?;
        let data = &report["data"];
        ensure(
            data["status"] == "recorded"
                && data["target"]["verified"] == true
                && data["target"]["id"] == first_item_ids[0]
                && data["event"]["signal"] == signal
                && data["event"]["evidenceJsonPresent"] == true
                && data["feedback"]["totalCount"] == count,
            format!("{signal} feedback did not reach the recorded item: {data}"),
        )?;
    }
    let graded = run_ee(&[
        "--json",
        "--workspace",
        &workspace,
        "pack",
        "replay",
        &first_pack_id,
    ])?;
    ensure_command_success(&graded, "replay after feedback")?;
    ensure(
        stdout_json(&graded)?["data"]["replay"]["ledger"]
            == replay_json["data"]["replay"]["ledger"],
        "feedback changed the historical selection",
    )
}

#[test]
fn low_match_pack_is_deterministic() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let workspace = tempdir.path().to_string_lossy().to_string();

    // Initialize and add one memory to create indexes
    let init = run_ee(&["--workspace", &workspace, "init", "--json"])?;
    ensure_command_success(&init, "init")?;

    // Add a memory about something unrelated to our query
    let remember = run_ee(&[
        "--workspace",
        &workspace,
        "remember",
        "The database uses PostgreSQL for persistence",
        "--kind",
        "fact",
        "--json",
    ])?;
    ensure_command_success(&remember, "remember")?;

    // Run context query for unrelated topic
    let as_of = chrono::Utc::now().to_rfc3339();
    let query_args = [
        "--workspace",
        &workspace,
        "pack",
        "quantum physics formulas xyz123",
        "--as-of",
        &as_of,
        "--json",
    ];

    let mut hashes = Vec::new();

    for i in 0..3 {
        let output = run_ee(&query_args)?;
        ensure_command_success(&output, &format!("context run {i}"))?;

        let json = stdout_json(&output)?;
        hashes.push(extract_pack_hash(&json).ok_or_else(|| format!("run {i}: missing hash"))?);
    }

    let first = &hashes[0];
    for (i, hash) in hashes.iter().enumerate().skip(1) {
        ensure(
            hash == first,
            format!("low-match pack hash mismatch: run 0 = {first}, run {i} = {hash}"),
        )?;
    }

    Ok(())
}
