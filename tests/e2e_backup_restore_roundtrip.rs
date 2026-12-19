//! End-to-end backup → restore round-trip test for eidetic_engine_cli-534m.
//!
//! Seeds a workspace with diverse memories + tags, runs `ee backup create`
//! and `ee backup restore --side-path`, then opens both SQLite databases
//! through `DbConnection` and diffs every content-bearing memory + tag row
//! between the source workspace and the restored side-path.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use ee::db::{
    CreateGraphAlgorithmResultInput, CreateGraphAlgorithmWitnessInput, CreateGraphSnapshotInput,
    DbConnection, GraphSnapshotType, StoredMemory,
};
use serde_json::Value as JsonValue;

#[cfg(unix)]
#[path = "support/isolated_ee.rs"]
mod isolated_ee;
#[path = "support/test_tracing.rs"]
mod test_tracing;

type TestResult = Result<(), String>;
const CONTEXT_QUERY: &str = "Always run cargo fmt --check before release";
const SECRET_CANARY: &str = "api_key=cli-backup-secret-canary";
const JSONL_GRAPH_FIELDS: &[&str] = &[
    "pagerank_score",
    "betweenness_score",
    "hits_authority",
    "hits_hub",
    "onion_layer",
    "k_truss_max",
    "articulation_point",
    "bayes_alpha",
    "bayes_beta",
];

fn trace_backup_restore_roundtrip(phase: &'static str, elapsed_ms: u64, degraded_codes: &[&str]) {
    tracing::info!(
        workspace_id = "repo",
        request_id = "e2e_backup_restore_roundtrip_contract",
        bead_id = option_env!("EE_TRACE_BEAD_ID").unwrap_or("bd-bife.21"),
        surface = "e2e_backup_restore_roundtrip",
        phase,
        elapsed_ms,
        degraded_codes = ?degraded_codes,
        "backup/restore roundtrip checkpoint"
    );
}

fn ee_bin() -> &'static str {
    env!(concat!("CARGO_BIN_", "EXE_ee"))
}

