//! A resume bundle is one source snapshot, not a sequence of current reads.
//!
//! Session tags, open-loop labels and canonical decision fields must agree with
//! the admitted memory bodies. A concurrent writer may commit while we read,
//! but its changes belong to the next resume, never half of this one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use chrono::{DateTime, Utc};

use super::{
    ExplicitConflictEdge, RESUME_STORAGE_PAGE_SIZE, ResumeAdmissionBoundary, ResumeOptions,
    ScopedResumeOptions, load_decision_typed_fields,
};
use crate::core::evidence_scope::{AuthorizedSourceKind, EvidenceScope, ScopeRecordDecision};
use crate::db::{DbConnection, MemoryLinkRelation, StoredMemory};
use crate::models::DomainError;

pub(super) struct ResumeState {
    pub(super) workspace_id: String,
    pub(super) workspace_initialized: bool,
    pub(super) observed_generation: Option<u64>,
    pub(super) all_live: Vec<StoredMemory>,
    pub(super) tags: BTreeMap<String, Vec<String>>,
    pub(super) typed_decision_fields: BTreeMap<String, String>,
    pub(super) transcript_history: super::ResumeTranscriptHistory,
    pub(super) conflict_edges: Vec<ExplicitConflictEdge>,
    pub(super) evidence_withdrawn: bool,
    pub(super) saw_prior_branch_evidence: bool,
}

pub(super) fn load(
    connection: &DbConnection,
    options: &ResumeOptions<'_>,
    canonical_workspace: &Path,
    now: DateTime<Utc>,
) -> Result<ResumeState, DomainError> {
    load_with_boundary(connection, options, canonical_workspace, now, || Ok(()))
}

// The boundary permits deterministic real-writer interleavings in tests,
// following ask's corpus loader. Production supplies a no-op, not a mock store.
fn load_with_boundary(
    connection: &DbConnection,
    options: &ResumeOptions<'_>,
    canonical_workspace: &Path,
    now: DateTime<Utc>,
    after_memories: impl FnOnce() -> Result<(), DomainError>,
) -> Result<ResumeState, DomainError> {
    let snapshot = ResumeReadSnapshot::begin(connection)?;
    if connection
        .needs_migration()
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to inspect addressed workspace schema: {error}"),
            repair: Some("ee doctor --workspace . --json".to_owned()),
        })?
    {
        return Err(DomainError::MigrationRequired {
            message: "The addressed workspace database requires migration before resume."
                .to_owned(),
            repair: Some("ee migrate run --workspace . --json".to_owned()),
        });
    }
    let workspace_row = crate::core::workspace::addressed_workspace_row(
        connection,
        options.workspace_path,
        options.database_path,
    )?;
    let workspace_initialized = workspace_row.is_some();
    let workspace_id = workspace_row.map_or_else(
        || crate::core::workspace::stable_workspace_id(canonical_workspace),
        |row| row.id,
    );
    let observed_generation =
        connection
            .get_workspace_generation(&workspace_id)
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to inspect workspace generation for resume: {error}"),
                repair: Some("ee doctor --workspace . --json".to_owned()),
            })?;
    let mut current_memories = connection
        .list_recent_current_memories_for_retrieval(
            &workspace_id,
            // The storage query derives its own canonical validity bound.
            // Keep fractional precision for created_at/updated_at: a fresh
            // row must not disappear for the rest of the current second.
            &crate::core::memory::normalize_row_timestamp(now),
            u32::MAX,
        )
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list current resume memories: {error}"),
            repair: Some("ee doctor --workspace . --json".to_owned()),
        })?;
    after_memories()?;
    // A populated body is not proof of reveal. Resolve the actual seal in the
    // same snapshot before loading session tags or typed decision payloads;
    // otherwise a sealed decision can reappear as queued work or a revisit.
    // One workspace read replaces per-memory seal lookups, and the ordinary
    // empty-store path does not need an authority read at all.
    let mut sealed_or_held_removed = false;
    if !current_memories.is_empty() {
        let closed: BTreeSet<_> = crate::core::memory_lifecycle::load_memory_seals_for_admission(
            connection,
            &workspace_id,
        )
        .map_err(|_| DomainError::Storage {
            message: "Could not verify resume memory seals; bundle withheld".to_owned(),
            repair: Some("ee doctor --workspace . --json".to_owned()),
        })?
        .into_iter()
        .filter(|(_, seal)| seal.is_sealed())
        .map(|(memory_id, _)| memory_id)
        .collect();
        // Share the cache read across the bundle. Keep unavailable bodies
        // out of session grouping, tag lookup and decision sidecars alike.
        let mut bodies = crate::mesh::team::TeamBodyVisibility::default();
        let before_len = current_memories.len();
        current_memories
            .retain(|memory| !closed.contains(&memory.id) && bodies.allows(connection, memory));
        if current_memories.len() < before_len {
            sealed_or_held_removed = true;
        }
    }
    // The same current review hold enforced by search/ask must also apply to
    // the session bundle. Remove held identities before reading tags, typed
    // decisions or linked transcript history so none can reintroduce them as
    // queued work, staleness hints, counts or source evidence.
    let held = crate::core::memory_lifecycle::pending_memory_review_ids(
        connection,
        &workspace_id,
        &current_memories
            .iter()
            .map(|memory| memory.id.as_str())
            .collect::<Vec<_>>(),
    )
    .map_err(|_| DomainError::Storage {
        message: "Could not verify resume memory review authority; bundle withheld".to_owned(),
        repair: Some("ee doctor --workspace . --json".to_owned()),
    })?;
    if !held.is_empty() {
        sealed_or_held_removed = true;
    }
    current_memories.retain(|memory| !held.contains(&memory.id));
    let ids: Vec<&str> = current_memories
        .iter()
        .map(|memory| memory.id.as_str())
        .collect();
    let mut tags = BTreeMap::new();
    if ids.len() <= RESUME_STORAGE_PAGE_SIZE {
        for page in ids.chunks(RESUME_STORAGE_PAGE_SIZE) {
            let page_tags = connection
                .get_memory_tags_batch(page)
                .map_err(|error| DomainError::Storage {
                    message: format!(
                        "Failed to load memory tags required for resume session grouping, open-loop detection, and staleness: {error}"
                    ),
                    repair: Some(
                        "Run `ee doctor --workspace . --json`, repair the reported storage failure, then retry `ee resume`."
                            .to_owned(),
                    ),
                })?;
            tags.extend(page_tags);
        }
    } else {
        let id_set: BTreeSet<&str> = ids.iter().copied().collect();
        let rows = connection
            .query(
                "SELECT mt.memory_id, mt.tag FROM memory_tags mt JOIN memories m ON mt.memory_id = m.id WHERE m.workspace_id = ?1 AND m.tombstoned_at IS NULL ORDER BY mt.memory_id ASC, mt.tag ASC",
                &[sqlmodel_core::Value::Text(workspace_id.clone())],
            )
            .map_err(|error| DomainError::Storage {
                message: format!(
                    "Failed to load memory tags required for resume session grouping, open-loop detection, and staleness: {error}"
                ),
                repair: Some(
                    "Run `ee doctor --workspace . --json`, repair the reported storage failure, then retry `ee resume`."
                        .to_owned(),
                ),
            })?;
        for row in &rows {
            let (Some(memory_id), Some(tag)) = (
                row.get(0).and_then(sqlmodel_core::Value::as_str),
                row.get(1).and_then(sqlmodel_core::Value::as_str),
            ) else {
                return Err(DomainError::Storage {
                    message: "Failed to load memory tags required for resume session grouping, open-loop detection, and staleness: malformed memory_tags row".to_owned(),
                    repair: Some(
                        "Run `ee doctor --workspace . --json`, repair the reported storage failure, then retry `ee resume`."
                            .to_owned(),
                    ),
                });
            };
            if id_set.contains(memory_id) {
                tags.entry(memory_id.to_owned())
                    .or_insert_with(Vec::new)
                    .push(tag.to_owned());
            }
        }
    }

    // Apply the ordinary workspace-scope and public-content admission rules
    // only after the one batched tag read. The exact sealed placeholder and
    // secret-bearing bodies fail closed; tags and provenance remain eligible
    // for field-level public redaction during projection. This deliberately
    // performs no per-memory storage lookup.
    let admission =
        ResumeAdmissionBoundary::for_bound_workspace(canonical_workspace, workspace_id.clone());
    let all_live: Vec<StoredMemory> = current_memories
        .into_iter()
        .filter_map(|memory| {
            let memory_tags = tags.get(&memory.id).map(Vec::as_slice).unwrap_or_default();
            admission.admit(memory, memory_tags)
        })
        .collect();

    let typed_decision_fields = load_decision_typed_fields(connection, &all_live)?;
    let transcript_history =
        super::transcripts::load(connection, &workspace_id, &all_live, options.sessions)?;
    let conflict_edges = load_contradiction_edges(connection, &all_live)?;
    let evidence_withdrawn =
        detect_scoped_withdrawals(connection, &workspace_id, None, sealed_or_held_removed)?;
    snapshot.finish()?;
    Ok(ResumeState {
        workspace_id,
        workspace_initialized,
        observed_generation,
        all_live,
        tags,
        typed_decision_fields,
        transcript_history,
        conflict_edges,
        evidence_withdrawn,
        saw_prior_branch_evidence: false,
    })
}

