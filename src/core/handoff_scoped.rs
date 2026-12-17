//! Evidence-scope-bound handoff preview, create, and resume operations.
//!
//! Binds handoff capsules to the exact same [`EvidenceScope`] and
//! [`EvidenceLedger`] contract used by `core::resume` and `core::task_frame`:
//! - Embedded mode disables ambient coordination probes, ancestor `.git`
//!   crawling, ambient environment/config store redirection, and
//!   `use_latest` directory scans.
//! - Capsule bodies embed `evidence_scope`, `captured_branch`,
//!   `captured_generation`, `continuity_state`, `evidence_ledger`, and
//!   `scope_enforcement` inside the HMAC-authenticated payload.
//! - Resuming a capsule under a strict scope reconciles workspace identity,
//!   principal, branch/generation, authorized sources, withdrawals, and
//!   time cut without fabricating continuity.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::core::evidence_scope::{
    AuthorizedSourceKind, ContinuityState, EvidenceCitation, EvidenceEntry, EvidenceLedger,
    EvidenceScope, ScopeEnforcementSummary, ScopeRecordDecision, format_utc, parse_rfc3339_utc,
    read_local_git_branch_no_crawl,
};
use crate::core::focus::read_active_focus_state;
use crate::core::resume::{ScopedResumeOptions, build_scoped_resume_report};
use crate::core::task_frame::{
    TaskFrameRecord, TaskFrameShowOptions, show_scoped_task_frame, task_frame_store_path,
};
use crate::db::DbConnection;
use crate::models::DomainError;

use super::{
    ArtifactPointer, CapsuleMemorySnapshot, CapsuleSection, CreateOptions, CreateReport,
    DegradationInfo, EvidenceConfidence, HANDOFF_CAPSULE_SCHEMA_V1, HANDOFF_HMAC_SKIPPED_CODE,
    HANDOFF_SNAPSHOT_STALE_CODE, OmittedSection, PlannedSection, PreviewOptions, PreviewReport,
    ResumeOptions, ResumeReport, SelectedMemory, StaleSnapshot, WorkspaceIdentity, WorkspaceMatch,
    WorkspaceMismatchSeverity, add_task_frame_to_resume, collect_handoff_coordination_summaries,
    compare_workspace_identity, compute_canonical_capsule_hash, compute_content_hash,
    generate_capsule_id, handoff_audit_storage_error, handoff_stale_thresholds_for_workspace,
    memory_snapshot_tree_root, memory_snapshot_valid_window, open_handoff_audit_connection,
    read_regular_file_no_symlinks, reject_existing_symlink_component, render_focus_section,
    render_resume_prompt_fragment, render_task_frame_section, sha256_hex, sign_capsule_content,
    snapshot_by_key, snapshot_content_drift_score, snapshot_item_from_memory, snapshot_key,
    stale_threshold_breach, task_frame_evidence_ids, task_frame_json,
    verify_capsule_integrity_with_audit, write_regular_file_no_symlinks,
};
use crate::core::swarm_brief::{
    SystemSwarmBriefCommandRunner, render_swarm_brief_summary_for_handoff,
    swarm_brief_summary_evidence_id,
};

/// Caller-supplied evidence scope binding shared by scoped handoff preview,
/// create, and resume.
#[derive(Clone, Debug)]
pub struct HandoffScopeBinding {
    pub scope: EvidenceScope,
    /// Optional explicit database path. When `None`, resolves strictly to
    /// `<canonical_workspace>/.ee/ee.db` without ambient config or `.ee-campaign` fallback.
    pub database_path: Option<PathBuf>,
    /// Optional caller-supplied observed git branch override.
    pub observed_branch: Option<String>,
    /// Optional caller-supplied observed workspace generation override.
    pub observed_generation: Option<u64>,
}

impl HandoffScopeBinding {
    #[must_use]
    pub const fn new(scope: EvidenceScope) -> Self {
        Self {
            scope,
            database_path: None,
            observed_branch: None,
            observed_generation: None,
        }
    }

    #[must_use]
    pub fn with_database_path(mut self, database_path: PathBuf) -> Self {
        self.database_path = Some(database_path);
        self
    }

    #[must_use]
    pub fn with_observed_branch(mut self, branch: impl Into<String>) -> Self {
        self.observed_branch = Some(branch.into());
        self
    }

    #[must_use]
    pub const fn with_observed_generation(mut self, generation: u64) -> Self {
        self.observed_generation = Some(generation);
        self
    }
}

struct ResolvedScopedContext {
    database_path: PathBuf,
    workspace_identity: WorkspaceIdentity,
    observed_branch: Option<String>,
}

fn resolve_scoped_context(
    workspace: &Path,
    binding: &HandoffScopeBinding,
) -> Result<ResolvedScopedContext, DomainError> {
    binding.scope.validate_strict()?;
    let canonical_workspace =
        crate::config::workspace::canonical_workspace_root_or_lexical(workspace);
    binding.scope.verify_workspace_path(&canonical_workspace)?;
    let database_path = binding
        .database_path
        .clone()
        .unwrap_or_else(|| canonical_workspace.join(".ee").join("ee.db"));
    if !binding.scope.allows_store_path(&database_path) {
        return Err(DomainError::PolicyDenied {
            message: "Addressed database path is outside the caller's authorized store paths."
                .to_owned(),
            repair: Some(
                "Authorize the exact addressed store path in EvidenceScope::authorized_sources.store_paths."
                    .to_owned(),
            ),
        });
    }
    let observed_branch = binding
        .observed_branch
        .clone()
        .or_else(|| read_local_git_branch_no_crawl(&canonical_workspace));
    let workspace_identity =
        compute_scoped_workspace_identity(&canonical_workspace, &binding.scope);
    Ok(ResolvedScopedContext {
        database_path,
        workspace_identity,
        observed_branch,
    })
}

/// Compute workspace identity without crawling parent `.git` ancestors.
fn compute_scoped_workspace_identity(
    canonical_workspace: &Path,
    scope: &EvidenceScope,
) -> WorkspaceIdentity {
    let fingerprint = crate::config::workspace_fingerprint(canonical_workspace);
    let has_local_git = fs::symlink_metadata(canonical_workspace.join(".git"))
        .is_ok_and(|meta| meta.file_type().is_dir());
    let repository_fingerprint = scope
        .repository_fingerprint
        .clone()
        .or_else(|| has_local_git.then(|| format!("repo:{fingerprint}")));
    let scope_kind = if repository_fingerprint.is_some() {
        "repository".to_owned()
    } else {
        "standalone".to_owned()
    };
    WorkspaceIdentity {
        fingerprint,
        canonical_root: canonical_workspace.to_string_lossy().into_owned(),
        scope_kind,
        repository_fingerprint,
    }
}

struct ScopedMemoryCapture {
    store_initialized: bool,
    workspace_initialized: bool,
    observed_generation: Option<u64>,
    state_hash: Option<String>,
    snapshot: Option<CapsuleMemorySnapshot>,
    admitted_memory_ids: BTreeSet<String>,
}

