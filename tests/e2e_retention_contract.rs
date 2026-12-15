use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

type TestResult = Result<(), String>;

fn repo_file(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

fn read_repo_file(path: &str) -> Result<String, String> {
    fs::read_to_string(repo_file(path)).map_err(|error| format!("failed to read `{path}`: {error}"))
}

fn target_tmp_dir() -> PathBuf {
    option_env!("CARGO_TARGET_TMPDIR").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/e2e-retention-contract"),
        PathBuf::from,
    )
}

#[test]
fn shared_helper_defines_retention_manifest_and_guarded_cleanup() -> TestResult {
    let source = read_repo_file("scripts/e2e_overhaul/lib/shared.sh")?;
    for expected in [
        "EPIC_RETENTION_MANIFEST",
        "ee.e2e.retention_manifest.v1",
        "_epic_workspace_owned_by_setup",
        "retained_by_keep_workspace",
        "retained_cleanup_refused_unowned_path",
        "removed_by_default_cleanup",
        "EE_E2E_KEEP_WORKSPACE",
        "e2e_retention_manifest.json",
    ] {
        if !source.contains(expected) {
            return Err(format!("shared e2e helper missing `{expected}`"));
        }
    }

    let keep_pos = source
        .find("_epic_keep_workspace_enabled")
        .ok_or_else(|| "shared helper missing keep-workspace predicate".to_owned())?;
    let rm_pos = source
        .find("rm -rf \"$EPIC_WORKSPACE\"")
        .ok_or_else(|| "shared helper missing expected workspace cleanup command".to_owned())?;
    if keep_pos > rm_pos {
        return Err("workspace cleanup must be gated by keep-workspace handling".to_owned());
    }

    let ownership_pos = source
        .find("! _epic_workspace_owned_by_setup")
        .ok_or_else(|| "shared helper missing ownership proof before cleanup".to_owned())?;
    if ownership_pos > rm_pos {
        return Err("workspace cleanup must check setup ownership before rm -rf".to_owned());
    }

    Ok(())
}

#[test]
fn overhaul_epic_scripts_do_not_delete_workspaces_directly() -> TestResult {
    let root = repo_file("scripts/e2e_overhaul");
    for entry in fs::read_dir(&root).map_err(|error| format!("failed to read {root:?}: {error}"))? {
        let entry = entry.map_err(|error| format!("failed to read dir entry: {error}"))?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("sh") {
            continue;
        }
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("failed to read {}: {error}", path.display()))?;
        if text.contains("rm -rf") {
            return Err(format!(
                "{} deletes recursively instead of using shared retention cleanup",
                path.display()
            ));
        }
    }
    Ok(())
}

#[test]
fn testing_strategy_documents_e2e_retention_contract() -> TestResult {
    let docs = read_repo_file("docs/testing-strategy.md")?;
    for expected in [
        "ee.e2e.retention_manifest.v1",
        "EE_E2E_KEEP_WORKSPACE=1",
        "EE_E2E_KEEP_ARTIFACTS=1",
        "e2e_retention_manifest.json",
        "retained workspace",
    ] {
        if !docs.contains(expected) {
            return Err(format!(
                "testing strategy missing retention detail `{expected}`"
            ));
        }
    }
    Ok(())
}