pub(super) fn load_scoped(
    connection: &DbConnection,
    options: &ScopedResumeOptions<'_>,
) -> Result<ResumeState, DomainError> {
    let scope = &options.evidence_scope;
    let snapshot = ResumeReadSnapshot::begin(connection)?;
    if connection
        .needs_migration()
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to inspect addressed workspace schema: {error}"),
            repair: Some("ee doctor --workspace . --json".to_owned()),
        })?
    {
        return Err(DomainError::MigrationRequired {
            message: "The addressed workspace database requires migration before resume."
                .to_owned(),
            repair: Some("ee migrate run --workspace . --json".to_owned()),
        });
    }
    let workspace_id = scope.workspace_id.clone();
    let workspace_row =
        connection
            .get_workspace(&workspace_id)
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to inspect addressed workspace binding: {error}"),
                repair: Some("ee doctor --workspace . --json".to_owned()),
            })?;
    if workspace_row.is_none() {
        snapshot.finish()?;
        return Ok(ResumeState {
            workspace_id,
            workspace_initialized: false,
            observed_generation: options.observed_generation,
            all_live: Vec::new(),
            tags: BTreeMap::new(),
            typed_decision_fields: BTreeMap::new(),
            transcript_history: super::ResumeTranscriptHistory::default(),
            conflict_edges: Vec::new(),
            evidence_withdrawn: false,
            saw_prior_branch_evidence: false,
        });
    }
    let observed_generation = match options.observed_generation {
        Some(generation) => Some(generation),
        None => connection
            .get_workspace_generation(&workspace_id)
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to inspect workspace generation for resume: {error}"),
                repair: Some("ee doctor --workspace . --json".to_owned()),
            })?,
    };

    let now = scope.time_cut.as_of;
    let mut tags = BTreeMap::new();
    let mut all_live = Vec::new();
    let mut typed_decision_fields = BTreeMap::new();
    let mut conflict_edges = Vec::new();
    let mut sealed_or_held_removed = false;
    let mut saw_prior_branch_evidence = false;

    if scope.allows_source_kind(AuthorizedSourceKind::Memories) {
        let mut current_memories = connection
            .list_recent_current_memories_for_retrieval(
                &workspace_id,
                &crate::core::memory::normalize_row_timestamp(now),
                u32::MAX,
            )
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to list current resume memories: {error}"),
                repair: Some("ee doctor --workspace . --json".to_owned()),
            })?;
        if !current_memories.is_empty() {
            let closed: BTreeSet<_> =
                crate::core::memory_lifecycle::load_memory_seals_for_admission(
                    connection,
                    &workspace_id,
                )
                .map_err(|_| DomainError::Storage {
                    message: "Could not verify resume memory seals; bundle withheld".to_owned(),
                    repair: Some("ee doctor --workspace . --json".to_owned()),
                })?
                .into_iter()
                .filter(|(_, seal)| seal.is_sealed())
                .map(|(memory_id, _)| memory_id)
                .collect();
            let mut bodies = crate::mesh::team::TeamBodyVisibility::default();
            for memory in &current_memories {
                let hidden = closed.contains(&memory.id) || !bodies.allows(connection, memory);
                if hidden
                    && scope
                        .authorized_sources
                        .memory_ids
                        .as_ref()
                        .is_none_or(|allowed| allowed.contains(&memory.id))
                {
                    sealed_or_held_removed = true;
                }
            }
            current_memories
                .retain(|memory| !closed.contains(&memory.id) && bodies.allows(connection, memory));
        }
        let held = crate::core::memory_lifecycle::pending_memory_review_ids(
            connection,
            &workspace_id,
            &current_memories
                .iter()
                .map(|memory| memory.id.as_str())
                .collect::<Vec<_>>(),
        )
        .map_err(|_| DomainError::Storage {
            message: "Could not verify resume memory review authority; bundle withheld".to_owned(),
            repair: Some("ee doctor --workspace . --json".to_owned()),
        })?;
        if held.iter().any(|memory_id| {
            scope
                .authorized_sources
                .memory_ids
                .as_ref()
                .is_none_or(|allowed| allowed.contains(memory_id))
        }) {
            sealed_or_held_removed = true;
        }
        current_memories.retain(|memory| !held.contains(&memory.id));

        let ids: Vec<&str> = current_memories
            .iter()
            .map(|memory| memory.id.as_str())
            .collect();
        if ids.len() <= RESUME_STORAGE_PAGE_SIZE {
            for page in ids.chunks(RESUME_STORAGE_PAGE_SIZE) {
                let page_tags = connection
                    .get_memory_tags_batch(page)
                    .map_err(|error| DomainError::Storage {
                        message: format!(
                            "Failed to load memory tags required for resume session grouping, open-loop detection, and staleness: {error}"
                        ),
                        repair: Some(
                            "Run `ee doctor --workspace . --json`, repair the reported storage failure, then retry `ee resume`."
                                .to_owned(),
                        ),
                    })?;
                tags.extend(page_tags);
            }
        } else {
            let id_set: BTreeSet<&str> = ids.iter().copied().collect();
            let rows = connection
                .query(
                    "SELECT mt.memory_id, mt.tag FROM memory_tags mt JOIN memories m ON mt.memory_id = m.id WHERE m.workspace_id = ?1 AND m.tombstoned_at IS NULL ORDER BY mt.memory_id ASC, mt.tag ASC",
                    &[sqlmodel_core::Value::Text(workspace_id.clone())],
                )
                .map_err(|error| DomainError::Storage {
                    message: format!(
                        "Failed to load memory tags required for resume session grouping, open-loop detection, and staleness: {error}"
                    ),
                    repair: Some(
                        "Run `ee doctor --workspace . --json`, repair the reported storage failure, then retry `ee resume`."
                            .to_owned(),
                    ),
                })?;
            for row in &rows {
                let (Some(memory_id), Some(tag)) = (
                    row.get(0).and_then(sqlmodel_core::Value::as_str),
                    row.get(1).and_then(sqlmodel_core::Value::as_str),
                ) else {
                    return Err(DomainError::Storage {
                        message: "Failed to load memory tags required for resume session grouping, open-loop detection, and staleness: malformed memory_tags row".to_owned(),
                        repair: Some(
                            "Run `ee doctor --workspace . --json`, repair the reported storage failure, then retry `ee resume`."
                                .to_owned(),
                        ),
                    });
                };
                if id_set.contains(memory_id) {
                    tags.entry(memory_id.to_owned())
                        .or_insert_with(Vec::new)
                        .push(tag.to_owned());
                }
            }
        }
        for memory_tags in tags.values_mut() {
            memory_tags.sort();
            memory_tags.dedup();
        }

        let admission = ResumeAdmissionBoundary::for_evidence_scope(scope);
        for memory in current_memories {
            let memory_tags: &[String] = match tags.get(&memory.id) {
                Some(entries) => entries.as_slice(),
                None => &[],
            };
            match scope.evaluate_memory(&memory, memory_tags) {
                ScopeRecordDecision::Admitted => {
                    if let Some(admitted) = admission.admit(memory, memory_tags) {
                        all_live.push(admitted);
                    }
                }
                ScopeRecordDecision::OutOfBranch => {
                    saw_prior_branch_evidence = true;
                }
                ScopeRecordDecision::OutOfGeneration | ScopeRecordDecision::Denied => {}
            }
        }
        // Keep only tags belonging to admitted in-scope memories so excluded
        // rows can never participate in downstream projections or staleness.
        let admitted_ids: BTreeSet<String> =
            all_live.iter().map(|memory| memory.id.clone()).collect();
        tags.retain(|memory_id, _| admitted_ids.contains(memory_id));
        typed_decision_fields = load_decision_typed_fields(connection, &all_live)?;
        conflict_edges = load_contradiction_edges(connection, &all_live)?;
    }

    let scoped_transcripts = super::transcripts::load_scoped(
        connection,
        &workspace_id,
        &all_live,
        options.sessions,
        scope,
    )?;
    saw_prior_branch_evidence |= scoped_transcripts.saw_prior_branch_session;

    let evidence_withdrawn = detect_scoped_withdrawals(
        connection,
        &workspace_id,
        Some(scope),
        sealed_or_held_removed,
    )?;

    snapshot.finish()?;
    Ok(ResumeState {
        workspace_id,
        workspace_initialized: true,
        observed_generation,
        all_live,
        tags,
        typed_decision_fields,
        transcript_history: scoped_transcripts.history,
        conflict_edges,
        evidence_withdrawn,
        saw_prior_branch_evidence,
    })
}