fn capture_scoped_memory_state(
    database_path: &Path,
    scope: &EvidenceScope,
    observed_generation_override: Option<u64>,
    captured_at: &str,
) -> Result<ScopedMemoryCapture, DomainError> {
    match fs::symlink_metadata(database_path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(ScopedMemoryCapture {
                store_initialized: false,
                workspace_initialized: false,
                observed_generation: observed_generation_override,
                state_hash: None,
                snapshot: None,
                admitted_memory_ids: BTreeSet::new(),
            });
        }
        Err(error) => {
            return Err(handoff_audit_storage_error(
                "inspect handoff source",
                database_path,
                error.to_string(),
            ));
        }
        Ok(_) => {}
    }
    let storage_error = |error: crate::db::DbError| {
        handoff_audit_storage_error(
            "read scoped handoff source snapshot",
            database_path,
            error.to_string(),
        )
    };
    let connection = DbConnection::open_file_read_only(database_path).map_err(storage_error)?;
    connection.begin_read_snapshot().map_err(storage_error)?;
    let read = || -> Result<ScopedMemoryCapture, DomainError> {
        let row = connection
            .get_workspace(&scope.workspace_id)
            .map_err(storage_error)?;
        let Some(row) = row else {
            return Ok(ScopedMemoryCapture {
                store_initialized: true,
                workspace_initialized: false,
                observed_generation: observed_generation_override,
                state_hash: None,
                snapshot: None,
                admitted_memory_ids: BTreeSet::new(),
            });
        };
        let observed_generation = match observed_generation_override {
            Some(generation) => Some(generation),
            None => connection
                .get_workspace_generation(&row.id)
                .map_err(storage_error)?,
        };
        if !scope.allows_source_kind(AuthorizedSourceKind::Memories) {
            return Ok(ScopedMemoryCapture {
                store_initialized: true,
                workspace_initialized: true,
                observed_generation,
                state_hash: None,
                snapshot: None,
                admitted_memory_ids: BTreeSet::new(),
            });
        }

        let mut current = connection
            .list_recent_current_memories_for_retrieval(
                &row.id,
                &crate::core::memory::normalize_row_timestamp(scope.time_cut.as_of),
                u32::MAX,
            )
            .map_err(storage_error)?;
        if !current.is_empty() {
            let closed: BTreeSet<_> =
                crate::core::memory_lifecycle::load_memory_seals_for_admission(
                    &connection,
                    &row.id,
                )
                .map_err(|_| DomainError::Storage {
                    message: "Could not verify handoff memory seals; snapshot withheld".to_owned(),
                    repair: Some("ee doctor --workspace . --json".to_owned()),
                })?
                .into_iter()
                .filter(|(_, seal)| seal.is_sealed())
                .map(|(memory_id, _)| memory_id)
                .collect();
            let mut bodies = crate::mesh::team::TeamBodyVisibility::default();
            current.retain(|memory| {
                !closed.contains(&memory.id) && bodies.allows(&connection, memory)
            });
            let held = crate::core::memory_lifecycle::pending_memory_review_ids(
                &connection,
                &row.id,
                &current
                    .iter()
                    .map(|memory| memory.id.as_str())
                    .collect::<Vec<_>>(),
            )
            .map_err(|_| DomainError::Storage {
                message: "Could not verify handoff review authority; snapshot withheld".to_owned(),
                repair: Some("ee doctor --workspace . --json".to_owned()),
            })?;
            current.retain(|memory| !held.contains(&memory.id));
        }

        let mut snapshot_items = Vec::new();
        let mut projections = Vec::new();
        let mut admitted_memory_ids = BTreeSet::new();
        for memory in current {
            let mut tags = connection
                .get_memory_tags(&memory.id)
                .map_err(storage_error)?;
            tags.sort();
            tags.dedup();
            if scope.evaluate_memory(&memory, &tags) != ScopeRecordDecision::Admitted {
                continue;
            }
            if memory.content == crate::models::MEMORY_SEAL_PLACEHOLDER_CONTENT
                || !crate::policy::redact_secret_like_content(&memory.content)
                    .redacted_reasons
                    .is_empty()
            {
                continue;
            }
            admitted_memory_ids.insert(memory.id.clone());
            projections.push(format!(
                "level={};kind={};content={};tags={}",
                memory.level,
                memory.kind,
                memory.content,
                tags.join(",")
            ));
            snapshot_items.push(snapshot_item_from_memory(&memory, &tags));
        }
        projections.sort();
        let digest = blake3::hash(projections.join("\n").as_bytes()).to_hex();
        let state_hash = format!("blake3:{}", &digest.as_str()[..16]);

        let mut level_counts = BTreeMap::new();
        for item in &snapshot_items {
            *level_counts.entry(item.level.clone()).or_insert(0) += 1;
        }
        let valid_window = memory_snapshot_valid_window(&snapshot_items);
        snapshot_items.sort_by(|left, right| {
            snapshot_key(left)
                .cmp(&snapshot_key(right))
                .then_with(|| left.content_hash.cmp(&right.content_hash))
        });
        let content_hash_tree_root = memory_snapshot_tree_root(&snapshot_items);
        let memory_count = u64::try_from(snapshot_items.len()).unwrap_or(u64::MAX);
        let snapshot = CapsuleMemorySnapshot {
            captured_at: captured_at.to_owned(),
            memory_count,
            level_counts,
            content_hash_tree_root,
            valid_window,
            memories: snapshot_items,
        };
        Ok(ScopedMemoryCapture {
            store_initialized: true,
            workspace_initialized: true,
            observed_generation,
            state_hash: Some(state_hash),
            snapshot: Some(snapshot),
            admitted_memory_ids,
        })
    };
    let result = read();
    let release = connection.rollback_read_snapshot().map_err(storage_error);
    result.and_then(|capture| {
        release?;
        Ok(capture)
    })
}

fn read_scoped_handoff_task_frame(
    workspace: &Path,
    task_frame_id: Option<&str>,
    scope: &EvidenceScope,
) -> Result<Option<TaskFrameRecord>, DomainError> {
    if !scope.allows_source_kind(AuthorizedSourceKind::TaskFrames)
        || !scope.allows_store_path(&task_frame_store_path(workspace))
    {
        return Ok(None);
    }
    match show_scoped_task_frame(
        &TaskFrameShowOptions {
            workspace_path: workspace.to_path_buf(),
            frame_id: task_frame_id.map(ToOwned::to_owned),
            active: task_frame_id.is_none(),
        },
        scope,
    ) {
        Ok(report) => Ok(report.frame),
        Err(error) if task_frame_id.is_none() && error.code() == "not_found" => Ok(None),
        Err(error) if task_frame_id.is_none() && error.code() == "usage" => Ok(None),
        Err(error) => Err(error),
    }
}

fn read_scoped_active_focus(
    workspace: &Path,
    scope: &EvidenceScope,
    admitted_memory_ids: &BTreeSet<String>,
) -> Result<Option<crate::models::FocusState>, DomainError> {
    if !scope.allows_source_kind(AuthorizedSourceKind::Focus) {
        return Ok(None);
    }
    let Some(mut focus_state) = read_active_focus_state(workspace)? else {
        return Ok(None);
    };
    focus_state.items.retain(|item| {
        let id = item.memory_id.to_string();
        let allowed_by_ids = scope
            .authorized_sources
            .memory_ids
            .as_ref()
            .is_none_or(|allowed| allowed.contains(&id));
        let allowed_by_live = !scope.allows_source_kind(AuthorizedSourceKind::Memories)
            || admitted_memory_ids.contains(&id);
        allowed_by_ids && allowed_by_live
    });
    if let Some(focal) = focus_state.focal_memory_id {
        let focal_id = focal.to_string();
        if !focus_state
            .items
            .iter()
            .any(|item| item.memory_id.to_string() == focal_id)
        {
            focus_state.focal_memory_id = None;
        }
    }
    if focus_state.items.is_empty() {
        return Ok(None);
    }
    Ok(Some(focus_state))
}