#[test]
fn keep_workspace_runtime_writes_manifest_and_preserves_workspace() -> TestResult {
    // Retained logs from a previous process must never satisfy this run.
    let root = target_tmp_dir();
    fs::create_dir_all(&root).map_err(|error| error.to_string())?;
    let run_dir = tempfile::Builder::new()
        .prefix("j11-retention-")
        .tempdir_in(root.canonicalize().map_err(|error| error.to_string())?)
        .map_err(|error| error.to_string())?
        .keep();
    let test_log = run_dir.join("j1.jsonl");
    let binary = env!("CARGO_BIN_EXE_ee");
    let script = r#"set -uo pipefail
source "$1" || exit 2
epic_setup j11_retention_probe
printf '%s\n' "$EPIC_RETENTION_MANIFEST"
exit 7
"#;

    let probe = run_dir.join("retention-probe.sh");
    fs::write(&probe, script).map_err(|error| format!("write retention probe: {error}"))?;
    let output = Command::new("bash")
        .arg(probe)
        .arg(repo_file("scripts/e2e_overhaul/lib/shared.sh"))
        // Isolate Bash itself before it can load BASH_ENV or the shared helper.
        .env_clear()
        .envs(crate::isolated_ee::driver_environment())
        .env("HOME", &run_dir)
        .env("USERPROFILE", &run_dir)
        .env("TMPDIR", &run_dir)
        .env("EE_BINARY", binary)
        .env("EE_EMBED_DOWNLOAD", "off")
        // Debug init can exceed the shared helper's 60-second release budget.
        .env("EE_E2E_INIT_TIMEOUT_SECONDS", "180")
        .env("EE_E2E_KEEP_WORKSPACE", "1")
        .env("EE_E2E_TMPDIR", &run_dir)
        .env("EE_TEST_LOG_LEVEL", "normal")
        .env("EE_TEST_LOG_PATH", &test_log)
        .output()
        .map_err(|error| format!("failed to run retention smoke: {error}"))?;

    let code = output.status.code().unwrap_or(-1);
    if code != 7 {
        return Err(format!(
            "retention smoke should preserve script exit 7, got {code}; stderr={}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let manifest_path = stdout
        .lines()
        .last()
        .ok_or_else(|| "retention smoke did not print manifest path".to_owned())?;
    let manifest_text = fs::read_to_string(manifest_path)
        .map_err(|error| format!("failed to read manifest `{manifest_path}`: {error}"))?;
    let manifest: Value = serde_json::from_str(&manifest_text)
        .map_err(|error| format!("invalid retention manifest JSON: {error}"))?;

    if manifest["schema"] != "ee.e2e.retention_manifest.v1" {
        return Err(format!(
            "unexpected manifest schema: {}",
            manifest["schema"]
        ));
    }
    if manifest["cleanup_policy"] != "retained_by_keep_workspace" {
        return Err(format!(
            "unexpected cleanup policy: {}",
            manifest["cleanup_policy"]
        ));
    }
    if manifest["retained"] != true {
        return Err("manifest must mark retained=true in keep mode".to_owned());
    }

    let workspace = manifest["workspace"]
        .as_str()
        .ok_or_else(|| "manifest workspace must be a string".to_owned())?;
    let workspace = Path::new(workspace);
    if workspace.parent() != Some(run_dir.as_path())
        || workspace.join("e2e_retention_manifest.json") != Path::new(manifest_path)
        || manifest["phase"] != "teardown"
        || manifest["ee_binary"] != binary
        || manifest["test_log_path"].as_str().map(Path::new) != Some(test_log.as_path())
    {
        return Err(format!(
            "retention manifest does not match this run: {manifest_path}"
        ));
    }
    let database = workspace.join(".ee/ee.db");
    let metadata = fs::symlink_metadata(&database)
        .map_err(|error| format!("retained database {}: {error}", database.display()))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(format!(
            "missing initialized database at {}",
            database.display()
        ));
    }

    let log = fs::read_to_string(&test_log)
        .map_err(|error| format!("retained log {}: {error}", test_log.display()))?;
    let mut saw_end = false;
    for line in log.lines() {
        let event: Value = serde_json::from_str(line)
            .map_err(|error| format!("invalid retained log event: {error}"))?;
        if event["schema"] != "ee.test_event.v1" || event["test_id"] != "j11_retention_probe" {
            return Err("unexpected event in retained log".to_owned());
        }
        saw_end |= event["kind"] == "note"
            && event["fields"]["message"] == "test_end: j11_retention_probe";
    }
    if !saw_end {
        return Err("retained log is missing the teardown event".to_owned());
    }

    Ok(())
}