fn load_contradiction_edges(
    connection: &DbConnection,
    all_live: &[StoredMemory],
) -> Result<Vec<ExplicitConflictEdge>, DomainError> {
    let admitted_ids: BTreeSet<&str> = all_live.iter().map(|memory| memory.id.as_str()).collect();
    let ordered_ids: Vec<&str> = admitted_ids.iter().copied().collect();
    let mut pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let has_memory_links = if ordered_ids.len() >= 2 {
        !connection
            .query(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'memory_links' LIMIT 1",
                &[],
            )
            .map_err(|error| {
                super::resume_storage_error(format!(
                    "Failed to inspect memory_links schema for resume: {error}"
                ))
            })?
            .is_empty()
    } else {
        false
    };
    if has_memory_links {
        for page in ordered_ids.chunks(RESUME_STORAGE_PAGE_SIZE) {
            let links = connection
                .list_memory_links_for_memories(page, Some(MemoryLinkRelation::Contradicts))
                .map_err(|error| {
                    super::resume_storage_error(format!(
                        "Failed to load explicit memory contradiction links for resume: {error}"
                    ))
                })?;
            for link in links {
                if !admitted_ids.contains(link.src_memory_id.as_str())
                    || !admitted_ids.contains(link.dst_memory_id.as_str())
                    || link.src_memory_id == link.dst_memory_id
                {
                    continue;
                }
                let pair = if link.src_memory_id <= link.dst_memory_id {
                    (link.src_memory_id, link.dst_memory_id)
                } else {
                    (link.dst_memory_id, link.src_memory_id)
                };
                pairs.insert(pair);
            }
        }
    }
    Ok(pairs
        .into_iter()
        .map(|(memory_a, memory_b)| ExplicitConflictEdge {
            memory_a,
            memory_b,
            reason: "explicit_contradicts_link".to_owned(),
        })
        .collect())
}