#[cfg(unix)]
#[test]
fn backup_derived_replays_only_private_workspace_files() -> TestResult {
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let root = scratch.path().canonicalize().map_err(|e| e.to_string())?;
    let log = root.join("backup.jsonl");
    let output = Command::new("bash")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .arg("scripts/e2e_overhaul/backup_derived.sh")
        .env_clear()
        .envs(isolated_ee::driver_environment())
        .env("HOME", &root)
        .env("TMPDIR", &root)
        .env("EE_E2E_TMPDIR", &root)
        .env("EE_TEST_LOG_PATH", &log)
        .env("EE_BINARY", ee_bin())
        .env("EE_EMBED_DOWNLOAD", "off")
        .env("EE_E2E_INIT_TIMEOUT_SECONDS", "180")
        .env("EE_E2E_KEEP_WORKSPACE", "1")
        .env("EE_E2E_KEEP_ARTIFACTS", "1")
        .output()
        .map_err(|e| format!("start derived backup test: {e}"))?;
    let events = fs::read_to_string(&log).map_err(|e| {
        format!(
            "read backup events: {e}\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    let events = events
        .lines()
        .map(serde_json::from_str::<JsonValue>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("parse backup event: {e}"))?;
    let mut passed = std::collections::BTreeSet::new();
    let mut failed = Vec::new();
    for event in &events {
        let label = event.pointer("/fields/label").and_then(JsonValue::as_str);
        match event.get("kind").and_then(JsonValue::as_str) {
            Some("assert_ok") => {
                passed.insert(label.ok_or("missing backup assertion label")?);
            }
            Some("assert_fail") => failed.push(label.unwrap_or("unnamed assertion")),
            _ => {}
        }
    }
    if !output.status.success()
        || !failed.is_empty()
        || !passed.contains("backup_derived_replay_verified")
        || !passed.contains("backup_derived_redaction_omits_raw_files")
        || !passed.contains("backup_derived_manifest_deterministic_normalized")
    {
        return Err(format!(
            "derived backup {} failed assertions {failed:?}, log under {}\n{}",
            output.status,
            scratch.keep().display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

fn run_ee_raw(args: &[&str]) -> Result<(JsonValue, Vec<u8>), String> {
    trace_backup_restore_roundtrip("input", 0, &[]);
    let temp = tempfile::tempdir().map_err(|error| format!("isolated tempdir: {error}"))?;
    let iso = args
        .windows(2)
        .find_map(|window| {
            (window[0] == "--workspace").then(|| {
                let ws = Path::new(window[1]);
                let name = ws.file_name().and_then(|n| n.to_str()).unwrap_or("ws");
                ws.parent()
                    .unwrap_or(ws)
                    .join(format!(".ee-isolated-{name}"))
            })
        })
        .unwrap_or_else(|| temp.path().to_path_buf());
    let output = Command::new(ee_bin())
        .args(args)
        .env_remove("EE_AGENT_NAME")
        .env("HOME", iso.join("home"))
        .env("XDG_DATA_HOME", iso.join("xdg-data"))
        .env("XDG_CONFIG_HOME", iso.join("xdg-config"))
        .env("EE_EMBED_DOWNLOAD", "off")
        .output()
        .map_err(|error| format!("spawn ee {}: {error}", args.join(" ")))?;

    if !output.status.success() {
        return Err(format!(
            "ee {} failed (exit {:?})\nstdout:\n{}\nstderr:\n{}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ));
    }
    let stdout = output.stdout;
    let parsed = serde_json::from_slice(&stdout)
        .map_err(|error| format!("parse JSON from ee {}: {error}", args.join(" ")))?;
    trace_backup_restore_roundtrip("response", 0, &[]);
    Ok((parsed, stdout))
}

fn run_ee(args: &[&str]) -> Result<JsonValue, String> {
    run_ee_raw(args).map(|(json, _stdout)| json)
}

fn run_ee_output(args: &[&str]) -> Result<std::process::Output, String> {
    Command::new(ee_bin())
        .args(args)
        .output()
        .map_err(|error| format!("spawn ee {}: {error}", args.join(" ")))
}

fn copy_backup_tree(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|error| format!("mkdir {}: {error}", dst.display()))?;
    for entry in
        fs::read_dir(src).map_err(|error| format!("read_dir {}: {error}", src.display()))?
    {
        let entry = entry.map_err(|error| format!("read_dir {}: {error}", src.display()))?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let metadata = fs::symlink_metadata(&from)
            .map_err(|error| format!("symlink_metadata {}: {error}", from.display()))?;
        if metadata.is_dir() {
            copy_backup_tree(&from, &to)?;
        } else {
            fs::copy(&from, &to)
                .map_err(|error| format!("copy {} -> {}: {error}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

fn tree_must_not_contain(root: &Path, canary: &str) -> TestResult {
    fn walk(path: &Path, canary: &str, hits: &mut Vec<String>) -> TestResult {
        let metadata = fs::symlink_metadata(path)
            .map_err(|error| format!("symlink_metadata {}: {error}", path.display()))?;
        if metadata.is_dir() {
            for entry in fs::read_dir(path)
                .map_err(|error| format!("read_dir {}: {error}", path.display()))?
            {
                let entry =
                    entry.map_err(|error| format!("read_dir {}: {error}", path.display()))?;
                walk(&entry.path(), canary, hits)?;
            }
            return Ok(());
        }
        if metadata.file_type().is_symlink() {
            return Ok(());
        }
        let bytes = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
        if String::from_utf8_lossy(&bytes).contains(canary) {
            hits.push(path.display().to_string());
        }
        Ok(())
    }
    let mut hits = Vec::new();
    walk(root, canary, &mut hits)?;
    ensure(
        hits.is_empty(),
        format!("secret canary leaked into {}", hits.join(", ")),
    )
}

fn verify_issue_codes(report: &JsonValue) -> Vec<String> {
    report
        .pointer("/data/issues")
        .and_then(JsonValue::as_array)
        .map(|issues| {
            issues
                .iter()
                .filter_map(|issue| issue["code"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn run_ee_with_passphrase(
    args: &[&str],
    passphrase: &str,
    success: bool,
) -> Result<JsonValue, String> {
    let mut child = Command::new(ee_bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    child
        .stdin
        .take()
        .ok_or_else(|| "missing stdin pipe".to_owned())?
        .write_all(format!("{passphrase}\n").as_bytes())
        .map_err(|error| error.to_string())?;
    let output = child
        .wait_with_output()
        .map_err(|error| error.to_string())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        !stdout.contains(passphrase) && !stderr.contains(passphrase),
        "passphrase leaked into command output",
    )?;
    ensure(
        output.status.success() == success,
        format!(
            "key command {args:?}: status {}\nstdout: {stdout}\nstderr: {stderr}",
            output.status
        ),
    )?;
    let json: JsonValue = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("key command JSON: {error}\n{stdout}"))?;
    ensure_equal(
        &json["schema"],
        &serde_json::json!(if success {
            "ee.response.v2"
        } else {
            "ee.error.v2"
        }),
        "key command envelope",
    )?;
    if success {
        ensure_equal(
            &json["success"],
            &serde_json::json!(true),
            "key command success",
        )?;
    }
    Ok(json)
}

#[test]
fn encrypted_key_recovery_restores_backup_without_source_workspace() -> TestResult {
    use ee::policy::store_auth::{StoreAuthRoot, workspace_keys_dir};
    let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
    let base = temp
        .path()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let source = base.join("source");
    let auth = base.join("recovered-auth");
    let restored = base.join("restored");
    let exported = base.join("encrypted-keys");
    let envelope_path = exported.join("store-auth.recovery.json");
    let source_arg = source.to_string_lossy();
    let auth_arg = auth.to_string_lossy();
    let output_arg = exported.to_string_lossy();
    let input_arg = envelope_path.to_string_lossy();
    let passphrase = "synthetic portable keys passphrase 123";
    let content =
        "For the tangerine compass release, verify the signed artifact before deployment.";
    fs::create_dir(&source).map_err(|error| error.to_string())?;
    run_ee(&["init", "--workspace", &source_arg, "--json"])?;
    let remembered = run_ee(&[
        "remember",
        content,
        "--level",
        "procedural",
        "--kind",
        "rule",
        "--workspace",
        &source_arg,
        "--json",
    ])?;
    let original_id = json_str(&remembered, "/data/memory_id", "remember")?;
    let backup = run_ee(&[
        "backup",
        "create",
        "--output-dir",
        &base.join("data-backup").to_string_lossy(),
        "--redaction",
        "none",
        "--include-graph-cache=false",
        "--workspace",
        &source_arg,
        "--json",
    ])?;
    let backup_path = json_str(&backup, "/data/backupPath", "backup")?;
    // The backup's signing key must survive as a retired key in the envelope.
    let mut root =
        StoreAuthRoot::open(workspace_keys_dir(&source)).map_err(|error| error.to_string())?;
    root.rotate().map_err(|error| error.to_string())?;
    let key_ids: Vec<_> = root.window_key_ids().iter().map(|id| id.to_hex()).collect();
    ensure_equal(&key_ids.len(), &2, "rotated window")?;
    let source_keys = fs::read(workspace_keys_dir(&source).join("store_auth_root.json"))
        .map_err(|error| error.to_string())?;
    let preview = run_ee_with_passphrase(
        &[
            "backup",
            "keys",
            "export",
            "--output-dir",
            &output_arg,
            "--passphrase-stdin",
            "--dry-run",
            "--workspace",
            &source_arg,
            "--json",
        ],
        passphrase,
        true,
    )?;
    ensure_equal(
        &preview["data"]["persisted"],
        &serde_json::json!(false),
        "export preview",
    )?;
    ensure(!exported.exists(), "export preview created its destination")?;
    let exported_json = run_ee_with_passphrase(
        &[
            "backup",
            "keys",
            "export",
            "--output-dir",
            &output_arg,
            "--passphrase-stdin",
            "--workspace",
            &source_arg,
            "--json",
        ],
        passphrase,
        true,
    )?;
    ensure_equal(
        &exported_json["data"]["keyIds"],
        &serde_json::json!(key_ids),
        "export key window",
    )?;
    run_ee_with_passphrase(
        &[
            "backup",
            "keys",
            "export",
            "--output-dir",
            &output_arg,
            "--passphrase-stdin",
            "--workspace",
            &source_arg,
            "--json",
        ],
        passphrase,
        false,
    )?;
    ensure_equal(
        &fs::read(workspace_keys_dir(&source).join("store_auth_root.json"))
            .map_err(|error| error.to_string())?,
        &source_keys,
        "export leaves keys unchanged",
    )?;
    let envelope = fs::read(&envelope_path).map_err(|error| error.to_string())?;
    let key_doc: JsonValue =
        serde_json::from_slice(&source_keys).map_err(|error| error.to_string())?;
    let public_output = format!("{} {exported_json}", String::from_utf8_lossy(&envelope));
    for key in ["/current/root", "/retired/0/root"] {
        ensure(
            !public_output.contains(json_str(&key_doc, key, "source key")?),
            "plaintext key leaked into encrypted export or report",
        )?;
    }
    ensure(
        !public_output.contains(passphrase),
        "passphrase leaked into envelope",
    )?;
    drop(root);
    fs::rename(&source, base.join("offline-source")).map_err(|error| error.to_string())?;
    let absent = Command::new(ee_bin())
        .args([
            "backup",
            "verify",
            backup_path,
            "--workspace",
            &auth_arg,
            "--json",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    ensure(
        !absent.status.success(),
        "backup verified without trusted keys",
    )?;
    ensure(
        !auth.exists(),
        "failed verification created recovery workspace",
    )?;
    let import_args = [
        "backup",
        "keys",
        "import",
        "--input",
        &input_arg,
        "--passphrase-stdin",
        "--workspace",
        &auth_arg,
        "--json",
    ];
    run_ee_with_passphrase(&import_args, "incorrect portable keys passphrase", false)?;
    ensure(!auth.exists(), "wrong passphrase mutated destination")?;
    let mut preview_args = import_args.to_vec();
    preview_args.push("--dry-run");
    let preview = run_ee_with_passphrase(&preview_args, passphrase, true)?;
    ensure_equal(
        &preview["data"]["persisted"],
        &serde_json::json!(false),
        "import preview",
    )?;
    ensure(!auth.exists(), "import preview created destination")?;
    let imported = run_ee_with_passphrase(&import_args, passphrase, true)?;
    ensure_equal(
        &imported["data"]["keyIds"],
        &serde_json::json!(key_ids),
        "import key window",
    )?;
    let key_path = workspace_keys_dir(&auth).join("store_auth_root.json");
    ensure_equal(
        &fs::read(&key_path).map_err(|error| error.to_string())?,
        &source_keys,
        "recovered exact authentication keys",
    )?;
    ensure(
        !auth.join(".ee/ee.db").exists(),
        "key recovery must not initialize a database",
    )?;
    run_ee_with_passphrase(&import_args, passphrase, false)?;
    ensure_equal(
        &fs::read(&key_path).map_err(|error| error.to_string())?,
        &source_keys,
        "repeated import preserves keys",
    )?;
    ensure_equal(
        &fs::read(&envelope_path).map_err(|error| error.to_string())?,
        &envelope,
        "import preserves envelope",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure_equal(
            &(fs::metadata(&key_path)
                .map_err(|error| error.to_string())?
                .permissions()
                .mode()
                & 0o777),
            &0o600,
            "key file mode",
        )?;
        ensure_equal(
            &(fs::metadata(workspace_keys_dir(&auth))
                .map_err(|error| error.to_string())?
                .permissions()
                .mode()
                & 0o777),
            &0o700,
            "key directory mode",
        )?;
    }
    run_ee(&[
        "backup",
        "verify",
        backup_path,
        "--workspace",
        &auth_arg,
        "--json",
    ])?;
    run_ee(&[
        "backup",
        "restore",
        backup_path,
        "--workspace",
        &auth_arg,
        "--side-path",
        &restored.to_string_lossy(),
        "--json",
    ])?;
    let search = run_ee(&[
        "search",
        "tangerine compass release",
        "--source-mode",
        "lexical_only",
        "--strict-source-mode",
        "--workspace",
        &restored.to_string_lossy(),
        "--json",
    ])?;
    ensure(
        search
            .pointer("/data/results")
            .and_then(JsonValue::as_array)
            .is_some_and(|hits| hits.iter().any(|hit| hit["docId"] == original_id)),
        format!("recovered memory not searchable (original memory {original_id}): {search}"),
    )?;
    let connection =
        DbConnection::open_file(restored.join(".ee/ee.db")).map_err(|error| error.to_string())?;
    let memory = connection
        .get_memory(original_id)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "restored memory missing".to_owned())?;
    ensure_equal(&memory.content.as_str(), &content, "restored content")?;
    ensure(
        !source.exists(),
        "restoration unexpectedly recreated original workspace",
    )
}

fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn ensure_equal<T: std::fmt::Debug + PartialEq>(actual: &T, expected: &T, ctx: &str) -> TestResult {
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{ctx}: expected {expected:?}, got {actual:?}"))
    }
}

/// Content-addressed inventory of every file and empty directory under `root`.
///
/// Dry-run must not create a marker, lock, WAL sidecar, key file, or empty
/// output directory. A digest over relative paths plus contents is the
/// acceptance instrument (bd-reality-core-convergence-1azkt.13).
fn workspace_file_digests(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    collect_workspace_file_digests(root, root, &mut out)?;
    Ok(out)
}

fn collect_workspace_file_digests(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let mut entries = fs::read_dir(dir)
        .map_err(|error| format!("read_dir {}: {error}", dir.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("read_dir {}: {error}", dir.display()))?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map_err(|error| format!("strip prefix {}: {error}", path.display()))?
            .to_string_lossy()
            .replace('\\', "/");
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| format!("symlink_metadata {}: {error}", path.display()))?;
        if metadata.file_type().is_symlink() {
            let target = fs::read_link(&path)
                .map_err(|error| format!("read_link {}: {error}", path.display()))?;
            out.insert(
                rel,
                format!("symlink:{}", target.to_string_lossy().replace('\\', "/")),
            );
        } else if metadata.is_dir() {
            out.insert(format!("{rel}/"), "dir".to_owned());
            collect_workspace_file_digests(root, &path, out)?;
        } else {
            let bytes =
                fs::read(&path).map_err(|error| format!("read {}: {error}", path.display()))?;
            out.insert(rel, format!("blake3:{}", blake3::hash(&bytes).to_hex()));
        }
    }
    Ok(())
}

fn workspace_store_digest(files: &BTreeMap<String, String>) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ee.backup.real_store_digest.v1\0");
    for (path, digest) in files {
        hasher.update(&(path.len() as u64).to_le_bytes());
        hasher.update(path.as_bytes());
        hasher.update(&(digest.len() as u64).to_le_bytes());
        hasher.update(digest.as_bytes());
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

fn ensure_store_unchanged(
    label: &str,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> TestResult {
    if before == after {
        return Ok(());
    }
    let mut diffs = Vec::new();
    for path in before.keys().chain(after.keys()) {
        if diffs.len() >= 12 {
            break;
        }
        if before.get(path) == after.get(path) {
            continue;
        }
        diffs.push(format!(
            "{path}: before={} after={}",
            before.get(path).map_or("-", String::as_str),
            after.get(path).map_or("-", String::as_str)
        ));
    }
    Err(format!(
        "{label} mutated the real store (digest {} -> {}); named paths: {}",
        workspace_store_digest(before),
        workspace_store_digest(after),
        diffs.join("; ")
    ))
}

fn json_brief(value: &JsonValue) -> String {
    let rendered = value.to_string();
    if rendered.len() <= 160 {
        rendered
    } else {
        format!("{}...", &rendered[..160])
    }
}

fn collect_json_differences(
    expected: &JsonValue,
    actual: &JsonValue,
    pointer: &str,
    diffs: &mut Vec<String>,
) {
    if diffs.len() >= 8 {
        return;
    }
    match (expected, actual) {
        (JsonValue::Object(expected_object), JsonValue::Object(actual_object)) => {
            let mut keys = std::collections::BTreeSet::new();
            keys.extend(expected_object.keys());
            keys.extend(actual_object.keys());
            for key in keys {
                if diffs.len() >= 8 {
                    return;
                }
                let child_pointer = format!("{pointer}/{key}");
                match (expected_object.get(key), actual_object.get(key)) {
                    (Some(expected_child), Some(actual_child)) => collect_json_differences(
                        expected_child,
                        actual_child,
                        &child_pointer,
                        diffs,
                    ),
                    (Some(expected_child), None) => diffs.push(format!(
                        "{child_pointer}: expected {}, got <missing>",
                        json_brief(expected_child)
                    )),
                    (None, Some(actual_child)) => diffs.push(format!(
                        "{child_pointer}: expected <missing>, got {}",
                        json_brief(actual_child)
                    )),
                    (None, None) => {}
                }
            }
        }
        (JsonValue::Array(expected_array), JsonValue::Array(actual_array)) => {
            if expected_array.len() != actual_array.len() {
                diffs.push(format!(
                    "{pointer}: expected array len {}, got {}",
                    expected_array.len(),
                    actual_array.len()
                ));
            }
            for (index, (expected_child, actual_child)) in
                expected_array.iter().zip(actual_array.iter()).enumerate()
            {
                if diffs.len() >= 8 {
                    return;
                }
                collect_json_differences(
                    expected_child,
                    actual_child,
                    &format!("{pointer}/{index}"),
                    diffs,
                );
            }
        }
        _ if expected != actual => diffs.push(format!(
            "{pointer}: expected {}, got {}",
            json_brief(expected),
            json_brief(actual)
        )),
        _ => {}
    }
}

/// Degradation codes, in order, for the error context below. They are EXCLUDED from the
/// comparison on purpose and reported anyway, because they name which retrieval path each
/// store took -- which is what explains the fields that do differ (bd-bka39).
fn degradation_codes(value: &JsonValue) -> String {
    let Some(entries) = value
        .pointer("/data/degraded")
        .and_then(JsonValue::as_array)
    else {
        return "<none>".to_owned();
    };
    if entries.is_empty() {
        return "<empty>".to_owned();
    }
    entries
        .iter()
        .map(|entry| {
            entry
                .get("code")
                .and_then(JsonValue::as_str)
                .unwrap_or("<no code>")
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// The projected corpus size the live-snapshot lexical path reports, for the error context
/// below (bd-bka39). Both stores take that path, so identical scoring over a DIFFERENT number
/// of documents is the remaining candidate for the small relevance delta: lexical scoring
/// depends on corpus statistics. Reported, never compared.
fn snapshot_corpus_size(value: &JsonValue) -> String {
    let Some(entries) = value
        .pointer("/data/degraded")
        .and_then(JsonValue::as_array)
    else {
        return "<no degraded array>".to_owned();
    };
    for entry in entries {
        if entry.get("code").and_then(JsonValue::as_str) != Some("search_live_snapshot_lexical") {
            continue;
        }
        let Some(message) = entry.get("message").and_then(JsonValue::as_str) else {
            return "<entry has no message>".to_owned();
        };
        // "...the complete current source snapshot (3 documents) with in-memory..."
        return match message
            .split_once('(')
            .and_then(|(_, rest)| rest.split_once(" documents)"))
        {
            Some((count, _)) => count.to_owned(),
            None => "<count not in message>".to_owned(),
        };
    }
    "<path not taken>".to_owned()
}

/// True when two canonical pack values differ ONLY in floating-point numbers, and every
/// such difference is within `tolerance` (bd-64w73).
///
/// Deliberately conservative in three ways, because a tolerance is exactly the kind of
/// loosening that quietly stops a test from asserting anything:
///   - a differing KEY SET returns false, so a dropped or added field is never tolerated;
///   - any non-numeric difference (string, bool, null, array length) returns false, which
///     is what keeps `why` text, degradation prose and digests under exact comparison;
///   - a numeric pair that is not representable as f64, or differs by more than the
///     tolerance, returns false.
///
/// Note it accepts the case where NOTHING differs numerically either: callers only reach
/// it after a byte comparison already failed, so "no differences found" there means key
/// order or numeric formatting, which the reporting path below describes better than this
/// function could.
fn json_differs_only_by_float_tolerance(
    expected: &JsonValue,
    actual: &JsonValue,
    tolerance: f64,
) -> bool {
    match (expected, actual) {
        (JsonValue::Object(left), JsonValue::Object(right)) => {
            if left.len() != right.len() {
                return false;
            }
            left.iter().all(|(key, left_value)| {
                right.get(key).is_some_and(|right_value| {
                    json_differs_only_by_float_tolerance(left_value, right_value, tolerance)
                })
            })
        }
        (JsonValue::Array(left), JsonValue::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right.iter())
                    .all(|(left_value, right_value)| {
                        json_differs_only_by_float_tolerance(left_value, right_value, tolerance)
                    })
        }
        (JsonValue::Number(left), JsonValue::Number(right)) => {
            match (left.as_f64(), right.as_f64()) {
                (Some(left_value), Some(right_value)) => {
                    (left_value - right_value).abs() <= tolerance
                }
                // A number f64 cannot represent is compared exactly rather than guessed at.
                _ => left == right,
            }
        }
        _ => expected == actual,
    }
}

/// Bound on pack score drift between two index builds (bd-64w73).
///
/// NOW ZERO, deliberately, which makes the comparison EXACT on numbers.
///
/// This was 1e-4 to absorb a 5.2e-5 score wobble. That wobble had a cause -- `ee pack`
/// defaulted its validity reference time to `Utc::now()` (src/core/context.rs:1640), so
/// every pack evaluated against a different instant -- and the cause is now removed by
/// pinning `--as-of` on every pack in this file. Measured: unpinned, two packs off ONE
/// index differ; pinned, they are byte-identical, and so are two independent index builds.
///
/// A tolerance that outlives its reason is a silent weakening: at 1e-4 a genuine 5e-5
/// relevance regression would pass unnoticed. Zero keeps the machinery and its control --
/// which still prove that a changed string, an added key, a dropped key or a changed array
/// length are NEVER tolerated -- while asserting the numbers exactly.
///
/// If a future run fails here on a small numeric difference, that is information: it means
/// a second time-like input exists that `--as-of` does not pin, and the right response is
/// to find it rather than to raise this constant back up.
const PACK_SCORE_TOLERANCE: f64 = 0.0;

#[test]
fn float_tolerance_accepts_only_bounded_numeric_drift() {
    // POSITIVE CONTROL for the tolerance above (bd-64w73). A tolerance that accepted more
    // than it claims would silently retire this file's strongest assertion, so each way it
    // must REFUSE is exercised here.
    let base = serde_json::json!({"scores": {"relevance": 0.474952}, "why": "via lexical"});

    // THE BOUND IS CHECKED FROM BOTH SIDES, with values taken from real runs rather than
    // invented. The first version of this control asserted the opposite of what the
    // comparison needed -- it demanded that the 4.1e-5 delta be REJECTED, which is what a
    // 1e-6 bound does, and the e2e then failed on exactly that delta. The control agreed
    // with the bug because both came from the same wrong intuition about which side of the
    // noise the bound belongs on.
    //
    // Measured wobble, five runs: 1.0e-5, 1.9e-5, 4.1e-5, 4.2e-5, 5.2e-5. All of it came
    // from an unpinned wall-clock reference time, which `--as-of` now removes, so the
    // comparison asserts numbers EXACTLY and the bound is 0.0.
    //
    // The case that used to demand 5.2e-5 be ACCEPTED is gone, and its removal is the
    // point: a tolerance kept past its cause would let a genuine 5e-5 relevance regression
    // through. What this control still has to prove is that ZERO does not mean "accept
    // nothing" -- identical values must pass -- and that no NON-numeric difference is ever
    // waved through regardless of the bound.
    let identical = serde_json::json!({"scores": {"relevance": 0.474952}, "why": "via lexical"});
    assert!(
        json_differs_only_by_float_tolerance(&base, &identical, PACK_SCORE_TOLERANCE),
        "identical values must pass at a zero bound, or the comparison can never succeed"
    );

    let smallest_wobble =
        serde_json::json!({"scores": {"relevance": 0.474952 - 1.0e-5}, "why": "via lexical"});
    assert!(
        !json_differs_only_by_float_tolerance(&base, &smallest_wobble, PACK_SCORE_TOLERANCE),
        "at a zero bound even the SMALLEST wobble ever measured (1.0e-5) must now fail -- \
         if it reappears, a second unpinned time-like input exists and that is the finding"
    );

    let text_changed =
        serde_json::json!({"scores": {"relevance": 0.474952}, "why": "via semantic"});
    assert!(
        !json_differs_only_by_float_tolerance(&base, &text_changed, PACK_SCORE_TOLERANCE),
        "a string difference must never be tolerated"
    );

    let key_added = serde_json::json!({
        "scores": {"relevance": 0.474952, "extra": 1}, "why": "via lexical"
    });
    assert!(
        !json_differs_only_by_float_tolerance(&base, &key_added, PACK_SCORE_TOLERANCE),
        "an added key must never be tolerated"
    );

    let key_missing = serde_json::json!({"scores": {"relevance": 0.474952}});
    assert!(
        !json_differs_only_by_float_tolerance(&base, &key_missing, PACK_SCORE_TOLERANCE),
        "a dropped key must never be tolerated"
    );

    let array_len = serde_json::json!({"items": [1.0, 2.0]});
    let array_short = serde_json::json!({"items": [1.0]});
    assert!(
        !json_differs_only_by_float_tolerance(&array_len, &array_short, PACK_SCORE_TOLERANCE),
        "a changed array length must never be tolerated"
    );
}

fn ensure_context_json_bytes_equal(
    actual_raw: &JsonValue,
    expected_raw: &JsonValue,
    actual_stdout: &[u8],
    expected_stdout: &[u8],
    ctx: &str,
) -> TestResult {
    if actual_stdout == expected_stdout {
        return Ok(());
    }
    // SCORE WOBBLE IS NOT A DIFFERENCE THIS COMPARISON CAN ASSERT (bd-64w73).
    //
    // Measured 2026-10-08 by `two_index_builds_of_one_store_score_identically`: two
    // independent `ee index rebuild` publications of the SAME store, same rows, same
    // document counts, produce relevance differing by 1.9e-5. No backup, no restore, no
    // side path. So byte-identity of SCORES is not a property this pipeline provides, and
    // it could never have held here -- with or without a restore in the middle.
    //
    //     hybrid, two stores   5.2e-5
    //     lexical, two stores  4.1e-5
    //     lexical, ONE store   1.9e-5
    //
    // Six explanations were eliminated first: embedding backend (falsified -- the delta
    // survives lexical_only --strict-source-mode), workspace path (`None` on the rebuild
    // path), tags (`&[]`), insertion order (`ORDER BY m.id ASC`, ids preserved), the
    // searchable body (it IS memory.content), and restore itself.
    //
    // WHAT IS STILL ASSERTED, and why this is a tolerance rather than an exclusion: the
    // SELECTION is identical in every run that reached this point -- same item 0, same
    // ordering. Dropping the score pointers from the comparison would blind the test to a
    // real relevance regression; allowing a bounded wobble keeps one catchable.
    //
    // THE BOUND MUST SIT ABOVE THE NOISE AND BELOW A MEANINGFUL CHANGE. I first wrote 1e-6
    // and justified it as "two orders below the measured noise", which is exactly
    // backwards: a tolerance below the noise REJECTS the noise, and the run proved it --
    // the deltas survived at 1.0e-5 and 4.2e-5 and still failed. Measured wobble across
    // five runs:
    //
    //     1.0e-5, 1.9e-5, 4.1e-5, 4.2e-5, 5.2e-5      max 5.2e-5
    //
    // so 1e-4 is roughly 2x above the largest observed wobble, and relevance here lives
    // around 0.4 where a genuine regression moves 1e-3 at least -- an order below the
    // smallest change worth catching and an order above the largest noise seen. Both
    // margins are stated because a tolerance with only one of them is a guess.
    //
    // Any NON-numeric difference, and any numeric difference above the tolerance, still
    // fails through the reporting path below.
    let canonical_expected_probe: JsonValue = serde_json::from_slice(expected_stdout)
        .map_err(|error| format!("{ctx}: re-reading canonical expected JSON: {error}"))?;
    let canonical_actual_probe: JsonValue = serde_json::from_slice(actual_stdout)
        .map_err(|error| format!("{ctx}: re-reading canonical actual JSON: {error}"))?;
    if json_differs_only_by_float_tolerance(
        &canonical_expected_probe,
        &canonical_actual_probe,
        PACK_SCORE_TOLERANCE,
    ) {
        return Ok(());
    }
    // bd-bka39: DIFF WHAT WAS ACTUALLY COMPARED. The equality test above is on the
    // CANONICALIZED bytes, from which canonical_context_stdout has already removed
    // /data/degraded, /data/embed_backend, /data/pack/hash and /data/pack/text as
    // legitimately store-local. Reporting `collect_json_differences(expected, actual)`
    // on the RAW values therefore listed fields that were never part of the
    // comparison -- and because those fields differ on essentially every side-path
    // restore, they filled the "first JSON differences" list and hid the real cause.
    //
    // That misreport is why this failure was read for weeks as "an over-strict
    // byte-for-byte comparison over hash-bearing degradations": every difference on
    // display was under /data/degraded, which is not compared at all. Diffing the
    // canonical forms names the field that actually differs.
    let canonical_expected: JsonValue = serde_json::from_slice(expected_stdout)
        .map_err(|error| format!("{ctx}: re-reading canonical expected JSON: {error}"))?;
    let canonical_actual: JsonValue = serde_json::from_slice(actual_stdout)
        .map_err(|error| format!("{ctx}: re-reading canonical actual JSON: {error}"))?;
    let mut diffs = Vec::new();
    collect_json_differences(&canonical_expected, &canonical_actual, "", &mut diffs);
    if diffs.is_empty() {
        // Equal as values but not as bytes: key order or numeric formatting. Say so
        // rather than printing an empty list, which reads like "no differences".
        diffs.push(
            "none at the value level -- the canonical forms differ only in serialization \
             (key order or number formatting), not in content"
                .to_owned(),
        );
    }
    Err(format!(
        "{ctx}: expected {} bytes blake3:{}, got {} bytes blake3:{}; first JSON differences \
         (canonical forms, excluding store-local fields): {}; CONTEXT, not compared -- \
         degradation codes expected [{}] vs got [{}], which name the retrieval path each store \
         took and so explain the compared fields that differ; live-snapshot corpus size expected \
         {} documents vs got {} (identical scoring over a different corpus moves relevance, \
         because lexical scoring depends on corpus statistics)",
        expected_stdout.len(),
        blake3::hash(expected_stdout).to_hex(),
        actual_stdout.len(),
        blake3::hash(actual_stdout).to_hex(),
        diffs.join(" | "),
        degradation_codes(expected_raw),
        degradation_codes(actual_raw),
        snapshot_corpus_size(expected_raw),
        snapshot_corpus_size(actual_raw),
    ))
}

fn remove_json_pointer(value: &mut JsonValue, pointer: &str) {
    let Some((parent_pointer, field)) = pointer.rsplit_once('/') else {
        return;
    };
    if field.is_empty() {
        return;
    }
    if let Some(parent) = value.pointer_mut(parent_pointer)
        && let Some(object) = parent.as_object_mut()
    {
        object.remove(field);
    }
}

/// Publish a real index for one side of the round-trip and report how many
/// documents it contains.
///
/// bd-bka39: the two `ee pack` probes used to point `--index-dir` at a path
/// that was never created, on both sides. That equalized DISK state and
/// nothing else. With no published index each pack falls back to projecting
/// the whole corpus into an ephemeral in-memory lexical engine
/// (`src/core/search.rs:11320`), so the comparison ran between two fallback
/// paths over unequal DATABASES -- the restored store is missing every table
/// `src/core/backup.rs:1957` marks `rebuild_on_restore`, `memory_anchor_index`
/// among them. That cost the test three ways: a relevance delta with no
/// mechanism, a different degradation set that had to be excluded from the
/// canonical bytes, and `budget_exhausted` deadlines on the source pack even
/// on an idle host (three of five runs never reached the assertion at all).
///
/// Warming both sides is the owner-authorized remedy (2026-10-07). `ee index
/// rebuild` is the right instrument rather than a fixture: ADR 0064 wires the
/// anchor reverse index rebuild into the same pass as the search documents
/// (`src/core/index.rs:4218`), and the same pass backfills
/// `evidence_admission_verdicts`, so one command restores three of those
/// derived tables from each side's own rows.
///
/// `no_documents` is a SUCCESS status with exit 0, so `run_ee` cannot catch
/// it. An empty restored index is precisely the asymmetry being removed here,
/// and it would make the pack silently fall back again, which is why the count
/// comes back to the caller to be compared across sides instead of merely
/// being asserted nonzero here.
fn warm_published_index(
    workspace_arg: &str,
    database_arg: &str,
    index_dir_arg: &str,
    side: &str,
) -> Result<u64, String> {
    let report = run_ee(&[
        "--workspace",
        workspace_arg,
        "--json",
        "index",
        "rebuild",
        "--database",
        database_arg,
        "--index-dir",
        index_dir_arg,
    ])?;
    persist_json_artifact(&format!("bka39_index_warm_{side}"), &report)?;
    ensure_equal(
        &report.pointer("/data/status").and_then(JsonValue::as_str),
        &Some("success"),
        &format!("{side} index warm status"),
    )?;
    ensure_equal(
        &report.pointer("/data/dry_run").and_then(JsonValue::as_bool),
        &Some(false),
        &format!("{side} index warm actually wrote an index"),
    )?;
    let documents_total = report
        .pointer("/data/documents_total")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("{side} index warm report has no documents_total"))?;
    ensure(
        documents_total > 0,
        format!(
            "{side} index warm published a NON-EMPTY index (documents_total was \
             {documents_total}, which would leave the pack on the whole-corpus fallback this \
             warm exists to avoid)"
        ),
    )?;
    // Printed, not only asserted and persisted. A pass here only means something if the two
    // counts were actually observed: a warm that indexed the wrong corpus would put both
    // sides back on the fallback, and the test would then pass for the OLD reason while
    // looking like it passed for the new one. The JSON artifact lands on whichever machine
    // ran the test, so stdout is the only copy a remote run brings back.
    // The BREAKDOWN, not just the total. A first run reported `3` for a workspace seeded
    // with 4 memories and the total alone could not say why: two of the four seeds are
    // `procedural`, which the rebuild counts under rules_indexed rather than
    // memories_indexed, and a sealed memory is skipped outright
    // (src/core/index.rs:4196). The JSON artifact above carries all of this but it stays
    // on whichever machine ran the test, so a remote run brings back only what is printed.
    let part = |key: &str| -> i64 {
        report
            .pointer(&format!("/data/{key}"))
            .and_then(JsonValue::as_i64)
            .unwrap_or(-1)
    };
    eprintln!(
        "[bd-bka39] {side} warm index published {documents_total} documents \
         (memories={} sessions={} artifacts={} rules={} evidence={}; -1 means the field \
         was absent)",
        part("memories_indexed"),
        part("sessions_indexed"),
        part("artifacts_indexed"),
        part("rules_indexed"),
        part("evidence_indexed"),
    );
    Ok(documents_total)
}

/// bd-64w73 experiment 1: is `ee index rebuild` DETERMINISTIC?
///
/// Two indexes built from three identical documents score lexical relevance 4.1e-5 apart.
/// Five explanations are eliminated (embedding backend by measurement; workspace path,
/// tags, insertion order and searchable body by reading), and the remaining question
/// splits cleanly in half:
///
///   if two independent builds OF THE SAME STORE score identically, the nondeterminism is
///     RESTORE-SPECIFIC and the search moves to what restore changes about a document;
///   if they differ, index BUILDING is nondeterministic, restore is irrelevant to the
///     delta, and the parent test could never have held that assertion.
///
/// This removes restore as a variable entirely: one workspace, one database, one set of
/// rows, two index directories, two packs. Anything that differs is attributable to the
/// build (or to scoring over it) and to nothing else.
///
/// Pinned to `lexical_only --strict-source-mode` for the same reason the round-trip packs
/// are: `model_registry` is `rediscover_on_restore`, so the vector tier is a legitimately
/// varying input, and strict makes an unavailable tier FAIL rather than silently fall back.
#[test]
fn two_index_builds_of_one_store_score_identically() -> TestResult {
    let _trace = test_tracing::init_test_tracing("bd-64w73", "two_index_builds_of_one_store");
    let staging = tempfile::Builder::new()
        .prefix("ee-64w73-determinism-")
        .tempdir()
        .map_err(|error| format!("create temp dir: {error}"))?;
    let workspace = staging.path().join("ws");
    fs::create_dir_all(&workspace).map_err(|error| format!("mkdir ws: {error}"))?;
    let workspace_arg = workspace.to_string_lossy().into_owned();

    run_ee(&["--workspace", &workspace_arg, "--json", "init"])?;

    // The same three seeds the round-trip test uses, so a difference here is comparable to
    // the difference there. Seed 0's content IS the query, as it is there.
    for (level, kind, content) in [
        ("procedural", "rule", CONTEXT_QUERY),
        (
            "semantic",
            "fact",
            "The index lives under the workspace store.",
        ),
        (
            "episodic",
            "note",
            "Checked the release gate before publishing.",
        ),
    ] {
        run_ee(&[
            "remember",
            content,
            "--level",
            level,
            "--kind",
            kind,
            "--workspace",
            &workspace_arg,
            "--json",
        ])?;
    }

    let db = workspace.join(".ee").join("ee.db");
    let db_arg = db.to_string_lossy().into_owned();
    let mut packs = Vec::new();
    let mut counts = Vec::new();
    for round in ["first", "second"] {
        let index_dir = staging.path().join(format!("{round}-index"));
        let index_arg = index_dir.to_string_lossy().into_owned();
        // A SEPARATE directory each time, so this is two independent publications of the
        // same rows rather than one index read twice.
        counts.push(warm_published_index(
            &workspace_arg,
            &db_arg,
            &index_arg,
            round,
        )?);
        let (pack, _raw) = run_ee_raw(&[
            "--workspace",
            &workspace_arg,
            "--json",
            "pack",
            CONTEXT_QUERY,
            "--database",
            &db_arg,
            "--index-dir",
            &index_arg,
            "--candidate-pool",
            "1",
            "--source-mode",
            "lexical_only",
            "--strict-source-mode",
            // PIN THE VALIDITY REFERENCE TIME (bd-64w73). Experiment 2 showed the wobble is
            // at QUERY time, not in index construction, and src/core/context.rs:1640 is a
            // wall-clock default:
            //
            //     context_validity_reference_time(options, &options.filters)
            //         .unwrap_or_else(Utc::now)
            //
            // so every pack evaluates validity against a DIFFERENT instant. That is
            // time-varying by construction, which is exactly the shape of a difference that
            // survives an identical index and an identical store.
            //
            // This is a PROBE as much as a fix: if pinning it makes two packs off one index
            // byte-identical, the mechanism is confirmed; if the delta survives, a seventh
            // hypothesis is eliminated and the cause is elsewhere in the query path. Applied
            // here first, and NOT yet to the round-trip test, so the answer arrives from the
            // test built to ask it.
            //
            // A fixed future instant rather than a captured `now`: these seeds carry no
            // valid_to, so 2030 includes all of them, and a literal keeps the test
            // reproducible instead of merely self-consistent within one run.
            "--as-of",
            "2030-01-01T00:00:00Z",
        ])?;
        packs.push(pack);
    }

    ensure_equal(
        &counts[1],
        &counts[0],
        "both builds of the same store indexed the same document count",
    )?;
    // EMPTY-WORLD GUARD. Two empty packs compare equal, so a query that retrieved nothing
    // would make this whole test vacuous -- the same hole the round-trip test had.
    let first_items = context_item_contents(&packs[0], "first pack")?;
    ensure(
        !first_items.is_empty(),
        format!(
            "first pack returned at least one item for {CONTEXT_QUERY:?} (it returned none, \
             so both packs would be empty and this comparison would prove nothing)"
        ),
    )?;

    // EXPERIMENT 2 (bd-64w73), and it is the half that localizes the defect. Pack the
    // FIRST index a second time -- same store, same index directory, same query, nothing
    // rebuilt. That separates the two places the wobble could live:
    //
    //   these two packs AGREE     -> scoring is deterministic given a fixed index, so the
    //                                nondeterminism is in index CONSTRUCTION (build time)
    //   these two packs DIFFER    -> scoring itself varies over an identical index, so it
    //                                is a QUERY-time effect and rebuilding is irrelevant
    //
    // Worth doing here rather than in a separate test because the index and the seeds are
    // already built: one extra pack buys the distinction. Compared EXACTLY -- no tolerance
    // -- because over one unchanged index there is no legitimate source of drift, and
    // using the tolerance here would hide precisely what the experiment asks.
    let first_index_arg = staging
        .path()
        .join("first-index")
        .to_string_lossy()
        .into_owned();
    let (repack, _raw) = run_ee_raw(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "pack",
        CONTEXT_QUERY,
        "--database",
        &db_arg,
        "--index-dir",
        &first_index_arg,
        "--candidate-pool",
        "1",
        "--source-mode",
        "lexical_only",
        "--strict-source-mode",
        // Same pinned instant as the two packs above; the whole point is that all three
        // evaluate validity against one reference time instead of three wall-clock reads.
        "--as-of",
        "2030-01-01T00:00:00Z",
    ])?;
    let ids = std::collections::BTreeSet::from([
        saved_pack_id(&packs[0])?,
        saved_pack_id(&packs[1])?,
        saved_pack_id(&repack)?,
    ]);
    ensure(ids.len() == 3, "independent writes reused a receipt")?;
    ensure_equal(
        &json_str(&packs[0], "/data/pack/hash", "original")?,
        &json_str(&repack, "/data/pack/hash", "repeat")?,
        "receipt allocation must not change a repeated pack hash",
    )?;
    let first = canonical_context_stdout(packs[0].clone())?;
    let repacked = canonical_context_stdout(repack.clone())?;
    let scoring_is_deterministic = first == repacked;
    // The branches below were written while `--as-of` was unpinned, when a same-index
    // disagreement was the open question. With the reference time pinned there is no
    // disagreement left to localize, so the old "the wobble is in index CONSTRUCTION"
    // wording became FALSE the moment this started passing -- it reported a wobble that
    // no longer exists. Replaced with what each outcome now means.
    eprintln!(
        "[bd-64w73] two packs off ONE index with a pinned --as-of are {}{}",
        if scoring_is_deterministic {
            "IDENTICAL"
        } else {
            "DIFFERENT"
        },
        if scoring_is_deterministic {
            " -- as expected once the wall-clock reference time is removed"
        } else {
            " -- UNEXPECTED: a pinned reference time should make these exact, so a \
             second cause is present and the time hypothesis is incomplete"
        }
    );
    ensure(
        scoring_is_deterministic,
        format!(
            "packing the SAME index twice must be byte-identical; it is not, which means \
             scoring is nondeterministic at query time and bd-64w73's cause is NOT index \
             construction. first={} bytes, repack={} bytes",
            first.len(),
            repacked.len()
        ),
    )?;

    let second = canonical_context_stdout(packs[1].clone())?;
    ensure_context_json_bytes_equal(
        &packs[1],
        &packs[0],
        &second,
        &first,
        "two independent index builds of ONE store produce byte-identical packs",
    )
}

fn saved_pack_id(value: &JsonValue) -> Result<&str, String> {
    let id = json_str(value, "/data/ledgerPackId", "committed pack")?;
    ensure(
        id.parse::<ee::models::PackId>().is_ok(),
        "invalid ledger receipt",
    )?;
    Ok(id)
}

fn canonical_context_stdout(mut value: JsonValue) -> Result<Vec<u8>, String> {
    if !ee::obs::normalize_pack_slo_measurements(&mut value)? {
        return Err("backup context output missing producer SLO measurements".to_owned());
    }
    // Each successful write has its own receipt. Check it at the call site
    // before comparing the actual selection across independent invocations.
    remove_json_pointer(&mut value, "/data/ledgerPackId");
    // A side-path restore is a new store. Trust is deliberately capped at the
    // transport boundary, index publication may select a different available
    // embedding backend, and graph source generations are store-local. Those
    // values legitimately change the rendered text/hash and degradation prose;
    // the stable selection, provenance, explanations, and pack structure must
    // still match.
    // bd-bka39: /data/pack/advisoryBanner is `degraded` IN SUMMARY FORM, so excluding the
    // array while keeping the banner left the volatile channel leaking through a derived
    // field. src/output/mod.rs:4250 writes the banner's `degradationCount` straight from
    // `banner.degradation_count`, and its `summary` prose enumerates the same signals. A run
    // with the corrected diff reporter (12e7ac527) showed exactly that:
    //
    //     /data/pack/advisoryBanner/degradationCount   expected 4, got 3
    //     /data/pack/advisoryBanner/summary            prose enumerating those signals
    //
    // 4 vs 3 degradations is precisely the difference the list below exists to tolerate --
    // the restored store has no published index (backup.rs:1963 marks it
    // derived_rebuildable / rebuild_on_restore), so it retrieves differently and reports a
    // different degradation set. Adding the banner finishes that decision rather than
    // loosening it.
    //
    // THAT PREMISE IS NOW WEAKER. `warm_published_index` publishes a real index on BOTH
    // sides before either pack, so "the restored store has no published index" no longer
    // describes the run -- and MEASURED on 2026-10-08 (base f5307a005), warming equalized
    // the degradation sets outright: both stores reported exactly
    // [graph_ppr_snapshot_stale, pack_assembly_elapsed_over_budget,
    // global_lane_migration_required]. The 4-vs-3 difference the banner exclusion was
    // added for no longer occurs. The exclusions above are therefore candidates for
    // removal, one pointer at a time, each with its own run -- which is how the banner leak
    // was found and is not something to shortcut by deleting the list wholesale.
    //
    // THE TWO snapshotIdentity POINTERS BELOW ARE A DIFFERENT CASE, and they are excluded
    // on a NAMED mechanism rather than on tolerance.
    //
    // That same run reached the byte comparison for the first time. Only SEVEN pointers
    // differed, and two of them were
    //     /data/pack/snapshotIdentity/components/request
    //     /data/pack/snapshotIdentity/digest
    //
    // src/core/context.rs:9084-9130 lists every input to the request digest: query,
    // profile, budget.max_tokens, output.profile, output.resource_profile, five output
    // booleans, task_lens, task_paths, and `read_snapshot_generation`. NO workspace or
    // database path is hashed -- I assumed one was and was wrong. Every other input is
    // identical here by construction, because both packs run the same CLI arguments with
    // the same query. So by elimination the differing input is the snapshot GENERATION,
    // which is store-local: `workspace_generations` is one of the tables backup.rs:1957
    // marks derived_rebuildable / rebuild_on_restore, so a restore is DESIGNED not to carry
    // the counter across. Asserting byte-identity over it cannot hold, for a structural
    // reason that has nothing to do with retrieval.
    //
    // `digest` follows because the composite hashes the tagged component digests
    // (context.rs:9257), so it cannot match while `request` does not.
    //
    // NARROWED, NOT BLANKETED. Only those two pointers are removed. The other SIX
    // components -- reference_time, quality_scoring, items, omitted, degraded,
    // coordination, rendered_text -- stay under full byte comparison, and all of them
    // matched in that run. Excluding `/data/pack/snapshotIdentity` wholesale would have
    // thrown away seven working checks to tolerate one counter.
    //
    // WHAT EXCLUDING `digest` DOES COST, since it is a composite: the schema tag
    // (PACK_HASH_INPUT_SCHEMA_V4) and the conditional inclusion of `omitted` under
    // include_skipped are hashed into the composite and nowhere else, so those two inputs
    // are no longer compared. The eight component digests themselves still are. Recorded
    // here rather than discovered later.
    //
    // The guard below asserts the component SET, because a future change that dropped
    // components entirely would otherwise make this narrowing pass on nothing.
    for pointer in [
        "/data/pack/snapshotIdentity/components/request",
        "/data/pack/snapshotIdentity/components/storeScopes",
        "/data/pack/snapshotIdentity/digest",
        // DIGESTS OVER A TOLERATED VALUE (bd-64w73). These two hash score-bearing content
        // -- `items` covers the item scores, `renderedText` covers the why text, which
        // embeds relevance rounded to four decimals. Index rebuild is nondeterministic at
        // 1.9e-5 (measured: two builds of ONE store, same rows, no restore involved), and
        // once the underlying number is tolerated within PACK_SCORE_TOLERANCE, a DIGEST of it cannot be
        // asserted: a hash has no tolerance, so it converts a permitted wobble into a hard
        // failure.
        //
        // WHAT IS LOST, and where it is still covered: the `items` digest also covered item
        // CONTENT, which `context_item_contents` compares directly and exactly a few lines
        // below -- so content changes are still caught, by a check that reports WHICH item
        // changed instead of only that some hash moved. The `renderedText` digest covered
        // the why text, which is normalized and compared below rather than dropped.
        // The other five components stay under full byte comparison and are guarded.
        // items and renderedText WERE excluded here. Both were digests over score-bearing
        // content, and a hash has no tolerance, so while scores wobbled they converted a
        // permitted drift into a hard failure. The wobble is gone -- it was the pack's
        // wall-clock validity reference time, now pinned with `--as-of` -- and the scores
        // compare EXACTLY at PACK_SCORE_TOLERANCE = 0.0. A digest over exact content is
        // itself exact, so both are back under full comparison. Restoring them matters:
        // `items` is the only check that covers the item digest at all.
        "/data/degraded",
        "/degraded",
        "/data/pack/advisoryBanner",
        "/data/embed_backend",
        "/data/pack/hash",
        "/data/pack/text",
    ] {
        remove_json_pointer(&mut value, pointer);
    }
    // `why` WAS normalized here (bd-64w73): its text renders relevance to four decimals,
    // and a 1.9e-5 score wobble was enough to flip the last digit (0.4000 vs 0.3999), so
    // the parenthetical was replaced with "(scores normalized)". That is no longer needed.
    // The wobble was the pack's wall-clock validity reference time, now pinned with
    // `--as-of`, and the scores compare EXACTLY at PACK_SCORE_TOLERANCE = 0.0. A rendering
    // of an exact number is exact, so the full why text -- prose, matched content,
    // retrieval path AND the rendered scores -- is back under byte comparison.
    //
    // `why_normalization_drops_the_numbers_and_keeps_the_retrieval_path` is removed with
    // it: a control for a normalizer that no longer exists would pass while testing
    // nothing, which is the exact failure mode this file has now hit twice.
    // THE SURVIVING COMPONENTS MUST STILL BE THERE. Removing `components/request` and
    // `digest` is only safe while the other six components remain under comparison; if a
    // future change stopped emitting `snapshotIdentity/components` at all, every remaining
    // check inside it would silently disappear and this canonicalizer would compare two
    // objects that no longer carry a pack identity. Asserting the key set turns that into a
    // failure instead of a quieter pass. Measured 2026-10-08: these six matched byte-for-byte
    // across source and restored while `request` and `digest` did not.
    let components = value
        .pointer("/data/pack/snapshotIdentity/components")
        .and_then(JsonValue::as_object)
        .ok_or_else(|| {
            "backup context output has no /data/pack/snapshotIdentity/components object, so \
             the two pointers excluded above would be hiding the absence of the whole pack \
             identity rather than tolerating a store-local generation counter"
                .to_owned()
        })?;
    // CAMEL CASE, copied from the serializer rather than from the Rust struct.
    // src/output/mod.rs:2990-2997 writes these keys literally:
    //     request, referenceTime, qualityScoring, items, omitted, degraded,
    //     coordination, renderedText
    // I first wrote the struct's snake_case field names here, and the guard then failed on
    // the first run that ever reached it -- correctly, but for my reason rather than a
    // product one. The unit test did not catch it because I had invented its fixture with
    // snake_case keys, so it validated the guard against a document shape that does not
    // exist. The fixture below now uses the serialized names.
    // SEVEN: every component except `request`, which alone stays excluded because it
    // carries a store-local snapshot generation.
    //
    // This list has now been wrong in BOTH directions, from the same cause. 72527d90a
    // excluded `items` and `renderedText` and left the list at seven, so the guard demanded
    // components the canonicalizer had just removed. f808106e2 un-excluded them and left
    // the list at five, so the guard stopped checking two components that are compared
    // again. Three places encode one fact -- this list, the exclusion list above, and the
    // control test's absent/present assertions -- and a change to any one of them is a
    // change to all three. Adjacency is not enough on its own; that is what the control
    // exists for.
    for required in [
        "referenceTime",
        "qualityScoring",
        "items",
        "omitted",
        "degraded",
        "coordination",
        "renderedText",
    ] {
        if !components.contains_key(required) {
            return Err(format!(
                "snapshotIdentity component {required:?} is missing; the request/digest \
                 exclusions are only narrow because the remaining components stay compared"
            ));
        }
    }
    if let Some(items) = value
        .pointer_mut("/data/pack/items")
        .and_then(JsonValue::as_array_mut)
    {
        for item in items {
            if let Some(object) = item.as_object_mut() {
                object.remove("trust");
            }
        }
    }
    serde_json::to_vec(&value).map_err(|error| format!("canonicalize context JSON: {error}"))
}

#[test]
fn context_comparison_requires_producer_slo() {
    let missing_slo = serde_json::json!({
        "schema": "ee.response.v2",
        "success": true,
        "data": {"pack": {"schema": "ee.pack.v2", "items": []}}
    });
    assert_eq!(
        canonical_context_stdout(missing_slo),
        Err("backup context output missing producer SLO measurements".to_owned())
    );
}

/// A valid SLO block, so a test can get PAST the early return and exercise what follows.
///
/// Thresholds satisfy `0 < target <= warning < failure` and the statuses agree with
/// elapsedMs, which `normalize_pack_slo_measurements` checks in that order
/// (src/obs/volatile_fields.rs:144-174).
fn slo_fixture() -> JsonValue {
    serde_json::json!({
        "schema": "ee.pack.slo.v1",
        "budgetClass": {
            "elapsedMsTarget": 1000,
            "elapsedMsWarning": 2000,
            "elapsedMsFailure": 3000
        },
        "actuals": {"elapsedMs": 500},
        "resourceStatus": "within_budget",
        "elapsedStatus": "within_budget",
        "status": "within_budget"
    })
}

#[test]
fn canonical_context_requires_the_snapshot_identity_components_it_does_not_exclude() -> TestResult {
    // POSITIVE CONTROL for the narrowing at canonical_context_stdout (bd-bka39). That
    // canonicalizer drops /data/pack/snapshotIdentity/components/request and .../digest
    // because they carry a store-local snapshot generation. The narrowing is only
    // defensible while the OTHER components stay compared, so losing them has to fail.
    // Without this test the guard would be a line nobody had seen fire.
    let identity_absent = serde_json::json!({
        "schema": "ee.response.v2",
        "success": true,
        "data": {"pack": {"schema": "ee.pack.v2", "items": [], "slo": slo_fixture()}}
    });
    let error = canonical_context_stdout(identity_absent)
        .err()
        .ok_or_else(|| "a pack with no snapshotIdentity must not canonicalize".to_owned())?;
    assert!(
        error.contains("snapshotIdentity/components"),
        "the error must name the missing object, got: {error}"
    );

    // And the twin hole: components PRESENT but one of the compared six removed. This is
    // the likelier regression -- a field quietly dropped from the envelope -- and the
    // object-level check above cannot see it.
    let mut one_missing = serde_json::json!({
        "schema": "ee.response.v2",
        "success": true,
        "data": {"pack": {
            "schema": "ee.pack.v2",
            "items": [],
            "slo": slo_fixture(),
            // Keys copied from the serializer at src/output/mod.rs:2990-2997, NOT from
            // the Rust struct. An invented snake_case fixture here is what let the guard's
            // camelCase bug reach a real run.
            "snapshotIdentity": {"components": {
                "request": "blake3:aaa",
                "storeScopes": "blake3:jjj",
                "referenceTime": "blake3:bbb",
                "qualityScoring": "blake3:ccc",
                "items": "blake3:ddd",
                "omitted": "blake3:eee",
                "degraded": "blake3:fff",
                "coordination": "blake3:ggg",
                "renderedText": "blake3:hhh"
            }, "digest": "blake3:iii"}
        }}
    });
    // All nine present: canonicalizes, and the store-local pointers are gone.
    let full = canonical_context_stdout(one_missing.clone())
        .map_err(|error| format!("a complete snapshotIdentity must canonicalize: {error}"))?;
    let rendered = String::from_utf8(full)
        .map_err(|error| format!("canonical bytes must be UTF-8: {error}"))?;
    for (digest, label) in [
        ("blake3:aaa", "request (store-local snapshot generation)"),
        (
            "blake3:jjj",
            "storeScopes (store-local filesystem address digest)",
        ),
        ("blake3:iii", "digest (composite of the above)"),
    ] {
        assert!(
            !rendered.contains(digest),
            "{label} must be excluded from the compared bytes: {rendered}"
        );
    }
    // And every still-compared component must SURVIVE, checked by value rather than by the
    // object merely existing -- an exclusion list that quietly swallowed everything would
    // otherwise look identical to a correct one.
    //
    // `items` and `renderedText` are in this list now, and that is the whole point of
    // editing this control: f808106e2 un-excluded them once the score wobble was fixed, and
    // this assertion is what fails if they are ever silently dropped again.
    for (digest, label) in [
        ("blake3:bbb", "referenceTime"),
        ("blake3:ccc", "qualityScoring"),
        ("blake3:ddd", "items"),
        ("blake3:eee", "omitted"),
        ("blake3:fff", "degraded"),
        ("blake3:ggg", "coordination"),
        ("blake3:hhh", "renderedText"),
    ] {
        assert!(
            rendered.contains(digest),
            "{label} must still be compared: {rendered}"
        );
    }

    // Dropping a STILL-REQUIRED component must fail and name it. This used `items` until
    // 72527d90a excluded that one; a control asserting a now-excluded component would have
    // passed while testing nothing.
    one_missing
        .pointer_mut("/data/pack/snapshotIdentity/components")
        .and_then(JsonValue::as_object_mut)
        .ok_or_else(|| "snapshot identity fixture missing components object".to_owned())?
        .remove("qualityScoring");
    let error = canonical_context_stdout(one_missing)
        .err()
        .ok_or_else(|| "dropping a compared component must fail".to_owned())?;
    assert!(
        error.contains("\"qualityScoring\""),
        "the error must name the dropped component, got: {error}"
    );
    Ok(())
}

fn json_str<'a>(value: &'a JsonValue, pointer: &str, context: &str) -> Result<&'a str, String> {
    value
        .pointer(pointer)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("{context}: missing string at {pointer}"))
}

fn json_u64(value: &JsonValue, pointer: &str, context: &str) -> Result<u64, String> {
    value
        .pointer(pointer)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("{context}: missing integer at {pointer}"))
}

fn context_item_contents(report: &JsonValue, context: &str) -> Result<Vec<String>, String> {
    report
        .pointer("/data/pack/items")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("{context}: missing context pack items"))?
        .iter()
        .map(|item| {
            item.pointer("/content")
                .and_then(JsonValue::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("{context}: item missing content"))
        })
        .collect()
}

fn enable_ppr_context_feature(workspace_path: &Path) -> TestResult {
    let metadata_dir = workspace_path.join(".ee");
    fs::create_dir_all(&metadata_dir)
        .map_err(|error| format!("create PPR fixture config dir: {error}"))?;
    fs::write(
        metadata_dir.join("config.toml"),
        "[graph.feature.ppr]\nenabled = true\n",
    )
    .map_err(|error| format!("write PPR fixture config: {error}"))
}

fn artifact_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("e2e_backup_restore_roundtrip_artifacts")
}

fn persist_json_artifact(name: &str, value: &JsonValue) -> TestResult {
    trace_backup_restore_roundtrip("persistence", 0, &[]);
    let dir = artifact_dir();
    fs::create_dir_all(&dir).map_err(|error| format!("mkdir artifact dir: {error}"))?;
    let path = dir.join(format!("{name}.json"));
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("render artifact {name}: {error}"))?;
    bytes.push(b'\n');
    fs::write(&path, bytes).map_err(|error| format!("write artifact {}: {error}", path.display()))
}

fn read_jsonl_records(path: &Path) -> Result<Vec<JsonValue>, String> {
    let input = fs::read_to_string(path)
        .map_err(|error| format!("read JSONL {}: {error}", path.display()))?;
    input
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(serde_json::from_str::<JsonValue>(trimmed).map_err(|error| {
                    format!("parse JSONL {} line {}: {error}", path.display(), index + 1)
                }))
            }
        })
        .collect()
}

fn records_with_schema(records: &[JsonValue], schema: &str) -> Vec<JsonValue> {
    records
        .iter()
        .filter(|record| record.get("schema").and_then(JsonValue::as_str) == Some(schema))
        .cloned()
        .collect()
}

fn ensure_memory_records_include_graph_fields(records: &[JsonValue], context: &str) -> TestResult {
    let memories = records_with_schema(records, "ee.export.memory.v1");
    ensure(
        !memories.is_empty(),
        format!("{context}: no memory records"),
    )?;
    let mut observed_fields = std::collections::BTreeSet::new();
    for record in &memories {
        let memory_id = record
            .get("memory_id")
            .and_then(JsonValue::as_str)
            .unwrap_or("<missing-memory-id>");
        for field in JSONL_GRAPH_FIELDS {
            let Some(value) = record.get(*field) else {
                if *field == "k_truss_max" {
                    continue;
                }
                return Err(format!(
                    "{context}: memory {memory_id} missing graph-derived field {field}"
                ));
            };
            observed_fields.insert(*field);
            let valid_type = if *field == "articulation_point" {
                value.as_bool().is_some()
            } else {
                value.is_number()
            };
            ensure(
                valid_type,
                format!(
                    "{context}: memory {memory_id} graph-derived field {field} has invalid type: {value}"
                ),
            )?;
        }
    }
    for field in JSONL_GRAPH_FIELDS {
        ensure(
            observed_fields.contains(field),
            format!("{context}: no memory carried evidence-backed graph field {field}"),
        )?;
    }
    Ok(())
}

fn normalized_records_with_schema(
    records: &[JsonValue],
    schema: &str,
    ignored_fields: &[&str],
) -> Vec<JsonValue> {
    let mut normalized = records_with_schema(records, schema)
        .into_iter()
        .map(|mut record| {
            if let JsonValue::Object(object) = &mut record {
                for field in ignored_fields {
                    object.remove(*field);
                }
            }
            record
        })
        .collect::<Vec<_>>();
    normalized.sort_by_key(JsonValue::to_string);
    normalized
}

fn records_path_from_report(report: &JsonValue, context: &str) -> Result<PathBuf, String> {
    json_str(report, "/data/recordsPath", context).map(PathBuf::from)
}

fn workspace_id_from_db(conn: &DbConnection, workspace_path: &Path) -> Result<String, String> {
    let canonical = workspace_path
        .canonicalize()
        .unwrap_or_else(|_| workspace_path.to_path_buf());
    let path_str = canonical.to_string_lossy().into_owned();
    if let Some(workspace) = conn
        .get_workspace_by_path(&path_str)
        .map_err(|error| format!("get_workspace_by_path: {error}"))?
    {
        return Ok(workspace.id);
    }
    // Fall back to whichever workspace lives in the DB; backup/restore both
    // emit at most one workspace row.
    let workspaces = conn
        .list_workspaces()
        .map_err(|error| format!("list_workspaces: {error}"))?;
    workspaces
        .into_iter()
        .next()
        .map(|w| w.id)
        .ok_or_else(|| "no workspace row present in database".to_owned())
}

/// Memory fields that must survive authenticated, unredacted backup recovery,
/// including the original chronology, provenance and trust decisions. The
/// recovery audit is separate evidence and must not rewrite these fields.
#[derive(Clone, Debug, PartialEq)]
struct MemoryContent {
    level: String,
    kind: String,
    content: String,
    confidence_milli: i64, // milli units to compare floats deterministically
    utility_milli: i64,
    importance_milli: i64,
    created_at: String,
    updated_at: String,
    provenance_uri: Option<String>,
    trust_class: String,
    trust_subclass: Option<String>,
    tombstoned: bool,
    tombstoned_at: Option<String>,
    valid_from: Option<String>,
    valid_to: Option<String>,
}

fn milli(value: f32) -> i64 {
    (f64::from(value) * 1000.0).round() as i64
}

impl From<&StoredMemory> for MemoryContent {
    fn from(memory: &StoredMemory) -> Self {
        Self {
            level: memory.level.clone(),
            kind: memory.kind.clone(),
            content: memory.content.clone(),
            confidence_milli: milli(memory.confidence),
            utility_milli: milli(memory.utility),
            importance_milli: milli(memory.importance),
            created_at: memory.created_at.clone(),
            updated_at: memory.updated_at.clone(),
            provenance_uri: memory.provenance_uri.clone(),
            trust_class: memory.trust_class.clone(),
            trust_subclass: memory.trust_subclass.clone(),
            tombstoned: memory.tombstoned_at.is_some(),
            tombstoned_at: memory.tombstoned_at.clone(),
            valid_from: memory.valid_from.clone(),
            valid_to: memory.valid_to.clone(),
        }
    }
}

fn memory_with_tags(
    conn: &DbConnection,
    memory: &StoredMemory,
) -> Result<(MemoryContent, Vec<String>), String> {
    let tags = conn
        .get_memory_tags(&memory.id)
        .map_err(|error| format!("get_memory_tags({}): {error}", memory.id))?;
    Ok((MemoryContent::from(memory), tags))
}

#[test]
fn backup_verify_rejects_modified_inventory_with_nonzero_exit() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().join("workspace");
    fs::create_dir(&workspace).map_err(|error| error.to_string())?;
    let ws = workspace.to_string_lossy();
    run_ee(&["init", "--workspace", &ws, "--json"])?;
    run_ee(&[
        "remember",
        "Keep release verification evidence.",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let created = run_ee(&[
        "backup",
        "create",
        "--include-graph-cache=false",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let backup_path = json_str(&created, "/data/backupPath", "created backup")?;
    let verified = run_ee(&[
        "backup",
        "verify",
        backup_path,
        "--workspace",
        &ws,
        "--json",
    ])?;
    ensure_equal(
        &verified.pointer("/data/status").and_then(JsonValue::as_str),
        &Some("verified"),
        "unaltered signed backup passes public verification",
    )?;
    let manifest_path = Path::new(backup_path).join("manifest.json");
    let mut manifest: JsonValue =
        serde_json::from_slice(&fs::read(&manifest_path).map_err(|error| error.to_string())?)
            .map_err(|error| error.to_string())?;
    manifest["artifacts"] = serde_json::json!([]);
    fs::write(
        &manifest_path,
        serde_json::to_vec(&manifest).map_err(|error| error.to_string())?,
    )
    .map_err(|error| error.to_string())?;
    let rejected = Command::new(ee_bin())
        .args([
            "backup",
            "verify",
            backup_path,
            "--workspace",
            &ws,
            "--json",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    eprintln!(
        "verify stdout: {}\nverify stderr: {}",
        String::from_utf8_lossy(&rejected.stdout),
        String::from_utf8_lossy(&rejected.stderr)
    );
    ensure_equal(
        &rejected.status.code(),
        &Some(5),
        "invalid inventory must fail shell verification",
    )?;
    let report: JsonValue =
        serde_json::from_slice(&rejected.stdout).map_err(|error| error.to_string())?;
    ensure_equal(
        &report["success"].as_bool(),
        &Some(false),
        "failed verification envelope",
    )?;
    ensure_equal(
        &report.pointer("/data/status").and_then(JsonValue::as_str),
        &Some("failed"),
        "failed verification status",
    )?;
    ensure(
        report
            .pointer("/data/issues")
            .and_then(JsonValue::as_array)
            .is_some_and(|issues| {
                issues
                    .iter()
                    .any(|issue| issue["code"] == "manifest_authentication_failed")
            }),
        "public verification reports the manifest authentication defect",
    )?;
    let side_path = tempdir.path().join("rejected-restore");
    let restored = Command::new(ee_bin())
        .args([
            "backup",
            "restore",
            backup_path,
            "--side-path",
            &side_path.to_string_lossy(),
            "--workspace",
            &ws,
            "--json",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    eprintln!(
        "restore stdout: {}\nrestore stderr: {}",
        String::from_utf8_lossy(&restored.stdout),
        String::from_utf8_lossy(&restored.stderr)
    );
    ensure_equal(
        &restored.status.code(),
        &Some(5),
        "invalid inventory must fail restore",
    )?;
    ensure(
        !side_path.exists(),
        "rejected restore must not create its destination",
    )
}

#[test]
fn backup_verify_and_restore_reject_real_store_tamper_matrix() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().join("workspace");
    fs::create_dir(&workspace).map_err(|error| error.to_string())?;
    let ws = workspace.to_string_lossy().into_owned();
    run_ee(&["init", "--workspace", &ws, "--json"])?;
    run_ee(&[
        "remember",
        "Keep release verification evidence.",
        "--workspace",
        &ws,
        "--json",
    ])?;
    run_ee(&[
        "remember",
        "Second memory so records.jsonl has more than one body line.",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let created = run_ee(&[
        "backup",
        "create",
        "--include-graph-cache=false",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let original_backup = PathBuf::from(json_str(&created, "/data/backupPath", "created backup")?);
    let other = tempdir.path().join("other-workspace");
    fs::create_dir(&other).map_err(|error| error.to_string())?;
    let other_ws = other.to_string_lossy().into_owned();
    run_ee(&["init", "--workspace", &other_ws, "--json"])?;

    struct Case {
        name: &'static str,
        expected_code: &'static str,
        verify_workspace: String,
        tamper: fn(&Path) -> Result<(), String>,
    }

    let cases = [
        Case {
            name: "missing-records",
            expected_code: "artifact_missing",
            verify_workspace: ws.clone(),
            tamper: |backup| {
                fs::remove_file(backup.join("records.jsonl"))
                    .map_err(|error| format!("remove records.jsonl: {error}"))
            },
        },
        Case {
            name: "truncated-records",
            expected_code: "artifact_size_mismatch",
            verify_workspace: ws.clone(),
            tamper: |backup| {
                let path = backup.join("records.jsonl");
                let bytes = fs::read(&path).map_err(|error| format!("read records: {error}"))?;
                ensure(bytes.len() > 16, "records.jsonl too small to truncate")?;
                fs::write(&path, &bytes[..bytes.len() / 2])
                    .map_err(|error| format!("truncate records: {error}"))
            },
        },
        Case {
            name: "substituted-records",
            expected_code: "artifact_hash_mismatch",
            verify_workspace: ws.clone(),
            tamper: |backup| {
                let path = backup.join("records.jsonl");
                let mut bytes =
                    fs::read(&path).map_err(|error| format!("read records: {error}"))?;
                let last = bytes
                    .last_mut()
                    .ok_or_else(|| "records.jsonl is empty".to_owned())?;
                *last ^= 0x5a;
                fs::write(&path, bytes).map_err(|error| format!("substitute records: {error}"))
            },
        },
        Case {
            name: "reordered-records",
            expected_code: "artifact_hash_mismatch",
            verify_workspace: ws.clone(),
            tamper: |backup| {
                let path = backup.join("records.jsonl");
                let text = fs::read_to_string(&path)
                    .map_err(|error| format!("read records text: {error}"))?;
                let mut lines: Vec<&str> = text.lines().collect();
                ensure(
                    lines.len() >= 2,
                    "records.jsonl must have at least two lines to reorder",
                )?;
                lines.swap(0, 1);
                let mut reordered = lines.join("\n");
                if text.ends_with('\n') {
                    reordered.push('\n');
                }
                fs::write(&path, reordered).map_err(|error| format!("reorder records: {error}"))
            },
        },
        Case {
            name: "wrong-workspace",
            expected_code: "manifest_authentication_failed",
            verify_workspace: other_ws,
            tamper: |_| Ok(()),
        },
    ];

    for case in cases {
        let backup = tempdir.path().join(case.name);
        copy_backup_tree(&original_backup, &backup)?;
        (case.tamper)(&backup)?;
        let backup_arg = backup.to_string_lossy().into_owned();
        let verified = run_ee_output(&[
            "backup",
            "verify",
            &backup_arg,
            "--workspace",
            &case.verify_workspace,
            "--json",
        ])?;
        ensure_equal(
            &verified.status.code(),
            &Some(5),
            &format!("{} verify exit", case.name),
        )?;
        let report: JsonValue = serde_json::from_slice(&verified.stdout).map_err(|error| {
            format!(
                "{} verify JSON: {error}\n{}",
                case.name,
                String::from_utf8_lossy(&verified.stdout)
            )
        })?;
        ensure_equal(
            &report["success"].as_bool(),
            &Some(false),
            &format!("{} verify envelope", case.name),
        )?;
        let codes = verify_issue_codes(&report);
        ensure(
            codes.iter().any(|code| {
                if case.expected_code == "manifest_authentication_failed" {
                    code.starts_with("manifest_authentication")
                } else {
                    code == case.expected_code
                }
            }),
            format!(
                "{} expected issue {}, got {codes:?}",
                case.name, case.expected_code
            ),
        )?;
        let side_path = tempdir.path().join(format!("{}-restore", case.name));
        let restored = run_ee_output(&[
            "backup",
            "restore",
            &backup_arg,
            "--side-path",
            &side_path.to_string_lossy(),
            "--workspace",
            &case.verify_workspace,
            "--json",
        ])?;
        ensure(
            restored.status.code() != Some(0),
            format!("{} restore must fail", case.name),
        )?;
        ensure(
            !side_path.exists(),
            format!("{} restore must not create its destination", case.name),
        )?;
    }
    Ok(())
}

#[test]
fn backup_list_does_not_accept_create_staging_debris() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().join("workspace");
    fs::create_dir(&workspace).map_err(|error| error.to_string())?;
    let backup_dir = tempdir.path().join("backups");
    let ws = workspace.to_string_lossy().into_owned();
    let backup_dir_arg = backup_dir.to_string_lossy().into_owned();
    run_ee(&["init", "--workspace", &ws, "--json"])?;
    run_ee(&[
        "remember",
        "Atomic create must not list unpublished staging.",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let created = run_ee(&[
        "backup",
        "create",
        "--include-graph-cache=false",
        "--output-dir",
        &backup_dir_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;
    let backup_id = json_str(&created, "/data/backupId", "created backup")?;
    let backup_path = PathBuf::from(json_str(&created, "/data/backupPath", "created backup")?);
    let debris = backup_dir.join(".ee-backup-debris-fixture");
    copy_backup_tree(&backup_path, &debris)?;
    ensure(
        debris.join("manifest.json").is_file(),
        "planted staging debris has a complete manifest",
    )?;
    let listed = run_ee(&[
        "backup",
        "list",
        "--output-dir",
        &backup_dir_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;
    let backups = listed
        .pointer("/data/backups")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "backup list missing data.backups".to_owned())?;
    ensure_equal(
        &backups.len(),
        &1usize,
        "list accepts only the published backup",
    )?;
    let listed_backup = backups
        .first()
        .ok_or_else(|| "backup list missing published entry".to_owned())?;
    ensure_equal(
        &listed_backup.get("backupId").and_then(JsonValue::as_str),
        &Some(backup_id),
        "listed backup id",
    )?;
    let listed_path = listed_backup
        .get("backupPath")
        .and_then(JsonValue::as_str)
        .unwrap_or_default();
    ensure(
        !listed_path.contains(".ee-backup-"),
        format!("list accepted staging path {listed_path}"),
    )?;
    let names: Vec<_> = fs::read_dir(&backup_dir)
        .map_err(|error| error.to_string())?
        .map(|entry| entry.map(|entry| entry.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    ensure(
        names.iter().any(|name| name == ".ee-backup-debris-fixture"),
        "planted staging debris remains on disk",
    )?;
    Ok(())
}

#[test]
fn backup_restore_relative_destination_remains_addressable_from_other_directories() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let base = tempdir
        .path()
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let workspace = base.join("source");
    let elsewhere = base.join("elsewhere");
    fs::create_dir(&workspace).map_err(|error| error.to_string())?;
    fs::create_dir(&elsewhere).map_err(|error| error.to_string())?;
    let workspace_arg = workspace.to_string_lossy();
    let content = "The copper compass release must preserve authenticated recovery records.";

    // Change only child-process CWDs: process-wide chdir would race every
    // other test and could conceal the broken persisted workspace binding.
    let run = |cwd: &Path, args: &[&str]| -> Result<JsonValue, String> {
        let output = Command::new(ee_bin())
            .current_dir(cwd)
            .args(args)
            .env("EE_EMBED_DOWNLOAD", "off")
            .output()
            .map_err(|error| format!("spawn ee {args:?} in {}: {error}", cwd.display()))?;
        if !output.status.success() {
            return Err(format!(
                "ee {args:?} in {} failed (exit {:?})\nstdout:\n{}\nstderr:\n{}",
                cwd.display(),
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            ));
        }
        serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("parse ee {args:?} response: {error}"))
    };

    run(&base, &["init", "--workspace", &workspace_arg, "--json"])?;
    let remembered = run(
        &base,
        &[
            "remember",
            content,
            "--workspace",
            &workspace_arg,
            "--level",
            "semantic",
            "--kind",
            "fact",
            "--json",
        ],
    )?;
    let memory_id = json_str(&remembered, "/data/memory_id", "remember")?;
    let created = run(
        &base,
        &[
            "backup",
            "create",
            "--workspace",
            &workspace_arg,
            "--redaction",
            "none",
            "--include-graph-cache=false",
            "--json",
        ],
    )?;
    let archive = json_str(&created, "/data/backupPath", "backup create")?;
    let source_workspace_id = json_str(&created, "/data/workspaceId", "backup create")?;
    for (relative_side_path, side_path) in [
        (
            "missing-parent/nested/restored",
            base.join("missing-parent").join("nested").join("restored"),
        ),
        #[cfg(unix)]
        (
            "missing-detour/../canonical-parent/nested/restored",
            base.join("canonical-parent")
                .join("nested")
                .join("restored"),
        ),
    ] {
        let side_path_arg = side_path.to_string_lossy();
        ensure(
            !side_path.exists(),
            "relative restore destination starts absent",
        )?;
        let before_preview = workspace_file_digests(&base)?;
        let preview = run(
            &base,
            &[
                "backup",
                "restore",
                archive,
                "--workspace",
                &workspace_arg,
                "--side-path",
                relative_side_path,
                "--skip-graph-cache",
                "--dry-run",
                "--json",
            ],
        )?;
        let preview_path = PathBuf::from(json_str(&preview, "/data/sidePath", "restore preview")?);
        ensure(
            preview_path.is_absolute(),
            "restore preview reports an absolute destination",
        )?;
        #[cfg(unix)]
        ensure_equal(
            &preview_path,
            &base.join(relative_side_path),
            "preview anchors the path and preserves traversal through missing parents",
        )?;
        ensure_store_unchanged(
            "relative restore dry run",
            &before_preview,
            &workspace_file_digests(&base)?,
        )?;

        let restored = run(
            &base,
            &[
                "backup",
                "restore",
                archive,
                "--workspace",
                &workspace_arg,
                "--side-path",
                relative_side_path,
                "--skip-graph-cache",
                "--json",
            ],
        )?;
        ensure_equal(
            &preview_path
                .canonicalize()
                .map_err(|error| error.to_string())?,
            &side_path,
            "restore preview and execution address the same destination",
        )?;
        ensure_equal(
            &json_u64(&restored, "/data/counts/memoriesImported", "restore")?,
            &1,
            "relative restore imports its memory",
        )?;
        ensure_equal(
            &json_str(&restored, "/data/sidePath", "restore")?,
            &side_path_arg.as_ref(),
            "restore reports its canonical destination after creation",
        )?;
        let restored_database = side_path.join(".ee").join("ee.db");
        ensure_equal(
            &json_str(&restored, "/data/restoredDatabasePath", "restore")?,
            &restored_database.to_string_lossy().as_ref(),
            "restore reports its canonical database path",
        )?;
        let db = DbConnection::open_file_read_only(&restored_database)
            .map_err(|error| error.to_string())?;
        let workspaces = db.list_workspaces().map_err(|error| error.to_string())?;
        ensure_equal(
            &workspaces.len(),
            &1,
            "restore keeps one workspace identity",
        )?;
        let row = workspaces
            .first()
            .ok_or_else(|| "restored workspace missing".to_owned())?;
        ensure_equal(
            &row.path.as_str(),
            &side_path_arg.as_ref(),
            "stored canonical workspace path",
        )?;
        ensure_equal(
            &row.id.as_str(),
            &source_workspace_id,
            "restore preserves the source workspace id",
        )?;
        let memory = db
            .get_memory(memory_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "restored memory missing".to_owned())?;
        ensure_equal(
            &memory.content.as_str(),
            &content,
            "restored memory content",
        )?;
        db.close().map_err(|error| error.to_string())?;

        for (cwd, addressed_workspace) in [(&side_path, "."), (&elsewhere, side_path_arg.as_ref())]
        {
            let searched = run(
                cwd,
                &[
                    "search",
                    "copper compass release",
                    "--workspace",
                    addressed_workspace,
                    "--json",
                ],
            )?;
            let ids = searched
                .pointer("/data/results")
                .and_then(JsonValue::as_array)
                .ok_or_else(|| {
                    format!(
                        "search from {} has no results array: {searched}",
                        cwd.display()
                    )
                })?
                .iter()
                .filter_map(|hit| hit.get("docId").and_then(JsonValue::as_str))
                .collect::<Vec<_>>();
            ensure_equal(
                &ids,
                &vec![memory_id],
                "search retains the exact memory across working directories",
            )?;
        }
    }
    Ok(())
}

#[test]
fn backup_restore_roundtrips_pack_history_and_query_surfaces() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().join("workspace");
    let backup_dir = tempdir.path().join("backups");
    let side_path = tempdir.path().join("restored");
    fs::create_dir(&workspace).map_err(|error| error.to_string())?;
    let ws = workspace.to_string_lossy().into_owned();
    let backup_dir_arg = backup_dir.to_string_lossy().into_owned();
    let side_path_arg = side_path.to_string_lossy().into_owned();
    run_ee(&["init", "--workspace", &ws, "--json"])?;
    let remembered = run_ee(&[
        "remember",
        CONTEXT_QUERY,
        "--level",
        "procedural",
        "--kind",
        "rule",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let memory_id = json_str(&remembered, "/data/memory_id", "remember")?;
    run_ee(&[
        "remember",
        "FrankenSQLite is the durable source of truth.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let packed = run_ee(&["pack", CONTEXT_QUERY, "--workspace", &ws, "--json"])?;
    ensure_equal(
        &packed.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "source pack succeeded",
    )?;
    let original_id = saved_pack_id(&packed)?;
    let later = run_ee(&["pack", "FrankenSQLite", "--workspace", &ws, "--json"])?;
    let later_id = saved_pack_id(&later)?;
    ensure(original_id != later_id, "distinct backup receipts")?;
    let created = run_ee(&[
        "backup",
        "create",
        "--include-graph-cache=false",
        "--redaction",
        "none",
        "--output-dir",
        &backup_dir_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;
    let backup_id = json_str(&created, "/data/backupId", "created backup")?;
    let restored = run_ee(&[
        "backup",
        "restore",
        backup_id,
        "--output-dir",
        &backup_dir_arg,
        "--side-path",
        &side_path_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;
    ensure_equal(
        &restored
            .pointer("/data/counts/memoriesImported")
            .and_then(JsonValue::as_u64),
        &Some(2),
        "restored both memories",
    )?;
    let pack_records = restored
        .pointer("/data/counts/packHistoryRestored/records")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    ensure(
        pack_records >= 2,
        format!("expected restored pack history, got {pack_records} records"),
    )?;
    for (id, original) in [(original_id, &packed), (later_id, &later)] {
        let replay = run_ee(&[
            "pack",
            "replay",
            id,
            "--workspace",
            &side_path_arg,
            "--json",
        ])?;
        ensure(
            replay["data"]["pack"]["id"] == id
                && replay["data"]["pack"]["recordMetadataVerified"] == true
                && replay["data"]["pack"]["packHash"]
                    == json_str(original, "/data/pack/hash", "pack")?
                && replay["data"]["replay"]["status"] == "available",
            "private restore changed the original pack identity",
        )?;
        let expected = original["data"]["pack"]["items"]
            .as_array()
            .ok_or("pack items")?;
        let actual = replay["data"]["replay"]["selectedItems"]
            .as_array()
            .ok_or("replay items")?;
        ensure(
            !expected.is_empty() && actual.len() == expected.len(),
            "restored selection size",
        )?;
        for (item, saved) in expected.iter().zip(actual) {
            ensure(
                saved["memoryId"] == json_str(item, "/memoryId", "pack item")?
                    && saved["rank"] == json_u64(item, "/rank", "pack item")?
                    && saved["section"] == json_str(item, "/section", "pack item")?,
                "private restore changed an ordered selection",
            )?;
        }
    }
    let diff = run_ee(&[
        "pack",
        "diff",
        original_id,
        later_id,
        "--workspace",
        &side_path_arg,
        "--json",
    ])?;
    ensure(
        diff["data"]["packA"]["id"] == original_id
            && diff["data"]["packB"]["id"] == later_id
            && diff["data"]["diff"]["summary"]["replayable"] == true,
        "restored diff must compare both original receipts in order",
    )?;
    let searched = run_ee(&[
        "search",
        CONTEXT_QUERY,
        "--workspace",
        &side_path_arg,
        "--json",
    ])?;
    ensure_equal(
        &searched.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "restored search succeeded",
    )?;
    let why = run_ee(&["why", memory_id, "--workspace", &side_path_arg, "--json"])?;
    ensure_equal(
        &why.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "restored why succeeded",
    )?;
    let restored_pack = run_ee(&[
        "pack",
        CONTEXT_QUERY,
        "--workspace",
        &side_path_arg,
        "--json",
    ])?;
    ensure_equal(
        &restored_pack
            .pointer("/success")
            .and_then(JsonValue::as_bool),
        &Some(true),
        "restored pack succeeded",
    )?;
    Ok(())
}

#[test]
fn backup_restore_roundtrips_cli_families_and_redacts_secrets() -> TestResult {
    let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let workspace = tempdir.path().join("workspace");
    let backup_dir = tempdir.path().join("backups");
    let side_path = tempdir.path().join("restored");
    fs::create_dir(&workspace).map_err(|error| error.to_string())?;
    let ws = workspace.to_string_lossy().into_owned();
    let backup_dir_arg = backup_dir.to_string_lossy().into_owned();
    let side_path_arg = side_path.to_string_lossy().into_owned();
    run_ee(&["init", "--workspace", &ws, "--json"])?;
    let remembered = run_ee(&[
        "remember",
        CONTEXT_QUERY,
        "--level",
        "procedural",
        "--kind",
        "rule",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let memory_id = json_str(&remembered, "/data/memory_id", "remember rule")?;
    run_ee(&[
        "remember",
        "FrankenSQLite is the durable source of truth.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let secret_content = format!("Recover using {SECRET_CANARY}");
    run_ee(&[
        "remember",
        &secret_content,
        "--level",
        "semantic",
        "--kind",
        "note",
        "--allow-secret-mention",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let packed = run_ee(&["pack", CONTEXT_QUERY, "--workspace", &ws, "--json"])?;
    ensure_equal(
        &packed.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "source pack succeeded",
    )?;
    let outcome = run_ee(&[
        "outcome",
        memory_id,
        "--signal",
        "helpful",
        "--reason",
        "The release rule caught a clippy regression",
        "--workspace",
        &ws,
        "--json",
    ])?;
    ensure_equal(
        &outcome.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "source outcome succeeded",
    )?;
    let proposed = run_ee(&[
        "curate",
        "propose-derived",
        "--source-memory",
        memory_id,
        "--level",
        "semantic",
        "--kind",
        "insight",
        "--content",
        "Derived insight: format before release.",
        "--producer-kind",
        "e2e_test",
        "--workspace",
        &ws,
        "--json",
    ])?;
    ensure_equal(
        &proposed.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "source curate propose-derived succeeded",
    )?;
    let created = run_ee(&[
        "backup",
        "create",
        "--include-graph-cache=false",
        "--output-dir",
        &backup_dir_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;
    ensure(
        !created.to_string().contains(SECRET_CANARY),
        "backup create JSON leaked the secret canary",
    )?;
    let backup_id = json_str(&created, "/data/backupId", "created backup")?;
    let backup_path = PathBuf::from(json_str(&created, "/data/backupPath", "created backup")?);
    tree_must_not_contain(&backup_path, SECRET_CANARY)?;
    let restored = run_ee(&[
        "backup",
        "restore",
        backup_id,
        "--output-dir",
        &backup_dir_arg,
        "--side-path",
        &side_path_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;
    ensure(
        !restored.to_string().contains(SECRET_CANARY),
        "backup restore JSON leaked the secret canary",
    )?;
    ensure_equal(
        &restored
            .pointer("/data/counts/memoriesImported")
            .and_then(JsonValue::as_u64),
        &Some(3),
        "restored all planted memories",
    )?;
    let pack_records = restored
        .pointer("/data/counts/packHistoryRestored/records")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    ensure(
        pack_records >= 1,
        format!("expected restored pack history, got {pack_records} records"),
    )?;
    let feedback = restored
        .pointer("/data/counts/feedbackEventsRestored")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    ensure(
        feedback >= 1,
        format!("expected restored feedback events, got {feedback}"),
    )?;
    let curation = restored
        .pointer("/data/counts/curationCandidatesRestored")
        .and_then(JsonValue::as_u64)
        .unwrap_or(0);
    ensure(
        curation >= 1,
        format!("expected restored curation candidates, got {curation}"),
    )?;

    let searched = run_ee(&[
        "search",
        CONTEXT_QUERY,
        "--workspace",
        &side_path_arg,
        "--json",
    ])?;
    ensure_equal(
        &searched.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "restored search succeeded",
    )?;
    ensure(
        !searched.to_string().contains(SECRET_CANARY),
        "restored search leaked the secret canary",
    )?;
    let restored_memory_id = searched
        .pointer("/data/results")
        .and_then(JsonValue::as_array)
        .and_then(|hits| {
            hits.iter().find_map(|hit| {
                hit.get("docId")
                    .or_else(|| hit.get("memoryId"))
                    .or_else(|| hit.get("memory_id"))
                    .and_then(JsonValue::as_str)
                    .map(str::to_owned)
            })
        })
        .ok_or_else(|| format!("restored search missing memory id: {searched}"))?;
    let why = run_ee(&[
        "why",
        &restored_memory_id,
        "--workspace",
        &side_path_arg,
        "--json",
    ])?;
    ensure_equal(
        &why.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "restored why succeeded",
    )?;

    // bd-reality-core-convergence-1azkt.13. `feedbackEventsRestored >= 1` and
    // `curationCandidatesRestored >= 1` above are counts, and a count cannot
    // distinguish "the planted feedback survived" from "a feedback row
    // survived". The acceptance asks for outcomes/feedback and curation
    // lineage to be PRESERVED, so the content is read back from the restored
    // database.
    //
    // 6e7b24c5c put these two blocks in
    // backup_restore_roundtrips_pack_history_and_query_surfaces, which plants
    // neither fixture -- the reason string and the proposed content are both
    // created in THIS test. There they could only ever report `[]`, which is
    // what they did, in a target two verify.sh stages execute.
    //
    // Keyed to `restored_memory_id`, NOT the source `memory_id`: the `why`
    // call above resolves the id from a restored-side search rather than
    // reusing the source one, so the test holds whether or not the backup's
    // redaction level remaps identifiers (the default `minimal` keeps them;
    // bd-cjt23). These assertions therefore have to follow that search.
    let restored_db = side_path.join(".ee").join("ee.db");
    let restored_conn = DbConnection::open_file(&restored_db)
        .map_err(|error| format!("open restored db: {error}"))?;
    let restored_workspace_id = workspace_id_from_db(&restored_conn, &side_path)?;
    let restored_feedback = restored_conn
        .list_feedback_events_for_target("memory", &restored_memory_id)
        .map_err(|error| format!("list restored outcome feedback: {error}"))?;
    ensure(
        restored_feedback.iter().any(|event| {
            event.signal == "helpful"
                && event
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("caught a clippy regression"))
        }),
        format!("restored outcome feedback lost exact durable semantics: {restored_feedback:?}"),
    )?;
    let restored_candidates = restored_conn
        .list_curation_candidates(&restored_workspace_id, None, None, None)
        .map_err(|error| format!("list restored curation candidates: {error}"))?;
    ensure(
        restored_candidates.iter().any(|candidate| {
            candidate
                .proposed_content
                .as_deref()
                .is_some_and(|content| content == "Derived insight: format before release.")
        }),
        format!("restored curation lineage lost planted candidate: {restored_candidates:?}"),
    )?;
    let restored_pack = run_ee(&[
        "pack",
        CONTEXT_QUERY,
        "--workspace",
        &side_path_arg,
        "--json",
    ])?;
    ensure_equal(
        &restored_pack
            .pointer("/success")
            .and_then(JsonValue::as_bool),
        &Some(true),
        "restored pack succeeded",
    )?;
    ensure(
        !restored_pack.to_string().contains(SECRET_CANARY),
        "restored pack leaked the secret canary",
    )?;
    let curated = run_ee(&[
        "curate",
        "candidates",
        "--all",
        "--workspace",
        &side_path_arg,
        "--json",
    ])?;
    ensure_equal(
        &curated.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "restored curate candidates succeeded",
    )?;
    let maintain = run_ee(&[
        "maintenance",
        "status",
        "--workspace",
        &side_path_arg,
        "--json",
    ])?;
    ensure_equal(
        &maintain.pointer("/success").and_then(JsonValue::as_bool),
        &Some(true),
        "restored maintenance status succeeded",
    )?;
    Ok(())
}

#[test]
fn backup_then_restore_preserves_every_memory_and_tag() -> TestResult {
    let _trace = test_tracing::init_test_tracing(
        "bd-3usjw.53",
        "backup_then_restore_preserves_every_memory_and_tag",
    );
    let staging = tempfile::Builder::new()
        .prefix("ee-534m-roundtrip-")
        .tempdir()
        .map_err(|error| format!("create temp dir: {error}"))?;

    let workspace = staging.path().join("ws");
    let backup_dir = staging.path().join("backups");
    let side_path = staging.path().join("restored");
    // bd-bka39: these were `source-empty-index` / `restored-empty-index` and the
    // directories were never created. Both sides now publish a real index before
    // packing (see `warm_published_index`), so the old names would describe the
    // opposite of what the test does.
    let source_context_index = staging.path().join("source-warm-index");
    let restored_context_index = staging.path().join("restored-warm-index");

    std::fs::create_dir_all(&workspace).map_err(|error| format!("mkdir ws: {error}"))?;

    let workspace_arg = workspace.to_string_lossy().into_owned();
    let backup_dir_arg = backup_dir.to_string_lossy().into_owned();
    let side_path_arg = side_path.to_string_lossy().into_owned();
    let source_context_index_arg = source_context_index.to_string_lossy().into_owned();
    let restored_context_index_arg = restored_context_index.to_string_lossy().into_owned();

    // 1. Initialize the source workspace.
    let init = run_ee(&["--workspace", &workspace_arg, "--json", "init"])?;
    ensure_equal(
        &init.pointer("/data/status").and_then(JsonValue::as_str),
        &Some("created"),
        "init status",
    )?;
    enable_ppr_context_feature(&workspace)?;

    // 2. Seed with diverse memories: distinct levels, kinds, tag sets, scores.
    let seeds: &[(&str, &str, &str, &str, &str)] = &[
        (
            "procedural",
            "rule",
            "Always run cargo fmt --check before release",
            "alpha,backup-test",
            "0.95",
        ),
        (
            "semantic",
            "fact",
            "FrankenSQLite is the storage layer",
            "beta,backup-test",
            "0.90",
        ),
        (
            "episodic",
            "observation",
            "Saw the build pass after pinning the toolchain",
            "alpha,observation",
            "0.55",
        ),
        (
            "procedural",
            "anti-pattern",
            "Never invoke git reset --hard on dirty trees",
            "policy,backup-test",
            "0.99",
        ),
    ];

    let mut seeded_memory_ids = Vec::new();
    for (level, kind, content, tags, confidence) in seeds {
        let json = run_ee(&[
            "--workspace",
            &workspace_arg,
            "--json",
            "remember",
            "--level",
            level,
            "--kind",
            kind,
            "--tags",
            tags,
            "--confidence",
            confidence,
            content,
        ])?;
        ensure_equal(
            &json.pointer("/success").and_then(JsonValue::as_bool),
            &Some(true),
            &format!("remember `{content}` succeeded"),
        )?;
        seeded_memory_ids.push(json_str(&json, "/data/memory_id", "remember")?.to_owned());
    }

    run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "memory",
        "link",
        &seeded_memory_ids[0],
        &seeded_memory_ids[2],
        "--relation",
        "supports",
        "--weight",
        "0.75",
        "--confidence",
        "0.90",
        "--evidence-count",
        "2",
    ])?;

    let tombstoned_memory_id = seeded_memory_ids
        .get(1)
        .ok_or_else(|| "missing memory id to tombstone".to_owned())?;
    let tombstone = run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "curate",
        "tombstone",
        tombstoned_memory_id,
        "--reason",
        "backup-roundtrip-tombstone-fixture",
        "--actor",
        "e2e_backup_restore_roundtrip",
    ])?;
    ensure_equal(
        &tombstone.pointer("/persisted").and_then(JsonValue::as_bool),
        &Some(true),
        "tombstone persisted",
    )?;

    // 3. Capture source-side ground truth from the SQLite database directly,
    // including the tombstoned row so backup/restore must preserve it.
    let src_db = workspace.join(".ee").join("ee.db");
    ensure(src_db.exists(), "source database exists")?;
    let src_conn =
        DbConnection::open_file(&src_db).map_err(|error| format!("open src db: {error}"))?;
    let src_workspace_id = workspace_id_from_db(&src_conn, &workspace)?;
    let graph_snapshot_id = "gsnap_0000000000000000000000001";
    src_conn
        .insert_graph_snapshot(
            graph_snapshot_id,
            &CreateGraphSnapshotInput {
                workspace_id: src_workspace_id.clone(),
                snapshot_version: 1,
                schema_version: "ee.graph.snapshot.v1".to_owned(),
                graph_type: GraphSnapshotType::MemoryLinks,
                node_count: 4,
                edge_count: 3,
                metrics_json: serde_json::json!({"pagerank": {"backup": 0.42}}).to_string(),
                content_hash: "blake3:e2e-backup-graph-cache".to_owned(),
                source_generation: 1,
                expires_at: None,
            },
        )
        .map_err(|error| format!("insert graph snapshot: {error}"))?;
    src_conn
        .insert_graph_algorithm_witness(&CreateGraphAlgorithmWitnessInput {
            workspace_id: src_workspace_id.clone(),
            snapshot_id: graph_snapshot_id.to_owned(),
            algorithm: "pagerank".to_owned(),
            params_json: serde_json::json!({"alpha": 0.85}).to_string(),
            witness_json: serde_json::json!({"fixture": "backup-restore"}).to_string(),
        })
        .map_err(|error| format!("insert graph witness: {error}"))?;
    src_conn
        .upsert_graph_algorithm_result(&CreateGraphAlgorithmResultInput {
            workspace_id: src_workspace_id.clone(),
            snapshot_id: graph_snapshot_id.to_owned(),
            algorithm: "personalized_pagerank".to_owned(),
            params_hash: "blake3:e2e-backup-ppr-params".to_owned(),
            result_json: serde_json::json!({
                "scores": [{
                    "node": seeded_memory_ids[0],
                    "score": 1.0,
                }],
                "converged": true,
                "witness": {
                    "algorithm": "personalized_pagerank_acl_push",
                    "complexity_claim": "fixture",
                    "nodes_touched": 1,
                    "edges_scanned": 0,
                    "queue_peak": 1,
                },
            })
            .to_string(),
            ttl_seconds: 3600,
        })
        .map_err(|error| format!("insert graph result cache: {error}"))?;
    let src_memories = src_conn
        .list_memories(&src_workspace_id, None, true)
        .map_err(|error| format!("src list_memories: {error}"))?;
    ensure_equal(
        &src_memories.len(),
        &seeds.len(),
        "seeded memory count matches list_memories with tombstones",
    )?;
    ensure_equal(
        &src_memories
            .iter()
            .filter(|memory| memory.tombstoned_at.is_some())
            .count(),
        &1,
        "source has one tombstoned memory",
    )?;

    let mut src_pairs: Vec<(MemoryContent, Vec<String>)> = src_memories
        .iter()
        .map(|memory| memory_with_tags(&src_conn, memory))
        .collect::<Result<_, _>>()?;
    src_pairs.sort_by(|a, b| a.0.content.cmp(&b.0.content));
    let src_links = src_conn
        .list_all_memory_links(None)
        .map_err(|error| format!("source links: {error}"))?;
    ensure(
        !src_links.is_empty(),
        "source contains a real memory relationship",
    )?;
    drop(src_conn);
    let src_db_arg = src_db.to_string_lossy().into_owned();
    // Let the current context pipeline derive the seed-aware PPR params hash;
    // Frankensearch scores are part of the seed weights and should not be
    // guessed by this backup fixture.
    // The former `--ppr-weight` source/restored context probes (and the
    // `pprScore` cache-restoration assertions) were removed with the deprecated
    // `ee context` command: `ee pack`, the replacement surface, does not expose
    // `--ppr-weight` and hardcodes the PPR blend to disabled. The graph-cache
    // restoration is still verified directly against the SQLite store below;
    // here we keep a byte-identity check that the same `ee pack` query produces
    // identical output before and after the backup/restore round-trip.
    let source_index_documents = warm_published_index(
        &workspace_arg,
        &src_db_arg,
        &source_context_index_arg,
        "source",
    )?;
    // bd-bka39: TIME BOTH PACKS. The restored pack has died at its 60s command deadline
    // (exit 130, budget_exhausted) while the source pack succeeded, with both sides
    // retrieving from an identical 3-document index. Those two facts do not distinguish
    // "both packs sit just under the ceiling and the restored one is marginally slower"
    // from "the restored store is pathologically slower to read", and the remedies differ
    // completely: the first is a budget-headroom question, the second is a product defect
    // in the restored read path. Nothing in the log answered it -- the test emits no
    // per-phase timing, and rch merges stdout and stderr out of order, so surrounding
    // timestamps cannot be differenced either.
    let source_pack_started = Instant::now();
    let (source_context, _source_context_stdout) = run_ee_raw(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "pack",
        CONTEXT_QUERY,
        "--database",
        &src_db_arg,
        "--index-dir",
        &source_context_index_arg,
        "--candidate-pool",
        "1",
        // PIN THE RETRIEVAL TIER ON BOTH SIDES (bd-bka39). `ee pack` defaults to
        // `hybrid` (src/cli/mod.rs:3267), so relevance blends a VECTOR contribution --
        // and `model_registry` is one of the tables src/core/backup.rs marks
        // `rediscover_on_restore`, so a restored store does NOT inherit the source's
        // registered embedding model. The two stores can therefore resolve different
        // embedding backends, which is already why `/data/embed_backend` sits in the
        // canonicalizer's exclusion list.
        //
        // That is the surviving explanation for the 5.2e-5 relevance delta measured on
        // 2026-10-08 (relevance 0.474920 vs 0.474868, propagating into averageRelevance,
        // marginalGain, objectiveValue and totalObjectiveValue). Three alternatives were
        // eliminated by reading rather than guessing:
        //   workspace path in the document -- the rebuild passes `None`
        //                                     (src/core/index.rs memory_documents_with_anchors)
        //   tags in the document           -- the rebuild passes `&[]`
        //   insertion order / segment layout -- the rebuild fetches
        //                                     `ORDER BY m.id ASC` and restore preserves ids
        //
        // So the fix removes the legitimately-varying INPUT instead of tolerating its
        // OUTPUT. Excluding the five score pointers would blind this comparison to real
        // relevance regressions, which is the opposite of what it is for; pinning
        // lexical_only makes both sides deterministic over provably identical corpora.
        // The embedding tier's own equivalence across restore is a different property and
        // needs its own test, because restore is DESIGNED not to carry the registry.
        //
        // AND PIN THE VALIDITY REFERENCE TIME (bd-64w73), which is what actually made this
        // comparison deterministic. src/core/context.rs:1640 defaults it to `Utc::now`, so
        // each pack evaluated validity against a DIFFERENT instant -- and that, not index
        // nondeterminism, was the whole 5.2e-5 score delta this test chased for weeks.
        //
        // Proved by `two_index_builds_of_one_store_score_identically`: unpinned, two packs
        // off ONE index differ; pinned, they are byte-identical AND so are two independent
        // builds. Same instant on both sides here for the same reason.
        //
        // STRICT, because `--source-mode` alone is a PREFERENCE: its help says strict
        // "fail[s] instead of falling back when the requested retrieval source is
        // unavailable" (src/cli/mod.rs:3270). Without strict, a side that could not open
        // its lexical tier would quietly retrieve some other way and the comparison would
        // stop being apples-to-apples without saying so -- the exact silent-divergence
        // this pin exists to prevent. The sibling test at :452 already pairs the two flags
        // for the same reason.
        "--source-mode",
        "lexical_only",
        "--strict-source-mode",
        "--as-of",
        "2030-01-01T00:00:00Z",
    ])?;
    let source_pack_elapsed = source_pack_started.elapsed();
    eprintln!(
        "[bd-bka39] source pack took {:.1}s (ee pack's command deadline is 60s release, \
         300s debug after 99cfd324b)",
        source_pack_elapsed.as_secs_f64()
    );
    let source_context_stdout = canonical_context_stdout(source_context.clone())?;

    // 4. Create the backup with redaction = none so content survives intact.
    let backup = run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "backup",
        "create",
        "--output-dir",
        &backup_dir_arg,
        "--redaction",
        "none",
        "--label",
        "534m-roundtrip",
    ])?;
    persist_json_artifact("534m_01_backup_create", &backup)?;
    ensure_equal(
        &backup.pointer("/data/schema").and_then(JsonValue::as_str),
        &Some("ee.backup.create.v1"),
        "backup create schema",
    )?;
    let backup_id = backup
        .pointer("/data/backupId")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing backupId".to_owned())?
        .to_owned();
    ensure(backup_id.starts_with("bk_"), "backupId has bk_ prefix")?;
    let memory_records = backup
        .pointer("/data/counts/memoryRecords")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| "missing memoryRecords count".to_owned())?;
    ensure_equal(
        &usize::try_from(memory_records).unwrap_or(0),
        &seeds.len(),
        "backup memoryRecords matches seeded count",
    )?;
    ensure_equal(
        &backup
            .pointer("/data/includeGraphCache")
            .and_then(JsonValue::as_bool),
        &Some(true),
        "backup includes graph cache by default",
    )?;
    ensure_equal(
        &backup
            .pointer("/data/graphCache/assetCounts/graphAlgorithmResults")
            .and_then(JsonValue::as_u64),
        &Some(1),
        "backup graph result cache asset count",
    )?;
    let backup_records_path = records_path_from_report(&backup, "backup create")?;
    let backup_records = read_jsonl_records(&backup_records_path)?;
    let tombstoned_record = records_with_schema(&backup_records, "ee.export.memory.v1")
        .into_iter()
        .find(|record| {
            record.get("memory_id").and_then(JsonValue::as_str)
                == Some(tombstoned_memory_id.as_str())
        })
        .ok_or_else(|| "backup export did not include tombstoned memory record".to_owned())?;
    ensure(
        tombstoned_record
            .get("tombstoned_at")
            .and_then(JsonValue::as_str)
            .is_some_and(|value| !value.is_empty()),
        "backup export records tombstoned_at on tombstoned memory",
    )?;
    ensure_equal(
        &tombstoned_record
            .get("tombstoned_reason")
            .and_then(JsonValue::as_str),
        &Some("backup-roundtrip-tombstone-fixture"),
        "backup export records tombstoned reason",
    )?;

    // 5. Restore to the side path.
    let restore = run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "backup",
        "restore",
        &backup_id,
        "--output-dir",
        &backup_dir_arg,
        "--side-path",
        &side_path_arg,
    ])?;
    persist_json_artifact("534m_02_backup_restore", &restore)?;
    ensure_equal(
        &restore.pointer("/data/schema").and_then(JsonValue::as_str),
        &Some("ee.backup.restore.v1"),
        "restore schema",
    )?;
    ensure_equal(
        &restore.pointer("/data/dryRun").and_then(JsonValue::as_bool),
        &Some(false),
        "restore was not a dry run",
    )?;
    let import_status = restore
        .pointer("/data/importStatus")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing importStatus".to_owned())?;
    ensure(
        matches!(import_status, "imported" | "completed"),
        format!("import status was {import_status:?}, expected imported|completed"),
    )?;
    let imported = restore
        .pointer("/data/counts/memoriesImported")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| "missing memoriesImported".to_owned())?;
    ensure_equal(
        &usize::try_from(imported).unwrap_or(0),
        &seeds.len(),
        "memoriesImported matches seeded count",
    )?;
    ensure_equal(
        &restore
            .pointer("/data/counts/graphCacheRowsRestored")
            .and_then(JsonValue::as_u64),
        &Some(3),
        "restore replays graph cache rows by default",
    )?;

    // 6. Source database must still exist after restore (restore is non-destructive).
    ensure(
        src_db.exists(),
        "source database survives restore (no in-place mutation)",
    )?;

    // 7. Restored DB now has the full content. Diff every content-bearing field.
    let restored_db_path = restore
        .pointer("/data/restoredDatabasePath")
        .and_then(JsonValue::as_str)
        .map(PathBuf::from)
        .ok_or_else(|| "missing restoredDatabasePath".to_owned())?;
    ensure(
        restored_db_path.exists(),
        format!("restored database exists at {}", restored_db_path.display()),
    )?;
    let restored_db_path_arg = restored_db_path.to_string_lossy().into_owned();
    let restored_why = run_ee(&[
        "--workspace",
        &side_path_arg,
        "--json",
        "why",
        tombstoned_memory_id,
        "--database",
        &restored_db_path_arg,
    ])?;
    ensure_equal(
        &restored_why
            .pointer("/data/lifecycle/status")
            .and_then(JsonValue::as_str),
        &Some("tombstoned"),
        "restored why lifecycle status",
    )?;
    ensure_equal(
        &restored_why
            .pointer("/data/lifecycle/tombstoned_reason")
            .and_then(JsonValue::as_str),
        &Some("backup-roundtrip-tombstone-fixture"),
        "restored why lifecycle tombstone reason",
    )?;

    let restored_conn = DbConnection::open_file(&restored_db_path)
        .map_err(|error| format!("open restored db: {error}"))?;
    let restored_workspace_id = workspace_id_from_db(&restored_conn, &side_path)?;
    let restored_graph_snapshots = restored_conn
        .list_graph_snapshots(
            &restored_workspace_id,
            Some(GraphSnapshotType::MemoryLinks),
            10,
        )
        .map_err(|error| format!("restored graph snapshots: {error}"))?;
    ensure_equal(
        &restored_graph_snapshots.len(),
        &1,
        "restored graph snapshot count",
    )?;
    ensure_equal(
        &restored_graph_snapshots[0].content_hash.as_str(),
        &"blake3:e2e-backup-graph-cache",
        "restored graph snapshot content hash",
    )?;
    let restored_witnesses = restored_conn
        .list_graph_algorithm_witnesses(&restored_workspace_id, graph_snapshot_id, Some("pagerank"))
        .map_err(|error| format!("restored graph witnesses: {error}"))?;
    ensure_equal(
        &restored_witnesses.len(),
        &1,
        "restored graph witness count",
    )?;
    let restored_results = restored_conn
        .list_graph_algorithm_results(
            &restored_workspace_id,
            graph_snapshot_id,
            Some("personalized_pagerank"),
        )
        .map_err(|error| format!("restored graph result cache: {error}"))?;
    ensure_equal(
        &restored_results.len(),
        &1,
        "restored graph result cache count",
    )?;
    drop(restored_conn);
    enable_ppr_context_feature(&side_path)?;
    let restored_index_documents = warm_published_index(
        &side_path_arg,
        &restored_db_path_arg,
        &restored_context_index_arg,
        "restored",
    )?;
    // The comparability precondition, asserted BEFORE the bytes are compared so a byte diff
    // below can never be blamed on one side having fewer documents to retrieve from. Equal
    // counts are what "both sides retrieve from equivalent state" means operationally, and
    // the pack comparison is only meaningful once it holds. A failure here is the more
    // interesting outcome of the two: it would be a product finding about restore
    // completeness rather than an assertion defect.
    ensure_equal(
        &restored_index_documents,
        &source_index_documents,
        "restored warm index covers exactly the documents the source index covers",
    )?;
    let restored_pack_started = Instant::now();
    let (restored_context, _restored_context_stdout) = run_ee_raw(&[
        "--workspace",
        &side_path_arg,
        "--json",
        "pack",
        CONTEXT_QUERY,
        "--database",
        &restored_db_path_arg,
        "--index-dir",
        &restored_context_index_arg,
        "--candidate-pool",
        "1",
        // Must match the source pack's tier exactly; see the reasoning there. If these two
        // ever diverge the comparison silently stops being apples-to-apples, which is the
        // failure mode this flag exists to remove.
        "--source-mode",
        "lexical_only",
        "--strict-source-mode",
        // Must match the source pack's instant exactly; an unpinned reference time on
        // either side reintroduces the 5.2e-5 delta this test spent weeks on.
        "--as-of",
        "2030-01-01T00:00:00Z",
    ])?;
    // The ratio is the number that settles it. Both sides hold an identical 3-document
    // index, so a restored/source ratio near 1 means the pack is simply expensive in a
    // debug build (a budget question), while a large ratio means reading a RESTORED store
    // is itself slow (a product question). Printed on the success path because that is the
    // only path that reaches here -- when the restored pack exceeds its deadline, run_ee_raw
    // returns Err and the elapsed time is lost, so a FAILING run still has to be read as
    // ">= the deadline" rather than as a measurement.
    let restored_pack_elapsed = restored_pack_started.elapsed();
    eprintln!(
        "[bd-bka39] restored pack took {:.1}s vs source {:.1}s (ratio {:.2}x); both over an \
         identical {source_index_documents}-document index",
        restored_pack_elapsed.as_secs_f64(),
        source_pack_elapsed.as_secs_f64(),
        restored_pack_elapsed.as_secs_f64() / source_pack_elapsed.as_secs_f64().max(0.001),
    );
    ensure(
        saved_pack_id(&source_context)? != saved_pack_id(&restored_context)?,
        "new write in the restored store reused the source receipt",
    )?;
    let restored_context_stdout = canonical_context_stdout(restored_context.clone())?;
    ensure_context_json_bytes_equal(
        &restored_context,
        &source_context,
        &restored_context_stdout,
        &source_context_stdout,
        "restored canonical context selection matches source context byte-for-byte",
    )?;
    // EMPTY-WORLD GUARD, and it is load-bearing for everything above it (bd-bka39).
    //
    // `context_item_contents` returns an empty Vec for an empty `items` array, and
    // `ensure_equal(vec![], vec![])` passes. So two EMPTY packs satisfy both this
    // comparison and the byte-identity check above it, and the test would report success
    // having compared nothing. That hole predates `warm_published_index`, but the warm is
    // what makes it reachable: the pack query is verbatim the content of seed 0, so if a
    // published index ever excluded that document, both sides would retrieve nothing,
    // agree perfectly, and look green.
    //
    // Asserting non-empty on the SOURCE side specifically: it is the side with no
    // excuse. The restored side is allowed to differ in trust and degradation (see
    // canonical_context_stdout), but the source store is the one the query was written
    // for, and a pack with no items there means retrieval is broken, not that restore is.
    let source_items = context_item_contents(&source_context, "source context")?;
    ensure(
        !source_items.is_empty(),
        format!(
            "source pack returned at least one item for the query {CONTEXT_QUERY:?} \
             (it returned none, so every comparison in this test would be between two \
             empty packs and would pass without comparing anything)"
        ),
    )?;
    ensure_equal(
        &context_item_contents(&restored_context, "restored context")?,
        &source_items,
        "restored context item contents match source context",
    )?;

    let restored_conn = DbConnection::open_file(&restored_db_path)
        .map_err(|error| format!("re-open restored db after context: {error}"))?;
    let restored_memories = restored_conn
        .list_memories(&restored_workspace_id, None, true)
        .map_err(|error| format!("restored list_memories: {error}"))?;
    ensure_equal(
        &restored_memories.len(),
        &src_pairs.len(),
        "restored memory count matches source",
    )?;
    ensure_equal(
        &restored_memories
            .iter()
            .filter(|memory| memory.tombstoned_at.is_some())
            .count(),
        &1,
        "restored has one tombstoned memory",
    )?;

    let mut restored_pairs: Vec<(MemoryContent, Vec<String>)> = restored_memories
        .iter()
        .map(|memory| memory_with_tags(&restored_conn, memory))
        .collect::<Result<_, _>>()?;
    restored_pairs.sort_by(|a, b| a.0.content.cmp(&b.0.content));
    ensure_equal(
        &restored_conn
            .list_all_memory_links(None)
            .map_err(|error| format!("restored links: {error}"))?,
        &src_links,
        "backup restore preserves every link field, ID and timestamp",
    )?;

    // 8. Row-by-row diff. Content + tag set must match exactly per pair.
    for (index, (src_pair, restored_pair)) in
        src_pairs.iter().zip(restored_pairs.iter()).enumerate()
    {
        ensure_equal(
            &restored_pair.0,
            &src_pair.0,
            &format!("memory[{index}] content fields"),
        )?;
        ensure_equal(
            &restored_pair.1,
            &src_pair.1,
            &format!("memory[{index}] tag set"),
        )?;
    }

    // 9. Restore is idempotent for verification: re-running list_memories on
    //    the restored DB after a fresh open returns the same content.
    drop(restored_conn);
    let restored_conn2 = DbConnection::open_file(&restored_db_path)
        .map_err(|error| format!("re-open restored db: {error}"))?;
    let restored_again = restored_conn2
        .list_memories(&restored_workspace_id, None, true)
        .map_err(|error| format!("restored re-list: {error}"))?;
    ensure_equal(
        &restored_again.len(),
        &restored_pairs.len(),
        "restored count stable across reopen",
    )?;

    Ok(())
}

#[test]
fn export_import_export_preserves_memory_and_tag_records() -> TestResult {
    let staging = tempfile::Builder::new()
        .prefix("ee-0n9b5-jsonl-roundtrip-")
        .tempdir()
        .map_err(|error| format!("create temp dir: {error}"))?;

    let source_workspace = staging.path().join("source-ws");
    let imported_workspace = staging.path().join("imported-ws");
    let source_export_dir = staging.path().join("source-export");
    let imported_export_dir = staging.path().join("imported-export");
    let provenance_dir = staging.path().join("provenance");
    fs::create_dir_all(&source_workspace).map_err(|error| format!("mkdir source ws: {error}"))?;
    fs::create_dir_all(&imported_workspace)
        .map_err(|error| format!("mkdir imported ws: {error}"))?;
    fs::create_dir_all(&provenance_dir).map_err(|error| format!("mkdir provenance: {error}"))?;

    let source_workspace_arg = source_workspace.to_string_lossy().into_owned();
    let imported_workspace_arg = imported_workspace.to_string_lossy().into_owned();
    let source_export_dir_arg = source_export_dir.to_string_lossy().into_owned();
    let imported_export_dir_arg = imported_export_dir.to_string_lossy().into_owned();

    let init_source = run_ee(&["--workspace", &source_workspace_arg, "--json", "init"])?;
    persist_json_artifact("0n9b5_01_init_source", &init_source)?;

    let seeds: &[(&str, &str, &str, &str, &str)] = &[
        (
            "procedural",
            "rule",
            "JSONL roundtrip rule: run cargo fmt --check before release",
            "roundtrip,rule,release",
            "0.97",
        ),
        (
            "semantic",
            "fact",
            "JSONL roundtrip fact: FrankenSQLite is the source of truth",
            "roundtrip,fact,storage",
            "0.91",
        ),
        (
            "episodic",
            "decision",
            "JSONL roundtrip decision: compare normalized JSON records",
            "roundtrip,decision,testing",
            "0.86",
        ),
        (
            "working",
            "failure",
            "JSONL roundtrip failure: stale exports hide missing provenance",
            "roundtrip,failure,provenance",
            "0.52",
        ),
        (
            "procedural",
            "command",
            "JSONL roundtrip command: ee export --redaction none",
            "roundtrip,command,cli",
            "0.88",
        ),
        (
            "semantic",
            "convention",
            "JSONL roundtrip convention: stable JSON stays machine-readable",
            "roundtrip,convention,json",
            "0.82",
        ),
        (
            "procedural",
            "anti-pattern",
            "JSONL roundtrip anti-pattern: do not drop tags during import",
            "roundtrip,anti-pattern,tags",
            "0.94",
        ),
        (
            "working",
            "risk",
            "JSONL roundtrip risk: regenerated workspace IDs must be normalized",
            "roundtrip,risk,workspace",
            "0.64",
        ),
        (
            "episodic",
            "playbook-step",
            "JSONL roundtrip playbook step: verify memory IDs survive import",
            "roundtrip,playbook,ids",
            "0.79",
        ),
    ];

    let mut memory_ids = Vec::with_capacity(seeds.len());
    for (index, (level, kind, content, tags, confidence)) in seeds.iter().copied().enumerate() {
        let source_path = provenance_dir.join(format!("source-{index}.md"));
        fs::write(&source_path, content)
            .map_err(|error| format!("write provenance source {index}: {error}"))?;
        let source_uri = format!("file://{}#L1", source_path.display());
        let remembered = run_ee(&[
            "--workspace",
            &source_workspace_arg,
            "--json",
            "remember",
            "--level",
            level,
            "--kind",
            kind,
            "--tags",
            tags,
            "--confidence",
            confidence,
            "--source",
            &source_uri,
            "--no-propose-candidates",
            content,
        ])?;
        persist_json_artifact(&format!("0n9b5_02_remember_{index}"), &remembered)?;
        ensure_equal(
            &remembered.pointer("/success").and_then(JsonValue::as_bool),
            &Some(true),
            &format!("remember {index} succeeded"),
        )?;
        memory_ids.push(json_str(&remembered, "/data/memory_id", "remember")?.to_owned());
    }

    ensure_equal(&memory_ids.len(), &seeds.len(), "remembered memory count")?;

    // This fixture exercises ordinary cross-workspace JSONL import, whose
    // security contract correctly refuses to carry store-local
    // `human_explicit` trust into a foreign store. Seed the portable class the
    // transport is allowed to preserve; backup restore has a separate verified
    // path that tests explicit trust capping below.
    let source_db = source_workspace.join(".ee").join("ee.db");
    let source_conn = DbConnection::open_file(&source_db)
        .map_err(|error| format!("open source JSONL fixture DB: {error}"))?;
    for memory_id in &memory_ids {
        ensure(
            source_conn
                .update_memory_trust_class(memory_id, "agent_validated")
                .map_err(|error| format!("cap source memory trust: {error}"))?,
            format!("source memory {memory_id} trust class updated"),
        )?;
    }
    drop(source_conn);

    let link = run_ee(&[
        "--workspace",
        &source_workspace_arg,
        "--json",
        "memory",
        "link",
        &memory_ids[0],
        &memory_ids[1],
        "--relation",
        "supports",
        "--weight",
        "0.75",
        "--confidence",
        "0.90",
        "--evidence-count",
        "2",
        "--metadata",
        r#"{"reason":"eidetic_engine_cli-0n9b5 source fixture"}"#,
        "--actor",
        "jsonl-roundtrip-e2e",
    ])?;
    persist_json_artifact("0n9b5_03_link_source_memories", &link)?;
    ensure_equal(
        &link.pointer("/data/status").and_then(JsonValue::as_str),
        &Some("created"),
        "source memory link created",
    )?;

    // Build a connected source graph so every exported memory has real
    // centrality and structural evidence. JSONL round-trip assertions then
    // exercise preservation of derived fields without relying on fabricated
    // zero-value baselines.
    for index in 1..memory_ids.len().saturating_sub(1) {
        let link = run_ee(&[
            "--workspace",
            &source_workspace_arg,
            "--json",
            "memory",
            "link",
            &memory_ids[index],
            &memory_ids[index + 1],
            "--relation",
            "supports",
            "--weight",
            "0.75",
            "--confidence",
            "0.90",
            "--evidence-count",
            "2",
            "--actor",
            "jsonl-roundtrip-e2e",
        ])?;
        ensure_equal(
            &link.pointer("/data/status").and_then(JsonValue::as_str),
            &Some("created"),
            &format!("source memory link {index} created"),
        )?;
    }
    let triangle_link = run_ee(&[
        "--workspace",
        &source_workspace_arg,
        "--json",
        "memory",
        "link",
        &memory_ids[0],
        &memory_ids[2],
        "--relation",
        "supports",
        "--weight",
        "0.75",
        "--confidence",
        "0.90",
        "--evidence-count",
        "2",
        "--actor",
        "jsonl-roundtrip-e2e",
    ])?;
    ensure_equal(
        &triangle_link
            .pointer("/data/status")
            .and_then(JsonValue::as_str),
        &Some("created"),
        "source triangle-closing memory link created",
    )?;
    let centrality = run_ee(&[
        "--workspace",
        &source_workspace_arg,
        "--json",
        "graph",
        "centrality-refresh",
    ])?;
    persist_json_artifact("0n9b5_03b_refresh_source_centrality", &centrality)?;
    ensure_equal(
        &centrality
            .pointer("/data/status")
            .and_then(JsonValue::as_str),
        &Some("refreshed"),
        "source graph centrality refreshed",
    )?;

    let source_export = run_ee(&[
        "--workspace",
        &source_workspace_arg,
        "--json",
        "export",
        "--output-dir",
        &source_export_dir_arg,
        "--redaction",
        "none",
        "--label",
        "0n9b5-source",
    ])?;
    persist_json_artifact("0n9b5_04_export_source", &source_export)?;
    ensure_equal(
        &source_export
            .pointer("/data/schema")
            .and_then(JsonValue::as_str),
        &Some("ee.export.report.v1"),
        "source export schema",
    )?;
    ensure_equal(
        &json_u64(
            &source_export,
            "/data/counts/memoryRecords",
            "source export",
        )?,
        &(seeds.len() as u64),
        "source export memory count",
    )?;

    let source_records_path = records_path_from_report(&source_export, "source export")?;
    let source_records = read_jsonl_records(&source_records_path)?;
    let source_records_json = JsonValue::Array(source_records.clone());
    persist_json_artifact("0n9b5_05_source_records", &source_records_json)?;
    ensure_memory_records_include_graph_fields(&source_records, "source export")?;

    let source_link_records = records_with_schema(&source_records, "ee.export.link.v1");
    ensure(
        !source_link_records.is_empty(),
        "source export contains the explicit memory link fixture",
    )?;
    ensure(
        source_link_records.iter().any(|record| {
            record.get("source_memory_id").and_then(JsonValue::as_str)
                == Some(memory_ids[0].as_str())
                && record.get("target_memory_id").and_then(JsonValue::as_str)
                    == Some(memory_ids[1].as_str())
                && record.get("link_type").and_then(JsonValue::as_str) == Some("supports")
        }),
        "source export includes the expected supports link",
    )?;

    let init_imported = run_ee(&["--workspace", &imported_workspace_arg, "--json", "init"])?;
    persist_json_artifact("0n9b5_06_init_imported", &init_imported)?;

    let source_records_path_arg = source_records_path.to_string_lossy().into_owned();
    let import = run_ee(&[
        "--workspace",
        &imported_workspace_arg,
        "--json",
        "import",
        "jsonl",
        "--source",
        &source_records_path_arg,
    ])?;
    persist_json_artifact("0n9b5_07_import_jsonl", &import)?;
    ensure_equal(
        &import.pointer("/data/status").and_then(JsonValue::as_str),
        &Some("completed"),
        "import status",
    )?;
    ensure_equal(
        &json_u64(&import, "/data/memoriesImported", "import report")?,
        &(seeds.len() as u64),
        "imported memory count",
    )?;
    ensure_equal(
        &json_u64(&import, "/data/linksImported", "import report")?,
        &(source_link_records.len() as u64),
        "every exported relationship is imported",
    )?;

    let imported_export = run_ee(&[
        "--workspace",
        &imported_workspace_arg,
        "--json",
        "export",
        "--output-dir",
        &imported_export_dir_arg,
        "--redaction",
        "none",
        "--label",
        "0n9b5-imported",
    ])?;
    persist_json_artifact("0n9b5_08_export_imported", &imported_export)?;
    ensure_equal(
        &json_u64(
            &imported_export,
            "/data/counts/memoryRecords",
            "imported export",
        )?,
        &(seeds.len() as u64),
        "imported export memory count",
    )?;

    let imported_records_path = records_path_from_report(&imported_export, "imported export")?;
    let imported_records = read_jsonl_records(&imported_records_path)?;
    let imported_records_json = JsonValue::Array(imported_records.clone());
    persist_json_artifact("0n9b5_09_imported_records", &imported_records_json)?;
    ensure_memory_records_include_graph_fields(&imported_records, "imported export")?;

    let ignored_memory_fields = ["workspace_id", "created_at", "updated_at"];
    let source_memories = normalized_records_with_schema(
        &source_records,
        "ee.export.memory.v1",
        &ignored_memory_fields,
    );
    let imported_memories = normalized_records_with_schema(
        &imported_records,
        "ee.export.memory.v1",
        &ignored_memory_fields,
    );
    persist_json_artifact(
        "0n9b5_10_normalized_source_memories",
        &JsonValue::Array(source_memories.clone()),
    )?;
    persist_json_artifact(
        "0n9b5_11_normalized_imported_memories",
        &JsonValue::Array(imported_memories.clone()),
    )?;
    ensure_equal(
        &imported_memories,
        &source_memories,
        "normalized memory records survive export/import/export",
    )?;

    let ignored_tag_fields = ["created_at"];
    let source_tags =
        normalized_records_with_schema(&source_records, "ee.export.tag.v1", &ignored_tag_fields);
    let imported_tags =
        normalized_records_with_schema(&imported_records, "ee.export.tag.v1", &ignored_tag_fields);
    ensure_equal(
        &imported_tags,
        &source_tags,
        "normalized tag records survive export/import/export",
    )?;

    let source_links = normalized_records_with_schema(&source_records, "ee.export.link.v1", &[]);
    let imported_links =
        normalized_records_with_schema(&imported_records, "ee.export.link.v1", &[]);
    ensure_equal(
        &imported_links,
        &source_links,
        "complete link records survive export/import/export without normalization",
    )?;

    Ok(())
}

#[test]
fn backup_create_and_restore_dry_run_leave_real_store_hash_unchanged() -> TestResult {
    let staging = tempfile::Builder::new()
        .prefix("ee-1azkt13-dryrun-")
        .tempdir()
        .map_err(|error| format!("create temp dir: {error}"))?;

    let workspace = staging.path().join("ws");
    let nested_preview_dir = workspace.join("would-be-backup");
    let backup_dir = staging.path().join("backups");
    let side_path = staging.path().join("restored");
    std::fs::create_dir_all(&workspace).map_err(|error| format!("mkdir ws: {error}"))?;

    let workspace_arg = workspace.to_string_lossy().into_owned();
    let nested_preview_arg = nested_preview_dir.to_string_lossy().into_owned();
    let backup_dir_arg = backup_dir.to_string_lossy().into_owned();
    let side_path_arg = side_path.to_string_lossy().into_owned();

    run_ee(&["--workspace", &workspace_arg, "--json", "init"])?;
    run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "remember",
        "--level",
        "procedural",
        "--kind",
        "rule",
        "Dry-run probe memory",
    ])?;

    let before_create = workspace_file_digests(&workspace)?;
    let create_preview = run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "backup",
        "create",
        "--output-dir",
        &nested_preview_arg,
        "--redaction",
        "none",
        "--label",
        "1azkt13-create-dry-run",
        "--dry-run",
    ])?;
    ensure_equal(
        &create_preview
            .pointer("/data/dryRun")
            .and_then(JsonValue::as_bool),
        &Some(true),
        "create reports dryRun=true",
    )?;
    ensure(
        !nested_preview_dir.exists(),
        "create --dry-run must not create its output directory",
    )?;
    ensure_store_unchanged(
        "backup create --dry-run",
        &before_create,
        &workspace_file_digests(&workspace)?,
    )?;

    let backup = run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "backup",
        "create",
        "--output-dir",
        &backup_dir_arg,
        "--redaction",
        "none",
        "--label",
        "1azkt13-dryrun",
    ])?;
    let backup_id = backup
        .pointer("/data/backupId")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing backupId".to_owned())?
        .to_owned();

    let before_restore = workspace_file_digests(&workspace)?;
    let restore = run_ee(&[
        "--workspace",
        &workspace_arg,
        "--json",
        "backup",
        "restore",
        &backup_id,
        "--output-dir",
        &backup_dir_arg,
        "--side-path",
        &side_path_arg,
        "--dry-run",
    ])?;
    ensure_equal(
        &restore.pointer("/data/dryRun").and_then(JsonValue::as_bool),
        &Some(true),
        "restore reports dryRun=true",
    )?;
    ensure(
        !side_path.exists(),
        "dry-run restore must not create the side path",
    )?;
    ensure(
        !side_path.join(".ee").join("ee.db").exists(),
        "dry-run restore must not materialize a side-path database",
    )?;
    ensure_store_unchanged(
        "backup restore --dry-run",
        &before_restore,
        &workspace_file_digests(&workspace)?,
    )?;
    Ok(())
}

fn typed_fields_value(
    conn: &DbConnection,
    memory_id: &str,
    side: &str,
) -> Result<JsonValue, String> {
    let raw = conn
        .get_memory_typed_fields_json(memory_id)
        .map_err(|error| format!("{side} get_memory_typed_fields_json: {error}"))?
        .ok_or_else(|| format!("{side} memory {memory_id} has no typed fields"))?;
    serde_json::from_str(&raw).map_err(|error| format!("{side} typed fields are not JSON: {error}"))
}

/// bd-1n0np.23.2: typed memory fields survive backup -> restore.
///
/// This is the suite's one per-kind round trip at the DEFAULT redaction level
/// (no `--redaction` flag). The default is `minimal` since bd-cjt23, as are
/// the other per-kind tests, but this one keeps no flag so it follows the
/// default wherever it goes. The restored memory is found by its content, not
/// by its ID, so the test holds whether or not the default re-mints IDs.
#[test]
fn backup_restore_at_default_redaction_preserves_typed_memory_fields() -> TestResult {
    const CONTENT: &str = "Decision: keep the build cache on the remote workers.";
    let staging = tempfile::Builder::new()
        .prefix("ee-23-2-typed-")
        .tempdir()
        .map_err(|error| format!("create temp dir: {error}"))?;
    let workspace = staging.path().join("ws");
    let backup_dir = staging.path().join("backups");
    let side_path = staging.path().join("restored");
    fs::create_dir_all(&workspace).map_err(|error| format!("mkdir ws: {error}"))?;
    let ws = workspace.to_string_lossy().into_owned();
    let backup_dir_arg = backup_dir.to_string_lossy().into_owned();
    let side_path_arg = side_path.to_string_lossy().into_owned();

    run_ee(&["init", "--workspace", &ws, "--json"])?;
    let remembered = run_ee(&[
        "remember",
        CONTENT,
        "--level",
        "semantic",
        "--kind",
        "decision",
        "--field",
        "options=local",
        "--field",
        "options=remote",
        "--field",
        "chosen=remote",
        "--field",
        "rationale=keeps the SSD cold",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let source_id = json_str(&remembered, "/data/memory_id", "remember")?.to_owned();
    let source_conn = DbConnection::open_file(workspace.join(".ee/ee.db"))
        .map_err(|error| format!("open source db: {error}"))?;
    let source_fields = typed_fields_value(&source_conn, &source_id, "source")?;
    // Empty-world guard: the comparison below proves nothing unless the source
    // really holds the fields it was given.
    ensure_equal(
        &source_fields
            .pointer("/fields/chosen")
            .and_then(JsonValue::as_str),
        &Some("remote"),
        "source memory holds the typed field it was given",
    )?;

    let created = run_ee(&[
        "backup",
        "create",
        "--output-dir",
        &backup_dir_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;
    let backup_id = json_str(&created, "/data/backupId", "backup create")?;
    run_ee(&[
        "backup",
        "restore",
        backup_id,
        "--output-dir",
        &backup_dir_arg,
        "--side-path",
        &side_path_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;

    let restored_conn = DbConnection::open_file(side_path.join(".ee/ee.db"))
        .map_err(|error| format!("open restored db: {error}"))?;
    let restored_workspace_id = workspace_id_from_db(&restored_conn, &side_path)?;
    let restored: Vec<StoredMemory> = restored_conn
        .list_memories(&restored_workspace_id, None, true)
        .map_err(|error| format!("restored list_memories: {error}"))?
        .into_iter()
        .filter(|memory| memory.content == CONTENT)
        .collect();
    ensure_equal(
        &restored.len(),
        &1,
        "exactly one restored memory carries the content",
    )?;
    let restored_fields = typed_fields_value(&restored_conn, &restored[0].id, "restored")?;
    ensure_equal(
        &restored_fields,
        &source_fields,
        "typed fields after a default-redaction backup -> restore",
    )
}

/// One memory as `ee backup` sees it on each side of a restore (bd-cjt23).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct IdentityRow {
    content: String,
    id: String,
    trust_class: String,
}

/// What a CLI backup -> restore cycle did to memory identity (bd-cjt23).
struct IdentityRoundTrip {
    _staging: tempfile::TempDir,
    created: JsonValue,
    restored_report: JsonValue,
    source: Vec<IdentityRow>,
    restored: Vec<IdentityRow>,
}

fn identity_rows(db: &Path, workspace_path: &Path) -> Result<Vec<IdentityRow>, String> {
    let conn =
        DbConnection::open_file(db).map_err(|error| format!("open {}: {error}", db.display()))?;
    let workspace_id = workspace_id_from_db(&conn, workspace_path)?;
    let mut rows = conn
        .list_memories(&workspace_id, None, true)
        .map_err(|error| format!("list_memories {}: {error}", db.display()))?
        .into_iter()
        .map(|memory| IdentityRow {
            content: memory.content,
            id: memory.id,
            trust_class: memory.trust_class,
        })
        .collect::<Vec<_>>();
    rows.sort();
    Ok(rows)
}

/// Remember three memories through the CLI, back them up with `redaction`
/// (`None` = the default), and restore to a fresh side path using the same
/// workspace's keys.
fn cli_identity_round_trip(redaction: Option<&str>) -> Result<IdentityRoundTrip, String> {
    let staging = tempfile::Builder::new()
        .prefix("ee-cjt23-identity-")
        .tempdir()
        .map_err(|error| format!("create temp dir: {error}"))?;
    let workspace = staging.path().join("ws");
    let backup_dir = staging.path().join("backups");
    let side_path = staging.path().join("restored");
    fs::create_dir_all(&workspace).map_err(|error| format!("mkdir ws: {error}"))?;
    let ws = workspace.to_string_lossy().into_owned();
    let backup_dir_arg = backup_dir.to_string_lossy().into_owned();
    let side_path_arg = side_path.to_string_lossy().into_owned();

    run_ee(&["init", "--workspace", &ws, "--json"])?;
    for content in [
        "Alpha rule: run the formatter before committing.",
        "Beta fact: the index lives under the workspace store.",
        "Gamma decision: backups are recovery points.",
    ] {
        run_ee(&["remember", content, "--workspace", &ws, "--json"])?;
    }
    let source = identity_rows(&workspace.join(".ee/ee.db"), &workspace)?;

    let mut create_args = vec![
        "backup",
        "create",
        "--output-dir",
        &backup_dir_arg,
        "--workspace",
        &ws,
        "--json",
    ];
    if let Some(level) = redaction {
        create_args.extend(["--redaction", level]);
    }
    let created = run_ee(&create_args)?;
    let backup_id = json_str(&created, "/data/backupId", "backup create")?;
    let restored_report = run_ee(&[
        "backup",
        "restore",
        backup_id,
        "--output-dir",
        &backup_dir_arg,
        "--side-path",
        &side_path_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;
    let restored = identity_rows(&side_path.join(".ee/ee.db"), &side_path)?;
    Ok(IdentityRoundTrip {
        _staging: staging,
        created,
        restored_report,
        source,
        restored,
    })
}

fn restore_degraded_codes(report: &JsonValue) -> Vec<String> {
    report
        .pointer("/data/degraded")
        .and_then(JsonValue::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.get("code").and_then(JsonValue::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// A same-lineage restore keeps every (content, id, trust) row, completes, and
/// names no trust downgrade (bd-cjt23 ruling 2(b) through the real CLI).
fn ensure_same_lineage_identity(run: &IdentityRoundTrip) -> TestResult {
    // Empty-world guards: identity and trust comparisons prove nothing on an
    // empty or already-capped source.
    ensure_equal(&run.source.len(), &3, "source memories")?;
    ensure(
        run.source
            .iter()
            .all(|row| row.trust_class == "human_explicit"),
        format!("the source must hold human_explicit rows: {:?}", run.source),
    )?;
    ensure_equal(
        &run.restored,
        &run.source,
        "restored (content, id, trust) rows equal the source rows",
    )?;
    ensure_equal(
        &json_str(&run.restored_report, "/data/status", "backup restore")?,
        &"completed",
        "same-lineage restore completes",
    )?;
    ensure(
        !restore_degraded_codes(&run.restored_report)
            .iter()
            .any(|code| code == "verified_backup_trust_downgraded"),
        format!(
            "no trust downgrade on a same-lineage restore: {:?}",
            restore_degraded_codes(&run.restored_report)
        ),
    )
}

/// bd-cjt23 ruling 1: a default backup is a recovery point. It uses minimal
/// redaction, so restoring it with the source workspace's keys keeps every
/// memory id and `human_explicit` trust.
#[test]
fn default_backup_restore_keeps_every_memory_id_and_human_trust() -> TestResult {
    let run = cli_identity_round_trip(None)?;
    ensure_equal(
        &json_str(&run.created, "/data/redactionLevel", "backup create")?,
        &"minimal",
        "backup create defaults to minimal redaction",
    )?;
    ensure_same_lineage_identity(&run)
}

/// bd-cjt23 ruling 2(b) through the CLI, independent of which level is the
/// default: an explicit minimal backup keeps every id and `human_explicit`.
#[test]
fn explicit_minimal_backup_restore_keeps_every_memory_id_and_human_trust() -> TestResult {
    let run = cli_identity_round_trip(Some("minimal"))?;
    ensure_equal(
        &json_str(&run.created, "/data/redactionLevel", "backup create")?,
        &"minimal",
        "explicit minimal redaction",
    )?;
    ensure_same_lineage_identity(&run)
}

/// bd-cjt23: `--redaction standard` is the shareable backup. It re-mints every
/// memory id on restore while keeping the content.
#[test]
fn explicit_standard_backup_restore_remints_every_memory_id() -> TestResult {
    let run = cli_identity_round_trip(Some("standard"))?;
    ensure_equal(
        &json_str(&run.created, "/data/redactionLevel", "backup create")?,
        &"standard",
        "explicit standard redaction",
    )?;
    ensure_equal(&run.source.len(), &3, "source memories")?;
    ensure_equal(&run.restored.len(), &3, "restored memories")?;
    let contents = |rows: &[IdentityRow]| {
        let mut contents = rows
            .iter()
            .map(|row| row.content.clone())
            .collect::<Vec<_>>();
        contents.sort();
        contents
    };
    ensure_equal(
        &contents(&run.restored),
        &contents(&run.source),
        "standard restore keeps the content",
    )?;
    let reused = run
        .restored
        .iter()
        .filter(|row| run.source.iter().any(|source| source.id == row.id))
        .map(|row| row.id.clone())
        .collect::<Vec<_>>();
    ensure(
        reused.is_empty(),
        format!("standard restore must re-mint every id; reused {reused:?}"),
    )
}

/// A per-kind round-trip world: an initialized workspace plus the paths a
/// `backup create` / `backup restore --side-path` cycle needs.
struct KindRoundTrip {
    _staging: tempfile::TempDir,
    workspace: PathBuf,
    backup_dir: PathBuf,
    side_path: PathBuf,
}

impl KindRoundTrip {
    fn new(prefix: &str) -> Result<Self, String> {
        let staging = tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .map_err(|error| format!("create temp dir: {error}"))?;
        let workspace = staging.path().join("ws");
        fs::create_dir_all(&workspace).map_err(|error| format!("mkdir ws: {error}"))?;
        let world = Self {
            backup_dir: staging.path().join("backups"),
            side_path: staging.path().join("restored"),
            workspace,
            _staging: staging,
        };
        run_ee(&["init", "--workspace", &world.ws(), "--json"])?;
        Ok(world)
    }

    fn ws(&self) -> String {
        self.workspace.to_string_lossy().into_owned()
    }

    fn source_db(&self) -> Result<DbConnection, String> {
        DbConnection::open_file(self.workspace.join(".ee/ee.db"))
            .map_err(|error| format!("open source db: {error}"))
    }

    fn restored_db(&self) -> Result<DbConnection, String> {
        DbConnection::open_file(self.side_path.join(".ee/ee.db"))
            .map_err(|error| format!("open restored db: {error}"))
    }

    /// `backup create --redaction minimal`, then restore to the side path.
    /// Minimal keeps memory IDs, as does the default backup policy. The
    /// explicit level keeps these focused recovery fixtures independent of
    /// configured workspace redaction defaults.
    fn backup_minimal_and_restore(&self) -> Result<JsonValue, String> {
        let ws = self.ws();
        let backup_dir = self.backup_dir.to_string_lossy().into_owned();
        let side_path = self.side_path.to_string_lossy().into_owned();
        let created = run_ee(&[
            "backup",
            "create",
            "--redaction",
            "minimal",
            "--output-dir",
            &backup_dir,
            "--workspace",
            &ws,
            "--json",
        ])?;
        let backup_id = json_str(&created, "/data/backupId", "backup create")?;
        run_ee(&[
            "backup",
            "restore",
            backup_id,
            "--output-dir",
            &backup_dir,
            "--side-path",
            &side_path,
            "--workspace",
            &ws,
            "--json",
        ])
    }
}

#[cfg(feature = "graph")]
#[test]
fn backup_restore_preserves_graph_history_only_for_matching_memory_ids() -> TestResult {
    use ee::db::GraphSnapshotStatus;

    let world = KindRoundTrip::new("ee-graph-history-")?;
    let ws = world.ws();
    let remember = |text: &str| -> Result<String, String> {
        let response = run_ee(&[
            "remember",
            text,
            "--level",
            "semantic",
            "--kind",
            "fact",
            "--workspace",
            &ws,
            "--json",
        ])?;
        Ok(json_str(&response, "/data/memory_id", "remember")?.to_owned())
    };
    let first = remember("Review the birch checklist before deployment")?;
    let second = remember("Record the hyacinth checklist after the release")?;
    run_ee(&[
        "--workspace",
        &ws,
        "--json",
        "link",
        &first,
        &second,
        "--relation",
        "supports",
    ])?;
    for _ in 0..2 {
        run_ee(&["--workspace", &ws, "--json", "graph", "snapshot", "refresh"])?;
    }

    let history = |db: DbConnection, path: &Path| -> Result<_, String> {
        let id = workspace_id_from_db(&db, path)?;
        let rows = db
            .list_graph_snapshots(&id, Some(GraphSnapshotType::MemoryLinks), 10)
            .map_err(|e| e.to_string())?;
        let mut result = Vec::new();
        for row in rows {
            let metrics: JsonValue =
                serde_json::from_str(&row.metrics_json).map_err(|e| e.to_string())?;
            let nodes = metrics["nodes"].as_array().ok_or("missing graph nodes")?;
            for memory_id in [&first, &second] {
                ensure(
                    nodes
                        .iter()
                        .any(|node| node["memoryId"] == memory_id.as_str()),
                    format!("missing memory {memory_id} in graph {}", row.id),
                )?;
            }
            result.push((row.status, row.id, row.created_at, row.content_hash));
        }
        Ok(result)
    };
    let source = history(world.source_db()?, &world.workspace)?;
    ensure_equal(&source.len(), &2, "source graph history")?;
    ensure_equal(&source[0].0, &GraphSnapshotStatus::Valid, "latest graph")?;
    ensure_equal(&source[1].0, &GraphSnapshotStatus::Archived, "older graph")?;
    world.backup_minimal_and_restore()?;
    ensure_equal(
        &history(world.restored_db()?, &world.side_path)?,
        &source,
        "restored graph history",
    )?;

    // Graph files are normally written even without --include-derived.
    let standard = run_ee(&[
        "backup",
        "create",
        "--workspace",
        &ws,
        "--redaction",
        "standard",
        "--json",
    ])?;
    ensure_equal(
        &standard
            .pointer("/data/graphCache/included")
            .and_then(JsonValue::as_bool),
        &Some(false),
        "standard graph cache inclusion",
    )?;
    let backup = json_str(&standard, "/data/backupPath", "backup create")?;
    ensure(
        !Path::new(backup).join("derived/graph").exists(),
        "standard backup kept graph files with source memory IDs",
    )
}

/// bd-1n0np.23.2: sentinel specs survive backup -> restore unchanged, every
/// field of every spec, including the memory each belongs to.
#[test]
fn backup_restore_preserves_memory_sentinel_specs() -> TestResult {
    let world = KindRoundTrip::new("ee-23-2-sentinel-specs-")?;
    let remembered = run_ee(&[
        "remember",
        "The workspace keeps a README and a Cargo manifest at its root.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--sentinel",
        "path_exists:README.md",
        "--sentinel",
        "path_exists:Cargo.toml",
        "--workspace",
        &world.ws(),
        "--json",
    ])?;
    let memory_id = json_str(&remembered, "/data/memory_id", "remember")?.to_owned();
    let source_specs = world
        .source_db()?
        .list_memory_sentinel_specs(&memory_id)
        .map_err(|error| format!("source list_memory_sentinel_specs: {error}"))?;
    // Empty-world guard: two specs were attached, so two must be stored.
    ensure_equal(&source_specs.len(), &2, "source sentinel specs stored")?;

    world.backup_minimal_and_restore()?;

    let restored_specs = world
        .restored_db()?
        .list_memory_sentinel_specs(&memory_id)
        .map_err(|error| format!("restored list_memory_sentinel_specs: {error}"))?;
    ensure_equal(
        &restored_specs,
        &source_specs,
        "sentinel specs after backup -> restore",
    )
}

/// The query-miss ledger's rows, compared whole except for `workspace_id`,
/// which names the store the row lives in: a side-path restore is a different
/// store.
fn query_miss_rows(
    conn: &DbConnection,
    side: &str,
) -> Result<Vec<ee::db::StoredAuditEntry>, String> {
    let mut rows = conn
        .list_audit_by_action(ee::db::audit_actions::SEARCH_MISS_RECORDED, None)
        .map_err(|error| format!("{side} list_audit_by_action: {error}"))?;
    for row in &mut rows {
        row.workspace_id = None;
    }
    rows.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(rows)
}

/// bd-1n0np.23.2: the query-miss ledger survives backup -> restore, and restore
/// does not invent it.
///
/// The ledger is not a table: it is `audit_log` rows with action
/// `search.miss_recorded`. `audit_log` is append-only (a trigger aborts
/// DELETE), so the "rows removed" control cannot be staged by deleting rows in
/// a source store. Arm 2 therefore uses a store that never recorded a miss:
/// it must restore with none, so the rows arm 1 finds come from the backup and
/// not from anything the restore produced.
#[test]
fn backup_restore_preserves_query_miss_ledger_and_does_not_invent_it() -> TestResult {
    // Arm 1: a store with recorded misses.
    let world = KindRoundTrip::new("ee-23-2-miss-ledger-")?;
    let ws = world.ws();
    run_ee(&[
        "remember",
        "The release checklist runs cargo fmt before tagging.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--workspace",
        &ws,
        "--json",
    ])?;
    // An unsupported ask records an abstention independently of search
    // scoring. The row below is the witness regardless of the command's exit
    // status. The separate search case also checks the restored consumer.
    run_ee_output(&[
        "ask",
        "Which zebra orbits the quantum marmalade moon?",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let source_rows = query_miss_rows(&world.source_db()?, "source")?;
    // Empty-world guard: the ask must have recorded a miss, or the comparison
    // below compares two empty ledgers.
    ensure(
        !source_rows.is_empty(),
        "source ask recorded no query-miss row",
    )?;
    world.backup_minimal_and_restore()?;
    ensure_equal(
        &query_miss_rows(&world.restored_db()?, "restored")?,
        &source_rows,
        "query-miss ledger after backup -> restore",
    )?;

    // Arm 2: a store that never recorded a miss restores with none.
    let quiet = KindRoundTrip::new("ee-23-2-miss-ledger-quiet-")?;
    run_ee(&[
        "remember",
        "The release checklist runs cargo fmt before tagging.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--workspace",
        &quiet.ws(),
        "--json",
    ])?;
    ensure(
        query_miss_rows(&quiet.source_db()?, "quiet source")?.is_empty(),
        "quiet source has no query-miss rows",
    )?;
    quiet.backup_minimal_and_restore()?;
    ensure(
        query_miss_rows(&quiet.restored_db()?, "quiet restored")?.is_empty(),
        "restore invented query-miss rows the backup did not carry",
    )
}

/// Comparing rows without workspace IDs cannot detect a restore that leaves
/// demand attached to the source workspace. Exercise the consumer on both sides.
#[cfg(feature = "lexical-bm25")]
#[test]
fn backup_restore_keeps_empty_search_demand_visible_to_learn_gaps() -> TestResult {
    let world = KindRoundTrip::new("ee-miss-recovery-")?;
    let ws = world.ws();
    run_ee(&[
        "remember",
        "Review the release checklist before tagging.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--workspace",
        &ws,
        "--json",
    ])?;
    run_ee(&["index", "rebuild", "--workspace", &ws, "--json"])?;
    let query = "missingnarwhalrecord";
    for _ in 0..3 {
        let search = run_ee(&[
            "search",
            query,
            "--source-mode",
            "lexical_only",
            "--no-global",
            "--relevance-floor",
            "0.99",
            "--workspace",
            &ws,
            "--json",
        ])?;
        if json_str(&search, "/data/queryAssist/weakResultReason", "search")? != "empty_results"
            || json_u64(&search, "/data/queryAssist/candidateCount", "search")? != 0
        {
            return Err(format!("expected an empty lexical search, got {search}"));
        }
    }
    let expected_hash = ee::obs::audit_events::query_hash(query);
    let check_gap = |workspace: &str| {
        let report = run_ee(&["learn", "gaps", "--workspace", workspace, "--json"])?;
        ensure(
            json_u64(&report, "/scannedMissCount", "learn gaps")? == 3
                && json_u64(&report, "/clusterCount", "learn gaps")? == 1
                && json_u64(&report, "/gaps/0/missCount", "learn gaps")? == 3
                && json_str(&report, "/gaps/0/queryHash", "learn gaps")? == expected_hash
                && report.pointer("/gaps/0/reasons") == Some(&serde_json::json!(["empty_results"]))
                && !report.to_string().contains(query),
            format!("expected one hash-only gap in {workspace}, got {report}"),
        )
    };
    check_gap(&ws)?;
    world.backup_minimal_and_restore()?;
    check_gap(&world.side_path.to_string_lossy())
}

/// What anchor extraction produced for a memory, as a sorted set.
///
/// Anchors are not copied by backup: restore re-extracts them from the memory
/// content (backup_table_policy: derived_rebuildable / rebuild_on_restore),
/// once when the import inserts the memory and again when restore's index
/// rebuild backfills any memory left without anchors. So
/// the set compares what extraction yields: kind, value hash, redacted value,
/// captured-span hash, confidence and freshness. Left out on purpose:
/// `generation` and the timestamps (when the row was written), and `source` /
/// `provenance` (which write path ran the extraction; on restore it is import).
fn extracted_anchor_set(
    conn: &DbConnection,
    memory_id: &str,
    side: &str,
) -> Result<Vec<String>, String> {
    let mut anchors: Vec<String> = conn
        .list_memory_anchors(memory_id)
        .map_err(|error| format!("{side} list_memory_anchors: {error}"))?
        .iter()
        .map(|anchor| {
            format!(
                "{:?}|{}|{}|{}|{}|{:?}",
                anchor.anchor_kind,
                anchor.anchor_value_hash,
                anchor.redacted_anchor_value,
                anchor.captured_span_hash,
                anchor.confidence,
                anchor.freshness_state,
            )
        })
        .collect();
    anchors.sort();
    Ok(anchors)
}

/// bd-1n0np.23.2: a restored memory's anchors are the same set its source had.
#[test]
fn backup_restore_re_extracts_the_same_memory_anchors() -> TestResult {
    let world = KindRoundTrip::new("ee-23-2-anchors-")?;
    // Extraction is precision-first: it takes explicit `anchor:KIND:VALUE`
    // tokens, schema IDs and code fragments, not bare prose paths.
    let remembered = run_ee(&[
        "remember",
        "Backups carry ee.backup.recovery_inventory.v1; see anchor:path:src/core/backup.rs and anchor:env_var:EE_WORKSPACE.",
        "--level",
        "procedural",
        "--kind",
        "rule",
        "--workspace",
        &world.ws(),
        "--json",
    ])?;
    let memory_id = json_str(&remembered, "/data/memory_id", "remember")?.to_owned();
    let source_anchors = extracted_anchor_set(&world.source_db()?, &memory_id, "source")?;
    // Empty-world guard: the content carries a schema ID and two explicit
    // anchors, so extraction must have produced anchors, or the comparison
    // below compares two empty sets.
    ensure(
        !source_anchors.is_empty(),
        "source memory has no extracted anchors",
    )?;

    world.backup_minimal_and_restore()?;

    ensure_equal(
        &extracted_anchor_set(&world.restored_db()?, &memory_id, "restored")?,
        &source_anchors,
        "anchors re-extracted on restore",
    )
}

/// The latest sentinel status per spec for one memory.
fn sentinel_statuses(
    conn: &DbConnection,
    memory_id: &str,
    side: &str,
) -> Result<BTreeMap<String, String>, String> {
    Ok(conn
        .latest_memory_sentinel_results_for_memory(memory_id)
        .map_err(|error| format!("{side} latest_memory_sentinel_results_for_memory: {error}"))?
        .into_iter()
        .map(|result| (result.spec_hash, format!("{:?}", result.status)))
        .collect())
}

/// Run `ee sentinel check` on a workspace. Its exit status is not asserted: a
/// failing sentinel is a result, not a command error. The caller's guard on
/// the stored results carries this output if nothing was recorded.
fn sentinel_check(workspace: &str) -> Result<String, String> {
    let output = run_ee_output(&["sentinel", "check", "--workspace", workspace, "--json"])?;
    Ok(format!(
        "exit {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    ))
}

/// bd-1n0np.23.2: sentinel results are not copied by backup. Restore records
/// that they "must be checked afresh" (backup_table_policy:
/// derived_rebuildable / rebuild_on_restore), so the oracle is a re-check:
/// `ee sentinel check` on the restored store gives the same status per spec as
/// it gave on the source. Both targets are independent of the working tree,
/// because restore brings back the store, not the workspace's files.
#[test]
fn backup_restore_then_sentinel_recheck_reproduces_statuses() -> TestResult {
    let world = KindRoundTrip::new("ee-23-2-sentinel-results-")?;
    let ws = world.ws();
    let remembered = run_ee(&[
        "remember",
        "No generated file should exist, and EE_WORKSPACE stays a registered variable.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--sentinel",
        "path_exists:no/such/generated/file.txt",
        "--sentinel",
        "env_var_registered:EE_WORKSPACE",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let memory_id = json_str(&remembered, "/data/memory_id", "remember")?.to_owned();
    let source_check = sentinel_check(&ws)?;
    let source = sentinel_statuses(&world.source_db()?, &memory_id, "source")?;
    // Empty-world guard: two specs were attached and checked, so there must be
    // a result for each, or the comparison below compares two empty maps.
    ensure(
        source.len() == 2,
        format!("expected a source result per spec, got {source:?}\n{source_check}"),
    )?;

    world.backup_minimal_and_restore()?;

    let restored_check = sentinel_check(&world.side_path.to_string_lossy())?;
    ensure_equal(
        &sentinel_statuses(&world.restored_db()?, &memory_id, "restored")?,
        &source,
        &format!("sentinel statuses after restore and a re-check\n{restored_check}"),
    )
}

/// bd-1n0np.23.2: workspace generations are not copied (backup_table_policy:
/// derived_rebuildable / rebuild_on_restore); triggers on workspace and memory
/// writes rebuild them while restore imports. The value counts writes, so a
/// restored store legitimately differs from its source. The oracle is that the
/// restored store HAS a generation and that it still increases on a new write.
#[test]
fn backup_restore_rebuilds_a_workspace_generation_that_still_increases() -> TestResult {
    let world = KindRoundTrip::new("ee-23-2-generation-")?;
    run_ee(&[
        "remember",
        "Generations advance on every durable write.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--workspace",
        &world.ws(),
        "--json",
    ])?;
    let source_conn = world.source_db()?;
    let source_workspace_id = workspace_id_from_db(&source_conn, &world.workspace)?;
    // Empty-world guard: without a source generation there is nothing for the
    // restore to have rebuilt.
    ensure(
        source_conn
            .get_workspace_generation(&source_workspace_id)
            .map_err(|error| format!("source get_workspace_generation: {error}"))?
            .is_some(),
        "source store has no workspace generation",
    )?;
    drop(source_conn);

    world.backup_minimal_and_restore()?;

    let restored_conn = world.restored_db()?;
    let restored_workspace_id = workspace_id_from_db(&restored_conn, &world.side_path)?;
    let restored = restored_conn
        .get_workspace_generation(&restored_workspace_id)
        .map_err(|error| format!("restored get_workspace_generation: {error}"))?
        .ok_or("restored store has no workspace generation")?;
    drop(restored_conn);
    run_ee(&[
        "remember",
        "A write after restore advances the restored generation.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--workspace",
        &world.side_path.to_string_lossy(),
        "--json",
    ])?;
    let after_write = world
        .restored_db()?
        .get_workspace_generation(&restored_workspace_id)
        .map_err(|error| format!("restored get_workspace_generation after write: {error}"))?
        .ok_or("restored store lost its workspace generation after a write")?;
    ensure(
        after_write > restored,
        format!("restored generation did not increase on a write: {restored} -> {after_write}"),
    )
}

/// The `hash` of the hash-manifest entry with this `label`.
fn attest_manifest_hash<'a>(attest: &'a JsonValue, label: &str) -> Option<&'a str> {
    attest
        .pointer("/data/bundle/hashManifest/entries")?
        .as_array()?
        .iter()
        .find(|entry| entry.get("label").and_then(JsonValue::as_str) == Some(label))?
        .get("hash")?
        .as_str()
}

/// The `(id, contentHash)` of each evidence entry of this `kind`, sorted.
fn attest_evidence(attest: &JsonValue, kind: &str) -> Vec<(String, String)> {
    let mut entries: Vec<(String, String)> = attest
        .pointer("/data/bundle/evidenceManifest/entries")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry.get("kind").and_then(JsonValue::as_str) == Some(kind))
        .map(|entry| {
            let field = |name: &str| {
                entry
                    .get(name)
                    .and_then(JsonValue::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            (field("id"), field("contentHash"))
        })
        .collect();
    entries.sort();
    entries
}

/// The replacement hashes the redaction manifest records for this `field`, sorted.
fn attest_redaction_hashes(attest: &JsonValue, field: &str) -> Vec<String> {
    let mut hashes: Vec<String> = attest
        .pointer("/data/bundle/redactionManifest/entries")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry.get("field").and_then(JsonValue::as_str) == Some(field))
        .filter_map(|entry| entry.get("replacementHash").and_then(JsonValue::as_str))
        .map(str::to_owned)
        .collect();
    hashes.sort();
    hashes
}

/// The `field` of every omission the bundle declares.
fn attest_omissions(attest: &JsonValue) -> Vec<String> {
    attest
        .pointer("/data/bundle/omissions")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .filter_map(|omission| omission.get("field").and_then(JsonValue::as_str))
        .map(str::to_owned)
        .collect()
}

/// bd-1n0np.23.2: attestation bundles are not stored; `ee attest memory` builds
/// one on read from the memory, its links, anchors, audit rows and seal. The
/// bundle includes recovery history as well as the original memory evidence:
///
/// - The subject, content, links, trust/validity and memory provenance chain
///   remain equal. Recovery preserves absent provenance, and the re-extracted
///   anchors retain their original provenance and redacted values.
/// - Recovery adds exactly one audit row for the memory while preserving every
///   source audit. The audit manifest and aggregate bundle therefore change.
/// - Anchor timestamps can reflect re-extraction, so the aggregate anchor
///   hash is not a content-identity oracle.
///
/// `--redaction minimal` keeps the memory ID the bundle names.
#[test]
fn backup_restore_keeps_attestation_content_and_changes_only_custody() -> TestResult {
    let world = KindRoundTrip::new("ee-23-2-attestation-")?;
    let ws = world.ws();
    let remembered = run_ee(&[
        "remember",
        "Backups carry ee.backup.recovery_inventory.v1 and anchor:path:src/core/backup.rs.",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let memory_id = json_str(&remembered, "/data/memory_id", "remember")?.to_owned();
    let source = run_ee(&["attest", "memory", &memory_id, "--workspace", &ws, "--json"])?;
    // Empty-world guard: the source attestation must name this memory and
    // carry a bundle hash, or the comparison below compares two empty shapes.
    ensure_equal(
        &source
            .pointer("/data/subjectId")
            .and_then(JsonValue::as_str),
        &Some(memory_id.as_str()),
        "source attestation names the memory",
    )?;
    ensure(
        source
            .pointer("/data/bundleHash")
            .and_then(JsonValue::as_str)
            .is_some_and(|hash| !hash.is_empty()),
        "source attestation has a bundle hash",
    )?;

    world.backup_minimal_and_restore()?;

    let restored = run_ee(&[
        "attest",
        "memory",
        &memory_id,
        "--workspace",
        &world.side_path.to_string_lossy(),
        "--json",
    ])?;

    // CONTENT: equal.
    for pointer in ["/data/subjectKind", "/data/subjectId"] {
        ensure_equal(
            &restored.pointer(pointer),
            &source.pointer(pointer),
            pointer,
        )?;
    }
    for label in [
        "memory.redacted_content",
        "memory.links",
        "memory.trust_validity",
        "memory.provenance_chain",
    ] {
        ensure(
            attest_manifest_hash(&source, label).is_some(),
            format!("source attestation has no {label} hash"),
        )?;
        ensure_equal(
            &attest_manifest_hash(&restored, label),
            &attest_manifest_hash(&source, label),
            label,
        )?;
    }
    ensure_equal(
        &attest_evidence(&restored, "memory"),
        &attest_evidence(&source, "memory"),
        "the memory's own evidence entry (id and content hash)",
    )?;
    let anchor_ids = |attest: &JsonValue| -> Vec<String> {
        attest_evidence(attest, "memory_anchor")
            .into_iter()
            .map(|(id, _)| id)
            .collect()
    };
    ensure(
        !anchor_ids(&source).is_empty(),
        "source attestation has no anchor evidence",
    )?;
    ensure_equal(
        &anchor_ids(&restored),
        &anchor_ids(&source),
        "anchor evidence ids",
    )?;
    for field in ["memory.content", "memoryAnchors[].redactedAnchorValue"] {
        ensure_equal(
            &attest_redaction_hashes(&restored, field),
            &attest_redaction_hashes(&source, field),
            field,
        )?;
    }

    // Recovery does not invent provenance for the memory or its anchors.
    ensure(
        attest_redaction_hashes(&source, "memory.provenanceUri").is_empty(),
        "the source memory has no provenance URI",
    )?;
    ensure_equal(
        &attest_redaction_hashes(&restored, "memory.provenanceUri"),
        &attest_redaction_hashes(&source, "memory.provenanceUri"),
        "the restored memory retains absent provenance",
    )?;
    let omission = "publicProjection.provenanceUri".to_owned();
    ensure(
        !attest_omissions(&source).contains(&omission)
            && !attest_omissions(&restored).contains(&omission),
        "neither bundle invents a provenance URI omission",
    )?;

    ensure(
        !attest_redaction_hashes(&source, "memoryAnchors[].provenance").is_empty(),
        "the source has anchor provenance to compare",
    )?;
    ensure_equal(
        &attest_redaction_hashes(&restored, "memoryAnchors[].provenance"),
        &attest_redaction_hashes(&source, "memoryAnchors[].provenance"),
        "restored anchor provenance matches the original evidence",
    )?;

    // CUSTODY: restore adds exactly one audit row and keeps every source row.
    let source_audit = attest_evidence(&source, "audit_log");
    let restored_audit = attest_evidence(&restored, "audit_log");
    ensure(
        restored_audit.len() == source_audit.len() + 1
            && source_audit.iter().all(|row| restored_audit.contains(row)),
        format!("audit evidence: source {source_audit:?}, restored {restored_audit:?}"),
    )?;

    // The recovery event changes the audit manifest and bundle, while the
    // memory's own provenance chain above remains identical.
    ensure(
        attest_manifest_hash(&restored, "memory.audit")
            != attest_manifest_hash(&source, "memory.audit"),
        "the audit manifest must include the recovery event",
    )?;
    ensure(
        restored.pointer("/data/bundleHash") != source.pointer("/data/bundleHash"),
        "the bundle must distinguish the recovered audit history",
    )
}

/// bd-cjt23: round-trip CONTENT identity, asserted on the records root.
///
/// THE BEAD'S ASSERTION COULD NEVER HAVE HELD. It compared `data.recordsHash`
/// across backup -> restore -> re-backup. `recordsHash` covers the whole of
/// records.jsonl, whose header and footer carry THIS backup's own export id and
/// timestamps, so two backups of byte-identical content never share it.
/// `scripts/e2e_backup_roundtrip.sh` says so in those terms and moved the
/// assertion to the footer's `authentication.recordsRoot`, which covers only
/// the emitted memory, tag and link lines. A red from an unsatisfiable
/// assertion is an instrument defect, not a product defect.
///
/// THE BEAD'S SECOND HALF WAS TRUE, which is why this test exists: "the Rust
/// target claimed to supersede this check does not contain it". Before this
/// test, `recordsRoot` appeared ZERO times in this file. The property was
/// checked only by the shell e2e -- which is itself an ORPHAN that nothing
/// invokes (bd-udjrq) and cannot run on the `--clean-overlay` lane anyway,
/// because `--job` and `--clean-overlay` are mutually exclusive. So round-trip
/// identity had no pinned-revision proof anywhere.
///
/// BOTH POLARITIES, because an identity assertion with no negative control
/// passes equally well against a root that is constant for every input -- which
/// is the failure mode that produced the original bead:
///     same content    -> same root       (the identity claim)
///     changed content -> different root  (proves the root is content-bearing)
#[test]
fn re_backup_of_restored_state_reproduces_the_records_root() -> TestResult {
    let _trace = test_tracing::init_test_tracing(
        "bd-cjt23",
        "re_backup_of_restored_state_reproduces_the_records_root",
    );
    let staging = tempfile::Builder::new()
        .prefix("ee-cjt23-records-root-")
        .tempdir()
        .map_err(|error| format!("create temp dir: {error}"))?;

    let workspace = staging.path().join("ws");
    std::fs::create_dir_all(&workspace).map_err(|error| format!("mkdir ws: {error}"))?;
    let ws = workspace.to_string_lossy().into_owned();
    let first_dir = staging
        .path()
        .join("backup-1")
        .to_string_lossy()
        .into_owned();
    let second_dir = staging
        .path()
        .join("backup-2")
        .to_string_lossy()
        .into_owned();
    let third_dir = staging
        .path()
        .join("backup-3")
        .to_string_lossy()
        .into_owned();
    let side_arg = staging
        .path()
        .join("restored")
        .to_string_lossy()
        .into_owned();

    let init = run_ee(&["--workspace", &ws, "--json", "init"])?;
    ensure_equal(
        &init.pointer("/data/status").and_then(JsonValue::as_str),
        &Some("created"),
        "init status",
    )?;

    // Content spread across levels, kinds and tags, so the root covers memory,
    // tag AND link lines rather than a single trivial record.
    for (level, kind, content, tags) in [
        (
            "procedural",
            "rule",
            "Assert the records root, never the records hash",
            "cjt23,roundtrip",
        ),
        (
            "semantic",
            "fact",
            "recordsHash carries this backup's own export id",
            "cjt23,instrument",
        ),
        (
            "episodic",
            "observation",
            "The shell e2e named the cause in a comment",
            "cjt23",
        ),
    ] {
        run_ee(&[
            "remember",
            content,
            "--level",
            level,
            "--kind",
            kind,
            "--tags",
            tags,
            "--workspace",
            &ws,
            "--json",
        ])?;
    }

    let first = run_ee(&[
        "backup",
        "create",
        "--output-dir",
        &first_dir,
        "--redaction",
        "none",
        "--include-graph-cache=false",
        "--workspace",
        &ws,
        "--json",
    ])?;
    let first_path = json_str(&first, "/data/backupPath", "first backup")?.to_owned();
    let root_before = records_root(&first, "first backup")?;

    let restore = run_ee(&[
        "backup",
        "restore",
        &first_path,
        "--side-path",
        &side_arg,
        "--workspace",
        &ws,
        "--json",
    ])?;
    let restored_db = restore
        .pointer("/data/restoredDatabasePath")
        .or_else(|| restore.pointer("/data/databasePath"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("restore reported no restored database path: {restore}"))?
        .to_owned();
    // The restore must have put the store UNDER the side path we asked for. The
    // re-backups below address it by `--workspace side_arg`, which is only the
    // same store if this holds; without it they could silently re-backup the
    // SOURCE workspace and the identity assertion would compare a backup with
    // itself and always pass.
    ensure(
        restored_db.starts_with(&side_arg),
        format!("restore placed the store outside --side-path {side_arg}: {restored_db}"),
    )?;
    let imported = restore
        .pointer("/data/counts/memoriesImported")
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| format!("restore reported no numeric memoriesImported: {restore}"))?;
    // Guard the guard: a restore that imported nothing would make the identity
    // assertion below pass over an empty corpus, which proves nothing.
    ensure(
        imported >= 3,
        format!("restore must import the seeded memories, imported {imported}"),
    )?;

    // ADDRESS THE RESTORED STORE BY ITS OWN WORKSPACE ROOT, not by the source
    // workspace plus an overridden --database.
    //
    // `--workspace <source> --database <restored>` looks equivalent and is not:
    // the restored database carries no row for the SOURCE workspace path, so
    // `backup create` refuses with `{"code":"not_found","message":"workspace not
    // found: <source>"}` in 0 s. Probed directly before fixing this.
    //
    // I had copied that pairing from scripts/e2e_backup_roundtrip.sh, which does
    // `ee backup create --workspace "$WS" --database "$rs_db"`. That script is one
    // of the 52 e2e orphans nothing invokes (bd-udjrq), so the pairing had never
    // executed anywhere -- which is exactly how an unexecuted pattern propagates.
    let second = run_ee(&[
        "backup",
        "create",
        "--output-dir",
        &second_dir,
        "--redaction",
        "none",
        "--include-graph-cache=false",
        "--workspace",
        &side_arg,
        "--json",
    ])?;
    let root_after = records_root(&second, "second backup")?;

    ensure_equal(
        &root_after,
        &root_before,
        "re-backup of restored state must reproduce the records root (round-trip identity)",
    )?;

    // NEGATIVE CONTROL, sharing the mechanism: same command, same store, one
    // more memory. If this root also matched, the assertion above would be
    // measuring a constant and the identity claim would be vacuous.
    run_ee(&[
        "remember",
        "A fourth memory must move the records root",
        "--level",
        "semantic",
        "--kind",
        "fact",
        "--tags",
        "cjt23,control",
        "--workspace",
        &side_arg,
        "--json",
    ])?;
    let third = run_ee(&[
        "backup",
        "create",
        "--output-dir",
        &third_dir,
        "--redaction",
        "none",
        "--include-graph-cache=false",
        "--workspace",
        &side_arg,
        "--json",
    ])?;
    let root_changed = records_root(&third, "third backup")?;
    ensure(
        root_changed != root_before,
        format!(
            "adding a memory must move the records root, but it stayed {root_before}: the identity assertion above would be vacuous"
        ),
    )
}

/// The footer's content root for one backup report.
///
/// Fails when the footer carries no `authentication.recordsRoot`: this target is
/// built from the tree under test, where `finalize_records_root` exists, so
/// absence is a regression rather than an older-binary tolerance case. The
/// shell e2e drops that case as "unmeasured" because it must tolerate an older
/// installed binary; this target must not.
fn records_root(report: &JsonValue, context: &str) -> Result<String, String> {
    let records = records_path_from_report(report, context)?;
    let parsed = read_jsonl_records(&records)?;
    let footer = parsed
        .last()
        .ok_or_else(|| format!("{} is empty", records.display()))?;
    footer
        .pointer("/authentication/recordsRoot")
        .and_then(JsonValue::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            format!(
                "{} footer carries no authentication.recordsRoot: {}",
                records.display(),
                json_brief(footer)
            )
        })
}
