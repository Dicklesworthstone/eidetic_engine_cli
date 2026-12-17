//! Acceptance tests for typed evidence outcomes, proof admission vs. ledger
//! verification separation, 0.19.0 -> 0.20.1 historical fixture reconciliation,
//! and passive-read non-execution (issue #103).
//!
//! Covers all three acceptance criteria:
//! 1. Replay before initialization, initialized empty, missing anchor, same-key
//!    retry, and changed-payload conflict in fresh stores; check returned data,
//!    exit code, reinforcement count, and durable filesystem side effects.
//! 2. Exercise wait, dispatch allowed, reuse (passing), failed verification,
//!    unusable/local-bypass verification, and missing run records; require
//!    independent result validation before claiming success, and prove passive
//!    reads never execute proof commands.
//! 3. Run without network, downloads, or ambient workspaces; compare structured
//!    outputs across library and real CLI binary, and preserve explicit
//!    `unknown` whenever coverage is incomplete.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use chrono::{DateTime, Utc};
use ee::core::ask::{
    ASK_CANDIDATE_SCAN_CAP, ASK_MAX_EVIDENCE_DEFAULT, ASK_MIN_CONFIDENCE_DEFAULT, AskCandidate,
    AskRequest, AskWorkspaceOptions, ask_data_json, evaluate_ask, evaluate_ask_for_workspace,
};
use ee::core::context::{
    ContextPackOptions, ContextPackOutputOptions, ContextPackOutputProfile, run_context_pack,
};
use ee::core::evidence_scope::{AuthorizedSources, EvidenceScope, EvidenceTimeCut};
use ee::core::memory::{
    RememberMemoryOptions, RememberOutcome, RememberWriteControls, remember_memory_with_controls,
};
use ee::core::orient::{OrientFastContentOptions, orient_fast_typed_outcome};
use ee::core::resume::{
    ResumeOptions, ScopedResumeOptions, build_resume_report, build_scoped_resume_report,
};
use ee::core::search::SearchSourceMode;
use ee::core::why::{WhyDegradation, WhyOptions, WhyReport, explain_memory_outcome};
use ee::core::workspace::stable_workspace_id;
use ee::db::{DbConnection, audit_actions};
use ee::models::{
    DomainError, EvidenceCoverageState, MemoryScope, ProofAdmissionEvalRequest,
    ProofBrokerAdmissionVerdict, ProofBrokerFingerprintInput, ProofLedgerResultStatus,
    ProofStatusEvalRequest, QueryFilters, RedactionLevel, SourceValidityState,
    TypedEvidenceOutcome, TypedOutcomeStatus, VerificationRunInput, VerificationRunProvenance,
    VerificationRunRecord, evaluate_proof_admission, evaluate_proof_status,
    proof_broker_fingerprint, sample_proof_broker_ledger_records,
};
use ee::output::render_why_json;
use ee::pack::PackResourceProfile;
use ee::search::SpeedMode;
use ee::testing::validate_json_schema_instance;
use serde_json::Value;

type TestResult = Result<(), String>;

const FROZEN_TIME: &str = "2026-10-15T12:00:00Z";

fn ts(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .unwrap()
        .with_timezone(&Utc)
}

fn canonical_tempdir(prefix: &str) -> Result<tempfile::TempDir, String> {
    let base = std::env::temp_dir()
        .canonicalize()
        .map_err(|error| format!("canonicalize temp root: {error}"))?;
    tempfile::Builder::new()
        .prefix(prefix)
        .tempdir_in(base)
        .map_err(|error| format!("tempdir {prefix}: {error}"))
}

fn write_local_git_branch(workspace: &Path, branch: &str) -> Result<(), String> {
    let git_dir = workspace.join(".git");
    fs::create_dir_all(&git_dir).map_err(|e| format!("mkdir .git: {e}"))?;
    fs::write(git_dir.join("HEAD"), format!("ref: refs/heads/{branch}\n"))
        .map_err(|e| format!("write .git/HEAD: {e}"))
}