fn detect_scoped_withdrawals(
    connection: &DbConnection,
    workspace_id: &str,
    scope: Option<&EvidenceScope>,
    sealed_or_held_removed: bool,
) -> Result<bool, DomainError> {
    if sealed_or_held_removed {
        return Ok(true);
    }
    let check_transcripts =
        scope.is_none_or(|scope| scope.allows_source_kind(AuthorizedSourceKind::Transcripts));
    if check_transcripts {
        if connection.session_exclusions_available().map_err(|error| {
            super::resume_storage_error(format!(
                "Failed to inspect session exclusion state for resume: {error}"
            ))
        })? {
            let active_exclusions = connection
                .active_session_exclusions_for_workspace(workspace_id)
                .map_err(|error| {
                    super::resume_storage_error(format!(
                        "Failed to inspect session exclusions for resume: {error}"
                    ))
                })?;
            let matched = match scope.and_then(|s| s.authorized_sources.session_ids.as_ref()) {
                Some(allowed_sessions) => allowed_sessions
                    .iter()
                    .any(|session_id| active_exclusions.contains_session_id(session_id)),
                None => !active_exclusions.is_empty(),
            };
            if matched {
                return Ok(true);
            }
        }
        let denied_rows = connection
            .query(
                "SELECT id, session_id FROM evidence_spans WHERE workspace_id = ?1 AND (search_eligibility = 'denied' OR pack_eligibility = 'denied') LIMIT 256",
                &[sqlmodel_core::Value::Text(workspace_id.to_owned())],
            )
            .map_err(|error| {
                super::resume_storage_error(format!(
                    "Failed to inspect withdrawn evidence state for resume: {error}"
                ))
            })?;
        for row in denied_rows {
            let (Some(evidence_id), Some(session_id)) = (
                row.get(0).and_then(sqlmodel_core::Value::as_str),
                row.get(1).and_then(sqlmodel_core::Value::as_str),
            ) else {
                continue;
            };
            let session_ok = scope
                .and_then(|s| s.authorized_sources.session_ids.as_ref())
                .is_none_or(|allowed| allowed.contains(session_id));
            let evidence_ok = scope
                .and_then(|s| s.authorized_sources.evidence_ids.as_ref())
                .is_none_or(|allowed| allowed.contains(evidence_id));
            if session_ok && evidence_ok {
                return Ok(true);
            }
        }
    }

    let check_memories =
        scope.is_none_or(|scope| scope.allows_source_kind(AuthorizedSourceKind::Memories));
    if check_memories {
        let tombstoned_rows = connection
            .query(
                "SELECT id FROM memories WHERE workspace_id = ?1 AND tombstoned_at IS NOT NULL LIMIT 256",
                &[sqlmodel_core::Value::Text(workspace_id.to_owned())],
            )
            .map_err(|error| {
                super::resume_storage_error(format!(
                    "Failed to inspect tombstoned memory state for resume: {error}"
                ))
            })?;
        let allowed_memories = scope.and_then(|s| s.authorized_sources.memory_ids.as_ref());
        let allowed_sessions = scope.and_then(|s| s.authorized_sources.session_ids.as_ref());
        if !tombstoned_rows.is_empty() {
            if allowed_memories.is_none() && allowed_sessions.is_none() {
                return Ok(true);
            }
            let tombstoned_ids: Vec<String> = tombstoned_rows
                .iter()
                .filter_map(|row| row.get(0).and_then(sqlmodel_core::Value::as_str))
                .map(str::to_owned)
                .collect();
            if let Some(allowed) = allowed_memories
                && tombstoned_ids.iter().any(|id| allowed.contains(id))
            {
                return Ok(true);
            }
            if let Some(allowed_sessions) = allowed_sessions {
                let id_refs: Vec<&str> = tombstoned_ids.iter().map(String::as_str).collect();
                let tomb_tags = connection
                    .get_memory_tags_batch(&id_refs)
                    .map_err(|error| {
                        super::resume_storage_error(format!(
                            "Failed to inspect tombstoned memory session tags for resume: {error}"
                        ))
                    })?;
                if tomb_tags.values().any(|tag_list| {
                    tag_list
                        .iter()
                        .any(|tag| tag.starts_with("session-") && allowed_sessions.contains(tag))
                }) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

/// Own only a transaction whose BEGIN succeeded. A nested begin must not
/// release someone else's transaction; errors and unwinding release ours.
struct ResumeReadSnapshot<'a> {
    connection: &'a DbConnection,
    active: bool,
}

impl<'a> ResumeReadSnapshot<'a> {
    fn begin(connection: &'a DbConnection) -> Result<Self, DomainError> {
        connection
            .begin_read_snapshot()
            .map_err(|_| snapshot_error("begin"))?;
        Ok(Self {
            connection,
            active: true,
        })
    }

    fn finish(mut self) -> Result<(), DomainError> {
        self.connection
            .commit_read_snapshot()
            .map_err(|_| snapshot_error("finish"))?;
        self.active = false;
        Ok(())
    }
}

impl Drop for ResumeReadSnapshot<'_> {
    fn drop(&mut self) {
        if self.active && self.connection.rollback_read_snapshot().is_err() {
            tracing::error!(
                target: "ee::core::resume::snapshot",
                "failed to release resume read snapshot"
            );
        }
    }
}

fn snapshot_error(stage: &str) -> DomainError {
    DomainError::Storage {
        message: format!("Could not {stage} a coherent resume snapshot; bundle withheld"),
        repair: Some(
            "Retry ee resume; use ee doctor --workspace . --json if the failure persists."
                .to_owned(),
        ),
    }
}

#[cfg(test)]
#[path = "resume_snapshot_tests.rs"]
mod tests;

#[cfg(test)]
mod seal_authority_tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::db::{CreateMemoryInput, CreateWorkspaceInput};
    use std::path::PathBuf;

    const SEALED: &str = "mem_00000000000000000000000061";
    const PUBLIC: &str = "mem_00000000000000000000000062";
    const TIME: &str = "2026-08-09T10:00:00Z";
    const PRIVATE_BODY: &str = "Topic: Private launch\nChosen: reserved choice";

    struct Fixture {
        _root: tempfile::TempDir,
        workspace: PathBuf,
        database: PathBuf,
        workspace_id: String,
        writer: DbConnection,
        reader: DbConnection,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let workspace = root.path().join("workspace");
            std::fs::create_dir_all(workspace.join(".ee")).unwrap();
            let workspace = workspace.canonicalize().unwrap();
            let database = workspace.join(".ee/ee.db");
            let writer = DbConnection::open_file(&database).unwrap();
            writer.migrate().unwrap();
            let workspace_id = crate::core::workspace::stable_workspace_id(&workspace);
            writer
                .insert_workspace(
                    &workspace_id,
                    &CreateWorkspaceInput {
                        path: workspace.to_string_lossy().into_owned(),
                        name: None,
                    },
                )
                .unwrap();
            let reader = DbConnection::open_file_read_only(&database).unwrap();
            let fixture = Self {
                _root: root,
                workspace,
                database,
                workspace_id,
                writer,
                reader,
            };
            fixture.seed(SEALED, PRIVATE_BODY, true);
            fixture
        }

        fn seed(&self, id: &str, body: &str, decision: bool) {
            self.writer
                .insert_memory(
                    id,
                    &CreateMemoryInput {
                        workspace_id: self.workspace_id.clone(),
                        level: "episodic".to_owned(),
                        kind: if decision { "decision" } else { "note" }.to_owned(),
                        content: body.to_owned(),
                        workflow_id: None,
                        confidence: 0.9,
                        utility: 0.5,
                        importance: 0.5,
                        provenance_uri: Some(format!("ee://memory/{id}")),
                        trust_class: "agent_assertion".to_owned(),
                        trust_subclass: None,
                        tags: if decision {
                            vec!["next".to_owned(), "session-reserved".to_owned()]
                        } else {
                            vec!["session-public".to_owned()]
                        },
                        valid_from: Some(TIME.to_owned()),
                        valid_to: None,
                    },
                )
                .unwrap();
            if decision {
                self.writer
                    .set_memory_typed_fields_json(
                        id,
                        Some(
                            &serde_json::json!({
                                "options": ["reserved choice", "alternative"],
                                "chosen": "reserved choice",
                                "rationale": "Private launch plan",
                                "revisit_by": "2026-08-11T00:00:00Z"
                            })
                            .to_string(),
                        ),
                    )
                    .unwrap();
            }
            self.writer
                .execute_raw(&format!(
                    "UPDATE memories SET created_at = '{TIME}', updated_at = '{TIME}' WHERE id = '{id}'"
                ))
                .unwrap();
        }

        fn options(&self) -> ResumeOptions<'_> {
            ResumeOptions {
                workspace_path: &self.workspace,
                database_path: &self.database,
                sessions: 3,
            }
        }

        fn seal(&self) {
            self.writer
                .insert_memory_seal(SEALED, &format!("blake3:{}", "a".repeat(64)), TIME)
                .unwrap();
        }

        fn reveal(&self) {
            assert!(self.writer.mark_memory_seal_revealed(SEALED, TIME).unwrap());
        }

        fn load(&self) -> ResumeState {
            load(
                &self.reader,
                &self.options(),
                &self.workspace,
                reference_time(),
            )
            .unwrap()
        }

        fn hold(&self, number: u32, workspace: &str, kind: &str) -> String {
            let id = format!("fq_{number:026}");
            self.writer
                .insert_feedback_quarantine(
                    &id,
                    &crate::db::CreateFeedbackQuarantineInput {
                        workspace_id: workspace.to_owned(),
                        source_id: "PRIVATE-RESUME-REVIEW-SOURCE".to_owned(),
                        target_type: kind.to_owned(),
                        target_id: SEALED.to_owned(),
                        signal: "harmful".to_owned(),
                        weight: 1.0,
                        source_type: "outcome_observed".to_owned(),
                        proposed_event_id: None,
                        recorded_at: TIME.to_owned(),
                        reason: "PRIVATE-RESUME-REVIEW-REASON".to_owned(),
                        event_reason: None,
                        evidence_json: None,
                        session_id: None,
                        raw_event_hash: format!("blake3:{}", "a".repeat(64)),
                    },
                )
                .unwrap();
            id
        }

        fn review(&self, id: &str, status: &str) {
            assert!(
                self.writer
                    .update_feedback_quarantine_status(id, status, Some("operator"), None)
                    .unwrap()
            );
        }
    }

    fn reference_time() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2030-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn assert_hidden(state: &ResumeState) {
        assert!(state.all_live.iter().all(|memory| memory.id != SEALED));
        assert!(!state.tags.contains_key(SEALED));
        assert!(!state.typed_decision_fields.contains_key(SEALED));
    }

    #[test]
    fn pending_peer_body_is_absent_from_sessions_and_decision_sidecars() {
        let fixture = Fixture::new();
        fixture.seed(PUBLIC, "Independent local note.", false);
        let event = "mesh_oevt_00000000000000000000000061";
        fixture
            .writer
            .execute(
                "UPDATE memories SET trust_class = 'peer_human_attested', provenance_uri = ?1 WHERE id = ?2",
                &[
                    sqlmodel_core::Value::Text(event.to_owned()),
                    sqlmodel_core::Value::Text(SEALED.to_owned()),
                ],
            )
            .unwrap();
        let mut cache = crate::db::UpsertMeshBodyCacheMetadataInput {
            workspace_id: fixture.workspace_id.clone(),
            body_cache_key: "body_resume_peer".to_owned(),
            origin_node_id: "node_resume_peer".to_owned(),
            origin_workspace_id: "wsp_resume_peer".to_owned(),
            logical_memory_id: SEALED.to_owned(),
            content_hash: "blake3:deadbeef".to_owned(),
            body_ref_json: Some(
                serde_json::json!({"originEventId": event, "localMemoryId": SEALED}).to_string(),
            ),
            preview_hash: None,
            size_bytes: Some(PRIVATE_BODY.len() as u64),
            cache_status: "available".to_owned(),
            local_body_hash: Some(crate::mesh::cache::blake3_content_hash(
                PRIVATE_BODY.as_bytes(),
            )),
            cached_at: Some(TIME.to_owned()),
            expires_at: None,
        };
        let publish = |row: &crate::db::UpsertMeshBodyCacheMetadataInput| {
            fixture.writer.upsert_mesh_body_cache_metadata(row).unwrap()
        };
        publish(&cache);
        let live = fixture.load();
        assert_eq!(live.all_live.len(), 2);
        assert!(live.typed_decision_fields.contains_key(SEALED));
        cache.cache_status = "invalidated_pending_purge".to_owned();
        publish(&cache);
        let withheld = fixture.load();
        assert_hidden(&withheld);
        assert_eq!(withheld.all_live.len(), 1);
        assert_eq!(withheld.all_live[0].id, PUBLIC);
        assert_eq!(
            fixture.writer.get_memory(SEALED).unwrap().unwrap().content,
            PRIVATE_BODY
        );
    }

    #[test]
    fn closed_seals_withhold_session_queue_and_typed_decision_projections() {
        let fixture = Fixture::new();
        fixture.seed(PUBLIC, "Completed release validation.", false);
        fixture.seal();
        let before = fixture.writer.get_memory(SEALED).unwrap().unwrap();
        assert_eq!(
            before.content, PRIVATE_BODY,
            "exercise a non-placeholder body"
        );
        let audits = fixture.writer.count_table_rows("audit_log").unwrap();
        let state = fixture.load();
        assert_hidden(&state);
        assert_eq!(state.all_live.len(), 1);
        assert_eq!(state.all_live[0].id, PUBLIC);
        let report = super::super::build_resume_report(&fixture.options()).unwrap();
        assert_eq!(report.episodic_total, 1);
        assert_eq!(report.sessions.len(), 1);
        assert_eq!(report.sessions[0].label, "session-public");
        assert_eq!(report.open_loops.revisit_decisions_total, 0);
        assert_eq!(report.open_loops.tagged_items_total, 0);
        let output = serde_json::to_string(&report).unwrap();
        for hidden in [
            SEALED,
            "reserved choice",
            "session-reserved",
            "Private launch",
        ] {
            assert!(
                !output.contains(hidden),
                "hidden source must not reach any projection"
            );
        }
        assert_eq!(fixture.writer.get_memory(SEALED).unwrap().unwrap(), before);
        assert_eq!(
            fixture.writer.count_table_rows("audit_log").unwrap(),
            audits
        );
        assert!(!fixture.workspace.join(".ee/index").exists());
    }

    #[test]
    fn an_explicit_reveal_readmits_the_original_session_and_decision() {
        let fixture = Fixture::new();
        fixture.seal();
        assert_hidden(&fixture.load());
        fixture.reveal();
        let state = fixture.load();
        assert_eq!(state.all_live.len(), 1);
        assert_eq!(state.all_live[0].content, PRIVATE_BODY);
        assert!(state.tags[SEALED].contains(&"session-reserved".to_owned()));
        assert!(state.typed_decision_fields.contains_key(SEALED));
        let (decisions, total, truncated) = super::super::collect_revisit_decisions(
            &state.all_live,
            &state.typed_decision_fields,
            reference_time(),
        )
        .unwrap();
        assert_eq!(total, 1);
        assert!(!truncated);
        assert_eq!(decisions[0].memory_id, SEALED);
        assert_eq!(decisions[0].chosen, "reserved choice");
    }

    #[test]
    fn concurrent_sealing_affects_the_next_snapshot_not_half_the_current_bundle() {
        let fixture = Fixture::new();
        let state = load_with_boundary(
            &fixture.reader,
            &fixture.options(),
            &fixture.workspace,
            reference_time(),
            || {
                fixture.seal();
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(state.all_live.len(), 1);
        assert!(state.tags.contains_key(SEALED));
        assert!(state.typed_decision_fields.contains_key(SEALED));
        assert_hidden(&fixture.load());
    }

    #[test]
    fn concurrent_reveal_cannot_publish_a_body_from_a_still_sealed_snapshot() {
        let fixture = Fixture::new();
        fixture.seal();
        let state = load_with_boundary(
            &fixture.reader,
            &fixture.options(),
            &fixture.workspace,
            reference_time(),
            || {
                fixture.reveal();
                Ok(())
            },
        )
        .unwrap();
        assert_hidden(&state);
        let revealed = fixture.load();
        assert_eq!(revealed.all_live.len(), 1);
        assert!(revealed.tags.contains_key(SEALED));
        assert!(revealed.typed_decision_fields.contains_key(SEALED));
        fixture
            .reader
            .begin_read_snapshot()
            .expect("snapshot released");
        fixture.reader.rollback_read_snapshot().unwrap();
    }

    #[test]
    fn pending_review_withholds_every_resume_projection_without_source_writes() {
        let fixture = Fixture::new();
        fixture.seed(PUBLIC, "Completed release validation.", false);
        fixture.hold(1, &fixture.workspace_id, "memory");
        let before = fixture.writer.get_memory(SEALED).unwrap().unwrap();
        let generation = fixture
            .writer
            .get_workspace_generation(&fixture.workspace_id)
            .unwrap();
        let audits = fixture.writer.count_table_rows("audit_log").unwrap();
        let state = fixture.load();
        assert_hidden(&state);
        assert_eq!(state.all_live.len(), 1);
        let report = super::super::build_resume_report(&fixture.options()).unwrap();
        assert_eq!(report.episodic_total, 1);
        assert_eq!(report.sessions[0].label, "session-public");
        assert_eq!(report.open_loops.revisit_decisions_total, 0);
        assert_eq!(report.open_loops.tagged_items_total, 0);
        let public = serde_json::to_string(&report).unwrap();
        for hidden in [
            SEALED,
            "reserved choice",
            "session-reserved",
            "PRIVATE-RESUME-REVIEW",
        ] {
            assert!(!public.contains(hidden));
        }
        assert_eq!(fixture.writer.get_memory(SEALED).unwrap().unwrap(), before);
        assert_eq!(
            fixture
                .writer
                .get_workspace_generation(&fixture.workspace_id)
                .unwrap(),
            generation
        );
        assert_eq!(
            fixture.writer.count_table_rows("audit_log").unwrap(),
            audits
        );
        assert!(!fixture.workspace.join(".ee/index").exists());
    }

    #[test]
    fn review_release_restores_work_only_after_all_holds_and_seals_clear() {
        let fixture = Fixture::new();
        let first = fixture.hold(1, &fixture.workspace_id, "memory");
        let second = fixture.hold(2, &fixture.workspace_id, "memory");
        assert_hidden(&fixture.load());
        fixture.review(&first, "released");
        assert_hidden(&fixture.load());
        fixture.seal();
        fixture.review(&second, "rejected");
        assert_hidden(&fixture.load());
        fixture.reveal();
        let state = fixture.load();
        assert_eq!(state.all_live[0].id, SEALED);
        assert!(state.tags.contains_key(SEALED));
        assert!(state.typed_decision_fields.contains_key(SEALED));
    }

    #[test]
    fn foreign_and_rule_target_reviews_cannot_hold_a_resume_memory() {
        let fixture = Fixture::new();
        let other = "wsp_00000000000000000000000903";
        fixture
            .writer
            .insert_workspace(
                other,
                &CreateWorkspaceInput {
                    path: fixture
                        .workspace
                        .join("other")
                        .to_string_lossy()
                        .into_owned(),
                    name: None,
                },
            )
            .unwrap();
        fixture.hold(1, other, "memory");
        fixture.hold(2, &fixture.workspace_id, "rule");
        assert_eq!(fixture.load().all_live[0].id, SEALED);
    }

    #[test]
    fn hold_and_review_transitions_belong_to_the_next_resume_snapshot() {
        let fixture = Fixture::new();
        let mut review_id = None;
        let captured = load_with_boundary(
            &fixture.reader,
            &fixture.options(),
            &fixture.workspace,
            reference_time(),
            || {
                review_id = Some(fixture.hold(1, &fixture.workspace_id, "memory"));
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(captured.all_live[0].id, SEALED);
        assert_hidden(&fixture.load());
        let captured = load_with_boundary(
            &fixture.reader,
            &fixture.options(),
            &fixture.workspace,
            reference_time(),
            || {
                fixture.review(review_id.as_deref().unwrap(), "released");
                Ok(())
            },
        )
        .unwrap();
        assert_hidden(&captured);
        assert_eq!(fixture.load().all_live[0].id, SEALED);
        fixture.reader.begin_read_snapshot().unwrap();
        fixture.reader.rollback_read_snapshot().unwrap();
    }

    #[test]
    fn held_decision_sidecars_are_not_decoded_and_missing_authority_withholds_the_bundle() {
        let fixture = Fixture::new();
        fixture.hold(1, &fixture.workspace_id, "memory");
        fixture
            .writer
            .execute_raw(&format!(
                "UPDATE memories SET typed_fields_json = '{{\"chosen\":3,\"rationale\":\"PRIVATE-MALFORMED-DECISION\"}}' WHERE id = '{SEALED}'"
            ))
            .unwrap();
        assert_hidden(&fixture.load());
        crate::core::search::simulate_ddl(
            &fixture.writer,
            "ALTER TABLE feedback_quarantine RENAME TO private_unavailable_review",
            "hide review authority before loading the resume",
        )
        .unwrap();
        let error = load(
            &fixture.reader,
            &fixture.options(),
            &fixture.workspace,
            reference_time(),
        );
        let Err(error) = error else {
            panic!("missing review authority admitted a resume")
        };
        let diagnostic = format!("{error:?}");
        assert!(diagnostic.contains("review authority"));
        assert!(!diagnostic.contains("PRIVATE-MALFORMED-DECISION"));
        assert!(!diagnostic.contains("private_unavailable_review"));
        fixture.reader.begin_read_snapshot().unwrap();
        fixture.reader.rollback_read_snapshot().unwrap();
    }

    #[test]
    fn held_memory_cannot_return_as_linked_transcript_history() {
        use crate::db::{CreateEvidenceSpanInput, CreateSessionInput, EvidenceProducerKind};

        let fixture = Fixture::new();
        let session = crate::models::SessionId::from_uuid(uuid::Uuid::from_u128(901)).to_string();
        fixture
            .writer
            .insert_session(
                &session,
                &CreateSessionInput {
                    workspace_id: fixture.workspace_id.clone(),
                    cass_session_id: "resume-review-session".to_owned(),
                    source_path: None,
                    agent_name: Some("codex".to_owned()),
                    model: None,
                    started_at: Some(TIME.to_owned()),
                    ended_at: Some(TIME.to_owned()),
                    message_count: 2,
                    token_count: None,
                    content_hash: format!(
                        "blake3:{}",
                        blake3::hash(b"resume-review-session").to_hex()
                    ),
                    metadata_json: None,
                },
            )
            .unwrap();
        let mut evidence = Vec::new();
        for (number, parent) in [(902_u32, Some(SEALED.to_owned())), (903, None)] {
            let id =
                crate::models::EvidenceId::from_uuid(uuid::Uuid::from_u128(u128::from(number)))
                    .to_string();
            let body = "Previous session completed release validation.";
            fixture
                .writer
                .insert_evidence_span(
                    &id,
                    &CreateEvidenceSpanInput {
                        workspace_id: fixture.workspace_id.clone(),
                        session_id: session.clone(),
                        memory_id: parent,
                        producer_kind: EvidenceProducerKind::CassImport,
                        cass_span_id: format!("resume-review-span-{number}"),
                        span_kind: crate::cass::CassSpanKind::Message.as_str().to_owned(),
                        start_line: number,
                        end_line: number,
                        start_byte: None,
                        end_byte: None,
                        role: Some("assistant".to_owned()),
                        excerpt: body.to_owned(),
                        content_hash: format!("blake3:{}", blake3::hash(body.as_bytes()).to_hex()),
                        metadata_json: None,
                        inherited_redaction_classes: Vec::new(),
                    },
                )
                .unwrap();
            let span = fixture.writer.get_evidence_span(&id).unwrap().unwrap();
            assert!(span.is_direct_pack_admitted_for_session(
                &fixture.workspace_id,
                &fixture.writer.get_session(&session).unwrap().unwrap(),
            ));
            evidence.push(span);
        }
        assert_eq!(fixture.load().transcript_history.evidence_total, 2);
        let hold = fixture.hold(1, &fixture.workspace_id, "memory");
        let state = fixture.load();
        assert_hidden(&state);
        assert_eq!(state.transcript_history.evidence_total, 1);
        assert_eq!(
            state.transcript_history.sessions[0].items[0].evidence_id,
            evidence[1].id
        );
        assert!(
            !serde_json::to_string(&state.transcript_history)
                .unwrap()
                .contains(&evidence[0].id)
        );
        fixture.review(&hold, "released");
        assert_eq!(fixture.load().transcript_history.evidence_total, 2);
        for span in evidence {
            assert_eq!(
                fixture.writer.get_evidence_span(&span.id).unwrap().unwrap(),
                span
            );
        }
    }
}

#[cfg(test)]
#[path = "resume_transcript_tests.rs"]
mod transcript_tests;
