//! Acceptance tests for strict caller-supplied evidence scope across
//! `core::resume`, `core::task_frame`, and `core::handoff` (issue #102).
//!
//! Covers all three acceptance criteria:
//! 1. Interleaved sessions in neighboring workspaces (and same-store sessions)
//!    with matching timestamps and filenames: zero adjacent stores opened,
//!    zero unauthorized text, counts, or source IDs enter any result.
//! 2. Resume before initialization (`missing`), after an empty search (`empty`),
//!    after a branch/generation change (`stale`), and after withdrawal
//!    (`unknown`): distinct states without fabricating continuity.
//! 3. Frozen clock and explicit input records in different orders: deterministic
//!    selection, citations, explanations, and zero ambient discovery.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use ee::core::evidence::{
    EvidenceSessionExcludeOptions, EvidenceSessionTarget, exclude_cass_session_durably,
};
use ee::core::evidence_scope::{
    AuthorizedSources, ContinuityState, EvidenceScope, EvidenceTimeCut, PrincipalMatchPolicy,
};
use ee::core::handoff::{
    CapsuleProfile, CreateOptions as HandoffCreateOptions, HandoffScopeBinding,
    InspectOptions as HandoffInspectOptions, PreviewOptions as HandoffPreviewOptions,
    ResumeOptions as HandoffResumeOptions, create_handoff, create_handoff_scoped, inspect_handoff,
    preview_handoff_scoped, resume_handoff_scoped,
};
use ee::core::resume::{
    ExplicitConflictEdge, ExplicitResumeInputs, ExplicitTranscriptSession, ResumeOptions,
    ScopedResumeOptions, build_resume_report, build_resume_report_from_records,
    build_scoped_resume_report,
};
use ee::core::task_frame::{
    TASK_FRAME_SCHEMA_V1, TaskFrameCreateOptions, TaskFrameRecord, TaskFrameShowOptions,
    TaskFrameStatus, create_scoped_task_frame, show_scoped_task_frame,
};
use ee::core::workspace::stable_workspace_id;
use ee::db::{
    CreateEvidenceSpanInput, CreateMemoryInput, CreateMemoryLinkInput, CreateSessionInput,
    CreateWorkspaceInput, DbConnection, EvidenceProducerKind, MemoryLinkRelation, MemoryLinkSource,
    StoredEvidenceSpan, StoredMemory,
};
use ee::models::{DomainError, EvidenceId, MemoryId, ProcessExitCode, RedactionLevel, SessionId};
use ee::testing::validate_json_schema_instance;
use serde_json::Value;

type TestResult = Result<(), String>;

const FROZEN_TIME: &str = "2026-10-15T12:00:00Z";
const MATCHING_SESSION_TIME: &str = "2026-10-15T11:30:00Z";
const MATCHING_FILENAME: &str = "shared-transcript.jsonl";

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
    fs::create_dir_all(&git_dir).map_err(|error| format!("mkdir .git: {error}"))?;
    fs::write(git_dir.join("HEAD"), format!("ref: refs/heads/{branch}\n"))
        .map_err(|error| format!("write .git/HEAD: {error}"))
}

fn init_workspace_db(workspace: &Path, name: &str) -> Result<(PathBuf, String), String> {
    fs::create_dir_all(workspace.join(".ee")).map_err(|error| format!("mkdir .ee: {error}"))?;
    let canonical = workspace
        .canonicalize()
        .map_err(|error| format!("canonicalize workspace: {error}"))?;
    let db_path = canonical.join(".ee").join("ee.db");
    let conn = DbConnection::open_file(&db_path).map_err(|error| format!("open db: {error}"))?;
    conn.migrate()
        .map_err(|error| format!("migrate db: {error}"))?;
    let workspace_id = stable_workspace_id(&canonical);
    conn.insert_workspace(
        &workspace_id,
        &CreateWorkspaceInput {
            path: canonical.display().to_string(),
            name: Some(name.to_owned()),
        },
    )
    .map_err(|error| format!("insert workspace: {error}"))?;
    conn.close().map_err(|error| format!("close db: {error}"))?;
    Ok((db_path, workspace_id))
}

#[expect(clippy::too_many_arguments)]
fn seed_memory(
    db_path: &Path,
    workspace_id: &str,
    seed: u128,
    level: &str,
    kind: &str,
    content: &str,
    created_at: &str,
    principal: Option<&str>,
    tags: &[&str],
) -> Result<String, String> {
    let conn = DbConnection::open_file(db_path).map_err(|error| format!("open db: {error}"))?;
    let id = MemoryId::from_uuid(uuid::Uuid::from_u128(seed)).to_string();
    conn.insert_memory(
        &id,
        &CreateMemoryInput {
            workspace_id: workspace_id.to_owned(),
            level: level.to_owned(),
            kind: kind.to_owned(),
            content: content.to_owned(),
            workflow_id: None,
            confidence: 0.9,
            utility: 0.8,
            importance: 0.8,
            provenance_uri: Some(format!("ee-mem://{id}")),
            trust_class: "agent_assertion".to_owned(),
            trust_subclass: principal.map(|p| format!("agent:{p}")),
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            valid_from: Some(created_at.to_owned()),
            valid_to: None,
        },
    )
    .map_err(|error| format!("insert memory {id}: {error}"))?;
    conn.execute_raw(&format!(
        "UPDATE memories SET created_at = '{created_at}', updated_at = '{created_at}' WHERE id = '{id}'"
    ))
    .map_err(|error| format!("stamp memory timestamp: {error}"))?;
    conn.close().map_err(|error| format!("close db: {error}"))?;
    Ok(id)
}

#[expect(clippy::too_many_arguments)]
fn seed_transcript(
    db_path: &Path,
    workspace_id: &str,
    session_seed: u128,
    span_seed: u128,
    cass_session_id: &str,
    source_path: &str,
    principal: &str,
    branch: Option<&str>,
    when: &str,
    excerpt: &str,
) -> Result<(String, String), String> {
    let conn = DbConnection::open_file(db_path).map_err(|error| format!("open db: {error}"))?;
    let session_id = SessionId::from_uuid(uuid::Uuid::from_u128(session_seed)).to_string();
    let evidence_id = EvidenceId::from_uuid(uuid::Uuid::from_u128(span_seed)).to_string();
    let metadata = serde_json::json!({
        "principal": principal,
        "branch": branch,
    })
    .to_string();
    conn.insert_session(
        &session_id,
        &CreateSessionInput {
            workspace_id: workspace_id.to_owned(),
            cass_session_id: cass_session_id.to_owned(),
            source_path: Some(source_path.to_owned()),
            agent_name: Some(principal.to_owned()),
            model: None,
            started_at: Some(when.to_owned()),
            ended_at: Some(when.to_owned()),
            message_count: 1,
            token_count: None,
            content_hash: format!("blake3:{}", blake3::hash(excerpt.as_bytes()).to_hex()),
            metadata_json: Some(metadata),
        },
    )
    .map_err(|error| format!("insert session: {error}"))?;
    conn.insert_evidence_span(
        &evidence_id,
        &CreateEvidenceSpanInput {
            workspace_id: workspace_id.to_owned(),
            session_id: session_id.clone(),
            memory_id: None,
            producer_kind: EvidenceProducerKind::CassImport,
            cass_span_id: format!("span-{span_seed:x}"),
            span_kind: "message".to_owned(),
            start_line: 1,
            end_line: 3,
            start_byte: None,
            end_byte: None,
            role: Some("assistant".to_owned()),
            excerpt: excerpt.to_owned(),
            content_hash: format!("blake3:{}", blake3::hash(excerpt.as_bytes()).to_hex()),
            metadata_json: None,
            inherited_redaction_classes: Vec::new(),
        },
    )
    .map_err(|error| format!("insert evidence span: {error}"))?;
    conn.execute_raw(&format!(
        "UPDATE evidence_spans SET created_at = '{when}', updated_at = '{when}' WHERE id = '{evidence_id}'"
    ))
    .map_err(|error| format!("stamp evidence timestamp: {error}"))?;
    conn.close().map_err(|error| format!("close db: {error}"))?;
    Ok((session_id, evidence_id))
}

fn load_resume_schema() -> Result<Value, String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/schemas/ee.resume.v1.json");
    let raw = fs::read_to_string(&path).map_err(|error| format!("read schema: {error}"))?;
    serde_json::from_str(&raw).map_err(|error| format!("parse schema: {error}"))
}

