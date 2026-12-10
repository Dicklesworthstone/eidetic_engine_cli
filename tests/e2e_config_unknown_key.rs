//! bd-339a0: real-binary pin test for the UnknownKey branch of
//! `ee config get` and `ee config set`.
//!
//! `config_surface_error_to_domain` (src/cli/mod.rs:28226) maps
//! `ConfigSurfaceError` onto `DomainError::Configuration`. Under bd-p7wjm
//! that mapping is no longer shared between the two subcommands: `set`
//! reports an unwritable key, `get` reports the absence of a VALUE, and
//! only `set` is entitled to assert that a key does not exist.
//!
//! bd-p7wjm: `get` previously answered "Unknown config key" for any key
//! outside `config set`'s typed validation table, so it refused 83 of the
//! 117 keys declared in src/config/merge.rs while `config show` printed
//! every one of them with a value and a source. The two surfaces answer
//! different questions -- `set` is bounded by what it can type-check and
//! write, `get` by what the merged configuration actually holds -- and the
//! read path had been gated on the write path's table.
//!
//! tests/property_pack_metamorphic.rs covers the happy path for
//! `config set search.graph_weight` and `config get graph.ppr.alpha`, both
//! inside that table; the refusal text is pinned here instead.
//!
//! This pin-test mirrors the
//! `tests/e2e_schema_export_unknown.rs` harness shape.
//!
//! bd-config-unknown-keys-silent-mio6h extends the same real-binary
//! coverage to unknown keys read from `.ee/config.toml`. A typo inside a
//! task-lens override must fail both configuration inspection and lens
//! loading with the indexed key path and a sibling-key suggestion.

#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

type TestResult = Result<(), String>;

fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn run_ee(args: &[&str]) -> Result<Output, String> {
    let iso_root =
        std::env::temp_dir().join(format!("ee-config-unknown-key-iso-{}", std::process::id()));
    crate::isolated_ee::isolated_ee_command(&iso_root)?
        .args(args)
        .output()
        .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
}

fn unique_workspace(prefix: &str) -> Result<PathBuf, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| format!("clock moved backwards: {error}"))?
        .as_nanos();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("ee-config-unknown-key-pin")
        .join(format!("{prefix}-{}-{now}", std::process::id()));
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    Ok(dir)
}

fn init_workspace(workspace_arg: &str) -> TestResult {
    let init = run_ee(&["--workspace", workspace_arg, "--json", "init"])?;
    ensure(
        init.status.success(),
        format!(
            "ee init must succeed; stderr: {}",
            String::from_utf8_lossy(&init.stderr)
        ),
    )
}

fn workspace_with_task_lens_key_typo(prefix: &str) -> Result<String, String> {
    let workspace = unique_workspace(prefix)?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    let config_path = workspace.join(".ee").join("config.toml");
    fs::write(
        &config_path,
        r#"[[task_lens.overrides]]
id = "local-bugfix-override"
version = 1
description = "Local bugfix lens used to exercise config validation."
allowed_kind = ["failure", "risk"]
"#,
    )
    .map_err(|error| format!("failed to write {}: {error}", config_path.display()))?;

    Ok(workspace_arg)
}

fn assert_unknown_key_error(output: &Output, label: &str, expected_key: &str) -> TestResult {
    ensure(
        !output.status.success(),
        format!(
            "ee config {label} bogus key must fail; stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        ),
    )?;
    let parsed: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("stdout must be JSON: {error}"))?;
    let error = &parsed["error"];
    ensure(
        error.is_object(),
        format!("response must include an error object; got {parsed}"),
    )?;
    let message = error["message"].as_str().unwrap_or_default();
    let repair = error["repair"].as_str().unwrap_or_default();

    // bd-p7wjm: `get` and `set` no longer say the same thing, and this
    // assertion used to require that they did.
    //
    // It pinned "Unknown config key `X`." plus a repair naming `graph.*` for
    // BOTH subcommands. That text was false for `get`, which resolves against
    // the merged configuration: 83 of the 117 keys declared in
    // src/config/merge.rs were reported as unknown while `config show`
    // printed them with a value and a source. Measured end-to-end against the
    // shipped 0.14.2 binary, 76 of the 110 keys `config show` prints were
    // refused by `config get` -- the same 70%, and the same 34 accepted keys
    // (graph 26, search 6, memory 2) by both counts.
    //
    // The repair was wrong in the opposite direction: it recommended
    // `graph.*`, which is not the excluded prefix but 26 of the 34 accepted
    // ones. It pointed users at the only prefix that already worked.
    //
    // The two subcommands are now pinned separately because they answer
    // different questions. `set` genuinely cannot write outside its typed
    // surface, so "not a key `ee config set` can write" is true. `get` cannot
    // distinguish a misspelling from a valid-but-unset key -- only keys WITH
    // a value are in the merged report -- so it must not assert
    // non-existence.
    match label {
        "set" => {
            ensure(
                message.contains(&format!("`{expected_key}` is not a config key")),
                format!("set must report the key as unwritable, not unknown; got {message}"),
            )?;
            ensure(
                repair.contains("ee config show --json"),
                format!("set repair must point at the full key listing; got {repair}"),
            )?;
            // Naming `graph.*` is correct -- it is 26 of the 34 writable keys.
            // The old hint's defect was pointing at a FILTERED listing, so a
            // user who mistyped `cache.pack_l2.enabled` was sent to enumerate
            // graph keys. The repair must offer the full listing instead.
            ensure(
                !repair.contains("config show graph"),
                format!(
                    "set repair must not send the user to a filtered `config show graph.*` \
                     listing; the full listing is what answers `which keys exist`; got {repair}"
                ),
            )?;
        }
        _ => {
            ensure(
                message.contains(&format!("No value for config key `{expected_key}`")),
                format!(
                    "get must report absence of a VALUE, not absence of the key; got {message}"
                ),
            )?;
            ensure(
                !message.contains("Unknown config key"),
                format!(
                    "get must not assert the key does not exist -- it cannot tell a \
                     misspelling from an unset key; got {message}"
                ),
            )?;
            ensure(
                repair.contains("ee config show --json"),
                format!("get repair must point at the full key listing; got {repair}"),
            )?;
        }
    }
    Ok(())
}