fn durable_files(directory: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, String> {
    fn visit(path: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) -> Result<(), String> {
        if !path.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                visit(&path, files)?;
            } else if kind.is_file() && !entry.file_name().to_string_lossy().ends_with("-shm") {
                files.insert(path.clone(), fs::read(&path).map_err(|e| e.to_string())?);
            }
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    visit(directory, &mut files)?;
    Ok(files)
}

fn run_isolated_ee(
    iso_root: &Path,
    workspace: &Path,
    extra_path_prefix: Option<&Path>,
    args: &[&str],
) -> Result<(i32, Value, Output), String> {
    let mut command = crate::isolated_ee::isolated_ee_command(iso_root)?;
    if let Some(prefix) = extra_path_prefix {
        let current_path = std::env::var_os("PATH").unwrap_or_default();
        let mut combined = prefix.as_os_str().to_os_string();
        if !current_path.is_empty() {
            combined.push(":");
            combined.push(current_path);
        }
        command.env("PATH", combined);
    }
    let output = command
        .arg("--json")
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .output()
        .map_err(|e| format!("spawn isolated ee {args:?}: {e}"))?;
    let code = output.status.code().unwrap_or(-1);
    let parsed: Value = serde_json::from_slice(&output.stdout).map_err(|e| {
        format!(
            "parse stdout for {args:?} (exit={code}): {e}\nstdout={}\nstderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })?;
    Ok((code, parsed, output))
}

fn pack_options_lexical_read_only(
    workspace: &Path,
    _database_path: &Path,
    query: &str,
    as_of: Option<DateTime<Utc>>,
) -> ContextPackOptions {
    let mut filters = QueryFilters::default();
    filters.temporal.as_of = as_of;
    ContextPackOptions {
        no_global: true,
        task_paths: Vec::new(),
        workspace_path: workspace.to_path_buf(),
        database_path: None,
        index_dir: None,
        query: query.to_owned(),
        bead_id: None,
        speed: SpeedMode::Instant,
        source_mode: SearchSourceMode::LexicalOnly,
        strict_source_mode: false,
        filters,
        profile: None,
        max_tokens: None,
        candidate_pool: Some(100),
        max_results: None,
        include_tombstoned: false,
        as_of,
        include_expired: false,
        include_future: false,
        include_stale: false,
        relevance_floor: None,
        redaction_level: RedactionLevel::Minimal,
        memory_scope: MemoryScope::Workspace,
        strict_scope: false,
        ppr_weight: None,
        changed_symbols: Vec::new(),
        changed_symbols_from_git: false,
        pagination: None,
        coordination_snapshot_path: None,
        coordination_stale_after_ms: ee::pack::DEFAULT_COORDINATION_STALE_AFTER_MS,
        task_lens: None,
        require_fresh_sentinels: false,
        output_options: ContextPackOutputOptions::for_profile(ContextPackOutputProfile::Standard)
            .with_resource_profile(PackResourceProfile::Standard),
        persist_pack: false,
        baseline_write: None,
        no_lod: false,
    }
}

fn load_ask_schema() -> Result<Value, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/schemas/ee.ask.v1.json");
    let raw = fs::read_to_string(&path).map_err(|e| format!("read ask schema: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("parse ask schema: {e}"))
}

#[cfg(unix)]
fn install_proof_tool_canaries(dir: &Path, marker_file: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;

    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let script = format!(
        "#!/bin/sh\necho \"$0 $*\" >> \"{}\"\nexit 99\n",
        marker_file.display()
    );
    for tool in ["cargo", "rch", "lake", "tlc"] {
        let tool_path = dir.join(tool);
        fs::write(&tool_path, &script).map_err(|e| format!("write canary {tool}: {e}"))?;
        fs::set_permissions(&tool_path, fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod canary {tool}: {e}"))?;
    }
    Ok(())
}

/// Re-executes the named test inside a process whose `HOME`, `XDG_*`, and
/// `EE_EMBED_DOWNLOAD=off` match `isolated_ee_command`, insulating in-process
/// library calls (`run_context_pack`, `evaluate_ask_for_workspace`, etc.) from
/// whatever host global store or model cache exists on the runner.
fn run_in_isolated_test_process(
    marker_env: &str,
    exact_test_name: &str,
    body: impl FnOnce() -> TestResult,
) -> TestResult {
    if std::env::var_os(marker_env).is_some() {
        return body();
    }
    let iso = canonical_tempdir("ee-103-proc-iso-")?;
    let home = iso.path().join("home");
    let data = iso.path().join("xdg-data");
    let config = iso.path().join("xdg-config");
    let cache = iso.path().join("xdg-cache");
    let state = iso.path().join("xdg-state");
    let runtime = iso.path().join("xdg-runtime");
    let tmp = iso.path().join("tmp");
    for dir in [&home, &data, &config, &cache, &state, &runtime, &tmp] {
        fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    }
    let current_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let mut cmd = std::process::Command::new(current_exe);
    cmd.arg("--exact")
        .arg(exact_test_name)
        .arg("--nocapture")
        .env(marker_env, "1")
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_CACHE_HOME", &cache)
        .env("XDG_STATE_HOME", &state)
        .env("XDG_RUNTIME_DIR", &runtime)
        .env("TMPDIR", &tmp)
        .env("EE_EMBED_DOWNLOAD", "off")
        .env("NO_COLOR", "1");
    for key in [
        "GIT_DIR",
        "GIT_COMMON_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_PREFIX",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_GRAFT_FILE",
        "GIT_SHALLOW_FILE",
        "GIT_CONFIG",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_TEMPLATE_DIR",
        "EE_WORKSPACE",
        "EE_DATABASE_PATH",
        "EE_INDEX_DIR",
        "EE_WORKSPACE_REGISTRY",
        "EE_SHARDS_DIR",
        "EE_ALLOW_TRACKED_STORE",
        "EE_REFLECTION_HMAC_KEY_PATH",
        "EE_REFLECTION_HMAC_KEY_ID",
        "EE_FLIGHT_RECORDER_DIR",
        "EE_AMBIENT_CONTEXT_STATE_DIR",
        "EE_L2_PACK_CACHE_DIR",
    ] {
        cmd.env_remove(key);
    }
    for key in crate::isolated_ee::MODEL_SELECTION_ENV {
        cmd.env_remove(key);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("spawn isolated child: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || !stdout.contains("1 passed") {
        return Err(format!(
            "isolated child `{exact_test_name}` failed (status={:?})\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        ));
    }
    Ok(())
}

#[test]
fn criterion_1_pre_init_empty_missing_anchor_retry_and_conflict_reconciliation() -> TestResult {
    run_in_isolated_test_process(
        "EE_103_CRIT1_ISOLATED",
        "evidence_outcomes_and_proof_acceptance::criterion_1_pre_init_empty_missing_anchor_retry_and_conflict_reconciliation",
        criterion_1_body,
    )
}

fn criterion_1_body() -> TestResult {
    let temp = canonical_tempdir("ee-103-crit1-")?;
    let iso_root = temp.path().join("iso");
    let ws = temp.path().join("fresh_workspace");
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws, "main")?;
    let db_path = ws.join(".ee").join("ee.db");

    // ------------------------------------------------------------------
    // Phase A: Before initialization (zero .ee/ created by any read)
    // ------------------------------------------------------------------
    let (resume_exit, resume_json, _) = run_isolated_ee(&iso_root, &ws, None, &["resume"])?;
    assert_eq!(resume_exit, 0, "pre-init resume keeps historical exit 0");
    assert_eq!(
        resume_json.pointer("/data/report/continuityState"),
        Some(&Value::String("missing".to_owned()))
    );
    assert!(
        resume_json
            .pointer("/degraded")
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().any(
                |d| d.get("code").and_then(Value::as_str) == Some("resume_no_session_evidence")
            ))
    );
    let cli_resume_outcome = TypedEvidenceOutcome::from_cli_json("resume", &resume_json)
        .ok_or("decode pre-init resume CLI outcome")?;
    let lib_resume_outcome = build_resume_report(&ResumeOptions {
        workspace_path: &ws,
        database_path: &db_path,
        sessions: 3,
    })
    .map_err(|e| format!("lib pre-init resume: {e}"))?
    .typed_outcome();
    assert_eq!(cli_resume_outcome.status, TypedOutcomeStatus::MissingStore);
    assert_eq!(
        cli_resume_outcome.coverage,
        EvidenceCoverageState::Incomplete
    );
    assert!(!cli_resume_outcome.verified);
    assert_eq!(cli_resume_outcome, lib_resume_outcome);
    assert!(
        !ws.join(".ee").exists(),
        "pre-init resume must not create .ee"
    );

    // Pre-init `orient --fast` -> exit 10 + workspace_store_missing + zero side effects.
    let (orient_exit, orient_json, _) =
        run_isolated_ee(&iso_root, &ws, None, &["orient", "session-start", "--fast"])?;
    assert_eq!(orient_exit, 10, "pre-init orient --fast must exit 10");
    assert_eq!(
        orient_json.pointer("/error/code").and_then(Value::as_str),
        Some("workspace_store_missing")
    );
    let cli_orient_outcome = TypedEvidenceOutcome::from_cli_json("orient", &orient_json)
        .ok_or("decode pre-init orient CLI outcome")?;
    let lib_orient_err = orient_fast_typed_outcome(&OrientFastContentOptions {
        workspace_path: &ws,
        database_path: Some(&db_path),
        index_dir: None,
        task: "check",
        max_tokens: 1024,
        candidate_pool: 16,
    })
    .expect_err("lib pre-init orient must report missing store");
    let lib_orient_outcome =
        TypedEvidenceOutcome::from_domain_error("orient", &lib_orient_err, true);
    assert_eq!(cli_orient_outcome, lib_orient_outcome);
    assert_eq!(cli_orient_outcome.status, TypedOutcomeStatus::MissingStore);
    assert!(!ws.join(".ee").exists());

    // Pre-init `pack --read-only` -> exit 10 + workspace_store_missing + zero side effects.
    let (pack_exit, pack_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &[
            "pack",
            "missing store probe",
            "--read-only",
            "--source-mode",
            "lexical_only",
            "--no-global",
        ],
    )?;
    assert_eq!(pack_exit, 10, "pre-init pack --read-only must exit 10");
    assert_eq!(
        pack_json.pointer("/error/code").and_then(Value::as_str),
        Some("workspace_store_missing")
    );
    let cli_pack_outcome = TypedEvidenceOutcome::from_cli_json("pack", &pack_json)
        .ok_or("decode pre-init pack CLI outcome")?;
    let lib_pack_err = run_context_pack(&pack_options_lexical_read_only(
        &ws,
        &db_path,
        "missing store probe",
        None,
    ))
    .expect_err("lib pre-init pack must report missing store");
    assert_eq!(cli_pack_outcome, lib_pack_err.typed_outcome());
    assert!(!ws.join(".ee").exists());

    // Pre-init `ask --read-only` and `why` -> exit 10 + zero side effects.
    let (ask_pre_exit, ask_pre_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &["ask", "what failed?", "--read-only"],
    )?;
    assert_eq!(ask_pre_exit, 10, "pre-init ask must exit 10");
    let lib_ask_pre_err = evaluate_ask_for_workspace(&AskWorkspaceOptions {
        workspace_path: &ws,
        database_path: &db_path,
        question: "what failed?",
        reference_time: ts(FROZEN_TIME),
        memory_scope: MemoryScope::Workspace,
        paths: &[],
        min_confidence: ASK_MIN_CONFIDENCE_DEFAULT,
        max_evidence: ASK_MAX_EVIDENCE_DEFAULT,
        require_confidence: None,
        read_only: true,
    })
    .expect_err("lib pre-init ask must fail with missing store");
    assert_eq!(
        TypedEvidenceOutcome::from_cli_json("ask", &ask_pre_json).unwrap(),
        TypedEvidenceOutcome::from_domain_error("ask", &lib_ask_pre_err, true)
    );

    let (why_pre_exit, why_pre_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &["why", "mem_00000000000000000000000001"],
    )?;
    assert_eq!(why_pre_exit, 10, "pre-init why must exit 10");
    let lib_why_pre_err = explain_memory_outcome(
        &WhyOptions {
            database_path: &db_path,
            memory_id: "mem_00000000000000000000000001",
            confidence_threshold: 0.5,
        },
        &ws,
    )
    .expect_err("lib pre-init why must fail with missing store");
    assert_eq!(
        TypedEvidenceOutcome::from_cli_json("why", &why_pre_json).unwrap(),
        TypedEvidenceOutcome::from_domain_error("why", &lib_why_pre_err, true)
    );
    assert!(!ws.join(".ee").exists(), "no pre-init read may create .ee");

    // ------------------------------------------------------------------
    // Phase B: Initialized empty store (zero hits, zero read-only writes)
    // ------------------------------------------------------------------
    let (init_exit, _, _) = run_isolated_ee(&iso_root, &ws, None, &["init"])?;
    assert_eq!(init_exit, 0, "ee init must succeed");
    let empty_snapshot = durable_files(&ws.join(".ee"))?;

    let pack_as_of = Utc::now() + chrono::Duration::minutes(5);
    let pack_as_of_str = pack_as_of.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let pack_as_of = ts(&pack_as_of_str);

    let (pack_empty_exit, pack_empty_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &[
            "pack",
            "parser failure",
            "--read-only",
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--memory-scope",
            "workspace",
            "--as-of",
            &pack_as_of_str,
            "--no-global",
        ],
    )?;
    assert_eq!(pack_empty_exit, 0);
    assert_eq!(
        pack_empty_json
            .pointer("/data/pack/items")
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let cli_pack_empty = TypedEvidenceOutcome::from_cli_json("pack", &pack_empty_json)
        .ok_or("decode empty pack CLI outcome")?;
    let lib_pack_empty = run_context_pack(&pack_options_lexical_read_only(
        &ws,
        &db_path,
        "parser failure",
        Some(pack_as_of),
    ))
    .map_err(|e| format!("lib empty pack: {e}"))?
    .typed_outcome(None);
    assert_eq!(cli_pack_empty.status, TypedOutcomeStatus::Empty);
    assert_eq!(cli_pack_empty.coverage, EvidenceCoverageState::Complete);
    assert_eq!(
        cli_pack_empty.source_validity,
        SourceValidityState::NotApplicable
    );
    assert!(!cli_pack_empty.verified);
    assert_eq!(cli_pack_empty, lib_pack_empty);

    // Embedded scoped resume on initialized empty store reports `empty` with Complete coverage.
    let (resume_empty_exit, resume_empty_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &[
            "resume",
            "--embedded",
            "--scope-branch",
            "main",
            "--scope-principal",
            "agent-audit",
            "--scope-as-of",
            FROZEN_TIME,
        ],
    )?;
    assert_eq!(resume_empty_exit, 0);
    let cli_resume_empty = TypedEvidenceOutcome::from_cli_json("resume", &resume_empty_json)
        .ok_or("decode empty resume CLI outcome")?;
    let ws_id = stable_workspace_id(&ws);
    let scope = EvidenceScope::strict_embedded(
        ws_id.clone(),
        Some("main".to_owned()),
        None,
        AuthorizedSources::local_resume().with_store_paths([&db_path]),
        "agent-audit",
        EvidenceTimeCut::at(ts(FROZEN_TIME)),
    );
    let lib_resume_empty = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws,
        database_path: &db_path,
        sessions: 3,
        evidence_scope: scope,
        observed_branch: None,
        observed_generation: None,
    })
    .map_err(|e| format!("lib empty resume: {e}"))?
    .typed_outcome();
    assert_eq!(cli_resume_empty.status, TypedOutcomeStatus::Empty);
    assert_eq!(cli_resume_empty.coverage, EvidenceCoverageState::Complete);
    assert_eq!(cli_resume_empty, lib_resume_empty);

    // Read-only ask on initialized empty store reports Empty with Complete coverage.
    let (ask_empty_exit, ask_empty_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &["ask", "what failed?", "--read-only"],
    )?;
    assert_eq!(ask_empty_exit, 0);
    validate_json_schema_instance(
        ask_empty_json
            .get("data")
            .ok_or("ask response missing data")?,
        &load_ask_schema()?,
    )
    .map_err(|e| format!("empty ask schema validation failed: {e}"))?;
    let cli_ask_empty = TypedEvidenceOutcome::from_cli_json("ask", &ask_empty_json)
        .ok_or("decode empty ask CLI outcome")?;
    let lib_ask_empty = evaluate_ask_for_workspace(&AskWorkspaceOptions {
        workspace_path: &ws,
        database_path: &db_path,
        question: "what failed?",
        reference_time: ts(FROZEN_TIME),
        memory_scope: MemoryScope::Workspace,
        paths: &[],
        min_confidence: ASK_MIN_CONFIDENCE_DEFAULT,
        max_evidence: ASK_MAX_EVIDENCE_DEFAULT,
        require_confidence: None,
        read_only: true,
    })
    .map_err(|e| format!("lib empty ask: {e}"))?;
    // Offline `ask` runs without a semantic embedding model (`_semanticDegraded: true`),
    // so even on an initialized empty store it honestly preserves `Unknown` + `Incomplete`
    // across both CLI and library instead of fabricating complete coverage.
    assert_eq!(cli_ask_empty.status, TypedOutcomeStatus::Unknown);
    assert_eq!(cli_ask_empty.coverage, EvidenceCoverageState::Incomplete);
    assert!(
        cli_ask_empty
            .incomplete_coverage_reasons
            .iter()
            .any(|r| r == "ask_semantic_degraded")
    );
    assert!(!cli_ask_empty.verified);
    assert_eq!(cli_ask_empty, lib_ask_empty.outcome);

    // When semantic coverage IS complete (`semantic_degraded == false`) with 0 candidates,
    // `AskReport::typed_outcome` distinguishes `Empty` + `Complete`.
    let mut complete_empty_ask = lib_ask_empty.report.clone();
    complete_empty_ask.semantic_degraded = false;
    let complete_empty_outcome = complete_empty_ask.typed_outcome(None, &[]);
    assert_eq!(complete_empty_outcome.status, TypedOutcomeStatus::Empty);
    assert_eq!(
        complete_empty_outcome.coverage,
        EvidenceCoverageState::Complete
    );
    assert_eq!(
        durable_files(&ws.join(".ee"))?,
        empty_snapshot,
        "initialized read-only pack, resume, and ask must leave .ee durable files untouched"
    );

    // ------------------------------------------------------------------
    // Phase C: Synthetic failure with missing source anchor +
    //          same-key retry (`already_recorded`, 0 reinforcement) +
    //          changed-payload conflict (`remember_idempotency_conflict`, exit 1)
    // ------------------------------------------------------------------
    let failure_text = "Parser panic on truncated header ee-anchor:path:src/missing_anchor.rs";
    let (rem_exit, rem_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &[
            "remember",
            failure_text,
            "--kind",
            "failure",
            "--level",
            "episodic",
            "--source",
            "file://src/missing_anchor.rs",
            "--idempotency-key",
            "key-anchor-1",
        ],
    )?;
    assert_eq!(rem_exit, 0, "initial remember must succeed: {rem_json}");
    let original_id = rem_json
        .pointer("/data/memoryId")
        .or_else(|| rem_json.pointer("/data/id"))
        .and_then(Value::as_str)
        .ok_or_else(|| format!("remember missing memoryId/id: {rem_json}"))?
        .to_owned();

    // Capture exact DB state and durable files after initial write.
    let conn = DbConnection::open_file_read_only(&db_path).map_err(|e| e.to_string())?;
    let mem_count_before = conn
        .list_memories(&ws_id, None, true)
        .map_err(|e| e.to_string())?
        .len();
    let original_row = conn
        .get_memory(&original_id)
        .map_err(|e| e.to_string())?
        .ok_or("original remembered row missing")?;
    let reinforce_audits_before = conn
        .list_audit_entries(Some(&ws_id), None)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|entry| entry.action == audit_actions::MEMORY_REINFORCE)
        .count();
    drop(conn);
    assert_eq!(mem_count_before, 1);
    assert_eq!(reinforce_audits_before, 0);
    let post_write_snapshot = durable_files(&ws.join(".ee"))?;

    // Pack --read-only hits the synthetic failure AND flags `memory_drift_source_missing`.
    let (pack_hit_exit, pack_hit_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &[
            "pack",
            "Parser panic on truncated header",
            "--read-only",
            "--speed",
            "instant",
            "--source-mode",
            "lexical_only",
            "--memory-scope",
            "workspace",
            "--as-of",
            &pack_as_of_str,
            "--no-global",
        ],
    )?;
    assert_eq!(pack_hit_exit, 0);
    let pack_items = pack_hit_json
        .pointer("/data/pack/items")
        .and_then(Value::as_array)
        .ok_or("pack items array missing")?;
    assert_eq!(
        pack_items.len(),
        1,
        "pack must yield 1 hit for synthetic failure"
    );
    let cli_pack_hit = TypedEvidenceOutcome::from_cli_json("pack", &pack_hit_json)
        .ok_or("decode missing-anchor pack CLI outcome")?;
    let lib_pack_hit = run_context_pack(&pack_options_lexical_read_only(
        &ws,
        &db_path,
        "Parser panic on truncated header",
        Some(pack_as_of),
    ))
    .map_err(|e| format!("lib missing-anchor pack: {e}"))?
    .typed_outcome(None);
    assert_eq!(cli_pack_hit.status, TypedOutcomeStatus::StaleSource);
    assert_eq!(
        cli_pack_hit.source_validity,
        SourceValidityState::MissingAnchor
    );
    assert!(!cli_pack_hit.verified);
    assert!(
        cli_pack_hit
            .reason_codes
            .iter()
            .any(|c| c == "memory_drift_source_missing"),
        "missing source anchor must emit memory_drift_source_missing: {:?}",
        cli_pack_hit.reason_codes
    );
    assert_eq!(cli_pack_hit, lib_pack_hit);

    // `why` also flags `missing_anchor` / `stale_source` identically across CLI and library.
    let (why_hit_exit, why_hit_json, _) =
        run_isolated_ee(&iso_root, &ws, None, &["why", &original_id])?;
    assert_eq!(why_hit_exit, 0);
    let cli_why_hit = TypedEvidenceOutcome::from_cli_json("why", &why_hit_json)
        .ok_or("decode missing-anchor why CLI outcome")?;
    let lib_why_hit = explain_memory_outcome(
        &WhyOptions {
            database_path: &db_path,
            memory_id: &original_id,
            confidence_threshold: 0.5,
        },
        &ws,
    )
    .map_err(|e| format!("lib why missing anchor: {e}"))?;
    assert_eq!(cli_why_hit.status, TypedOutcomeStatus::StaleSource);
    assert_eq!(
        cli_why_hit.source_validity,
        SourceValidityState::MissingAnchor
    );
    assert!(!cli_why_hit.verified);
    assert_eq!(cli_why_hit, lib_why_hit.outcome);
    assert_eq!(
        durable_files(&ws.join(".ee"))?,
        post_write_snapshot,
        "read-only pack and why on missing-anchor memory must not mutate .ee"
    );

    // Same-key retry (even with `--reinforce`!) returns `already_recorded` WITHOUT reinforcement.
    let (retry_exit, retry_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &[
            "remember",
            failure_text,
            "--kind",
            "failure",
            "--level",
            "episodic",
            "--source",
            "file://src/missing_anchor.rs",
            "--idempotency-key",
            "key-anchor-1",
            "--reinforce",
        ],
    )?;
    assert_eq!(retry_exit, 0, "same-key retry must exit 0: {retry_json}");
    assert_eq!(
        retry_json.pointer("/data/status").and_then(Value::as_str),
        Some("already_recorded")
    );
    assert_eq!(
        retry_json.pointer("/data/memoryId").and_then(Value::as_str),
        Some(original_id.as_str())
    );
    assert_eq!(
        retry_json
            .pointer("/data/reinforced")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        retry_json
            .pointer("/data/persisted")
            .and_then(Value::as_bool),
        Some(false)
    );
    let cli_retry_outcome = TypedEvidenceOutcome::from_cli_json("remember", &retry_json)
        .ok_or("decode remember retry outcome")?;
    let lib_retry = remember_memory_with_controls(
        &RememberMemoryOptions {
            workspace_path: &ws,
            database_path: Some(&db_path),
            content: failure_text,
            workflow_id: None,
            level: "episodic",
            kind: "failure",
            tags: None,
            confidence: 0.8,
            source: Some("file://src/missing_anchor.rs"),
            allow_secret_mention: false,
            valid_from: None,
            valid_to: None,
            dry_run: false,
            auto_link: false,
            propose_candidates: false,
        },
        &RememberWriteControls {
            reinforce: true,
            idempotency_key: Some("key-anchor-1"),
            defer_index_processing: false,
        },
    )
    .map_err(|e| format!("lib remember retry: {e}"))?;
    assert!(matches!(lib_retry, RememberOutcome::AlreadyRecorded(_)));
    assert_eq!(cli_retry_outcome, lib_retry.typed_outcome());
    assert_eq!(
        cli_retry_outcome.status,
        TypedOutcomeStatus::AlreadyRecorded
    );
    assert_eq!(
        cli_retry_outcome.run_identity.idempotency_key.as_deref(),
        Some("key-anchor-1")
    );

    // Verify reinforcement count, memory count, and confidence did NOT change on replay!
    let conn = DbConnection::open_file_read_only(&db_path).map_err(|e| e.to_string())?;
    assert_eq!(
        conn.list_memories(&ws_id, None, true)
            .map_err(|e| e.to_string())?
            .len(),
        1
    );
    assert_eq!(
        conn.list_audit_entries(Some(&ws_id), None)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|entry| entry.action == audit_actions::MEMORY_REINFORCE)
            .count(),
        0,
        "same-key replay must keep reinforcement count at 0"
    );
    let after_retry_row = conn
        .get_memory(&original_id)
        .map_err(|e| e.to_string())?
        .ok_or("row missing after retry")?;
    assert_eq!(
        after_retry_row.confidence.to_bits(),
        original_row.confidence.to_bits()
    );
    let total_audits_before_conflict = conn
        .list_audit_entries(Some(&ws_id), None)
        .map_err(|e| e.to_string())?
        .len();
    drop(conn);

    // Changed payload with same idempotency key -> exit 1 (`remember_idempotency_conflict`), zero logical mutation.
    let pre_conflict_snapshot = durable_files(&ws.join(".ee"))?;
    let (conflict_exit, conflict_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &[
            "remember",
            "Changed payload text with same idempotency key",
            "--kind",
            "failure",
            "--level",
            "episodic",
            "--idempotency-key",
            "key-anchor-1",
        ],
    )?;
    assert_eq!(
        conflict_exit, 1,
        "changed-payload conflict must exit 1: {conflict_json}"
    );
    assert_eq!(
        conflict_json.pointer("/error/code").and_then(Value::as_str),
        Some("remember_idempotency_conflict")
    );
    let lib_conflict_err = remember_memory_with_controls(
        &RememberMemoryOptions {
            workspace_path: &ws,
            database_path: Some(&db_path),
            content: "Changed payload text with same idempotency key",
            workflow_id: None,
            level: "episodic",
            kind: "failure",
            tags: None,
            confidence: 0.8,
            source: None,
            allow_secret_mention: false,
            valid_from: None,
            valid_to: None,
            dry_run: false,
            auto_link: false,
            propose_candidates: false,
        },
        &RememberWriteControls {
            reinforce: false,
            idempotency_key: Some("key-anchor-1"),
            defer_index_processing: false,
        },
    )
    .expect_err("lib changed payload must fail with remember_idempotency_conflict");
    assert!(matches!(
        lib_conflict_err,
        DomainError::UsageCodeWithDetails {
            code: "remember_idempotency_conflict",
            ..
        }
    ));
    assert_eq!(
        TypedEvidenceOutcome::from_cli_json("remember", &conflict_json).unwrap(),
        TypedEvidenceOutcome::from_domain_error("remember", &lib_conflict_err, false)
    );
    // Acquiring the writer lock / opening SQLite RW updates only transient lock/WAL
    // metadata; verify zero logical mutation to memories, audit rows, audit.jsonl, or files.
    let post_conflict_snapshot = durable_files(&ws.join(".ee"))?;
    let pre_keys: std::collections::BTreeSet<&PathBuf> = pre_conflict_snapshot.keys().collect();
    let post_keys: std::collections::BTreeSet<&PathBuf> = post_conflict_snapshot.keys().collect();
    assert_eq!(
        post_keys, pre_keys,
        "changed-payload conflict must not create or remove files under .ee"
    );
    for (path, pre_bytes) in &pre_conflict_snapshot {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matches!(name, "ee.write.lock" | "ee.db-wal" | "ee.db-shm") {
            continue;
        }
        assert_eq!(
            post_conflict_snapshot.get(path),
            Some(pre_bytes),
            "changed-payload conflict must not mutate {}",
            path.display()
        );
    }
    let conn = DbConnection::open_file_read_only(&db_path).map_err(|e| e.to_string())?;
    let memories_after_conflict = conn
        .list_memories(&ws_id, None, true)
        .map_err(|e| e.to_string())?;
    assert_eq!(memories_after_conflict.len(), 1);
    assert_eq!(memories_after_conflict[0].id, original_id);
    assert_eq!(memories_after_conflict[0].content, failure_text);
    assert_eq!(
        memories_after_conflict[0].confidence.to_bits(),
        original_row.confidence.to_bits()
    );
    let audits_after_conflict = conn
        .list_audit_entries(Some(&ws_id), None)
        .map_err(|e| e.to_string())?;
    assert_eq!(
        audits_after_conflict.len(),
        total_audits_before_conflict,
        "changed-payload conflict must not append audit rows"
    );
    assert_eq!(
        audits_after_conflict
            .iter()
            .filter(|entry| entry.action == audit_actions::MEMORY_REINFORCE)
            .count(),
        0
    );
    drop(conn);
    Ok(())
}

#[test]
fn criterion_2_proof_admission_vs_ledger_validation_and_zero_passive_execution() -> TestResult {
    let temp = canonical_tempdir("ee-103-crit2-")?;
    let iso_root = temp.path().join("iso");
    let ws = temp.path().join("proof_ws");
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws, "main")?;

    // Install poison proof-tool canaries (`cargo`, `rch`, `lake`, `tlc`) on PATH
    // so any accidental proof execution during passive reads immediately fails the test!
    let canary_bin = temp.path().join("canary_bin");
    let canary_marker = temp.path().join("PROOF_EXECUTION_TRIGGERED.marker");
    #[cfg(unix)]
    install_proof_tool_canaries(&canary_bin, &canary_marker)?;
    #[cfg(unix)]
    let canary_prefix = Some(canary_bin.as_path());
    #[cfg(not(unix))]
    let canary_prefix: Option<&Path> = None;

    let records = sample_proof_broker_ledger_records();
    let reuse_row = &records[0];
    let inflight_row = &records[1];
    let now_str = "2026-06-05T17:30:00Z";
    let now = ts(now_str);

    let ledger_path = temp.path().join("proof-ledger.json");
    fs::write(
        &ledger_path,
        serde_json::to_string_pretty(&records).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let ledger_str = ledger_path.to_string_lossy().into_owned();

    let make_run = |exit_code: Option<i32>, substrate: &str| {
        VerificationRunRecord::from_input(VerificationRunInput {
            run_id: reuse_row.run_id.as_deref(),
            bead_id: reuse_row.fingerprint.bead_id.as_deref(),
            agent_name: Some("agent-verifier"),
            source_hash: Some(&reuse_row.fingerprint.source_tree_fingerprint),
            command_argv: &["cargo", "test", "--lib"],
            command_hash: Some(&reuse_row.fingerprint.command_hash),
            cargo_target_dir: Some("/var/tmp/target"),
            execution_substrate: substrate,
            worker_host: Some("worker-remote-1"),
            started_at: reuse_row.started_at.as_deref(),
            finished_at: reuse_row.completed_at.as_deref(),
            exit_code,
            stdout_hash: Some("sha256:stdout"),
            stderr_excerpt: None,
            artifact_manifest_hash: Some("blake3:artifact-manifest"),
            retained_log_path: None,
            provenance: vec![VerificationRunProvenance {
                source: "rch_verify_ledger".to_owned(),
                event_kind: "command_end".to_owned(),
                line: Some(1),
            }],
        })
    };

    let passing_runs_path = temp.path().join("runs-pass.json");
    let failed_runs_path = temp.path().join("runs-fail.json");
    let local_runs_path = temp.path().join("runs-local.json");
    let empty_runs_path = temp.path().join("runs-empty.json");

    let passing_run = make_run(Some(0), &reuse_row.fingerprint.execution_substrate);
    let failed_run = make_run(Some(101), &reuse_row.fingerprint.execution_substrate);
    let local_run = make_run(Some(0), "local_cargo");

    fs::write(
        &passing_runs_path,
        serde_json::to_string(&[&passing_run]).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    fs::write(
        &failed_runs_path,
        serde_json::to_string(&[&failed_run]).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    fs::write(
        &local_runs_path,
        serde_json::to_string(&[&local_run]).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    fs::write(&empty_runs_path, "[]").map_err(|e| e.to_string())?;

    // 1. WAIT FOR IN-FLIGHT (`proof status`) -> admission WaitForInflight, proofSucceeded == false.
    let (wait_exit, wait_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        canary_prefix,
        &[
            "proof",
            "status",
            "--ledger-json",
            &ledger_str,
            "--runs-json",
            &empty_runs_path.to_string_lossy(),
            "--now",
            now_str,
            "--agent-mail-status",
            "fresh",
            "--fingerprint",
            &inflight_row.fingerprint.fingerprint_id,
        ],
    )?;
    assert_eq!(wait_exit, 0);
    assert_eq!(
        wait_json
            .pointer("/data/admission/verdict")
            .and_then(Value::as_str),
        Some("wait_for_inflight")
    );
    assert_eq!(
        wait_json
            .pointer("/data/ledgerVerification/status")
            .and_then(Value::as_str),
        Some("in_flight")
    );
    assert_eq!(
        wait_json
            .pointer("/data/proofSucceeded")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        wait_json
            .pointer("/data/proofExecutionTriggered")
            .and_then(Value::as_bool),
        Some(false)
    );
    let lib_wait = evaluate_proof_status(&ProofStatusEvalRequest {
        fingerprint_id: &inflight_row.fingerprint.fingerprint_id,
        broker_records: &records,
        broker_ledger_supplied: true,
        verification_runs: Some(&[]),
        verification_evidence: None,
        now,
        agent_mail_status: "fresh",
    });
    assert_eq!(
        lib_wait.admission.verdict,
        ProofBrokerAdmissionVerdict::WaitForInflight
    );
    assert_eq!(
        lib_wait.ledger_verification.status,
        ProofLedgerResultStatus::InFlight
    );
    assert!(!lib_wait.proof_succeeded);
    assert_eq!(
        TypedEvidenceOutcome::from_cli_json("proof_status", &wait_json).unwrap(),
        lib_wait.outcome
    );

    // 2. DISPATCH ALLOWED (`proof admit` with fresh command & trailing `-- cargo test`) ->
    //    admission DispatchAllowed, ledger NotExecuted, proofSucceeded == false, ZERO cargo spawn!
    let (dispatch_exit, dispatch_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        canary_prefix,
        &[
            "proof",
            "admit",
            "--ledger-json",
            &ledger_str,
            "--runs-json",
            &empty_runs_path.to_string_lossy(),
            "--now",
            now_str,
            "--agent-mail-status",
            "fresh",
            "--command-hash",
            "blake3:fresh-command-hash",
            "--normalized-argv-hash",
            "blake3:fresh-argv-hash",
            "--source-hash",
            "blake3:fresh-source-tree",
            "--source-materialization",
            "git_worktree",
            "--dirty-status-hash",
            "blake3:clean",
            "--env-fingerprint-class",
            "class:external_cargo_target",
            "--target-profile",
            "debug",
            "--execution-substrate",
            "rch",
            "--rch-runtime-class",
            "class:rch_ok",
            "--worker-requirement",
            "required_runtime:rust",
            "--local-cargo-tripwire-class",
            "class:tripwire_clean",
            "--build-admission-posture",
            "remote_required_no_local_fallback",
            "--",
            "cargo",
            "test",
            "--lib",
            "fresh_gate",
        ],
    )?;
    assert_eq!(dispatch_exit, 0);
    assert_eq!(
        dispatch_json
            .pointer("/data/admission/verdict")
            .and_then(Value::as_str),
        Some("dispatch_allowed")
    );
    assert_eq!(
        dispatch_json
            .pointer("/data/ledgerVerification/status")
            .and_then(Value::as_str),
        Some("not_executed")
    );
    assert_eq!(
        dispatch_json
            .pointer("/data/proofSucceeded")
            .and_then(Value::as_bool),
        Some(false)
    );
    let lib_dispatch = evaluate_proof_admission(&ProofAdmissionEvalRequest {
        fingerprint: proof_broker_fingerprint(ProofBrokerFingerprintInput {
            bead_id: None,
            command_class: "cargo_test",
            command_hash: "blake3:fresh-command-hash",
            normalized_argv_hash: "blake3:fresh-argv-hash",
            source_tree_fingerprint: Some("blake3:fresh-source-tree"),
            source_materialization: Some("git_worktree"),
            dirty_status_hash: Some("blake3:clean"),
            env_fingerprint_class: Some("class:external_cargo_target"),
            target_profile: Some("debug"),
            execution_substrate: "rch",
            rch_runtime_class: Some("class:rch_ok"),
            worker_requirement: Some("required_runtime:rust"),
            local_cargo_tripwire_class: Some("class:tripwire_clean"),
            build_admission_posture: Some("remote_required_no_local_fallback"),
        }),
        command_text: Some("cargo test --lib fresh_gate"),
        broker_records: &records,
        broker_ledger_supplied: true,
        verification_runs: Some(&[]),
        verification_evidence: None,
        now,
        agent_mail_status: "fresh",
    });
    assert_eq!(
        lib_dispatch.admission.verdict,
        ProofBrokerAdmissionVerdict::DispatchAllowed
    );
    assert_eq!(
        lib_dispatch.ledger_verification.status,
        ProofLedgerResultStatus::NotExecuted
    );
    assert!(!lib_dispatch.proof_succeeded);
    assert_eq!(
        TypedEvidenceOutcome::from_cli_json("proof_admit", &dispatch_json).unwrap(),
        lib_dispatch.outcome
    );

    // Helper arguments addressing `reuse_row` in `ee proof admit`.
    let base_reuse_args = [
        "proof",
        "admit",
        "--ledger-json",
        ledger_str.as_str(),
        "--now",
        now_str,
        "--agent-mail-status",
        "fresh",
        "--bead-id",
        reuse_row.fingerprint.bead_id.as_deref().unwrap(),
        "--command-hash",
        reuse_row.fingerprint.command_hash.as_str(),
        "--normalized-argv-hash",
        reuse_row.fingerprint.normalized_argv_hash.as_str(),
        "--source-hash",
        reuse_row.fingerprint.source_tree_fingerprint.as_str(),
        "--source-materialization",
        reuse_row.fingerprint.source_materialization.as_str(),
        "--dirty-status-hash",
        reuse_row.fingerprint.dirty_status_hash.as_str(),
        "--env-fingerprint-class",
        reuse_row.fingerprint.env_fingerprint_class.as_str(),
        "--target-profile",
        reuse_row.fingerprint.target_profile.as_deref().unwrap(),
        "--execution-substrate",
        reuse_row.fingerprint.execution_substrate.as_str(),
        "--rch-runtime-class",
        reuse_row.fingerprint.rch_runtime_class.as_str(),
        "--worker-requirement",
        reuse_row.fingerprint.worker_requirement.as_str(),
        "--local-cargo-tripwire-class",
        reuse_row.fingerprint.local_cargo_tripwire_class.as_str(),
        "--build-admission-posture",
        reuse_row.fingerprint.build_admission_posture.as_str(),
    ];

    // 3. REUSE WITH MISSING RUN RECORD (both omitted `--runs-json` AND empty `--runs-json`) ->
    //    admission stays `reuse_existing`, ledger says `missing_run_record`, proofSucceeded == false!
    let (no_runs_exit, no_runs_json, _) =
        run_isolated_ee(&iso_root, &ws, canary_prefix, &base_reuse_args)?;
    assert_eq!(no_runs_exit, 0);
    assert_eq!(
        no_runs_json
            .pointer("/data/admission/verdict")
            .and_then(Value::as_str),
        Some("reuse_existing")
    );
    assert_eq!(
        no_runs_json
            .pointer("/data/ledgerVerification/status")
            .and_then(Value::as_str),
        Some("missing_run_record")
    );
    assert_eq!(
        no_runs_json
            .pointer("/data/proofSucceeded")
            .and_then(Value::as_bool),
        Some(false)
    );
    assert_eq!(
        no_runs_json
            .pointer("/data/outcome/status")
            .and_then(Value::as_str),
        Some("unknown")
    );

    let empty_runs_str = empty_runs_path.to_string_lossy().into_owned();
    let mut missing_args = base_reuse_args.to_vec();
    missing_args.extend(["--runs-json", &empty_runs_str]);
    let (missing_exit, missing_json, _) =
        run_isolated_ee(&iso_root, &ws, canary_prefix, &missing_args)?;
    assert_eq!(missing_exit, 0);
    assert_eq!(
        missing_json
            .pointer("/data/ledgerVerification/status")
            .and_then(Value::as_str),
        Some("missing_run_record")
    );
    assert_eq!(
        missing_json
            .pointer("/data/proofSucceeded")
            .and_then(Value::as_bool),
        Some(false)
    );
    let lib_missing = evaluate_proof_admission(&ProofAdmissionEvalRequest {
        fingerprint: reuse_row.fingerprint.clone(),
        command_text: None,
        broker_records: &records,
        broker_ledger_supplied: true,
        verification_runs: Some(&[]),
        verification_evidence: None,
        now,
        agent_mail_status: "fresh",
    });
    assert_eq!(
        lib_missing.admission.verdict,
        ProofBrokerAdmissionVerdict::ReuseExisting
    );
    assert_eq!(
        lib_missing.ledger_verification.status,
        ProofLedgerResultStatus::MissingRunRecord
    );
    assert!(!lib_missing.proof_succeeded);
    assert_eq!(
        TypedEvidenceOutcome::from_cli_json("proof_admit", &missing_json).unwrap(),
        lib_missing.outcome
    );

    // 4. REUSE WITH FAILED VERIFICATION (exit_code = 101) AND LOCAL_CARGO BYPASS ->
    //    admission remains `reuse_existing` data, ledger reports `verified_failed` / `rejected_unusable`,
    //    and `proofSucceeded` is FALSE!
    let failed_runs_str = failed_runs_path.to_string_lossy().into_owned();
    let mut fail_args = base_reuse_args.to_vec();
    fail_args.extend(["--runs-json", &failed_runs_str]);
    let (fail_exit, fail_json, _) = run_isolated_ee(&iso_root, &ws, canary_prefix, &fail_args)?;
    assert_eq!(fail_exit, 0);
    assert_eq!(
        fail_json
            .pointer("/data/admission/verdict")
            .and_then(Value::as_str),
        Some("reuse_existing")
    );
    assert_eq!(
        fail_json
            .pointer("/data/ledgerVerification/status")
            .and_then(Value::as_str),
        Some("verified_failed")
    );
    assert_eq!(
        fail_json
            .pointer("/data/ledgerVerification/exitCode")
            .and_then(Value::as_i64),
        Some(101)
    );
    assert_eq!(
        fail_json
            .pointer("/data/proofSucceeded")
            .and_then(Value::as_bool),
        Some(false)
    );
    let lib_failed = evaluate_proof_admission(&ProofAdmissionEvalRequest {
        fingerprint: reuse_row.fingerprint.clone(),
        command_text: None,
        broker_records: &records,
        broker_ledger_supplied: true,
        verification_runs: Some(std::slice::from_ref(&failed_run)),
        verification_evidence: None,
        now,
        agent_mail_status: "fresh",
    });
    assert_eq!(
        lib_failed.admission.verdict,
        ProofBrokerAdmissionVerdict::ReuseExisting
    );
    assert_eq!(
        lib_failed.ledger_verification.status,
        ProofLedgerResultStatus::VerifiedFailed
    );
    assert!(!lib_failed.proof_succeeded);
    assert_eq!(
        TypedEvidenceOutcome::from_cli_json("proof_admit", &fail_json).unwrap(),
        lib_failed.outcome
    );

    let local_runs_str = local_runs_path.to_string_lossy().into_owned();
    let mut local_args = base_reuse_args.to_vec();
    local_args.extend(["--runs-json", &local_runs_str]);
    let (local_exit, local_json, _) = run_isolated_ee(&iso_root, &ws, canary_prefix, &local_args)?;
    assert_eq!(local_exit, 0);
    assert_eq!(
        local_json
            .pointer("/data/ledgerVerification/status")
            .and_then(Value::as_str),
        Some("rejected_unusable")
    );
    assert_eq!(
        local_json
            .pointer("/data/proofSucceeded")
            .and_then(Value::as_bool),
        Some(false)
    );

    // 5. REUSE WITH INDEPENDENTLY VALIDATED PASSING RUN RECORD ->
    //    `ledgerVerification.status == verified_passed`, `proofSucceeded == true`, `outcome.verified == true`!
    let pass_runs_str = passing_runs_path.to_string_lossy().into_owned();
    let mut pass_args = base_reuse_args.to_vec();
    pass_args.extend(["--runs-json", &pass_runs_str]);
    let (pass_exit, pass_json, _) = run_isolated_ee(&iso_root, &ws, canary_prefix, &pass_args)?;
    assert_eq!(pass_exit, 0);
    assert_eq!(
        pass_json
            .pointer("/data/admission/verdict")
            .and_then(Value::as_str),
        Some("reuse_existing")
    );
    assert_eq!(
        pass_json
            .pointer("/data/ledgerVerification/status")
            .and_then(Value::as_str),
        Some("verified_passed")
    );
    assert_eq!(
        pass_json
            .pointer("/data/ledgerVerification/validated")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        pass_json
            .pointer("/data/proofSucceeded")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        pass_json
            .pointer("/data/outcome/verified")
            .and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        pass_json
            .pointer("/data/outcome/runIdentity/runId")
            .and_then(Value::as_str),
        reuse_row.run_id.as_deref()
    );
    let lib_pass = evaluate_proof_admission(&ProofAdmissionEvalRequest {
        fingerprint: reuse_row.fingerprint.clone(),
        command_text: None,
        broker_records: &records,
        broker_ledger_supplied: true,
        verification_runs: Some(std::slice::from_ref(&passing_run)),
        verification_evidence: None,
        now,
        agent_mail_status: "fresh",
    });
    assert_eq!(
        lib_pass.admission.verdict,
        ProofBrokerAdmissionVerdict::ReuseExisting
    );
    assert_eq!(
        lib_pass.ledger_verification.status,
        ProofLedgerResultStatus::VerifiedPassed
    );
    assert!(lib_pass.proof_succeeded);
    assert_eq!(
        TypedEvidenceOutcome::from_cli_json("proof_admit", &pass_json).unwrap(),
        lib_pass.outcome
    );

    // Also run passive reads on the workspace with the poison PATH canary active!
    let _ = run_isolated_ee(&iso_root, &ws, canary_prefix, &["resume"])?;
    let _ = run_isolated_ee(
        &iso_root,
        &ws,
        canary_prefix,
        &["orient", "session-start", "--fast"],
    )?;
    let _ = run_isolated_ee(
        &iso_root,
        &ws,
        canary_prefix,
        &["pack", "probe", "--read-only", "--no-global"],
    )?;
    let _ = run_isolated_ee(
        &iso_root,
        &ws,
        canary_prefix,
        &["ask", "probe", "--read-only"],
    )?;
    assert!(
        !canary_marker.exists(),
        "passive reads MUST NEVER invoke cargo/rch/lake/tlc (canary marker appeared!)"
    );
    Ok(())
}

#[test]
fn criterion_3_offline_cli_library_parity_and_explicit_unknown_on_incomplete_coverage() -> TestResult
{
    run_in_isolated_test_process(
        "EE_103_CRIT3_ISOLATED",
        "evidence_outcomes_and_proof_acceptance::criterion_3_offline_cli_library_parity_and_explicit_unknown_on_incomplete_coverage",
        criterion_3_body,
    )
}

fn criterion_3_body() -> TestResult {
    let temp = canonical_tempdir("ee-103-crit3-")?;
    let iso_root = temp.path().join("iso");
    let ws = temp.path().join("offline_ws");
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws, "main")?;
    let db_path = ws.join(".ee").join("ee.db");

    // Initialize and seed one unrelated memory so offline `ask` runs through
    // local semantic model lookup (offline -> `semantic_degraded = true`) and
    // abstains under INCOMPLETE coverage -> MUST preserve explicit `unknown`!
    let (init_exit, _, _) = run_isolated_ee(&iso_root, &ws, None, &["init"])?;
    assert_eq!(init_exit, 0);
    let (rem_exit, rem_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &[
            "remember",
            "The backup rotation interval is every fourteen days.",
            "--kind",
            "fact",
            "--level",
            "semantic",
        ],
    )?;
    assert_eq!(rem_exit, 0);
    let mem_id = rem_json
        .pointer("/data/memoryId")
        .or_else(|| rem_json.pointer("/data/id"))
        .and_then(Value::as_str)
        .ok_or("missing memoryId")?
        .to_owned();

    // 1. Offline CLI vs library `ask --read-only` abstaining with `semantic_degraded = true`:
    //    MUST preserve `status: unknown`, `coverage: incomplete`, `verified: false`!
    let (ask_exit, ask_json, _) = run_isolated_ee(
        &iso_root,
        &ws,
        None,
        &[
            "ask",
            "What TCP port does the billing webhook listen on?",
            "--read-only",
        ],
    )?;
    assert_eq!(ask_exit, 0);
    validate_json_schema_instance(
        ask_json.get("data").ok_or("ask missing data")?,
        &load_ask_schema()?,
    )
    .map_err(|e| format!("offline ask failed ee.ask.v1 schema: {e}"))?;
    assert_eq!(
        ask_json.pointer("/data/abstained").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        ask_json
            .pointer("/data/_semanticDegraded")
            .and_then(Value::as_bool),
        Some(true),
        "offline isolated ask without model fixture must report _semanticDegraded"
    );
    let cli_ask_outcome = TypedEvidenceOutcome::from_cli_json("ask", &ask_json)
        .ok_or("decode offline ask outcome")?;
    assert_eq!(cli_ask_outcome.status, TypedOutcomeStatus::Unknown);
    assert_eq!(cli_ask_outcome.coverage, EvidenceCoverageState::Incomplete);
    assert!(!cli_ask_outcome.verified);
    assert!(
        cli_ask_outcome
            .incomplete_coverage_reasons
            .iter()
            .any(|r| r == "ask_semantic_degraded")
    );

    let lib_ask = evaluate_ask_for_workspace(&AskWorkspaceOptions {
        workspace_path: &ws,
        database_path: &db_path,
        question: "What TCP port does the billing webhook listen on?",
        reference_time: ts(FROZEN_TIME),
        memory_scope: MemoryScope::Workspace,
        paths: &[],
        min_confidence: ASK_MIN_CONFIDENCE_DEFAULT,
        max_evidence: ASK_MAX_EVIDENCE_DEFAULT,
        require_confidence: None,
        read_only: true,
    })
    .map_err(|e| format!("lib offline ask: {e}"))?;
    assert_eq!(cli_ask_outcome, lib_ask.outcome);
    assert_eq!(
        ask_data_json(&lib_ask.report).get("evidenceOutcome"),
        ask_json.pointer("/data/evidenceOutcome")
    );

    // 2. Pure library `ask` at `ASK_CANDIDATE_SCAN_CAP` abstaining -> explicit `Unknown`
    //    due to `ask_candidate_scan_capped`!
    let capped_candidates: Vec<AskCandidate> = (0..ASK_CANDIDATE_SCAN_CAP)
        .map(|idx| AskCandidate {
            memory_id: format!("mem_{idx:026}"),
            content: format!("Unrelated log entry number {idx} about widget calibration."),
            confidence: 0.9,
            trust_class: "agent_assertion".to_owned(),
            provenance_uri: None,
            level: "episodic".to_owned(),
            kind: "fact".to_owned(),
            team_provenance: None,
        })
        .collect();
    let capped_report = evaluate_ask(
        &AskRequest {
            question: "What port does the billing webhook listen on?".to_owned(),
            ..AskRequest::default()
        },
        &capped_candidates,
    );
    let capped_outcome = capped_report.typed_outcome(None, &[]);
    assert_eq!(capped_outcome.status, TypedOutcomeStatus::Unknown);
    assert_eq!(capped_outcome.coverage, EvidenceCoverageState::Incomplete);
    assert!(
        capped_outcome
            .incomplete_coverage_reasons
            .iter()
            .any(|r| r == "ask_candidate_scan_capped")
    );

    // 3. `why` CLI vs library parity on observed memory (no verification evidence -> Observed, verified=false),
    //    plus explicit `Unknown` when explanation coverage is incomplete!
    let (why_exit, why_json, _) = run_isolated_ee(&iso_root, &ws, None, &["why", &mem_id])?;
    assert_eq!(why_exit, 0);
    let cli_why_outcome =
        TypedEvidenceOutcome::from_cli_json("why", &why_json).ok_or("decode why CLI outcome")?;
    let lib_why = explain_memory_outcome(
        &WhyOptions {
            database_path: &db_path,
            memory_id: &mem_id,
            confidence_threshold: 0.5,
        },
        &ws,
    )
    .map_err(|e| format!("lib why: {e}"))?;
    assert_eq!(cli_why_outcome, lib_why.outcome);
    assert!(!cli_why_outcome.verified);

    let mut incomplete_why: WhyReport = lib_why.report.clone();
    incomplete_why.degraded.push(WhyDegradation {
        code: "explanation_budget_exhausted",
        severity: "warning",
        message: "Explanation budget exhausted before graph and history sections ran.".to_owned(),
        repair: None,
    });
    let incomplete_why_outcome = incomplete_why.typed_outcome(None);
    assert_eq!(incomplete_why_outcome.status, TypedOutcomeStatus::Unknown);
    assert_eq!(
        incomplete_why_outcome.coverage,
        EvidenceCoverageState::Incomplete
    );
    assert!(!incomplete_why_outcome.verified);
    let rendered_incomplete_why: Value =
        serde_json::from_str(&render_why_json(&incomplete_why)).map_err(|e| e.to_string())?;
    assert_eq!(
        TypedEvidenceOutcome::from_cli_json("why", &rendered_incomplete_why).unwrap(),
        incomplete_why_outcome
    );

    // 4a. `orient --fast` on a non-git workspace stub honestly preserves Incomplete coverage
    //     (`orient_workspace_hygiene_unavailable`) instead of hiding partial orientation.
    let (orient_stub_exit, orient_stub_json, _) =
        run_isolated_ee(&iso_root, &ws, None, &["orient", "session-start", "--fast"])?;
    assert_eq!(orient_stub_exit, 0);
    let cli_orient_stub = TypedEvidenceOutcome::from_cli_json("orient", &orient_stub_json)
        .ok_or("decode stub orient CLI outcome")?;
    assert_eq!(cli_orient_stub.status, TypedOutcomeStatus::Observed);
    assert_eq!(cli_orient_stub.coverage, EvidenceCoverageState::Incomplete);
    assert!(!cli_orient_stub.verified);
    assert!(
        cli_orient_stub
            .incomplete_coverage_reasons
            .iter()
            .any(|r| r == "orient_workspace_hygiene_unavailable"),
        "expected orient_workspace_hygiene_unavailable in {:?}",
        cli_orient_stub.incomplete_coverage_reasons
    );

    // 4b. `orient --fast` CLI vs library parity on an offline local git workspace with 1 memory.
    let git_ws = temp.path().join("offline_git_ws");
    fs::create_dir_all(&git_ws).map_err(|e| e.to_string())?;
    let git_init_status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&git_ws)
        .status()
        .map_err(|e| format!("git init offline_git_ws: {e}"))?;
    assert!(git_init_status.success(), "local git init must succeed");
    let git_db_path = git_ws.join(".ee").join("ee.db");
    let (git_ee_init_exit, _, _) = run_isolated_ee(&iso_root, &git_ws, None, &["init"])?;
    assert_eq!(git_ee_init_exit, 0);
    let (git_rem_exit, _, _) = run_isolated_ee(
        &iso_root,
        &git_ws,
        None,
        &[
            "remember",
            "Offline local git workspace orient parity fixture.",
            "--kind",
            "fact",
            "--level",
            "semantic",
        ],
    )?;
    assert_eq!(git_rem_exit, 0);
    let (orient_exit, orient_json, _) = run_isolated_ee(
        &iso_root,
        &git_ws,
        None,
        &["orient", "session-start", "--fast"],
    )?;
    assert_eq!(orient_exit, 0);
    let cli_orient = TypedEvidenceOutcome::from_cli_json("orient", &orient_json)
        .ok_or("decode orient CLI outcome")?;
    let lib_orient = orient_fast_typed_outcome(&OrientFastContentOptions {
        workspace_path: &git_ws,
        database_path: Some(&git_db_path),
        index_dir: None,
        task: "session-start",
        max_tokens: 1024,
        candidate_pool: 16,
    })
    .map_err(|e| format!("lib orient: {e}"))?;
    assert_eq!(cli_orient.status, TypedOutcomeStatus::Observed);
    assert_eq!(cli_orient.status, lib_orient.status);
    assert_eq!(
        cli_orient.coverage,
        EvidenceCoverageState::Complete,
        "clean local git orient should have complete coverage; got {cli_orient:?}"
    );
    assert_eq!(cli_orient.coverage, lib_orient.coverage);
    assert_eq!(cli_orient.source_validity, lib_orient.source_validity);
    assert!(!cli_orient.verified);
    Ok(())
}