fn embedded_scope(
    workspace: &Path,
    db_path: &Path,
    branch: Option<&str>,
    generation: Option<u64>,
    principal: &str,
    sources: AuthorizedSources,
    as_of: &str,
) -> EvidenceScope {
    let canonical = ee::config::workspace::canonical_workspace_root_or_lexical(workspace);
    let workspace_id = stable_workspace_id(&canonical);
    let fingerprint = ee::config::workspace_fingerprint(&canonical);
    EvidenceScope::strict_embedded(
        workspace_id,
        branch.map(str::to_owned),
        generation,
        sources.with_store_paths([db_path]),
        principal,
        EvidenceTimeCut::at(ts(as_of)),
    )
    .with_workspace_fingerprint(fingerprint)
}

#[test]
fn criterion_1_interleaved_neighboring_workspaces_no_adjacent_store_opened_and_no_leak()
-> TestResult {
    let temp = canonical_tempdir("ee-102-neighbors-")?;
    let parent = temp.path();

    // Populate ancestor store (`parent/.ee/ee.db`), sibling (`ws_beta`),
    // and child (`ws_alpha/child_ws`).
    let (parent_db, parent_ws_id) = init_workspace_db(parent, "parent-ancestor")?;
    let parent_mem_id = seed_memory(
        &parent_db,
        &parent_ws_id,
        0xA100_0001,
        "episodic",
        "note",
        "ANCESTOR_UNAUTHORIZED_CANARY_9911",
        MATCHING_SESSION_TIME,
        Some("agent-alpha"),
        &["session-shared-window"],
    )?;

    let ws_alpha = parent.join("ws_alpha");
    let ws_beta = parent.join("ws_beta");
    let child_ws = ws_alpha.join("child_ws");
    fs::create_dir_all(&ws_alpha).map_err(|e| e.to_string())?;
    fs::create_dir_all(&ws_beta).map_err(|e| e.to_string())?;
    fs::create_dir_all(&child_ws).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws_alpha, "main")?;
    write_local_git_branch(&ws_beta, "main")?;

    let (child_db, child_ws_id) = init_workspace_db(&child_ws, "child-neighbor")?;
    let child_mem_id = seed_memory(
        &child_db,
        &child_ws_id,
        0xA100_0002,
        "episodic",
        "note",
        "CHILD_UNAUTHORIZED_CANARY_7722",
        MATCHING_SESSION_TIME,
        Some("agent-alpha"),
        &["session-shared-window"],
    )?;

    let (beta_db, beta_ws_id) = init_workspace_db(&ws_beta, "beta-neighbor")?;
    let beta_mem_id = seed_memory(
        &beta_db,
        &beta_ws_id,
        0xA100_0003,
        "episodic",
        "note",
        "BETA_NEIGHBOR_CANARY_4433",
        MATCHING_SESSION_TIME,
        Some("agent-alpha"),
        &["session-shared-window", "next", "shared-topic"],
    )?;
    let (beta_sess_id, beta_ev_id) = seed_transcript(
        &beta_db,
        &beta_ws_id,
        0xB100_0001,
        0xB200_0001,
        "shared-session-file",
        &ws_beta.join(MATCHING_FILENAME).display().to_string(),
        "agent-alpha",
        Some("main"),
        MATCHING_SESSION_TIME,
        "BETA_TRANSCRIPT_CANARY_5544 matching filename",
    )?;
    let beta_scope = embedded_scope(
        &ws_beta,
        &beta_db,
        Some("main"),
        None,
        "agent-alpha",
        AuthorizedSources::local_resume(),
        FROZEN_TIME,
    );
    let beta_frame = create_scoped_task_frame(
        &TaskFrameCreateOptions {
            workspace_path: ws_beta.clone(),
            goal: "BETA_TASK_FRAME_CANARY_6655".to_owned(),
            actor: "agent-alpha".to_owned(),
            status: TaskFrameStatus::Active,
            current_focus: Some("BETA_FOCUS_CANARY".to_owned()),
            blockers: vec!["BETA_BLOCKER_CANARY".to_owned()],
            evidence_links: Vec::new(),
            created_at: Some(MATCHING_SESSION_TIME.to_owned()),
            dry_run: false,
        },
        &beta_scope,
    )
    .map_err(|e| format!("create beta frame: {e}"))?
    .frame
    .unwrap();

    // Positive control: unscoped resume on uninitialized `ws_alpha` DOES run
    // adjacent-store discovery and finds `child_ws`.
    let alpha_db = ws_alpha.join(".ee").join("ee.db");
    let unscoped_cold = build_resume_report(&ResumeOptions {
        workspace_path: &ws_alpha,
        database_path: &alpha_db,
        sessions: 3,
    })
    .map_err(|e| format!("unscoped cold resume: {e}"))?;
    assert!(
        unscoped_cold.nearby_stores.is_some(),
        "positive control: unscoped cold resume must run nearby-store discovery"
    );
    assert!(
        unscoped_cold.scope_enforcement.ambient_discovery_performed,
        "positive control must record ambient discovery"
    );

    // Strict embedded scope on uninitialized `ws_alpha` MUST NOT open any
    // adjacent store (parent, sibling, or child) and must return `Missing`.
    let alpha_cold_scope = embedded_scope(
        &ws_alpha,
        &alpha_db,
        Some("main"),
        None,
        "agent-alpha",
        AuthorizedSources::local_resume(),
        FROZEN_TIME,
    );
    let scoped_cold = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws_alpha,
        database_path: &alpha_db,
        sessions: 3,
        evidence_scope: alpha_cold_scope.clone(),
        observed_branch: None,
        observed_generation: None,
    })
    .map_err(|e| format!("scoped cold resume: {e}"))?;
    assert_eq!(scoped_cold.continuity_state, ContinuityState::Missing);
    assert!(!scoped_cold.evidence_ledger.continuity_established);
    assert!(scoped_cold.nearby_stores.is_none());
    assert!(scoped_cold.scope_enforcement.implicit_expansion_disabled);
    assert!(!scoped_cold.scope_enforcement.ambient_discovery_performed);
    assert_eq!(scoped_cold.scope_enforcement.adjacent_stores_opened, 0);
    assert!(!ws_alpha.join(".ee").exists());

    // Refuse opening `ws_beta`'s database under `ws_alpha`'s scope BEFORE opening it.
    let unauthorized_open = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws_alpha,
        database_path: &beta_db,
        sessions: 3,
        evidence_scope: alpha_cold_scope,
        observed_branch: None,
        observed_generation: None,
    });
    assert!(
        matches!(unauthorized_open, Err(DomainError::PolicyDenied { .. })),
        "opening a neighboring workspace's store path must fail closed with PolicyDenied"
    );

    // Now initialize `ws_alpha` and interleave matching timestamps, filenames,
    // session tags, transcripts, and task frames in `ws_alpha`.
    let (alpha_db, alpha_ws_id) = init_workspace_db(&ws_alpha, "alpha-target")?;
    let alpha_mem_id = seed_memory(
        &alpha_db,
        &alpha_ws_id,
        0xA100_0004,
        "episodic",
        "note",
        "ALPHA_AUTHORIZED_CONTINUITY_1100",
        MATCHING_SESSION_TIME,
        Some("agent-alpha"),
        &["session-shared-window", "next", "shared-topic"],
    )?;
    let (alpha_sess_id, alpha_ev_id) = seed_transcript(
        &alpha_db,
        &alpha_ws_id,
        0xC100_0001,
        0xC200_0001,
        "shared-session-file",
        &ws_alpha.join(MATCHING_FILENAME).display().to_string(),
        "agent-alpha",
        Some("main"),
        MATCHING_SESSION_TIME,
        "ALPHA_TRANSCRIPT_AUTHORIZED_2200 matching filename",
    )?;
    let alpha_scope = embedded_scope(
        &ws_alpha,
        &alpha_db,
        Some("main"),
        None,
        "agent-alpha",
        AuthorizedSources::local_handoff(),
        FROZEN_TIME,
    );
    let alpha_frame = create_scoped_task_frame(
        &TaskFrameCreateOptions {
            workspace_path: ws_alpha.clone(),
            goal: "ALPHA_TASK_FRAME_AUTHORIZED_3300".to_owned(),
            actor: "agent-alpha".to_owned(),
            status: TaskFrameStatus::Active,
            current_focus: Some("ALPHA_FOCUS_AUTHORIZED".to_owned()),
            blockers: Vec::new(),
            evidence_links: Vec::new(),
            created_at: Some(MATCHING_SESSION_TIME.to_owned()),
            dry_run: false,
        },
        &alpha_scope,
    )
    .map_err(|e| format!("create alpha frame: {e}"))?
    .frame
    .unwrap();

    let alpha_resume = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws_alpha,
        database_path: &alpha_db,
        sessions: 5,
        evidence_scope: alpha_scope.clone(),
        observed_branch: None,
        observed_generation: None,
    })
    .map_err(|e| format!("scoped alpha resume: {e}"))?;
    assert_eq!(alpha_resume.continuity_state, ContinuityState::Observed);
    assert!(alpha_resume.evidence_ledger.continuity_established);
    assert_eq!(alpha_resume.episodic_total, 1);
    assert_eq!(alpha_resume.sessions.len(), 1);
    assert_eq!(alpha_resume.transcript_history.session_total, 1);
    assert_eq!(alpha_resume.transcript_history.evidence_total, 1);
    assert_eq!(alpha_resume.task_frames.active_total, Some(1));
    assert!(alpha_resume.nearby_stores.is_none());
    assert!(!alpha_resume.scope_enforcement.ambient_discovery_performed);
    assert_eq!(alpha_resume.scope_enforcement.adjacent_stores_opened, 0);

    // Validate against public ee.resume.v1 JSON schema.
    let resume_value = serde_json::to_value(&alpha_resume).map_err(|e| e.to_string())?;
    validate_json_schema_instance(&resume_value, &load_resume_schema()?)
        .map_err(|e| format!("ee.resume.v1 schema validation failed: {e}"))?;

    // Bind handoff create + resume to the exact same EvidenceScope.
    let capsule_path = ws_alpha.join("out").join("alpha.handoff.json");
    fs::create_dir_all(capsule_path.parent().unwrap()).map_err(|e| e.to_string())?;
    let binding =
        HandoffScopeBinding::new(alpha_scope.clone()).with_database_path(alpha_db.clone());
    let created = create_handoff_scoped(
        &HandoffCreateOptions {
            workspace: ws_alpha.clone(),
            output: capsule_path.clone(),
            profile: CapsuleProfile::Resume,
            since: None,
            dry_run: false,
            task_frame_id: None,
            bind_to_machine: false,
            machine_salt_path: None,
            redaction_level: RedactionLevel::Standard,
            command_timeout_ms: 5000,
            agent_mail: Default::default(),
        },
        &binding,
    )
    .map_err(|e| format!("create_handoff_scoped: {e}"))?;
    assert_eq!(created.continuity_state, Some(ContinuityState::Observed));
    assert_eq!(
        created
            .scope_enforcement
            .as_ref()
            .and_then(|s| s.scope_hash.as_deref()),
        alpha_resume.scope_enforcement.scope_hash.as_deref()
    );

    let resumed = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: capsule_path.clone(),
            use_latest: false,
            workspace: ws_alpha.clone(),
            max_sections: None,
            task_frame_id: None,
            bound_workspace_id: None,
            bound_workspace_identity: None,
            include_prompt_fragment: true,
            require_fresh: true,
            insecure_skip_hmac: false,
            machine_salt_path: None,
            agent_mail: Default::default(),
        },
        &binding,
    )
    .map_err(|e| format!("resume_handoff_scoped: {e}"))?;
    assert_eq!(resumed.continuity_state, Some(ContinuityState::Observed));
    assert!(
        resumed
            .evidence_ledger
            .as_ref()
            .is_some_and(|l| l.continuity_established)
    );

    let resume_wire = serde_json::to_string(&alpha_resume).map_err(|e| e.to_string())?;
    let capsule_wire = fs::read_to_string(&capsule_path).map_err(|e| e.to_string())?;
    let handoff_resume_wire = serde_json::to_string(&resumed).map_err(|e| e.to_string())?;

    // Authorized Alpha items must be present; ZERO unauthorized neighboring
    // text, counts, or source IDs may appear anywhere.
    assert!(resume_wire.contains(&alpha_mem_id));
    assert!(resume_wire.contains(&alpha_sess_id));
    assert!(resume_wire.contains(&alpha_ev_id));
    assert!(resume_wire.contains(&alpha_frame.id));
    assert!(handoff_resume_wire.contains(&alpha_mem_id));
    assert!(handoff_resume_wire.contains(&alpha_frame.id));

    for forbidden in [
        parent_mem_id.as_str(),
        child_mem_id.as_str(),
        beta_mem_id.as_str(),
        beta_sess_id.as_str(),
        beta_ev_id.as_str(),
        beta_frame.id.as_str(),
        "ANCESTOR_UNAUTHORIZED_CANARY_9911",
        "CHILD_UNAUTHORIZED_CANARY_7722",
        "BETA_NEIGHBOR_CANARY_4433",
        "BETA_TRANSCRIPT_CANARY_5544",
        "BETA_TASK_FRAME_CANARY_6655",
        "BETA_FOCUS_CANARY",
        "BETA_BLOCKER_CANARY",
        "ws_beta",
        "child_ws",
    ] {
        assert!(
            !resume_wire.contains(forbidden),
            "scoped resume leaked unauthorized neighbor token `{forbidden}`"
        );
        assert!(
            !capsule_wire.contains(forbidden),
            "scoped handoff capsule leaked unauthorized neighbor token `{forbidden}`"
        );
        assert!(
            !handoff_resume_wire.contains(forbidden),
            "scoped handoff resume leaked unauthorized neighbor token `{forbidden}`"
        );
    }
    Ok(())
}