fn assert_config_file_unknown_key_error(output: &Output, command: &str) -> TestResult {
    ensure(
        output.status.code() == Some(2),
        format!(
            "ee {command} must exit 2 for an unknown config-file key; status: {:?}; stdout: {}; stderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
    )?;
    let parsed: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("ee {command} stdout must be JSON: {error}"))?;
    ensure(
        parsed["schema"].as_str() == Some("ee.error.v2"),
        format!("ee {command} must emit ee.error.v2; got {parsed}"),
    )?;
    ensure(
        parsed["error"]["code"].as_str() == Some("configuration"),
        format!("ee {command} must emit error code configuration; got {parsed}"),
    )?;

    let message = parsed["error"]["message"].as_str().unwrap_or_default();
    ensure(
        message.contains("task_lens.overrides[0].allowed_kind"),
        format!("ee {command} error must identify the indexed offending path; got `{message}`"),
    )?;
    ensure(
        message.contains("allowed_kinds"),
        format!("ee {command} error must suggest `allowed_kinds`; got `{message}`"),
    )
}

#[test]
fn config_get_unknown_key_returns_configuration_error() -> TestResult {
    let workspace = unique_workspace("get-unknown")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    let phantom = "bogus.unknown.config.key";
    let output = run_ee(&[
        "--workspace",
        workspace_arg.as_str(),
        "--json",
        "config",
        "get",
        phantom,
    ])?;
    assert_unknown_key_error(&output, "get", phantom)
}

/// `config get` returns a value for a key outside the settable surface.
/// bd-p7wjm.
///
/// This is the assertion the bead is actually about. Changing the error text
/// alone would leave the defect intact: 83 of the 117 keys declared in
/// src/config/merge.rs were REFUSED by `config get` while `config show`
/// printed them with a value and a source, because the read path gated on
/// `config_key_spec` -- a table that exists for `config set`'s value
/// validation. That table matches 8 keys directly and delegates its `_` arm
/// to `graph_key_spec`, which matches 26 more: 34 accepted, 83 refused.
///
/// `cache.pack_l2.enabled` is the live instance that exposed it. It is
/// declared at merge.rs:81, parsed at file.rs:480, policed at file.rs:1598
/// and emitted by `to_show_report()` at merge.rs:502 -- and `config get`
/// answered "Unknown config key". It is deliberately a key `config set`
/// still cannot write, so this proves READ was decoupled from WRITE rather
/// than the two surfaces being merged.
#[test]
fn config_get_returns_a_key_outside_the_settable_surface() -> TestResult {
    let workspace = unique_workspace("get-nonsettable")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    fs::write(
        workspace.join(".ee").join("config.toml"),
        "[cache.pack_l2]\nenabled = true\n",
    )
    .map_err(|error| format!("write config.toml: {error}"))?;

    let output = run_ee(&[
        "--workspace",
        workspace_arg.as_str(),
        "--json",
        "config",
        "get",
        "cache.pack_l2.enabled",
    ])?;
    // bd-w5bza: the exit code belongs in the message alongside the two
    // streams. I introduced this site at df8f39ec0 with stdout and stderr but
    // no code, which is exactly the `[code]` gap
    // `open_coded_success_assertions_do_not_grow` reports: under `--json` the
    // ee.error.v2 envelope goes to stdout and stderr stays empty, so without
    // the code a cancellation (130) and a rejection are indistinguishable.
    ensure(
        output.status.success(),
        format!(
            "config get must succeed for a set key outside the settable surface; exit: {:?}; stdout: {}; stderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        ),
    )?;
    let parsed: Value = serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("stdout must be JSON: {error}"))?;
    ensure(
        parsed["data"]["key"].as_str() == Some("cache.pack_l2.enabled"),
        format!("response must echo the requested key; got {parsed}"),
    )?;
    ensure(
        parsed["data"]["value"].as_str() == Some("true"),
        format!("response must carry the configured value; got {parsed}"),
    )?;

    // The write surface is deliberately unchanged: this key is readable and
    // still not settable. If a later change makes `config set` accept it,
    // that is a separate decision and this assertion should fail loudly
    // rather than pass quietly.
    let set_output = run_ee(&[
        "--workspace",
        workspace_arg.as_str(),
        "--json",
        "config",
        "set",
        "cache.pack_l2.enabled",
        "false",
    ])?;
    ensure(
        !set_output.status.success(),
        "config set must still refuse a key outside its typed surface".to_owned(),
    )?;
    Ok(())
}