/// Preview a handoff capsule bound strictly to a caller-supplied [`EvidenceScope`].
pub fn preview_handoff_scoped(
    options: &PreviewOptions,
    binding: &HandoffScopeBinding,
) -> Result<PreviewReport, DomainError> {
    let ctx = resolve_scoped_context(&options.workspace, binding)?;
    let scope = &binding.scope;
    let frozen_now = format_utc(scope.time_cut.as_of);

    let resume_report = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &options.workspace,
        database_path: &ctx.database_path,
        sessions: 8,
        evidence_scope: scope.clone(),
        observed_branch: ctx.observed_branch.clone(),
        observed_generation: binding.observed_generation,
    })?;
    let memory_capture = capture_scoped_memory_state(
        &ctx.database_path,
        scope,
        binding.observed_generation,
        &frozen_now,
    )?;

    let mut report = PreviewReport::new(options.workspace.clone(), options.profile);
    report.generated_at = frozen_now;

    let workspace_section = CapsuleSection::new("workspace", "Workspace Identity")
        .with_content(format!(
            "WorkspaceId: {}\nScopeHash: {}",
            scope.workspace_id,
            scope.scope_hash()
        ))
        .with_confidence(EvidenceConfidence::Verified);
    report.planned_sections.push(PlannedSection {
        id: workspace_section.id,
        title: workspace_section.title,
        confidence: workspace_section.confidence.as_str().to_owned(),
        evidence_count: 0,
        token_estimate: workspace_section.token_estimate,
    });

    if scope.allows_source_kind(AuthorizedSourceKind::Memories)
        && !memory_capture.admitted_memory_ids.is_empty()
    {
        let ids: Vec<String> = memory_capture.admitted_memory_ids.iter().cloned().collect();
        let section = CapsuleSection::new("scoped_memories", "Scoped Workspace Memories")
            .with_content(format!("Admitted in-scope memories: {}", ids.len()))
            .with_confidence(
                if resume_report.continuity_state == ContinuityState::Observed {
                    EvidenceConfidence::Verified
                } else {
                    EvidenceConfidence::Stale
                },
            )
            .with_evidence(ids.clone());
        report.evidence_ids.extend(ids);
        report.planned_sections.push(PlannedSection {
            id: section.id,
            title: section.title,
            confidence: section.confidence.as_str().to_owned(),
            evidence_count: section.evidence_ids.len(),
            token_estimate: section.token_estimate,
        });
    }

    match read_scoped_active_focus(
        &options.workspace,
        scope,
        &memory_capture.admitted_memory_ids,
    ) {
        Ok(Some(focus_state)) => {
            let focus_ids: Vec<String> = focus_state
                .items
                .iter()
                .map(|item| item.memory_id.to_string())
                .collect();
            let focus_section = CapsuleSection::new("active_focus", "Active Memory Focus")
                .with_content(render_focus_section(&focus_state))
                .with_confidence(EvidenceConfidence::Verified)
                .with_evidence(focus_ids.clone());
            report.evidence_ids.extend(focus_ids);
            report.active_focus = Some(focus_state.data_json());
            report.planned_sections.push(PlannedSection {
                id: focus_section.id,
                title: focus_section.title,
                confidence: focus_section.confidence.as_str().to_owned(),
                evidence_count: focus_section.evidence_ids.len(),
                token_estimate: focus_section.token_estimate,
            });
        }
        Ok(None) => {}
        Err(error) => report.degradations.push(
            DegradationInfo::new(
                "handoff_focus_state_unavailable",
                format!("Active focus state could not be read: {}", error.message()),
            )
            .with_next_action("ee focus show --json"),
        ),
    }

    match read_scoped_handoff_task_frame(
        &options.workspace,
        options.task_frame_id.as_deref(),
        scope,
    ) {
        Ok(Some(frame)) => {
            let ids = task_frame_evidence_ids(&frame);
            let task_section = CapsuleSection::new("task_frame", "Passive Task Frame")
                .with_content(render_task_frame_section(&frame))
                .with_confidence(EvidenceConfidence::Verified)
                .with_evidence(ids.clone());
            report.evidence_ids.extend(ids);
            report.task_frame = task_frame_json(&frame);
            report.planned_sections.push(PlannedSection {
                id: task_section.id,
                title: task_section.title,
                confidence: task_section.confidence.as_str().to_owned(),
                evidence_count: task_section.evidence_ids.len(),
                token_estimate: task_section.token_estimate,
            });
        }
        Ok(None) => {}
        Err(error) => report.degradations.push(
            DegradationInfo::new(
                "handoff_task_frame_unavailable",
                format!("Task-frame state could not be read: {}", error.message()),
            )
            .with_next_action("ee task-frame show --active --json"),
        ),
    }

    if scope.implicit_expansion_allowed()
        && scope.allows_source_kind(AuthorizedSourceKind::CoordinationSummaries)
    {
        let (swarm_brief_summary, _, reservations) = collect_handoff_coordination_summaries(
            &options.workspace,
            options.command_timeout_ms,
            &options.agent_mail,
            &SystemSwarmBriefCommandRunner,
        );
        let swarm_brief_evidence = vec![swarm_brief_summary_evidence_id(&swarm_brief_summary)];
        let section = CapsuleSection::new("swarm_brief_summary", "Swarm Brief Summary")
            .with_content(render_swarm_brief_summary_for_handoff(&swarm_brief_summary))
            .with_confidence(EvidenceConfidence::Verified)
            .with_evidence(swarm_brief_evidence.clone());
        report.evidence_ids.extend(reservations.evidence_ids);
        report.evidence_ids.extend(swarm_brief_evidence);
        report.swarm_brief_summary = Some(swarm_brief_summary);
        report.planned_sections.push(PlannedSection {
            id: section.id,
            title: section.title,
            confidence: section.confidence.as_str().to_owned(),
            evidence_count: section.evidence_ids.len(),
            token_estimate: section.token_estimate,
        });
    } else {
        report.omitted_sections.push(OmittedSection {
            id: "coordination_summaries".to_owned(),
            reason: "Ambient coordination probes are disabled by the active evidence scope."
                .to_owned(),
        });
    }

    report.evidence_ids.sort();
    report.evidence_ids.dedup();
    report.token_estimate = report
        .planned_sections
        .iter()
        .map(|section| section.token_estimate)
        .sum();
    report.byte_estimate = report.token_estimate * 4;
    report.sufficient_for_resume =
        matches!(resume_report.continuity_state, ContinuityState::Observed);
    report.evidence_scope = Some(scope.clone());
    report.continuity_state = Some(resume_report.continuity_state);
    report.evidence_ledger = Some(resume_report.evidence_ledger);
    report.scope_enforcement = Some(resume_report.scope_enforcement);
    Ok(report)
}