#[test]
fn criterion_1_same_store_interleaved_sessions_and_principals_strictly_isolated() -> TestResult {
    let temp = canonical_tempdir("ee-102-same-store-")?;
    let ws = temp.path().join("shared_ws");
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws, "main")?;
    let (db_path, ws_id) = init_workspace_db(&ws, "shared-ws")?;

    // Interleave Session A (principal alpha) and Session B (principal beta) at
    // identical timestamps and matching filenames inside the SAME database.
    let mem_a = seed_memory(
        &db_path,
        &ws_id,
        0xD100_0001,
        "episodic",
        "note",
        "ALPHA_SAME_STORE_CONTENT",
        MATCHING_SESSION_TIME,
        Some("agent-alpha"),
        &["session-alpha", "next", "auth"],
    )?;
    let mem_b = seed_memory(
        &db_path,
        &ws_id,
        0xD100_0002,
        "episodic",
        "note",
        "BETA_SAME_STORE_FORBIDDEN",
        MATCHING_SESSION_TIME,
        Some("agent-beta"),
        &["session-beta", "next", "auth"],
    )?;
    let mem_unattributed = seed_memory(
        &db_path,
        &ws_id,
        0xD100_0003,
        "episodic",
        "note",
        "UNATTRIBUTED_WORKSPACE_NOTE",
        MATCHING_SESSION_TIME,
        None,
        &["session-alpha"],
    )?;
    let (sess_a, ev_a) = seed_transcript(
        &db_path,
        &ws_id,
        0xD200_0001,
        0xD300_0001,
        "same-filename-a",
        &ws.join(MATCHING_FILENAME).display().to_string(),
        "agent-alpha",
        Some("main"),
        MATCHING_SESSION_TIME,
        "ALPHA_SAME_STORE_TRANSCRIPT",
    )?;
    let (sess_b, ev_b) = seed_transcript(
        &db_path,
        &ws_id,
        0xD200_0002,
        0xD300_0002,
        "same-filename-b",
        &ws.join(MATCHING_FILENAME).display().to_string(),
        "agent-beta",
        Some("main"),
        MATCHING_SESSION_TIME,
        "BETA_SAME_STORE_TRANSCRIPT_FORBIDDEN",
    )?;

    let scope_alpha = embedded_scope(
        &ws,
        &db_path,
        Some("main"),
        None,
        "agent-alpha",
        AuthorizedSources::local_handoff().with_session_ids(["session-alpha", sess_a.as_str()]),
        FROZEN_TIME,
    )
    .with_principal_policy(PrincipalMatchPolicy::RequireAttributed);

    let scope_beta = embedded_scope(
        &ws,
        &db_path,
        Some("main"),
        None,
        "agent-beta",
        AuthorizedSources::local_resume(),
        FROZEN_TIME,
    );

    let frame_a = create_scoped_task_frame(
        &TaskFrameCreateOptions {
            workspace_path: ws.clone(),
            goal: "ALPHA_FRAME_GOAL".to_owned(),
            actor: "agent-alpha".to_owned(),
            status: TaskFrameStatus::Active,
            current_focus: None,
            blockers: Vec::new(),
            evidence_links: Vec::new(),
            created_at: Some(MATCHING_SESSION_TIME.to_owned()),
            dry_run: false,
        },
        &scope_alpha,
    )
    .map_err(|e| format!("frame a: {e}"))?
    .frame
    .unwrap();
    let frame_b = create_scoped_task_frame(
        &TaskFrameCreateOptions {
            workspace_path: ws.clone(),
            goal: "BETA_FRAME_FORBIDDEN".to_owned(),
            actor: "agent-beta".to_owned(),
            status: TaskFrameStatus::Active,
            current_focus: None,
            blockers: Vec::new(),
            evidence_links: Vec::new(),
            created_at: Some(MATCHING_SESSION_TIME.to_owned()),
            dry_run: false,
        },
        &scope_beta,
    )
    .map_err(|e| format!("frame b: {e}"))?
    .frame
    .unwrap();

    let report = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws,
        database_path: &db_path,
        sessions: 5,
        evidence_scope: scope_alpha.clone(),
        observed_branch: None,
        observed_generation: None,
    })
    .map_err(|e| format!("scoped resume alpha: {e}"))?;

    assert_eq!(report.continuity_state, ContinuityState::Observed);
    assert_eq!(report.episodic_total, 1, "only alpha's attributed memory");
    assert_eq!(report.sessions.len(), 1);
    assert_eq!(report.open_loops.tagged_items_total, 1);
    assert_eq!(report.transcript_history.session_total, 1);
    assert_eq!(report.transcript_history.evidence_total, 1);
    assert_eq!(report.task_frames.active_total, Some(1));
    assert_eq!(report.task_frames.excluded_total, Some(0));

    let wire = serde_json::to_string(&report).map_err(|e| e.to_string())?;
    assert!(wire.contains(&mem_a));
    assert!(wire.contains(&ev_a));
    assert!(wire.contains(&frame_a.id));
    for forbidden in [
        mem_b.as_str(),
        mem_unattributed.as_str(),
        sess_b.as_str(),
        ev_b.as_str(),
        frame_b.id.as_str(),
        "BETA_SAME_STORE_FORBIDDEN",
        "UNATTRIBUTED_WORKSPACE_NOTE",
        "BETA_SAME_STORE_TRANSCRIPT_FORBIDDEN",
        "BETA_FRAME_FORBIDDEN",
    ] {
        assert!(
            !wire.contains(forbidden),
            "unauthorized same-store token `{forbidden}` leaked into alpha resume"
        );
    }

    // Scoped task-frame show must also see only alpha's frame.
    let shown = show_scoped_task_frame(
        &TaskFrameShowOptions {
            workspace_path: ws.clone(),
            frame_id: None,
            active: true,
        },
        &scope_alpha,
    )
    .map_err(|e| format!("show scoped frame: {e}"))?;
    assert_eq!(shown.frame.unwrap().id, frame_a.id);

    // Embedded mode MUST reject allow_implicit_expansion = true.
    let illegal_embedded = scope_alpha.with_allow_implicit_expansion(true);
    assert!(matches!(
        illegal_embedded.validate_strict(),
        Err(DomainError::PolicyDenied { .. })
    ));
    Ok(())
}