#[test]
fn config_set_unknown_key_returns_configuration_error_before_write() -> TestResult {
    let workspace = unique_workspace("set-unknown")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?
        .to_owned();
    init_workspace(&workspace_arg)?;

    let phantom = "bogus.unknown.config.key";
    let output = run_ee(&[
        "--workspace",
        workspace_arg.as_str(),
        "--json",
        "config",
        "set",
        phantom,
        "0.5",
    ])?;
    assert_unknown_key_error(&output, "set", phantom)
}

#[test]
fn scoring_config_cli_dry_run_set_get_show_and_invalid_value() -> TestResult {
    let workspace = unique_workspace("scoring-round-trip")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?;
    init_workspace(workspace_arg)?;
    let config_path = workspace.join(".ee").join("config.toml");
    let original = fs::read(&config_path).ok();
    for (label, command) in [
        (
            "dry-run",
            vec!["set", "scoring.confidence_floor", "0.35", "--dry-run"],
        ),
        ("set", vec!["set", "scoring.confidence_floor", "0.35"]),
        ("get", vec!["get", "scoring.confidence_floor"]),
        ("show", vec!["show", "scoring.*"]),
    ] {
        let mut arguments = vec!["--workspace", workspace_arg, "--json", "config"];
        arguments.extend(command);
        let output = run_ee(&arguments)?;
        ensure(
            output.status.success(),
            format!(
                "scoring config {label} failed; exit: {:?}; stdout: {}; stderr: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            ),
        )?;
        let parsed: Value = serde_json::from_slice(&output.stdout)
            .map_err(|error| format!("scoring {label} stdout must contain only JSON: {error}"))?;
        let data = &parsed["data"];
        if label == "show" {
            let entries = data["entries"]
                .as_array()
                .ok_or("config show entries missing")?;
            ensure(
                entries.len() == 9,
                "config show must list the nine active scoring knobs",
            )?;
            ensure(
                entries.iter().any(|entry| {
                    entry["key"] == "scoring.confidence_floor"
                        && entry["value"] == "0.35"
                        && entry["source"] == "project"
                }),
                format!("config show lost the effective scoring override: {parsed}"),
            )?;
        } else {
            ensure(
                data["key"] == "scoring.confidence_floor" && data["value"] == "0.35",
                format!("scoring {label} lost the requested setting: {parsed}"),
            )?;
        }
        if label == "dry-run" {
            ensure(
                fs::read(&config_path).ok() == original && data["applied"] == false,
                "scoring dry-run must preserve configuration bytes",
            )?;
        }
    }
    let before_invalid = fs::read(&config_path).map_err(|error| error.to_string())?;
    let rejected = run_ee(&[
        "--workspace",
        workspace_arg,
        "--json",
        "config",
        "set",
        "scoring.confidence_floor",
        "1.1",
    ])?;
    ensure(
        !rejected.status.success(),
        "out-of-range scoring value must fail",
    )?;
    let error: Value = serde_json::from_slice(&rejected.stdout)
        .map_err(|error| format!("rejected scoring value must emit only JSON: {error}"))?;
    ensure(
        error["error"]["code"] == "configuration"
            && fs::read(&config_path).ok().as_ref() == Some(&before_invalid),
        "rejected scoring value must preserve configuration bytes and report configuration error",
    )
}

#[test]
fn config_show_rejects_unknown_task_lens_override_key() -> TestResult {
    let workspace_arg = workspace_with_task_lens_key_typo("show-file-typo")?;
    let output = run_ee(&[
        "--workspace",
        workspace_arg.as_str(),
        "--json",
        "config",
        "show",
    ])?;

    assert_config_file_unknown_key_error(&output, "config show")
}

#[test]
fn lens_list_rejects_unknown_task_lens_override_key() -> TestResult {
    let workspace_arg = workspace_with_task_lens_key_typo("lens-file-typo")?;
    let output = run_ee(&[
        "--workspace",
        workspace_arg.as_str(),
        "--json",
        "lens",
        "list",
    ])?;

    assert_config_file_unknown_key_error(&output, "lens list")
}

fn isolated_config_explain(workspace: &std::path::Path, key: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ee"));
    command
        .current_dir(workspace)
        .env_clear()
        .env("HOME", workspace.join("home"))
        .env("XDG_CONFIG_HOME", workspace.join("user-config"))
        .arg("--workspace")
        .arg(workspace)
        .args(["--json", "config", "explain", key]);
    command
}

fn config_explain_data(command: &mut Command) -> Result<Value, String> {
    let output = command.output().map_err(|error| error.to_string())?;
    ensure(
        output.status.success(),
        format!(
            "config explain failed ({}, code {:?}): stdout={} stderr={}",
            output.status,
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    )?;
    let response: Value =
        serde_json::from_slice(&output.stdout).map_err(|error| error.to_string())?;
    ensure(
        response["data"]["schema"] == "ee.config_explain.v1"
            && response["data"]["lintFindings"].is_array(),
        format!("missing config explanation contract: {response}"),
    )?;
    Ok(response["data"].clone())
}

fn config_lint_count(data: &Value, code: &str) -> usize {
    data["lintFindings"].as_array().map_or(0, |findings| {
        findings
            .iter()
            .filter(|finding| finding["code"] == code)
            .count()
    })
}

/// These assertions drive the production config reader, fact gathering, and
/// renderer. A shape-only lintFindings assertion cannot substitute for them.
#[test]
fn config_explain_lints_real_lens_modes_without_treating_fast_as_lexical() -> TestResult {
    use ee::core::config_explain::LINT_CONTRADICTORY_LEXICAL_MODE;

    let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
    let ee_dir = workspace.path().join(".ee");
    fs::create_dir(&ee_dir).map_err(|error| error.to_string())?;
    let config_path = ee_dir.join("config.toml");
    for (mode, expected_findings) in [("lexical-only", 1), ("lexical_only", 1), ("hybrid", 0)] {
        let contents = format!(
            "[search]\ndefault_speed = \"fast\"\nsemantic_weight = 0.45\n\
             [[task_lens.overrides]]\nid = \"local-review\"\nversion = 1\n\
             description = \"Config lint regression fixture.\"\nsource_mode = \"{mode}\"\n"
        );
        fs::write(&config_path, &contents).map_err(|error| error.to_string())?;
        let data = config_explain_data(&mut isolated_config_explain(
            workspace.path(),
            "search.semantic_weight",
        ))?;
        ensure(
            data["effectiveValue"] == "0.45" && data["sourceLayer"] == "project",
            format!("explain lost the effective project config: {data}"),
        )?;
        ensure(
            config_lint_count(&data, LINT_CONTRADICTORY_LEXICAL_MODE) == expected_findings,
            format!("source_mode={mode} did not reach the real lint rule: {data}"),
        )?;
        let findings = data["lintFindings"]
            .as_array()
            .ok_or("lint findings missing")?;
        ensure(
            findings.len() == expected_findings,
            "unknown neural posture or fast speed must not invent additional findings",
        )?;
        for finding in findings {
            let message = finding["message"].as_str().unwrap_or_default();
            ensure(
                finding["severity"] == "advisory"
                    && message.contains("local-review")
                    && message.contains("when this lens is selected"),
                format!("lens warning must be conditional and advisory: {finding}"),
            )?;
        }
        ensure(
            fs::read(&config_path).map_err(|error| error.to_string())? == contents.as_bytes(),
            "config explain must preserve the inspected config",
        )?;
    }
    ensure(
        fs::read_dir(&ee_dir)
            .map_err(|error| error.to_string())?
            .count()
            == 1,
        "config explain must not create a store, index, or lock beside config.toml",
    )
}

#[test]
fn config_explain_surfaces_real_env_faults_without_values_or_store_writes() -> TestResult {
    use std::os::unix::ffi::OsStringExt;

    use ee::core::config_explain::{
        LINT_EMBEDDING_MODEL_PATH_MISSING, LINT_UNKNOWN_ENV_VAR, LINT_WEIGHT_WITHOUT_NEURAL_TIER,
    };

    let workspace = tempfile::tempdir().map_err(|error| error.to_string())?;
    let model_dir = workspace.path().join("model-cache");
    let injected_path = workspace.path().join("injected-model");
    let unknown_value = "opaque-config-lint-canary-value";
    let invalid_name = std::ffi::OsString::from_vec(vec![b'E', b'E', b'_', 0xff]);
    let mut command = isolated_config_explain(workspace.path(), "search.semantic_weight");
    command
        .env("EE_EMBED_MODEL_DIR", &model_dir)
        .env("EE_EMBED_MODEL_PATH", &injected_path)
        .env("EE_EMBED_DOWNLOAD", "off")
        .env("EE_UNRECOGNIZED_CONFIG_LINT", unknown_value)
        .env("OTHER_APPLICATION_SETTING", unknown_value)
        .env(invalid_name, unknown_value);
    let missing = config_explain_data(&mut command)?;
    ensure(
        config_lint_count(&missing, LINT_EMBEDDING_MODEL_PATH_MISSING) == 2
            && config_lint_count(&missing, LINT_UNKNOWN_ENV_VAR) == 1
            && config_lint_count(&missing, LINT_WEIGHT_WITHOUT_NEURAL_TIER) == 1,
        format!("real bad environment did not populate lintFindings: {missing}"),
    )?;
    let rendered = missing.to_string();
    ensure(
        rendered.contains("EE_UNRECOGNIZED_CONFIG_LINT")
            && rendered.contains("EE_EMBED_MODEL_DIR")
            && rendered.contains("EE_EMBED_MODEL_PATH")
            && rendered.contains("fault-injection")
            && !rendered.contains(unknown_value)
            && !rendered.contains("OTHER_APPLICATION_SETTING")
            && !missing["lintFindings"]
                .to_string()
                .contains("deterministic hash"),
        "environment diagnostics must report names and observed faults without values or invented hash state",
    )?;

    let unrelated = config_explain_data(
        isolated_config_explain(workspace.path(), "storage.database_path")
            .env("EE_EMBED_MODEL_DIR", &model_dir)
            .env("EE_UNRECOGNIZED_CONFIG_LINT", unknown_value),
    )?;
    ensure(
        unrelated["lintFindings"] == serde_json::json!([]),
        "search environment findings must not leak into unrelated storage explanations",
    )?;

    // A missing model cache alone is not proof of an inactive neural tier:
    // normal execution may download models. The explicit fault caused the
    // previous neural warning, and removing that fault must remove the warning.
    command.env_remove("EE_EMBED_MODEL_PATH");
    let cache_only = config_explain_data(&mut command)?;
    ensure(
        config_lint_count(&cache_only, LINT_EMBEDDING_MODEL_PATH_MISSING) == 1
            && config_lint_count(&cache_only, LINT_WEIGHT_WITHOUT_NEURAL_TIER) == 0,
        "missing cache assets must leave neural posture unknown",
    )?;

    fs::create_dir(&model_dir).map_err(|error| error.to_string())?;
    fs::create_dir(&injected_path).map_err(|error| error.to_string())?;
    command
        .env("EE_EMBED_MODEL_PATH", &injected_path)
        .env_remove("EE_UNRECOGNIZED_CONFIG_LINT");
    let existing = config_explain_data(&mut command)?;
    ensure(
        existing["lintFindings"] == serde_json::json!([]),
        format!("repaired paths/recognized environment should clear the findings: {existing}"),
    )?;
    ensure(
        !workspace.path().join(".ee").exists()
            && !workspace.path().join("home").exists()
            && !workspace.path().join("user-config").exists()
            && fs::read_dir(&model_dir)
                .map_err(|error| error.to_string())?
                .count()
                == 0
            && fs::read_dir(&injected_path)
                .map_err(|error| error.to_string())?
                .count()
                == 0,
        "config explain must remain storeless and must not download or load model files",
    )
}

fn run_ee_with_env(args: &[&str], envs: &[(&str, &str)]) -> Result<Output, String> {
    let iso_root =
        std::env::temp_dir().join(format!("ee-config-unknown-key-iso-{}", std::process::id()));
    let mut command = crate::isolated_ee::isolated_ee_command(&iso_root)?;
    command.args(args);
    for &(key, value) in envs {
        command.env(key, value);
    }
    command
        .output()
        .map_err(|error| format!("failed to run ee {}: {error}", args.join(" ")))
}

#[test]
fn retired_config_keys_return_migration_guidance_across_cli_and_file() -> TestResult {
    let workspace = unique_workspace("retired-keys")?;
    let workspace_arg = workspace
        .to_str()
        .ok_or_else(|| "workspace path must be UTF-8".to_string())?;
    init_workspace(workspace_arg)?;

    let cases = [
        (
            "storage.jsonl_export",
            "[storage]\njsonl_export = true\n",
            "ee export",
        ),
        (
            "runtime.daemon",
            "[runtime]\ndaemon = true\n",
            "ee daemon start",
        ),
        (
            "curation.decay_half_life_days",
            "[curation]\ndecay_half_life_days = 60\n",
            "[learn.decay]",
        ),
        (
            "trust.default_class",
            "[trust]\ndefault_class = \"agent_assertion\"\n",
            "ADR 0009",
        ),
    ];

    for (key, toml_snippet, expected_hint) in cases {
        for subcommand in [
            vec!["config", "get", key],
            vec!["config", "set", key, "true"],
            vec!["config", "explain", key],
        ] {
            let mut argv = vec!["--workspace", workspace_arg, "--json"];
            argv.extend(subcommand.iter().copied());
            let output = run_ee(&argv)?;
            ensure(
                output.status.code() == Some(2),
                format!(
                    "ee {} must exit 2 for retired key `{key}`; exit={:?} stdout={} stderr={}",
                    subcommand.join(" "),
                    output.status.code(),
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr),
                ),
            )?;
            let parsed: Value = serde_json::from_slice(&output.stdout)
                .map_err(|error| format!("stdout must be JSON: {error}"))?;
            let message = parsed["error"]["message"].as_str().unwrap_or_default();
            let repair = parsed["error"]["repair"].as_str().unwrap_or_default();
            ensure(
                message.contains(key) && message.contains("retired"),
                format!("expected retired-key error for {key}; got message={message}"),
            )?;
            ensure(
                repair.contains(expected_hint),
                format!("expected migration hint `{expected_hint}` for {key}; got repair={repair}"),
            )?;
        }

        // Retired key inside .ee/config.toml must also fail closed with the hint.
        let config_path = workspace.join(".ee").join("config.toml");
        fs::write(&config_path, toml_snippet).map_err(|error| error.to_string())?;
        let show = run_ee(&["--workspace", workspace_arg, "--json", "config", "show"])?;
        ensure(
            show.status.code() == Some(2),
            format!(
                "config show must reject retired key `{key}` in config.toml; exit={:?} stdout={}",
                show.status.code(),
                String::from_utf8_lossy(&show.stdout)
            ),
        )?;
        let parsed: Value = serde_json::from_slice(&show.stdout)
            .map_err(|error| format!("config show error must be JSON: {error}"))?;
        let message = parsed["error"]["message"].as_str().unwrap_or_default();
        ensure(
            message.contains(key) && message.contains(expected_hint),
            format!(
                "config.toml parse error for {key} must cite migration `{expected_hint}`; got `{message}`"
            ),
        )?;
        fs::write(&config_path, "").map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[test]
fn wired_config_knobs_round_trip_and_affect_live_pack_storage_and_outcomes() -> TestResult {
    let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
    let sandbox = temp.path().join("sandbox");
    let workspace = sandbox.join("ws");
    let outside = temp.path().join("outside");
    fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
    fs::create_dir_all(&outside).map_err(|error| error.to_string())?;
    let canonical_sandbox = sandbox.canonicalize().map_err(|error| error.to_string())?;
    let canonical_ws = workspace
        .canonicalize()
        .map_err(|error| error.to_string())?;
    let canonical_outside = outside.canonicalize().map_err(|error| error.to_string())?;
    let ws_arg = canonical_ws.to_str().ok_or("utf8 ws")?;
    let sandbox_arg = canonical_sandbox.to_str().ok_or("utf8 sandbox")?;

    // 1. EE_DATABASE_PATH & EE_INDEX_DIR redirect init, remember, and pack inside EE_FS_BOUNDARY.
    let custom_db = canonical_sandbox.join("alt-store").join("custom.db");
    let custom_idx = canonical_sandbox.join("alt-index");
    let custom_env = [
        ("EE_FS_BOUNDARY", sandbox_arg),
        ("EE_DATABASE_PATH", custom_db.to_str().ok_or("utf8 db")?),
        ("EE_INDEX_DIR", custom_idx.to_str().ok_or("utf8 idx")?),
    ];
    let init = run_ee_with_env(&["--workspace", ws_arg, "--json", "init"], &custom_env)?;
    ensure(
        init.status.success(),
        format!(
            "init with EE_DATABASE_PATH/EE_INDEX_DIR must succeed: {} (code {:?})\nstdout={}\nstderr={}",
            init.status,
            init.status.code(),
            String::from_utf8_lossy(&init.stdout),
            String::from_utf8_lossy(&init.stderr)
        ),
    )?;
    ensure(
        custom_db.is_file() && custom_idx.is_dir(),
        format!(
            "custom store {} and index {} must be created",
            custom_db.display(),
            custom_idx.display()
        ),
    )?;
    ensure(
        !canonical_ws.join(".ee").join("ee.db").exists(),
        "default .ee/ee.db must NOT be created when EE_DATABASE_PATH overrides it",
    )?;

    // Escaping EE_FS_BOUNDARY via EE_DATABASE_PATH must fail closed.
    let escape_db = canonical_outside.join("escape.db");
    let escape_init = run_ee_with_env(
        &["--workspace", ws_arg, "--json", "init"],
        &[
            ("EE_FS_BOUNDARY", sandbox_arg),
            (
                "EE_DATABASE_PATH",
                escape_db.to_str().ok_or("utf8 escape db")?,
            ),
        ],
    )?;
    ensure(
        !escape_init.status.success() && !escape_db.exists(),
        format!(
            "EE_DATABASE_PATH escaping EE_FS_BOUNDARY must fail closed; exit={:?} stdout={}",
            escape_init.status.code(),
            String::from_utf8_lossy(&escape_init.stdout)
        ),
    )?;

    // 2. Config set + explain on the newly wired keys.
    for (key, value) in [
        ("pack.default_format", "json"),
        ("runtime.job_budget_ms", "1500"),
        ("runtime.import_batch_size", "4"),
        ("curation.harmful_weight", "4.5"),
    ] {
        let set = run_ee_with_env(
            &["--workspace", ws_arg, "--json", "config", "set", key, value],
            &custom_env,
        )?;
        ensure(
            set.status.success(),
            format!(
                "config set {key} {value} failed: {} (code {:?})\nstdout={}\nstderr={}",
                set.status,
                set.status.code(),
                String::from_utf8_lossy(&set.stdout),
                String::from_utf8_lossy(&set.stderr),
            ),
        )?;
        let explain = run_ee_with_env(
            &["--workspace", ws_arg, "--json", "config", "explain", key],
            &custom_env,
        )?;
        ensure(
            explain.status.success(),
            format!(
                "config explain {key} failed: {} (code {:?})\nstdout={}\nstderr={}",
                explain.status,
                explain.status.code(),
                String::from_utf8_lossy(&explain.stdout),
                String::from_utf8_lossy(&explain.stderr),
            ),
        )?;
        let explain_json: Value = serde_json::from_slice(&explain.stdout)
            .map_err(|error| format!("explain JSON: {error}"))?;
        ensure(
            explain_json["data"]["status"].as_str() == Some("active"),
            format!("config explain {key} must report status=active; got {explain_json}"),
        )?;
    }

    // 3. Remember a memory into the redirected store and verify `ee pack` without `--json`
    // honors `pack.default_format = "json"` AND explicit `--format markdown` overrides it.
    let remember = run_ee_with_env(
        &[
            "--workspace",
            ws_arg,
            "--json",
            "remember",
            "Wired config knobs govern pack format and harmful weight.",
            "--level",
            "semantic",
            "--kind",
            "fact",
        ],
        &custom_env,
    )?;
    ensure(
        remember.status.success(),
        format!(
            "remember into redirected DB failed: {} (code {:?})\nstdout={}\nstderr={}",
            remember.status,
            remember.status.code(),
            String::from_utf8_lossy(&remember.stdout),
            String::from_utf8_lossy(&remember.stderr),
        ),
    )?;
    let remember_json: Value = serde_json::from_slice(&remember.stdout)
        .map_err(|error| format!("remember JSON: {error}"))?;
    let memory_id = remember_json["data"]["memoryId"]
        .as_str()
        .or_else(|| remember_json["data"]["id"].as_str())
        .ok_or_else(|| format!("missing memory id in {remember_json}"))?
        .to_owned();

    let pack_default_json = run_ee_with_env(
        &[
            "--workspace",
            ws_arg,
            "pack",
            "Wired config knobs govern pack format",
        ],
        &custom_env,
    )?;
    ensure(
        pack_default_json.status.success(),
        format!(
            "ee pack with pack.default_format=json failed: {} (code {:?})\nstdout={}\nstderr={}",
            pack_default_json.status,
            pack_default_json.status.code(),
            String::from_utf8_lossy(&pack_default_json.stdout),
            String::from_utf8_lossy(&pack_default_json.stderr),
        ),
    )?;
    let pack_parsed: Value = serde_json::from_slice(&pack_default_json.stdout).map_err(|error| {
        format!(
            "ee pack without --json must emit JSON when pack.default_format=json: {error}; stdout={}",
            String::from_utf8_lossy(&pack_default_json.stdout)
        )
    })?;
    ensure(
        pack_parsed["schema"].as_str() == Some("ee.response.v2"),
        format!("expected ee.response.v2 JSON pack envelope; got {pack_parsed}"),
    )?;

    let pack_explicit_md = run_ee_with_env(
        &[
            "--workspace",
            ws_arg,
            "--format",
            "markdown",
            "pack",
            "Wired config knobs govern pack format",
        ],
        &custom_env,
    )?;
    ensure(
        pack_explicit_md.status.success(),
        format!(
            "ee pack --format markdown failed: {} (code {:?})\nstdout={}\nstderr={}",
            pack_explicit_md.status,
            pack_explicit_md.status.code(),
            String::from_utf8_lossy(&pack_explicit_md.stdout),
            String::from_utf8_lossy(&pack_explicit_md.stderr),
        ),
    )?;
    ensure(
        serde_json::from_slice::<Value>(&pack_explicit_md.stdout).is_err(),
        "explicit --format markdown must override pack.default_format=json",
    )?;

    // 4. Live `ee outcome --signal harmful` honors `curation.harmful_weight = 4.5`
    // (posterior beta delta 4.5 instead of 2.5 -> confidenceAfter drops sharply below 0.25).
    let outcome = run_ee_with_env(
        &[
            "--workspace",
            ws_arg,
            "--json",
            "outcome",
            &memory_id,
            "--signal",
            "harmful",
            "--reason",
            "verifying wired curation.harmful_weight",
        ],
        &custom_env,
    )?;
    ensure(
        outcome.status.success(),
        format!(
            "ee outcome failed: {} (code {:?})\nstdout={}\nstderr={}",
            outcome.status,
            outcome.status.code(),
            String::from_utf8_lossy(&outcome.stdout),
            String::from_utf8_lossy(&outcome.stderr),
        ),
    )?;
    let outcome_json: Value = serde_json::from_slice(&outcome.stdout)
        .map_err(|error| format!("outcome JSON: {error}"))?;
    let conf_after = outcome_json
        .pointer("/data/confidence/after")
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing data.confidence.after in {outcome_json}"))?;
    // With default Jeffreys prior (0.5, 0.5) + harmful_weight 4.5 -> 0.5 / (0.5 + 0.5 + 4.5) = 0.0909,
    // whereas default 2.5 would yield 0.5 / (0.5 + 0.5 + 2.5) = 0.1429.
    ensure(
        conf_after < 0.11,
        format!(
            "expected data.confidence.after < 0.11 for harmful_weight=4.5 (vs 0.143 for 2.5), got {conf_after} ({outcome_json})"
        ),
    )?;
    Ok(())
}

/// bd-reality-core-convergence-1azkt.101: execute Part 2 (black-box no-mock CLI
/// E2E covering V135 recorder links + backup/restore, freshness_sweep, .98
/// wired vs retired config keys, outcome calibration, pack/why --cards,
/// write_immune hold + whitelist + release, and query_miss_cluster privacy)
/// against the compiled `ee` binary on remote RCH workers.
#[cfg(unix)]
#[test]
fn e2e_reality_check_convergence_part2_runs_real_binary() -> TestResult {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let ee_bin = PathBuf::from(env!("CARGO_BIN_EXE_ee"));
    let sandbox = tempfile::tempdir().map_err(|error| format!("create tempdir: {error}"))?;
    let home = sandbox.path().join("home");
    let xdg_data = sandbox.path().join("xdg-data");
    fs::create_dir_all(&home).map_err(|error| format!("create {}: {error}", home.display()))?;
    fs::create_dir_all(&xdg_data)
        .map_err(|error| format!("create {}: {error}", xdg_data.display()))?;
    let output = Command::new("bash")
        .arg(manifest_dir.join("scripts/e2e_reality_check_convergence.sh"))
        .arg("--e2e-only")
        .arg("--ee-bin")
        .arg(&ee_bin)
        .current_dir(&manifest_dir)
        .env("HOME", &home)
        .env("XDG_DATA_HOME", &xdg_data)
        .env_remove("EE_DATABASE_PATH")
        .env_remove("EE_INDEX_DIR")
        .env_remove("EE_FS_BOUNDARY")
        .env_remove("EE_CONFIG_PATH")
        .env_remove("EE_WORKSPACE")
        .env_remove("EE_TEST_LOG_PATH")
        .env("EE_EMBED_DOWNLOAD", "off")
        .output()
        .map_err(|error| format!("run scripts/e2e_reality_check_convergence.sh: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    ensure(
        output.status.success(),
        format!(
            "scripts/e2e_reality_check_convergence.sh --e2e-only failed with status={:?} code={:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status,
            output.status.code(),
        ),
    )?;
    ensure(
        stdout.contains("EE_RC20261202_101_E2E_RC=0"),
        format!(
            "missing EE_RC20261202_101_E2E_RC=0 marker (status={:?} code={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status,
            output.status.code(),
        ),
    )
}