/// Create a handoff capsule bound strictly to a caller-supplied [`EvidenceScope`].
/// Embeds the scope, captured branch/generation, and evidence ledger directly
/// inside the HMAC-authenticated capsule body.
pub fn create_handoff_scoped(
    options: &CreateOptions,
    binding: &HandoffScopeBinding,
) -> Result<CreateReport, DomainError> {
    let ctx = resolve_scoped_context(&options.workspace, binding)?;
    let scope = &binding.scope;
    let frozen_now = format_utc(scope.time_cut.as_of);

    let resume_report = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &options.workspace,
        database_path: &ctx.database_path,
        sessions: 8,
        evidence_scope: scope.clone(),
        observed_branch: ctx.observed_branch.clone(),
        observed_generation: binding.observed_generation,
    })?;
    let memory_capture = capture_scoped_memory_state(
        &ctx.database_path,
        scope,
        binding.observed_generation,
        &frozen_now,
    )?;

    let capsule_id = generate_capsule_id();
    let mut report = CreateReport::new(
        capsule_id.clone(),
        options.workspace.clone(),
        options.output.clone(),
    );
    report.profile = options.profile.as_str().to_owned();
    report.dry_run = options.dry_run;
    report.created_at = frozen_now.clone();

    let mut sections = Vec::new();
    sections.push(
        CapsuleSection::new("workspace", "Workspace Identity")
            .with_content(format!(
                "WorkspaceId: {}\nProfile: {}\nScopeHash: {}",
                scope.workspace_id,
                options.profile.as_str(),
                scope.scope_hash()
            ))
            .with_confidence(EvidenceConfidence::Verified),
    );

    let active_focus = match read_scoped_active_focus(
        &options.workspace,
        scope,
        &memory_capture.admitted_memory_ids,
    ) {
        Ok(Some(focus_state)) => {
            let focus_ids: Vec<String> = focus_state
                .items
                .iter()
                .map(|item| item.memory_id.to_string())
                .collect();
            sections.push(
                CapsuleSection::new("active_focus", "Active Memory Focus")
                    .with_content(render_focus_section(&focus_state))
                    .with_confidence(EvidenceConfidence::Verified)
                    .with_evidence(focus_ids.clone()),
            );
            report.evidence_count = report.evidence_count.saturating_add(focus_ids.len());
            Some(focus_state.data_json())
        }
        Ok(None) | Err(_) => None,
    };
    report.active_focus = active_focus.clone();

    let task_frame = read_scoped_handoff_task_frame(
        &options.workspace,
        options.task_frame_id.as_deref(),
        scope,
    )?;
    let task_frame_value = task_frame.as_ref().and_then(task_frame_json);
    if let Some(frame) = &task_frame {
        let ids = task_frame_evidence_ids(frame);
        sections.push(
            CapsuleSection::new("task_frame", "Passive Task Frame")
                .with_content(render_task_frame_section(frame))
                .with_confidence(EvidenceConfidence::Verified)
                .with_evidence(ids.clone()),
        );
        report.evidence_count = report.evidence_count.saturating_add(ids.len());
    }
    report.task_frame = task_frame_value.clone();

    // Emit genuine scoped decisions and memories without fabricating placeholder objectives.
    let mut scoped_decisions = Vec::new();
    for decision in &resume_report.open_loops.revisit_decisions {
        scoped_decisions.push(serde_json::json!({
            "memoryId": decision.memory_id,
            "topic": decision.topic,
            "chosen": decision.chosen,
            "revisitBy": decision.revisit_by,
            "revisitStatus": decision.revisit_status,
            "createdAt": decision.created_at,
        }));
    }
    if !scoped_decisions.is_empty() {
        let decision_ids: Vec<String> = resume_report
            .open_loops
            .revisit_decisions
            .iter()
            .map(|decision| decision.memory_id.clone())
            .collect();
        let rendered = resume_report
            .open_loops
            .revisit_decisions
            .iter()
            .map(|decision| {
                format!(
                    "{}: {} ({})",
                    decision.memory_id, decision.topic, decision.chosen
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(
            CapsuleSection::new("decisions", "Scoped Decisions")
                .with_content(rendered)
                .with_confidence(EvidenceConfidence::Verified)
                .with_evidence(decision_ids.clone()),
        );
        report.evidence_count = report.evidence_count.saturating_add(decision_ids.len());
    }

    let mut scoped_sessions = Vec::new();
    for session in &resume_report.sessions {
        let is_inferred = session.label.starts_with("inferred-");
        let item_ids: Vec<String> = session
            .items
            .iter()
            .map(|entry| entry.memory_id.clone())
            .collect();
        scoped_sessions.push(serde_json::json!({
            "label": session.label,
            "inferred": is_inferred,
            "memberCount": session.member_count,
            "memoryIds": item_ids,
        }));
        if !item_ids.is_empty() {
            sections.push(
                CapsuleSection::new(
                    format!("session:{}", session.label),
                    format!("Session {}", session.label),
                )
                .with_content(
                    session
                        .items
                        .iter()
                        .map(|entry| format!("- {}: {}", entry.memory_id, entry.content))
                        .collect::<Vec<_>>()
                        .join("\n"),
                )
                .with_confidence(if is_inferred {
                    EvidenceConfidence::Inferred
                } else {
                    EvidenceConfidence::Verified
                })
                .with_evidence(item_ids.clone()),
            );
            report.evidence_count = report.evidence_count.saturating_add(item_ids.len());
        }
    }

    let mut scoped_transcript_ids = Vec::new();
    for session in &resume_report.transcript_history.sessions {
        for item in &session.items {
            scoped_transcript_ids.push(item.evidence_id.clone());
        }
    }
    scoped_transcript_ids.sort();
    scoped_transcript_ids.dedup();
    if !scoped_transcript_ids.is_empty() {
        sections.push(
            CapsuleSection::new("transcript_history", "Scoped Transcript History")
                .with_content(format!(
                    "Admitted transcript sessions: {}, spans: {}",
                    resume_report.transcript_history.session_total,
                    resume_report.transcript_history.evidence_total
                ))
                .with_confidence(EvidenceConfidence::Verified)
                .with_evidence(scoped_transcript_ids.clone()),
        );
        report.evidence_count = report
            .evidence_count
            .saturating_add(scoped_transcript_ids.len());
    }

    let mut swarm_brief_summary = None;
    if scope.implicit_expansion_allowed()
        && scope.allows_source_kind(AuthorizedSourceKind::CoordinationSummaries)
    {
        let (summary, _, reservations) = collect_handoff_coordination_summaries(
            &options.workspace,
            options.command_timeout_ms,
            &options.agent_mail,
            &SystemSwarmBriefCommandRunner,
        );
        report.evidence_count = report
            .evidence_count
            .saturating_add(reservations.evidence_ids.len());
        sections.push(reservations);
        let swarm_brief_evidence = vec![swarm_brief_summary_evidence_id(&summary)];
        sections.push(
            CapsuleSection::new("swarm_brief_summary", "Swarm Brief Summary")
                .with_content(render_swarm_brief_summary_for_handoff(&summary))
                .with_confidence(EvidenceConfidence::Verified)
                .with_evidence(swarm_brief_evidence.clone()),
        );
        report.evidence_count = report
            .evidence_count
            .saturating_add(swarm_brief_evidence.len());
        swarm_brief_summary = Some(summary);
    }
    report.swarm_brief_summary = swarm_brief_summary.clone();

    report.sections_included = sections.len();
    report.token_count = sections.iter().map(|section| section.token_estimate).sum();
    report.byte_count = report.token_count * 4;

    let admitted_memory_ids: Vec<String> = memory_capture.admitted_memory_ids.into_iter().collect();

    let capsule_content = serde_json::json!({
        "schema": HANDOFF_CAPSULE_SCHEMA_V1,
        "capsule_id": capsule_id,
        "workspace": options.workspace,
        "workspace_identity": ctx.workspace_identity,
        "workspace_state_hash": memory_capture.state_hash,
        "memory_snapshot": memory_capture.snapshot,
        "profile": options.profile.as_str(),
        "sections": sections,
        "active_focus": active_focus,
        "task_frame": task_frame_value,
        "swarm_brief_summary": swarm_brief_summary,
        "evidence_scope": scope,
        "captured_branch": ctx.observed_branch,
        "captured_generation": memory_capture.observed_generation,
        "continuity_state": resume_report.continuity_state,
        "evidence_ledger": resume_report.evidence_ledger,
        "scope_enforcement": resume_report.scope_enforcement,
        "scoped_admitted_memory_ids": admitted_memory_ids,
        "scoped_decisions": scoped_decisions,
        "scoped_sessions": scoped_sessions,
        "scoped_transcript_ids": scoped_transcript_ids,
        "created_at": frozen_now,
    });
    let capsule_content = if options.dry_run {
        capsule_content
    } else {
        sign_capsule_content(
            capsule_content,
            &options.workspace,
            options.bind_to_machine,
            options.machine_salt_path.as_deref(),
        )?
    };

    let content_str = crate::core::serialize_pretty_or_error(&capsule_content);
    report.content_hash = compute_content_hash(&content_str);
    report.canonical_content_hash = compute_canonical_capsule_hash(&capsule_content);
    report.evidence_scope = Some(scope.clone());
    report.continuity_state = Some(resume_report.continuity_state);
    report.evidence_ledger = Some(resume_report.evidence_ledger);
    report.scope_enforcement = Some(resume_report.scope_enforcement);

    if !options.dry_run {
        write_regular_file_no_symlinks(&options.output, &content_str, "handoff capsule")?;
    }

    Ok(report)
}

/// Resume from a handoff capsule bound strictly to a caller-supplied [`EvidenceScope`].
/// Enforces HMAC integrity, reconciles capsule scope against caller scope and live
/// workspace state, prevents resurrection of withdrawn or unauthorized items, and
/// emits distinct `observed`, `inferred`, `missing`, and `conflicting` evidence.
pub fn resume_handoff_scoped(
    options: &ResumeOptions,
    binding: &HandoffScopeBinding,
) -> Result<ResumeReport, DomainError> {
    let ctx = resolve_scoped_context(&options.workspace, binding)?;
    let caller_scope = &binding.scope;
    if options.use_latest && !caller_scope.implicit_expansion_allowed() {
        return Err(DomainError::PolicyDenied {
            message: "Implicit latest-capsule directory scanning is disabled under strict/embedded evidence scope."
                .to_owned(),
            repair: Some("Pass an explicit capsule path instead of `latest`.".to_owned()),
        });
    }
    let path = if options.use_latest {
        super::find_latest_capsule(&options.workspace)?
    } else {
        options.path.clone()
    };

    reject_existing_symlink_component(&path, "handoff capsule")?;
    if !path.exists() {
        return Err(DomainError::Storage {
            message: format!("Capsule not found: {}", path.display()),
            repair: Some("Provide an explicit path to an existing handoff capsule.".to_owned()),
        });
    }

    let content = read_regular_file_no_symlinks(&path, "handoff capsule")?;
    let capsule: serde_json::Value =
        serde_json::from_str(&content).map_err(|error| DomainError::Storage {
            message: format!("Failed to parse capsule: {error}"),
            repair: Some("Verify the capsule file contains valid JSON".to_owned()),
        })?;
    let capsule_id = capsule
        .get("capsule_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown")
        .to_owned();

    let frozen_now = format_utc(caller_scope.time_cut.as_of);
    let mut report = ResumeReport::new(capsule_id, path);
    report.resumed_at = frozen_now.clone();

    if options.insecure_skip_hmac {
        record_scoped_insecure_load_audit(
            &ctx.database_path,
            &report.capsule_path,
            &content,
            &report.capsule_id,
        )?;
        report.degradations.push(
            DegradationInfo::new(
                HANDOFF_HMAC_SKIPPED_CODE,
                "Handoff capsule HMAC verification was explicitly skipped; resumed content may be tampered.",
            )
            .with_severity("high")
            .with_next_action(
                "Recreate the capsule without --insecure-skip-hmac before trusting it.",
            ),
        );
    } else {
        verify_capsule_integrity_with_audit(
            &capsule,
            &options.workspace,
            &report.capsule_path,
            &content,
            &report.capsule_id,
            options.machine_salt_path.as_deref(),
        )?;
    }

    report.workspace = capsule
        .get("workspace")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    // Inspect live workspace under the exact same EvidenceScope (read-only, zero ambient discovery).
    let live_resume = build_scoped_resume_report(&ScopedResumeOptions {
        workspace_path: &options.workspace,
        database_path: &ctx.database_path,
        sessions: 8,
        evidence_scope: caller_scope.clone(),
        observed_branch: ctx.observed_branch.clone(),
        observed_generation: binding.observed_generation,
    })?;
    let live_capture = capture_scoped_memory_state(
        &ctx.database_path,
        caller_scope,
        binding.observed_generation,
        &frozen_now,
    )?;

    let mut ledger = EvidenceLedger::new(ContinuityState::Empty);
    let mut hard_scope_conflict = false;
    let mut branch_changed = live_resume.scope_enforcement.branch_changed;
    let mut generation_changed = live_resume.scope_enforcement.generation_changed;
    let mut capsule_missing_scope = false;

    // Reconcile capsule workspace_identity against scoped identity.
    let capsule_identity = capsule
        .get("workspace_identity")
        .and_then(|value| serde_json::from_value::<WorkspaceIdentity>(value.clone()).ok());
    let bound_identity = options
        .bound_workspace_identity
        .as_ref()
        .unwrap_or(&ctx.workspace_identity);
    if let Some(cap_id) = capsule_identity.as_ref() {
        let match_level = compare_workspace_identity(cap_id, bound_identity);
        report.workspace_match = Some(match_level);
        report.workspace_mismatch = match_level.to_mismatch_severity();
        if !matches!(match_level, WorkspaceMatch::Exact) {
            hard_scope_conflict = true;
            let code = if matches!(match_level, WorkspaceMatch::Hard) {
                "workspace_mismatch_hard"
            } else {
                "workspace_mismatch_soft"
            };
            report.degradations.push(
                DegradationInfo::new(
                    code,
                    format!(
                        "Workspace identity match: {} (capsule fingerprint=`{}`, bound fingerprint=`{}`).",
                        match_level.as_str(),
                        cap_id.fingerprint,
                        bound_identity.fingerprint
                    ),
                )
                .with_next_action("re-create the handoff capsule in the authorized workspace"),
            );
            ledger.conflicting.push(EvidenceEntry {
                code: "handoff_scope_workspace_mismatch".to_owned(),
                source_kind: AuthorizedSourceKind::HandoffCapsule.as_str().to_owned(),
                summary: format!(
                    "Handoff capsule workspace mismatch ({})",
                    match_level.as_str()
                ),
                explanation: "Capsule workspace identity does not exactly match the caller's authorized workspace scope."
                    .to_owned(),
                continuity_established: false,
                citations: vec![EvidenceCitation {
                    id: report.capsule_id.clone(),
                    kind: "handoff_capsule".to_owned(),
                    uri: None,
                    revision: None,
                    timestamp: capsule
                        .get("created_at")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned),
                }],
            });
        }
    }

    // Reconcile embedded EvidenceScope.
    let capsule_scope = capsule
        .get("evidence_scope")
        .and_then(|value| serde_json::from_value::<EvidenceScope>(value.clone()).ok());
    let captured_branch = capsule
        .get("captured_branch")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let captured_generation = capsule
        .get("captured_generation")
        .and_then(serde_json::Value::as_u64);
    let capsule_created_at = capsule
        .get("created_at")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    if let Some(created_at) = capsule_created_at.as_deref().and_then(parse_rfc3339_utc)
        && created_at > caller_scope.time_cut.as_of
    {
        hard_scope_conflict = true;
        ledger.conflicting.push(EvidenceEntry {
            code: "handoff_scope_time_cut_violation".to_owned(),
            source_kind: AuthorizedSourceKind::HandoffCapsule.as_str().to_owned(),
            summary: "Handoff capsule was created after the caller's time cut".to_owned(),
            explanation: "A capsule created after `time_cut.as_of` cannot establish continuity at an earlier cut."
                .to_owned(),
            continuity_established: false,
            citations: vec![EvidenceCitation {
                id: report.capsule_id.clone(),
                kind: "handoff_capsule".to_owned(),
                uri: None,
                revision: None,
                timestamp: capsule_created_at.clone(),
            }],
        });
    }

    if let Some(cap_scope) = capsule_scope.as_ref() {
        let reconciliation = caller_scope.reconcile_with(cap_scope);
        if reconciliation.workspace_mismatch {
            hard_scope_conflict = true;
            report.workspace_mismatch = WorkspaceMismatchSeverity::Hard;
            ledger.conflicting.push(EvidenceEntry {
                code: "handoff_scope_workspace_mismatch".to_owned(),
                source_kind: AuthorizedSourceKind::HandoffCapsule.as_str().to_owned(),
                summary: "Capsule evidence_scope workspace_id disagrees with caller scope".to_owned(),
                explanation: "Cross-workspace handoff capsules cannot establish continuity under a strict workspace scope."
                    .to_owned(),
                continuity_established: false,
                citations: vec![EvidenceCitation {
                    id: report.capsule_id.clone(),
                    kind: "handoff_capsule".to_owned(),
                    uri: None,
                    revision: None,
                    timestamp: capsule_created_at.clone(),
                }],
            });
        }
        if reconciliation.principal_mismatch {
            hard_scope_conflict = true;
            ledger.conflicting.push(EvidenceEntry {
                code: "handoff_scope_principal_mismatch".to_owned(),
                source_kind: AuthorizedSourceKind::HandoffCapsule.as_str().to_owned(),
                summary: "Capsule principal disagrees with caller evidence scope principal"
                    .to_owned(),
                explanation: "A handoff capsule bound to one principal cannot be adopted silently by another principal."
                    .to_owned(),
                continuity_established: false,
                citations: vec![EvidenceCitation {
                    id: report.capsule_id.clone(),
                    kind: "handoff_capsule".to_owned(),
                    uri: None,
                    revision: None,
                    timestamp: capsule_created_at.clone(),
                }],
            });
        }
        if reconciliation.time_cut_violation {
            hard_scope_conflict = true;
            ledger.conflicting.push(EvidenceEntry {
                code: "handoff_scope_time_cut_violation".to_owned(),
                source_kind: AuthorizedSourceKind::HandoffCapsule.as_str().to_owned(),
                summary: "Capsule time cut exceeds caller time cut".to_owned(),
                explanation:
                    "Capsule scope `time_cut.as_of` is strictly newer than caller `time_cut.as_of`."
                        .to_owned(),
                continuity_established: false,
                citations: vec![EvidenceCitation {
                    id: report.capsule_id.clone(),
                    kind: "handoff_capsule".to_owned(),
                    uri: None,
                    revision: None,
                    timestamp: capsule_created_at.clone(),
                }],
            });
        }
        if reconciliation.branch_changed {
            branch_changed = true;
        }
        if reconciliation.generation_changed {
            generation_changed = true;
        }
    } else {
        capsule_missing_scope = true;
        ledger.missing.push(EvidenceEntry {
            code: "capsule_missing_evidence_scope".to_owned(),
            source_kind: AuthorizedSourceKind::HandoffCapsule.as_str().to_owned(),
            summary: "Handoff capsule carries no signed evidence_scope".to_owned(),
            explanation: "Unscoped legacy capsules cannot prove scope authorization under strict embedded resume."
                .to_owned(),
            continuity_established: false,
            citations: vec![EvidenceCitation {
                id: report.capsule_id.clone(),
                kind: "handoff_capsule".to_owned(),
                uri: None,
                revision: None,
                timestamp: capsule_created_at.clone(),
            }],
        });
    }

    if let (Some(cap_branch), Some(live_branch)) =
        (captured_branch.as_deref(), ctx.observed_branch.as_deref())
        && cap_branch != live_branch
    {
        branch_changed = true;
    }
    let generation_pinned = caller_scope.generation.is_some()
        || capsule_scope
            .as_ref()
            .is_some_and(|scope| scope.generation.is_some());
    if generation_pinned
        && let (Some(cap_gen), Some(live_gen)) =
            (captured_generation, live_capture.observed_generation)
        && cap_gen != live_gen
    {
        generation_changed = true;
    }

    // Compute stale snapshot strictly over scoped live memories and frozen clock.
    let stale_snapshot = compute_scoped_stale_snapshot(&capsule, &live_capture, &frozen_now);
    let stale_thresholds = if caller_scope.implicit_expansion_allowed() {
        handoff_stale_thresholds_for_workspace(&options.workspace)
    } else {
        super::HandoffStaleThresholds::default()
    };
    let mut snapshot_drifted = false;
    if let Some(snapshot) = &stale_snapshot {
        snapshot_drifted = snapshot.drift_detected;
        if let Some(breach) = stale_threshold_breach(snapshot, &stale_thresholds) {
            report.degradations.push(
                DegradationInfo::new(
                    HANDOFF_SNAPSHOT_STALE_CODE,
                    "Workspace memory set has drifted since this capsule was captured; the resumed pack may not reflect current ground truth.",
                )
                .with_severity(breach.severity)
                .with_next_action(breach.repair_hint),
            );
        }
    }
    if branch_changed || generation_changed {
        if !report
            .degradations
            .iter()
            .any(|degradation| degradation.code == HANDOFF_SNAPSHOT_STALE_CODE)
        {
            report.degradations.push(
                DegradationInfo::new(
                    HANDOFF_SNAPSHOT_STALE_CODE,
                    "Workspace branch or generation changed since the capsule scope was bound; continuity is stale.",
                )
                .with_severity("high")
                .with_next_action("Recreate the handoff capsule on the active branch and generation."),
            );
        }
        if branch_changed {
            ledger.missing.push(EvidenceEntry {
                code: "handoff_scope_branch_changed".to_owned(),
                source_kind: AuthorizedSourceKind::HandoffCapsule.as_str().to_owned(),
                summary: "Workspace branch changed relative to handoff scope".to_owned(),
                explanation: "Observed or active branch differs from the capsule's bound branch; prior-branch capsule evidence is stale."
                    .to_owned(),
                continuity_established: false,
                citations: vec![EvidenceCitation {
                    id: report.capsule_id.clone(),
                    kind: "handoff_capsule".to_owned(),
                    uri: None,
                    revision: None,
                    timestamp: capsule_created_at.clone(),
                }],
            });
        }
        if generation_changed {
            ledger.missing.push(EvidenceEntry {
                code: "handoff_scope_generation_changed".to_owned(),
                source_kind: AuthorizedSourceKind::HandoffCapsule.as_str().to_owned(),
                summary: "Workspace generation changed relative to handoff scope".to_owned(),
                explanation: "Observed storage generation differs from the capsule's bound generation; continuity is stale."
                    .to_owned(),
                continuity_established: false,
                citations: vec![EvidenceCitation {
                    id: report.capsule_id.clone(),
                    kind: "handoff_capsule".to_owned(),
                    uri: None,
                    revision: None,
                    timestamp: capsule_created_at.clone(),
                }],
            });
        }
    }
    report.stale_snapshot = stale_snapshot;

    if options.require_fresh && (snapshot_drifted || branch_changed || generation_changed) {
        return Err(DomainError::UnsatisfiedDegradedMode {
            message: "Capsule snapshot or scope branch/generation is stale and --require-fresh was set; refresh the capsule before resuming."
                .to_owned(),
            repair: Some(
                "ee handoff create --workspace . --out handoff-refresh.json --json".to_owned(),
            ),
        });
    }

    // Only project capsule evidence when there is no hard workspace/principal/time-cut conflict
    // and the capsule source kind is authorized. Never resurrect withdrawn or unauthorized items.
    let capsule_authorized = !hard_scope_conflict
        && !capsule_missing_scope
        && caller_scope.allows_source_kind(AuthorizedSourceKind::HandoffCapsule);
    let scope_stale = branch_changed || generation_changed || snapshot_drifted;

    if capsule_authorized {
        // Active focus (only if Focus is authorized and items remain admitted).
        if caller_scope.allows_source_kind(AuthorizedSourceKind::Focus)
            && let Some(mut active_focus) = capsule
                .get("active_focus")
                .cloned()
                .filter(|value| !value.is_null())
        {
            if let Some(items) = active_focus
                .get_mut("items")
                .and_then(serde_json::Value::as_array_mut)
            {
                items.retain(|entry| {
                    entry
                        .get("memoryId")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| {
                            caller_scope
                                .authorized_sources
                                .memory_ids
                                .as_ref()
                                .is_none_or(|allowed| allowed.contains(id))
                                && (!caller_scope
                                    .allows_source_kind(AuthorizedSourceKind::Memories)
                                    || live_capture.admitted_memory_ids.contains(id))
                        })
                });
                if !items.is_empty() {
                    for entry in items.iter() {
                        if let Some(memory_id) =
                            entry.get("memoryId").and_then(serde_json::Value::as_str)
                        {
                            let reason = entry
                                .get("reason")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("Included by passive focus state.");
                            report.selected_memories.push(SelectedMemory {
                                id: memory_id.to_owned(),
                                reason: format!("From active focus state: {reason}"),
                                confidence: if scope_stale {
                                    "stale".to_owned()
                                } else {
                                    "verified".to_owned()
                                },
                            });
                            ledger.observed.push(EvidenceEntry {
                                code: "observed_focus_memory".to_owned(),
                                source_kind: AuthorizedSourceKind::Focus.as_str().to_owned(),
                                summary: format!("Focused memory `{memory_id}` from capsule"),
                                explanation: "Authorized active focus memory still admitted within caller scope."
                                    .to_owned(),
                                continuity_established: !scope_stale,
                                citations: vec![EvidenceCitation {
                                    id: memory_id.to_owned(),
                                    kind: "memory".to_owned(),
                                    uri: None,
                                    revision: None,
                                    timestamp: capsule_created_at.clone(),
                                }],
                            });
                        }
                    }
                    report.active_focus = Some(active_focus);
                }
            }
        }

        // Task frame (only if TaskFrames authorized and frame passes caller scope).
        if caller_scope.allows_source_kind(AuthorizedSourceKind::TaskFrames) {
            let scoped_frame = match options.task_frame_id.as_deref() {
                Some(_) => read_scoped_handoff_task_frame(
                    &options.workspace,
                    options.task_frame_id.as_deref(),
                    caller_scope,
                )?
                .and_then(|frame| task_frame_json(&frame)),
                None => capsule
                    .get("task_frame")
                    .and_then(|value| serde_json::from_value::<TaskFrameRecord>(value.clone()).ok())
                    .filter(|frame| {
                        caller_scope.evaluate_task_frame(frame) == ScopeRecordDecision::Admitted
                    })
                    .and_then(|frame| task_frame_json(&frame)),
            };
            if let Some(frame_value) = scoped_frame {
                if let Some(frame_id) = frame_value.get("id").and_then(serde_json::Value::as_str) {
                    ledger.observed.push(EvidenceEntry {
                        code: "observed_task_frame".to_owned(),
                        source_kind: AuthorizedSourceKind::TaskFrames.as_str().to_owned(),
                        summary: format!("Passive task frame `{frame_id}` from capsule"),
                        explanation:
                            "Directly observed passive task frame verified against caller scope."
                                .to_owned(),
                        continuity_established: !scope_stale,
                        citations: vec![EvidenceCitation {
                            id: frame_id.to_owned(),
                            kind: "task_frame".to_owned(),
                            uri: None,
                            revision: None,
                            timestamp: frame_value
                                .get("updatedAt")
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned),
                        }],
                    });
                }
                add_task_frame_to_resume(&mut report, frame_value);
                // Filter any memory links carried by the task frame against live scope/withdrawals.
                report.selected_memories.retain(|selected| {
                    caller_scope
                        .authorized_sources
                        .memory_ids
                        .as_ref()
                        .is_none_or(|allowed| allowed.contains(&selected.id))
                        && (!caller_scope.allows_source_kind(AuthorizedSourceKind::Memories)
                            || live_capture.admitted_memory_ids.contains(&selected.id))
                });
            }
        }

        // Scoped memories / decisions / transcripts from live scoped resume (never resurrecting withdrawn items).
        if caller_scope.allows_source_kind(AuthorizedSourceKind::Memories) {
            for decision in &live_resume.open_loops.revisit_decisions {
                report.recent_decisions.push(format!(
                    "{}: {} -> {}",
                    decision.memory_id, decision.topic, decision.chosen
                ));
            }
            for session in &live_resume.sessions {
                let is_inferred = session.label.starts_with("inferred-");
                for item in &session.items {
                    if !report
                        .selected_memories
                        .iter()
                        .any(|existing| existing.id == item.memory_id)
                    {
                        report.selected_memories.push(SelectedMemory {
                            id: item.memory_id.clone(),
                            reason: if is_inferred {
                                format!(
                                    "Heuristically clustered in `{}` (not established continuity).",
                                    session.label
                                )
                            } else {
                                format!("Observed in explicit session `{}`.", session.label)
                            },
                            confidence: if scope_stale {
                                "stale".to_owned()
                            } else if is_inferred {
                                "inferred".to_owned()
                            } else {
                                "verified".to_owned()
                            },
                        });
                    }
                }
            }
        }
        if caller_scope.allows_source_kind(AuthorizedSourceKind::Transcripts) {
            for session in &live_resume.transcript_history.sessions {
                for item in &session.items {
                    report.artifact_pointers.push(ArtifactPointer {
                        id: item.evidence_id.clone(),
                        path: None,
                        description: format!(
                            "Admitted transcript span in session {} (lines {}..={}).",
                            session.session_id, item.start_line, item.end_line
                        ),
                    });
                }
            }
        }

        // Merge live scoped ledger entries (observed, inferred, conflicting, missing).
        for mut entry in live_resume.evidence_ledger.observed {
            if scope_stale {
                entry.continuity_established = false;
            }
            ledger.observed.push(entry);
        }
        ledger.inferred.extend(live_resume.evidence_ledger.inferred);
        ledger
            .conflicting
            .extend(live_resume.evidence_ledger.conflicting);
        for missing in live_resume.evidence_ledger.missing {
            if missing.code != "scope_empty" {
                ledger.missing.push(missing);
            }
        }
    }

    // Determine exact ContinuityState for handoff resume.
    let has_any_evidence = !ledger.observed.is_empty()
        || !ledger.inferred.is_empty()
        || !ledger.conflicting.is_empty();
    let continuity_state = if hard_scope_conflict {
        ContinuityState::Conflicting
    } else if (!live_capture.store_initialized || !live_capture.workspace_initialized)
        && !has_any_evidence
    {
        if !ledger.missing.iter().any(|entry| {
            entry.code == "store_uninitialized" || entry.code == "workspace_uninitialized"
        }) {
            ledger.missing.push(EvidenceEntry {
                code: if !live_capture.store_initialized {
                    "store_uninitialized".to_owned()
                } else {
                    "workspace_uninitialized".to_owned()
                },
                source_kind: "workspace_scope".to_owned(),
                summary: "Addressed workspace store is not initialized".to_owned(),
                explanation:
                    "Workspace database is missing or uninitialized; no continuity fabricated."
                        .to_owned(),
                continuity_established: false,
                citations: Vec::new(),
            });
        }
        ContinuityState::Missing
    } else if branch_changed || live_resume.continuity_state == ContinuityState::Stale {
        ContinuityState::Stale
    } else if capsule_missing_scope
        || (!has_any_evidence && live_resume.continuity_state == ContinuityState::Unknown)
    {
        ContinuityState::Unknown
    } else if generation_changed || snapshot_drifted {
        ContinuityState::Stale
    } else if !ledger.conflicting.is_empty() {
        ContinuityState::Conflicting
    } else if !ledger.observed.is_empty() {
        ContinuityState::Observed
    } else if !ledger.inferred.is_empty() {
        ContinuityState::InferredOnly
    } else {
        ledger.missing.push(EvidenceEntry {
            code: "scope_empty".to_owned(),
            source_kind: "workspace_scope".to_owned(),
            summary: "No matching evidence within the active handoff scope".to_owned(),
            explanation: "Initialized workspace and capsule contain zero admissible records within the active evidence scope."
                .to_owned(),
            continuity_established: false,
            citations: Vec::new(),
        });
        ContinuityState::Empty
    };

    ledger.continuity_state = continuity_state;
    ledger.canonicalize();

    report.selected_memories.sort_by(|left, right| {
        left.id
            .cmp(&right.id)
            .then_with(|| left.confidence.cmp(&right.confidence))
            .then_with(|| left.reason.cmp(&right.reason))
    });
    report.recent_decisions.sort();
    report.recent_decisions.dedup();
    report
        .artifact_pointers
        .sort_by(|left, right| left.id.cmp(&right.id));

    let scope_enforcement = ScopeEnforcementSummary::from_scope(
        caller_scope,
        false,
        0,
        ctx.observed_branch,
        live_capture.observed_generation,
        branch_changed,
        generation_changed,
    );
    report.evidence_scope = Some(caller_scope.clone());
    report.continuity_state = Some(continuity_state);
    report.evidence_ledger = Some(ledger);
    report.scope_enforcement = Some(scope_enforcement);

    if options.include_prompt_fragment {
        report.prompt_fragment = Some(render_resume_prompt_fragment(&report));
    }

    Ok(report)
}