#[test]
fn criterion_2_distinct_missing_empty_stale_and_unknown_states_without_fabricating_continuity()
-> TestResult {
    // 1. BEFORE INITIALIZATION -> Missing
    let temp_missing = canonical_tempdir("ee-102-missing-")?;
    let ws_missing = temp_missing.path().join("uninitialized");
    fs::create_dir_all(&ws_missing).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws_missing, "main")?;
    let db_missing = ws_missing.join(".ee").join("ee.db");
    let scope_missing = embedded_scope(
        &ws_missing,
        &db_missing,
        Some("main"),
        None,
        "agent-alpha",
        AuthorizedSources::local_handoff(),
        FROZEN_TIME,
    );
    let report_missing = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws_missing,
        database_path: &db_missing,
        sessions: 3,
        evidence_scope: scope_missing.clone(),
        observed_branch: None,
        observed_generation: None,
    })
    .map_err(|e| format!("missing resume: {e}"))?;
    assert_eq!(report_missing.continuity_state, ContinuityState::Missing);
    assert!(!report_missing.evidence_ledger.continuity_established);
    assert!(report_missing.evidence_ledger.observed.is_empty());
    assert!(report_missing.evidence_ledger.inferred.is_empty());
    assert!(
        report_missing
            .evidence_ledger
            .missing
            .iter()
            .any(|entry| entry.code == "store_uninitialized")
    );
    assert!(!ws_missing.join(".ee").exists());

    // Preview handoff on uninitialized store also returns Missing with no fabricated objective.
    let preview_missing = preview_handoff_scoped(
        &HandoffPreviewOptions {
            workspace: ws_missing.clone(),
            ..Default::default()
        },
        &HandoffScopeBinding::new(scope_missing).with_database_path(db_missing),
    )
    .map_err(|e| format!("preview missing: {e}"))?;
    assert_eq!(
        preview_missing.continuity_state,
        Some(ContinuityState::Missing)
    );
    assert!(!preview_missing.sufficient_for_resume);
    assert!(
        preview_missing
            .planned_sections
            .iter()
            .all(|s| s.id != "objective" && s.id != "next_actions"),
        "scoped preview must never fabricate placeholder objective/next_actions"
    );

    // 2. AFTER AN EMPTY SEARCH -> Empty (distinct from Missing, Stale, Unknown)
    let temp_empty = canonical_tempdir("ee-102-empty-")?;
    let ws_empty = temp_empty.path().join("initialized_empty");
    fs::create_dir_all(&ws_empty).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws_empty, "main")?;
    let (db_empty, _) = init_workspace_db(&ws_empty, "empty-ws")?;
    let scope_empty = embedded_scope(
        &ws_empty,
        &db_empty,
        Some("main"),
        None,
        "agent-alpha",
        AuthorizedSources::local_handoff().with_session_ids(["session-no-match"]),
        FROZEN_TIME,
    );
    let report_empty = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws_empty,
        database_path: &db_empty,
        sessions: 3,
        evidence_scope: scope_empty.clone(),
        observed_branch: None,
        observed_generation: None,
    })
    .map_err(|e| format!("empty resume: {e}"))?;
    assert_eq!(report_empty.continuity_state, ContinuityState::Empty);
    assert!(!report_empty.evidence_ledger.continuity_established);
    assert!(report_empty.evidence_ledger.observed.is_empty());
    assert!(report_empty.evidence_ledger.inferred.is_empty());
    assert!(
        report_empty
            .evidence_ledger
            .missing
            .iter()
            .any(|entry| entry.code == "scope_empty")
    );

    // Handoff create + resume on initialized empty scope stays Empty with no fabricated objective.
    let empty_capsule = ws_empty.join("out").join("empty.handoff.json");
    fs::create_dir_all(empty_capsule.parent().unwrap()).map_err(|e| e.to_string())?;
    let empty_binding = HandoffScopeBinding::new(scope_empty).with_database_path(db_empty.clone());
    let empty_created = create_handoff_scoped(
        &HandoffCreateOptions {
            workspace: ws_empty.clone(),
            output: empty_capsule.clone(),
            ..Default::default()
        },
        &empty_binding,
    )
    .map_err(|e| format!("empty handoff create: {e}"))?;
    assert_eq!(empty_created.continuity_state, Some(ContinuityState::Empty));
    let empty_resumed = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: empty_capsule,
            workspace: ws_empty.clone(),
            ..Default::default()
        },
        &empty_binding,
    )
    .map_err(|e| format!("empty handoff resume: {e}"))?;
    assert_eq!(empty_resumed.continuity_state, Some(ContinuityState::Empty));
    assert!(
        empty_resumed.current_objective.is_none(),
        "empty handoff resume must never fabricate an objective"
    );
    assert!(empty_resumed.next_actions.is_empty());

    // 3. AFTER A BRANCH CHANGE -> Stale (distinct from Missing, Empty, Unknown)
    let temp_branch = canonical_tempdir("ee-102-branch-")?;
    let ws_branch = temp_branch.path().join("branch_ws");
    fs::create_dir_all(&ws_branch).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws_branch, "main")?;
    let (db_branch, ws_branch_id) = init_workspace_db(&ws_branch, "branch-ws")?;
    seed_memory(
        &db_branch,
        &ws_branch_id,
        0xE100_0001,
        "episodic",
        "note",
        "Main branch release note.",
        MATCHING_SESSION_TIME,
        Some("agent-alpha"),
        &["session-main", "branch:main"],
    )?;
    let scope_main = embedded_scope(
        &ws_branch,
        &db_branch,
        Some("main"),
        None,
        "agent-alpha",
        AuthorizedSources::local_handoff(),
        FROZEN_TIME,
    );
    let branch_capsule = ws_branch.join("out").join("main.handoff.json");
    fs::create_dir_all(branch_capsule.parent().unwrap()).map_err(|e| e.to_string())?;
    create_handoff_scoped(
        &HandoffCreateOptions {
            workspace: ws_branch.clone(),
            output: branch_capsule.clone(),
            ..Default::default()
        },
        &HandoffScopeBinding::new(scope_main.clone()).with_database_path(db_branch.clone()),
    )
    .map_err(|e| format!("create main capsule: {e}"))?;

    // Switch local git branch from `main` to `feature/diverged`.
    write_local_git_branch(&ws_branch, "feature/diverged")?;

    let report_stale = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws_branch,
        database_path: &db_branch,
        sessions: 3,
        evidence_scope: scope_main.clone(),
        observed_branch: None,
        observed_generation: None,
    })
    .map_err(|e| format!("stale resume: {e}"))?;
    assert_eq!(report_stale.continuity_state, ContinuityState::Stale);
    assert!(!report_stale.evidence_ledger.continuity_established);
    assert!(report_stale.scope_enforcement.branch_changed);
    assert_eq!(
        report_stale.scope_enforcement.expected_branch.as_deref(),
        Some("main")
    );
    assert_eq!(
        report_stale.scope_enforcement.observed_branch.as_deref(),
        Some("feature/diverged")
    );
    assert!(
        report_stale
            .evidence_ledger
            .missing
            .iter()
            .any(|entry| entry.code == "scope_branch_changed")
    );

    // Resuming on the new branch `feature/diverged` when only `branch:main` records exist is ALSO Stale.
    let scope_new_branch = embedded_scope(
        &ws_branch,
        &db_branch,
        Some("feature/diverged"),
        None,
        "agent-alpha",
        AuthorizedSources::local_handoff(),
        FROZEN_TIME,
    );
    let report_prior_branch = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws_branch,
        database_path: &db_branch,
        sessions: 3,
        evidence_scope: scope_new_branch.clone(),
        observed_branch: None,
        observed_generation: None,
    })
    .map_err(|e| format!("prior-branch resume: {e}"))?;
    assert_eq!(report_prior_branch.continuity_state, ContinuityState::Stale);
    assert!(!report_prior_branch.evidence_ledger.continuity_established);
    assert_eq!(report_prior_branch.episodic_total, 0);

    // Resuming the `main`-bound handoff capsule after branch change returns Stale,
    // and fails closed with require_fresh = true.
    let handoff_stale = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: branch_capsule.clone(),
            workspace: ws_branch.clone(),
            require_fresh: false,
            ..Default::default()
        },
        &HandoffScopeBinding::new(scope_new_branch.clone()).with_database_path(db_branch.clone()),
    )
    .map_err(|e| format!("handoff stale resume: {e}"))?;
    assert_eq!(handoff_stale.continuity_state, Some(ContinuityState::Stale));
    assert!(
        handoff_stale
            .evidence_ledger
            .as_ref()
            .is_some_and(|l| !l.continuity_established)
    );
    let handoff_fresh_refused = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: branch_capsule,
            workspace: ws_branch.clone(),
            require_fresh: true,
            ..Default::default()
        },
        &HandoffScopeBinding::new(scope_new_branch).with_database_path(db_branch),
    );
    assert!(matches!(
        handoff_fresh_refused,
        Err(DomainError::UnsatisfiedDegradedMode { .. })
    ));

    // 4. AFTER WITHDRAWAL -> Unknown (distinct from Missing, Empty, Stale)
    let temp_withdraw = canonical_tempdir("ee-102-withdraw-")?;
    let ws_withdraw = temp_withdraw.path().join("withdraw_ws");
    fs::create_dir_all(&ws_withdraw).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws_withdraw, "main")?;
    let (db_withdraw, ws_withdraw_id) = init_workspace_db(&ws_withdraw, "withdraw-ws")?;
    let (withdrawn_sess_id, withdrawn_ev_id) = seed_transcript(
        &db_withdraw,
        &ws_withdraw_id,
        0xF100_0001,
        0xF200_0001,
        "withdrawn-cass-session",
        &ws_withdraw.join(MATCHING_FILENAME).display().to_string(),
        "agent-alpha",
        Some("main"),
        MATCHING_SESSION_TIME,
        "WITHDRAWN_PRIVATE_TRANSCRIPT_CANARY_8899",
    )?;
    let scope_withdraw = embedded_scope(
        &ws_withdraw,
        &db_withdraw,
        Some("main"),
        None,
        "agent-alpha",
        AuthorizedSources::local_handoff(),
        FROZEN_TIME,
    );
    let pre_withdraw_capsule = ws_withdraw.join("out").join("pre-withdraw.handoff.json");
    fs::create_dir_all(pre_withdraw_capsule.parent().unwrap()).map_err(|e| e.to_string())?;
    create_handoff_scoped(
        &HandoffCreateOptions {
            workspace: ws_withdraw.clone(),
            output: pre_withdraw_capsule.clone(),
            ..Default::default()
        },
        &HandoffScopeBinding::new(scope_withdraw.clone()).with_database_path(db_withdraw.clone()),
    )
    .map_err(|e| format!("create pre-withdraw capsule: {e}"))?;

    // Durably exclude / withdraw the session.
    exclude_cass_session_durably(&EvidenceSessionExcludeOptions {
        workspace_path: &ws_withdraw,
        database_path: Some(&db_withdraw),
        target: EvidenceSessionTarget::SessionId(withdrawn_sess_id.as_str()),
        reason: "operator withdrawal for acceptance test",
        actor: Some("operator-audit"),
        dry_run: false,
    })
    .map_err(|e| format!("exclude session: {e}"))?;

    let report_unknown = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &ws_withdraw,
        database_path: &db_withdraw,
        sessions: 3,
        evidence_scope: scope_withdraw.clone(),
        observed_branch: None,
        observed_generation: None,
    })
    .map_err(|e| format!("unknown resume after withdrawal: {e}"))?;
    assert_eq!(report_unknown.continuity_state, ContinuityState::Unknown);
    assert!(!report_unknown.evidence_ledger.continuity_established);
    assert!(report_unknown.evidence_ledger.observed.is_empty());
    assert!(report_unknown.evidence_ledger.inferred.is_empty());
    assert!(
        report_unknown
            .evidence_ledger
            .missing
            .iter()
            .any(|entry| entry.code == "evidence_withdrawn")
    );
    let unknown_wire = serde_json::to_string(&report_unknown).map_err(|e| e.to_string())?;
    for hidden in [
        withdrawn_sess_id.as_str(),
        withdrawn_ev_id.as_str(),
        "WITHDRAWN_PRIVATE_TRANSCRIPT_CANARY_8899",
    ] {
        assert!(
            !unknown_wire.contains(hidden),
            "post-withdrawal resume leaked withdrawn token `{hidden}`"
        );
    }

    // Resuming the pre-withdrawal handoff capsule must also report Unknown and
    // must NOT resurrect withdrawn session/evidence IDs or text.
    let handoff_unknown = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: pre_withdraw_capsule,
            workspace: ws_withdraw.clone(),
            ..Default::default()
        },
        &HandoffScopeBinding::new(scope_withdraw).with_database_path(db_withdraw),
    )
    .map_err(|e| format!("handoff resume after withdrawal: {e}"))?;
    assert_eq!(
        handoff_unknown.continuity_state,
        Some(ContinuityState::Unknown)
    );
    let handoff_unknown_wire =
        serde_json::to_string(&handoff_unknown).map_err(|e| e.to_string())?;
    assert!(!handoff_unknown_wire.contains("WITHDRAWN_PRIVATE_TRANSCRIPT_CANARY_8899"));
    assert!(!handoff_unknown_wire.contains(&withdrawn_ev_id));

    // Confirm all four lifecycle states are pairwise distinct!
    let states = BTreeSet::from([
        report_missing.continuity_state,
        report_empty.continuity_state,
        report_stale.continuity_state,
        report_unknown.continuity_state,
    ]);
    assert_eq!(
        states.len(),
        4,
        "missing, empty, stale, and unknown must be four distinct states: {states:?}"
    );
    Ok(())
}

#[test]
fn criterion_3_frozen_clock_and_reordered_explicit_inputs_deterministic_zero_ambient_discovery()
-> TestResult {
    let fake_workspace_root = "/nonexistent/embedded-scope/workspace";
    let ws_id = stable_workspace_id(Path::new(fake_workspace_root));
    let scope = EvidenceScope::strict_embedded(
        ws_id.clone(),
        Some("main".to_owned()),
        Some(7),
        AuthorizedSources::local_resume(),
        "agent-alpha",
        EvidenceTimeCut::at(ts(FROZEN_TIME)),
    );

    let make_mem = |seed: u128, level: &str, kind: &str, content: &str, created_at: &str| {
        let id = MemoryId::from_uuid(uuid::Uuid::from_u128(seed)).to_string();
        StoredMemory {
            id: id.clone(),
            workspace_id: ws_id.clone(),
            level: level.to_owned(),
            kind: kind.to_owned(),
            content: content.to_owned(),
            workflow_id: None,
            confidence: 0.9,
            utility: 0.7,
            importance: 0.7,
            provenance_uri: Some(format!("ee-mem://{id}")),
            trust_class: "agent_assertion".to_owned(),
            trust_subclass: Some("agent:agent-alpha".to_owned()),
            provenance_chain_hash: None,
            provenance_chain_hash_version: "1".to_owned(),
            provenance_verification_status: "verified".to_owned(),
            provenance_verified_at: None,
            provenance_verification_note: None,
            created_at: created_at.to_owned(),
            updated_at: created_at.to_owned(),
            tombstoned_at: None,
            valid_from: Some(created_at.to_owned()),
            valid_to: None,
        }
    };

    // Observed tagged session items + superseded item + untagged inferred cluster +
    // conflicting decisions + future item (strictly after FROZEN_TIME -> excluded).
    let m_obs_old = make_mem(
        0x1001,
        "episodic",
        "note",
        "Initial parser design note.",
        "2026-10-15T09:00:00Z",
    );
    let m_obs_new = make_mem(
        0x1002,
        "episodic",
        "note",
        "Updated parser design note superseding initial note.",
        "2026-10-15T10:00:00Z",
    );
    let m_inferred_1 = make_mem(
        0x1003,
        "episodic",
        "note",
        "Untagged episodic scratch note one.",
        "2026-10-15T11:00:00Z",
    );
    let m_inferred_2 = make_mem(
        0x1004,
        "episodic",
        "note",
        "Untagged episodic scratch note two.",
        "2026-10-15T11:15:00Z",
    );
    let m_dec_a = make_mem(
        0x1005,
        "semantic",
        "decision",
        "Topic: Transport\nChosen: tcp\nRevisit by: 2026-10-15T11:00:00Z",
        "2026-10-15T10:30:00Z",
    );
    let m_dec_b = make_mem(
        0x1006,
        "semantic",
        "decision",
        "Topic: Transport\nChosen: quic\nRevisit by: 2026-10-16T00:00:00Z",
        "2026-10-15T10:45:00Z",
    );
    let m_future = make_mem(
        0x1007,
        "episodic",
        "note",
        "FUTURE_POST_CUT_FORBIDDEN",
        "2026-10-15T12:00:01Z",
    );

    let sess_id = SessionId::from_uuid(uuid::Uuid::from_u128(0x2001)).to_string();
    let ev_1_id = EvidenceId::from_uuid(uuid::Uuid::from_u128(0x2101)).to_string();
    let ev_2_id = EvidenceId::from_uuid(uuid::Uuid::from_u128(0x2102)).to_string();
    let make_span = |id: &str, line: u32, text: &str| StoredEvidenceSpan {
        id: id.to_owned(),
        workspace_id: ws_id.clone(),
        session_id: sess_id.clone(),
        memory_id: None,
        cass_span_id: format!("span-{line}"),
        span_kind: "message".to_owned(),
        start_line: line,
        end_line: line,
        start_byte: None,
        end_byte: None,
        role: Some("assistant".to_owned()),
        excerpt: text.to_owned(),
        content_hash: format!("blake3:{}", blake3::hash(text.as_bytes()).to_hex()),
        metadata_json: None,
        producer_kind: "cass_import".to_owned(),
        screening_version: 1,
        secret_redaction_status: "clean".to_owned(),
        redaction_classes_json: "[]".to_owned(),
        instruction_risk: "none".to_owned(),
        search_eligibility: "admitted".to_owned(),
        pack_eligibility: "admitted".to_owned(),
        canonical_provenance_revision: 1,
        canonical_excerpt_hash: None,
        security_policy_epoch: 1,
        upstream_ref_hash: None,
        created_at: "2026-10-15T11:20:00Z".to_owned(),
        updated_at: "2026-10-15T11:20:00Z".to_owned(),
        reader_projection: None,
    };

    let make_frame = |n: usize, goal: &str| TaskFrameRecord {
        schema: TASK_FRAME_SCHEMA_V1.to_owned(),
        id: format!("tf_{n:026x}"),
        workspace_root: fake_workspace_root.to_owned(),
        root_goal: goal.to_owned(),
        status: TaskFrameStatus::Active,
        actor: "agent-alpha".to_owned(),
        source: "ee task-frame create".to_owned(),
        current_focus: None,
        blockers: vec!["blocker-b".to_owned(), "blocker-a".to_owned()],
        subgoals: Vec::new(),
        evidence_links: Vec::new(),
        suggested_commands: Vec::new(),
        redaction_status: "none".to_owned(),
        non_executing_contract: "passive".to_owned(),
        created_at: "2026-10-15T10:00:00Z".to_owned(),
        updated_at: "2026-10-15T11:00:00Z".to_owned(),
        closed_at: None,
        close_reason: None,
        branch: Some("main".to_owned()),
        generation: Some(7),
        evidence_scope_hash: None,
    };

    let base_memories = vec![
        m_obs_old.clone(),
        m_obs_new.clone(),
        m_inferred_1.clone(),
        m_inferred_2.clone(),
        m_dec_a.clone(),
        m_dec_b.clone(),
        m_future,
    ];
    let mut base_tags = BTreeMap::new();
    base_tags.insert(
        m_obs_old.id.clone(),
        vec![
            "parser".to_owned(),
            "session-alpha".to_owned(),
            "next".to_owned(),
        ],
    );
    base_tags.insert(
        m_obs_new.id.clone(),
        vec!["session-alpha".to_owned(), "parser".to_owned()],
    );
    let base_sessions = vec![ExplicitTranscriptSession {
        id: sess_id.clone(),
        workspace_id: ws_id.clone(),
        started_at: Some("2026-10-15T11:00:00Z".to_owned()),
        ended_at: Some("2026-10-15T11:20:00Z".to_owned()),
        principal: Some("agent-alpha".to_owned()),
        branch: Some("main".to_owned()),
    }];
    let base_spans = vec![
        make_span(&ev_1_id, 1, "Transcript step one verified."),
        make_span(&ev_2_id, 2, "Transcript step two verified."),
    ];
    let base_frames = vec![
        make_frame(1, "Primary task frame"),
        make_frame(2, "Competing task frame"),
    ];
    let base_edges = vec![ExplicitConflictEdge {
        memory_a: m_obs_old.id.clone(),
        memory_b: m_obs_new.id.clone(),
        reason: "explicit_contradicts_link".to_owned(),
    }];

    let baseline = build_resume_report_from_records(
        &scope,
        5,
        &ExplicitResumeInputs {
            store_initialized: true,
            workspace_initialized: true,
            observed_branch: Some("main".to_owned()),
            observed_generation: Some(7),
            evidence_withdrawn: false,
            memories: base_memories.clone(),
            tags: base_tags.clone(),
            typed_decision_fields: BTreeMap::new(),
            transcript_sessions: base_sessions.clone(),
            evidence_spans: base_spans.clone(),
            task_frames: base_frames.clone(),
            conflict_edges: base_edges.clone(),
            workspace_roots: vec![fake_workspace_root.to_owned()],
        },
    )
    .map_err(|e| format!("baseline explicit resume: {e}"))?;

    // Verify observed, inferred, and conflicting are all distinctly preserved!
    assert_eq!(baseline.continuity_state, ContinuityState::Conflicting);
    assert!(!baseline.evidence_ledger.observed.is_empty());
    assert!(
        baseline
            .evidence_ledger
            .inferred
            .iter()
            .any(|e| e.code == "inferred_time_clustered_session" && !e.continuity_established)
    );
    assert!(
        baseline
            .evidence_ledger
            .inferred
            .iter()
            .any(|e| e.code == "inferred_subject_staleness" && !e.continuity_established)
    );
    assert!(
        baseline
            .evidence_ledger
            .conflicting
            .iter()
            .any(|e| e.code == "memory_contradiction")
    );
    assert!(
        baseline
            .evidence_ledger
            .conflicting
            .iter()
            .any(|e| e.code == "conflicting_decisions")
    );
    assert!(
        baseline
            .evidence_ledger
            .conflicting
            .iter()
            .any(|e| e.code == "competing_task_frames")
    );
    assert!(baseline.nearby_stores.is_none());
    assert!(!baseline.scope_enforcement.ambient_discovery_performed);
    assert_eq!(baseline.scope_enforcement.adjacent_stores_opened, 0);
    assert_eq!(baseline.scope_enforcement.time_cut_as_of, FROZEN_TIME);

    let baseline_json = serde_json::to_string(&baseline).map_err(|e| e.to_string())?;
    assert!(!baseline_json.contains("FUTURE_POST_CUT_FORBIDDEN"));

    // Frozen clock governs revisitStatus deterministically:
    // m_dec_a revisit_by 11:00 < 12:00 => overdue; m_dec_b revisit_by next day => future.
    let status_by_id: BTreeMap<_, _> = baseline
        .open_loops
        .revisit_decisions
        .iter()
        .map(|d| (d.memory_id.as_str(), d.revisit_status.as_str()))
        .collect();
    assert_eq!(status_by_id.get(m_dec_a.id.as_str()), Some(&"overdue"));
    assert_eq!(status_by_id.get(m_dec_b.id.as_str()), Some(&"future"));

    // Repeat with 5 distinct input orderings (reversed, rotated, flipped edge
    // endpoints, reversed tags, reversed spans/frames) and confirm byte-identical JSON.
    for perm in 0..5 {
        let mut memories = base_memories.clone();
        let mut spans = base_spans.clone();
        let mut frames = base_frames.clone();
        let mut edges = base_edges.clone();
        let mut tags = base_tags.clone();
        match perm {
            0 => {
                memories.reverse();
                spans.reverse();
                frames.reverse();
                for list in tags.values_mut() {
                    list.reverse();
                }
            }
            1 => {
                memories.rotate_left(3);
                spans.reverse();
                edges = vec![ExplicitConflictEdge {
                    memory_a: m_obs_new.id.clone(),
                    memory_b: m_obs_old.id.clone(),
                    reason: "explicit_contradicts_link".to_owned(),
                }];
            }
            2 => {
                memories.rotate_right(2);
                frames.reverse();
                for frame in &mut frames {
                    frame.blockers.reverse();
                }
            }
            3 => {
                memories.reverse();
                memories.rotate_left(1);
                edges.push(ExplicitConflictEdge {
                    memory_a: m_obs_new.id.clone(),
                    memory_b: m_obs_old.id.clone(),
                    reason: "explicit_contradicts_link".to_owned(),
                });
            }
            _ => {
                memories.rotate_left(5);
                spans.push(spans[0].clone()); // duplicate record in different slot
            }
        }
        let permuted = build_resume_report_from_records(
            &scope,
            5,
            &ExplicitResumeInputs {
                store_initialized: true,
                workspace_initialized: true,
                observed_branch: Some("main".to_owned()),
                observed_generation: Some(7),
                evidence_withdrawn: false,
                memories,
                tags,
                typed_decision_fields: BTreeMap::new(),
                transcript_sessions: base_sessions.clone(),
                evidence_spans: spans,
                task_frames: frames,
                conflict_edges: edges,
                workspace_roots: vec![fake_workspace_root.to_owned()],
            },
        )
        .map_err(|e| format!("permuted explicit resume {perm}: {e}"))?;
        assert_eq!(
            permuted, baseline,
            "permutation {perm} drifted in structured resume report"
        );
        let permuted_json = serde_json::to_string(&permuted).map_err(|e| e.to_string())?;
        assert_eq!(
            permuted_json, baseline_json,
            "permutation {perm} drifted in serialized JSON bytes"
        );
    }

    // Heuristic-only (untagged memories only) MUST report InferredOnly and
    // NEVER establish continuity!
    let heuristic_only = build_resume_report_from_records(
        &scope,
        5,
        &ExplicitResumeInputs {
            store_initialized: true,
            workspace_initialized: true,
            observed_branch: Some("main".to_owned()),
            observed_generation: Some(7),
            evidence_withdrawn: false,
            memories: vec![m_inferred_1, m_inferred_2],
            tags: BTreeMap::new(),
            typed_decision_fields: BTreeMap::new(),
            transcript_sessions: Vec::new(),
            evidence_spans: Vec::new(),
            task_frames: Vec::new(),
            conflict_edges: Vec::new(),
            workspace_roots: vec![fake_workspace_root.to_owned()],
        },
    )
    .map_err(|e| format!("heuristic-only resume: {e}"))?;
    assert_eq!(
        heuristic_only.continuity_state,
        ContinuityState::InferredOnly
    );
    assert!(!heuristic_only.evidence_ledger.continuity_established);
    assert!(heuristic_only.evidence_ledger.observed.is_empty());
    assert_eq!(heuristic_only.evidence_ledger.inferred.len(), 1);
    Ok(())
}