fn compute_scoped_stale_snapshot(
    capsule: &serde_json::Value,
    live_capture: &ScopedMemoryCapture,
    computed_at: &str,
) -> Option<StaleSnapshot> {
    let captured = capsule
        .get("workspace_state_hash")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    let captured_at = capsule
        .get("memory_snapshot")
        .and_then(|value| value.get("captured_at"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| {
            capsule
                .get("created_at")
                .and_then(serde_json::Value::as_str)
        })
        .map(str::to_owned);
    let captured_snapshot = capsule
        .get("memory_snapshot")
        .and_then(|value| serde_json::from_value::<CapsuleMemorySnapshot>(value.clone()).ok());
    let current = live_capture.state_hash.clone();
    let current_snapshot = live_capture.snapshot.as_ref();

    if captured.is_none()
        && current.is_none()
        && captured_snapshot.is_none()
        && current_snapshot.is_none()
    {
        return None;
    }

    let hash_drift_detected = captured != current;
    let source_became_unavailable = (captured.is_some() || captured_snapshot.is_some())
        && current.is_none()
        && current_snapshot.is_none();
    let captured_at_time = captured_at.as_deref().and_then(parse_rfc3339_utc);
    let computed_at_time = parse_rfc3339_utc(computed_at);

    let memories_added_since = match (
        captured_snapshot.as_ref(),
        current_snapshot,
        captured_at_time.as_ref(),
    ) {
        (Some(_), Some(snapshot), Some(captured_at)) => Some(
            snapshot
                .memories
                .iter()
                .filter(|memory| {
                    parse_rfc3339_utc(&memory.created_at)
                        .is_some_and(|created_at| &created_at > captured_at)
                })
                .count()
                .try_into()
                .unwrap_or(u64::MAX),
        ),
        _ => None,
    };

    let memories_expired_since = match (
        captured_snapshot.as_ref(),
        current_snapshot,
        captured_at_time.as_ref(),
        computed_at_time.as_ref(),
    ) {
        (Some(captured_snapshot), Some(current_snapshot), Some(captured_at), Some(computed_at)) => {
            let captured_by_key = snapshot_by_key(captured_snapshot);
            Some(
                current_snapshot
                    .memories
                    .iter()
                    .filter(|memory| captured_by_key.contains_key(&snapshot_key(memory)))
                    .filter(|memory| {
                        memory.valid_to.as_deref().is_some_and(|valid_to| {
                            parse_rfc3339_utc(valid_to).is_some_and(|valid_to| {
                                &valid_to > captured_at && &valid_to <= computed_at
                            })
                        })
                    })
                    .count()
                    .try_into()
                    .unwrap_or(u64::MAX),
            )
        }
        _ => None,
    };

    let memories_revised_since = match (captured_snapshot.as_ref(), current_snapshot) {
        (Some(captured_snapshot), Some(current_snapshot)) => {
            let current_by_key = snapshot_by_key(current_snapshot);
            Some(
                captured_snapshot
                    .memories
                    .iter()
                    .filter(|captured_memory| {
                        current_by_key
                            .get(&snapshot_key(captured_memory))
                            .is_some_and(|current_memory| {
                                current_memory.content_hash != captured_memory.content_hash
                            })
                    })
                    .count()
                    .try_into()
                    .unwrap_or(u64::MAX),
            )
        }
        _ => None,
    };

    let content_drift_score = match (
        captured_snapshot.as_ref(),
        current_snapshot,
        captured_at_time.as_ref(),
        computed_at_time.as_ref(),
    ) {
        (Some(captured_snapshot), Some(current_snapshot), Some(captured_at), Some(computed_at)) => {
            Some(snapshot_content_drift_score(
                captured_snapshot,
                captured_at,
                current_snapshot,
                computed_at,
            ))
        }
        _ => None,
    };

    let measured_drift_detected = memories_added_since.is_some_and(|count| count > 0)
        || memories_expired_since.is_some_and(|count| count > 0)
        || memories_revised_since.is_some_and(|count| count > 0)
        || content_drift_score.is_some_and(|score| score > 0.0);
    let drift_detected =
        hash_drift_detected || measured_drift_detected || source_became_unavailable;
    let mut repair_hints = Vec::new();
    if drift_detected {
        repair_hints.push(
            "Refresh: ee handoff create --workspace . --out handoff-refresh.json --json".to_owned(),
        );
    }

    Some(StaleSnapshot {
        computed_at: computed_at.to_owned(),
        captured_state_hash: captured,
        current_state_hash: current,
        drift_detected,
        memories_added_since,
        memories_expired_since,
        memories_revised_since,
        content_drift_score,
        repair_hints,
    })
}

fn record_scoped_insecure_load_audit(
    database_path: &Path,
    capsule_path: &Path,
    capsule_bytes: &str,
    capsule_id: &str,
) -> Result<String, DomainError> {
    let conn = open_handoff_audit_connection(database_path, "insecure HMAC bypass")?;
    let audit_id = crate::db::generate_audit_id();
    let details = serde_json::json!({
        "schema": "ee.audit.handoff_insecure_load.v1",
        "severity": "critical",
        "capsulePath": capsule_path.display().to_string(),
        "capsuleSha256": format!("sha256:{}", sha256_hex(capsule_bytes.as_bytes())),
        "capsuleId": capsule_id,
        "reason": "caller passed --insecure-skip-hmac",
        "secretMaterialLogged": false,
    });
    let input = crate::db::CreateAuditInput {
        workspace_id: None,
        actor: Some("ee handoff resume".to_owned()),
        action: crate::db::audit_actions::HANDOFF_INSECURE_LOAD.to_owned(),
        target_type: Some("handoff_capsule".to_owned()),
        target_id: Some(capsule_id.to_owned()),
        details: Some(details.to_string()),
    };
    conn.insert_audit(&audit_id, &input).map_err(|error| {
        handoff_audit_storage_error(
            "record insecure HMAC bypass audit",
            database_path,
            error.to_string(),
        )
    })?;
    Ok(audit_id)
}