#[test]
fn handoff_scope_binding_tamper_cross_principal_and_embedded_guards() -> TestResult {
    let temp = canonical_tempdir("ee-102-handoff-guards-")?;
    let ws = temp.path().join("ws");
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws, "main")?;
    let (db_path, ws_id) = init_workspace_db(&ws, "handoff-guards")?;

    let m1 = seed_memory(
        &db_path,
        &ws_id,
        0x9100_0001,
        "episodic",
        "note",
        "Observed session fact A.",
        "2026-10-15T10:00:00Z",
        Some("agent-alpha"),
        &["session-alpha"],
    )?;
    let m2 = seed_memory(
        &db_path,
        &ws_id,
        0x9100_0002,
        "episodic",
        "note",
        "Contradicting session fact B.",
        "2026-10-15T10:05:00Z",
        Some("agent-alpha"),
        &["session-alpha"],
    )?;
    let conn = DbConnection::open_file(&db_path).map_err(|e| e.to_string())?;
    let link_id = format!("link_{:026x}", 0x9200_0001_u128);
    conn.insert_memory_link(
        &link_id,
        &CreateMemoryLinkInput {
            src_memory_id: m1,
            dst_memory_id: m2,
            relation: MemoryLinkRelation::Contradicts,
            weight: 1.0,
            confidence: 0.9,
            directed: false,
            evidence_count: 1,
            last_reinforced_at: None,
            source: MemoryLinkSource::Agent,
            created_by: Some("agent-alpha".to_owned()),
            metadata_json: None,
        },
    )
    .map_err(|e| format!("insert contradiction link: {e}"))?;
    let current_gen = conn
        .get_workspace_generation(&ws_id)
        .map_err(|e| e.to_string())?;
    conn.close().map_err(|e| e.to_string())?;

    let scope_alpha = embedded_scope(
        &ws,
        &db_path,
        Some("main"),
        current_gen,
        "agent-alpha",
        AuthorizedSources::local_handoff(),
        FROZEN_TIME,
    );
    let binding_alpha =
        HandoffScopeBinding::new(scope_alpha.clone()).with_database_path(db_path.clone());
    let capsule_path = ws.join("out").join("scoped.handoff.json");
    fs::create_dir_all(capsule_path.parent().unwrap()).map_err(|e| e.to_string())?;

    let created = create_handoff_scoped(
        &HandoffCreateOptions {
            workspace: ws.clone(),
            output: capsule_path.clone(),
            ..Default::default()
        },
        &binding_alpha,
    )
    .map_err(|e| format!("create scoped capsule: {e}"))?;
    assert_eq!(
        created.continuity_state,
        Some(ContinuityState::Conflicting),
        "DB contradiction link must propagate into scoped handoff continuity_state"
    );

    // Inspect surfaces embedded scope and ledger.
    let inspected = inspect_handoff(&HandoffInspectOptions {
        path: capsule_path.clone(),
        verify_hash: false,
        check_evidence: false,
    })
    .map_err(|e| format!("inspect scoped capsule: {e}"))?;
    assert_eq!(inspected.evidence_scope.as_ref(), Some(&scope_alpha));
    assert_eq!(
        inspected.continuity_state,
        Some(ContinuityState::Conflicting)
    );

    // Embedded mode MUST refuse `use_latest = true`.
    let latest_refused = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: PathBuf::new(),
            use_latest: true,
            workspace: ws.clone(),
            ..Default::default()
        },
        &binding_alpha,
    );
    assert!(matches!(
        latest_refused,
        Err(DomainError::PolicyDenied { .. })
    ));

    // Cross-principal resume must detect principal mismatch and refuse continuity.
    let scope_beta = embedded_scope(
        &ws,
        &db_path,
        Some("main"),
        current_gen,
        "agent-beta",
        AuthorizedSources::local_handoff(),
        FROZEN_TIME,
    );
    let cross_principal = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: capsule_path.clone(),
            workspace: ws.clone(),
            ..Default::default()
        },
        &HandoffScopeBinding::new(scope_beta).with_database_path(db_path.clone()),
    )
    .map_err(|e| format!("cross principal resume: {e}"))?;
    assert_eq!(
        cross_principal.continuity_state,
        Some(ContinuityState::Conflicting)
    );
    assert!(cross_principal.evidence_ledger.as_ref().is_some_and(|l| {
        l.conflicting
            .iter()
            .any(|e| e.code == "handoff_scope_principal_mismatch")
            && !l.continuity_established
    }));

    // Tampering with embedded `evidence_scope` inside the capsule breaks HMAC verification!
    let raw = fs::read_to_string(&capsule_path).map_err(|e| e.to_string())?;
    let mut tampered: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    tampered["evidence_scope"]["principal"] = Value::String("agent-tampered".to_owned());
    let tampered_path = ws.join("out").join("tampered.handoff.json");
    fs::write(
        &tampered_path,
        serde_json::to_string_pretty(&tampered).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    let tampered_result = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: tampered_path,
            workspace: ws.clone(),
            ..Default::default()
        },
        &binding_alpha,
    );
    assert!(
        tampered_result.is_err(),
        "tampering with signed evidence_scope must fail HMAC verification"
    );

    // Unscoped legacy capsule (created at wall clock > FROZEN_TIME) fails the
    // earlier time cut with Conflicting, and under a current time cut returns
    // Unknown (capsule_missing_evidence_scope) without establishing continuity.
    let legacy_path = ws.join("out").join("legacy.handoff.json");
    create_handoff(&HandoffCreateOptions {
        workspace: ws.clone(),
        output: legacy_path.clone(),
        ..Default::default()
    })
    .map_err(|e| format!("create legacy capsule: {e}"))?;
    let legacy_future_cut = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: legacy_path.clone(),
            workspace: ws.clone(),
            ..Default::default()
        },
        &binding_alpha,
    )
    .map_err(|e| format!("resume legacy under earlier time cut: {e}"))?;
    assert_eq!(
        legacy_future_cut.continuity_state,
        Some(ContinuityState::Conflicting)
    );
    assert!(legacy_future_cut.evidence_ledger.as_ref().is_some_and(|l| {
        l.conflicting
            .iter()
            .any(|e| e.code == "handoff_scope_time_cut_violation")
            && !l.continuity_established
    }));

    let mut current_cut_scope = scope_alpha;
    current_cut_scope.time_cut = EvidenceTimeCut::at(Utc::now() + chrono::Duration::seconds(60));
    let legacy_resumed = resume_handoff_scoped(
        &HandoffResumeOptions {
            path: legacy_path,
            workspace: ws.clone(),
            ..Default::default()
        },
        &HandoffScopeBinding::new(current_cut_scope).with_database_path(db_path),
    )
    .map_err(|e| format!("resume legacy under strict scope: {e}"))?;
    assert_eq!(
        legacy_resumed.continuity_state,
        Some(ContinuityState::Unknown)
    );
    assert!(legacy_resumed.evidence_ledger.as_ref().is_some_and(|l| {
        l.missing
            .iter()
            .any(|e| e.code == "capsule_missing_evidence_scope")
            && !l.continuity_established
    }));
    Ok(())
}

#[test]
fn cli_embedded_resume_and_handoff_dispatch_end_to_end() -> TestResult {
    let temp = canonical_tempdir("ee-102-cli-")?;
    let ws = temp.path().join("cli_ws");
    let neighbor = ws.join("neighbor_child");
    fs::create_dir_all(&ws).map_err(|e| e.to_string())?;
    fs::create_dir_all(&neighbor).map_err(|e| e.to_string())?;
    write_local_git_branch(&ws, "main")?;
    let (neighbor_db, neighbor_id) = init_workspace_db(&neighbor, "cli-neighbor")?;
    seed_memory(
        &neighbor_db,
        &neighbor_id,
        0x7700_0001,
        "episodic",
        "note",
        "CLI_NEIGHBOR_CANARY_MUST_NOT_LEAK",
        MATCHING_SESSION_TIME,
        Some("agent-cli"),
        &["session-cli"],
    )?;

    // Run `ee resume --embedded ...` on uninitialized `ws` via CLI runner.
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let exit = ee::cli::run(
        [
            "ee",
            "resume",
            "--workspace",
            ws.to_str().unwrap(),
            "--embedded",
            "--scope-branch",
            "main",
            "--scope-principal",
            "agent-cli",
            "--scope-as-of",
            FROZEN_TIME,
            "--json",
        ]
        .into_iter()
        .map(OsString::from),
        &mut stdout,
        &mut stderr,
    );
    assert_eq!(
        exit,
        ProcessExitCode::Success,
        "CLI embedded resume failed: stderr={}",
        String::from_utf8_lossy(&stderr)
    );
    let parsed: Value = serde_json::from_slice(&stdout).map_err(|e| e.to_string())?;
    let report = parsed
        .pointer("/data/report")
        .ok_or("CLI resume missing data.report")?;
    assert_eq!(
        report.pointer("/continuityState").and_then(Value::as_str),
        Some("missing")
    );
    assert!(report.pointer("/nearbyStores").is_some_and(Value::is_null));
    assert_eq!(
        report
            .pointer("/scopeEnforcement/ambientDiscoveryPerformed")
            .and_then(Value::as_bool),
        Some(false)
    );
    validate_json_schema_instance(report, &load_resume_schema()?)
        .map_err(|e| format!("CLI embedded resume failed ee.resume.v1 schema: {e}"))?;
    let stdout_str = String::from_utf8(stdout).map_err(|e| e.to_string())?;
    assert!(!stdout_str.contains("CLI_NEIGHBOR_CANARY_MUST_NOT_LEAK"));
    assert!(!ws.join(".ee").exists());

    // Now initialize `ws`, seed one authorized memory, and verify CLI `handoff create`
    // and `handoff resume` bound to the same embedded scope (plus `latest` refusal).
    let (ws_db, ws_id) = init_workspace_db(&ws, "cli-ws")?;
    seed_memory(
        &ws_db,
        &ws_id,
        0x7700_0002,
        "episodic",
        "note",
        "CLI_AUTHORIZED_CONTINUITY_FACT",
        MATCHING_SESSION_TIME,
        Some("agent-cli"),
        &["session-cli"],
    )?;
    let capsule_path = ws.join("out").join("cli-embedded.handoff.json");
    fs::create_dir_all(capsule_path.parent().unwrap()).map_err(|e| e.to_string())?;

    let mut create_stdout = Vec::new();
    let mut create_stderr = Vec::new();
    let create_exit = ee::cli::run(
        [
            "ee",
            "--workspace",
            ws.to_str().unwrap(),
            "--json",
            "handoff",
            "create",
            "--out",
            capsule_path.to_str().unwrap(),
            "--embedded",
            "--scope-branch",
            "main",
            "--scope-principal",
            "agent-cli",
            "--scope-as-of",
            FROZEN_TIME,
        ]
        .into_iter()
        .map(OsString::from),
        &mut create_stdout,
        &mut create_stderr,
    );
    assert_eq!(
        create_exit,
        ProcessExitCode::Success,
        "CLI embedded handoff create failed: stderr={}",
        String::from_utf8_lossy(&create_stderr)
    );
    let create_json: Value = serde_json::from_slice(&create_stdout).map_err(|e| e.to_string())?;
    assert_eq!(
        create_json
            .pointer("/continuity_state")
            .and_then(Value::as_str),
        Some("observed"),
        "unexpected create_json: {create_json}"
    );
    let create_wire = String::from_utf8(create_stdout).map_err(|e| e.to_string())?;
    assert!(!create_wire.contains("CLI_NEIGHBOR_CANARY_MUST_NOT_LEAK"));

    let mut resume_stdout = Vec::new();
    let mut resume_stderr = Vec::new();
    let resume_exit = ee::cli::run(
        [
            "ee",
            "--workspace",
            ws.to_str().unwrap(),
            "--json",
            "handoff",
            "resume",
            capsule_path.to_str().unwrap(),
            "--embedded",
            "--scope-branch",
            "main",
            "--scope-principal",
            "agent-cli",
            "--scope-as-of",
            FROZEN_TIME,
        ]
        .into_iter()
        .map(OsString::from),
        &mut resume_stdout,
        &mut resume_stderr,
    );
    assert_eq!(
        resume_exit,
        ProcessExitCode::Success,
        "CLI embedded handoff resume failed: stderr={}",
        String::from_utf8_lossy(&resume_stderr)
    );
    let resume_json: Value = serde_json::from_slice(&resume_stdout).map_err(|e| e.to_string())?;
    assert_eq!(
        resume_json
            .pointer("/continuity_state")
            .and_then(Value::as_str),
        Some("observed"),
        "unexpected resume_json: {resume_json}"
    );
    assert_eq!(
        resume_json
            .pointer("/scope_enforcement/ambientDiscoveryPerformed")
            .and_then(Value::as_bool),
        Some(false)
    );

    // Embedded CLI `handoff resume latest` must fail closed with PolicyDenied.
    let mut latest_stdout = Vec::new();
    let mut latest_stderr = Vec::new();
    let latest_exit = ee::cli::run(
        [
            "ee",
            "--workspace",
            ws.to_str().unwrap(),
            "--json",
            "handoff",
            "resume",
            "latest",
            "--embedded",
            "--scope-branch",
            "main",
            "--scope-principal",
            "agent-cli",
            "--scope-as-of",
            FROZEN_TIME,
        ]
        .into_iter()
        .map(OsString::from),
        &mut latest_stdout,
        &mut latest_stderr,
    );
    assert_eq!(
        latest_exit,
        ProcessExitCode::PolicyDenied,
        "CLI embedded `handoff resume latest` must fail closed with PolicyDenied"
    );
    Ok(())
}
