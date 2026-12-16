//! Durable, workspace-scoped CASS session exclusion and audited eligibility restoration.
//!
//! Unlike one-time retained-source withdrawal (`evidence_session_withdrawal.rs`),
//! durable session exclusion persists a policy row keyed by stable
//! `(workspace_id, session_id, source_identity_hash)` identity. It denies
//! currently retained CASS rows atomically and blocks reimports, extended
//! transcripts, reindexing, cached context reuse, proof selection, explanations,
//! answer validation, and recovery publication until an explicit authorized
//! restore transitions the policy back to `restored`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::super::{Result, StoredSession, is_canonical_blake3_hash, optional_text, required_text};
use super::{
    CassEvidenceWithdrawalError, CreateAuditInput, DbConnection, DbError, DbOperation,
    EvidenceProducerKind, StoredEvidenceSpan, Value, audit_actions, generate_audit_id,
    stored_evidence_security_state_hash, withdrawal_metadata,
};

const PORTABLE_SESSION_RESTORE_METADATA_SCHEMA_V1: &str = "ee.cass.session_restore_metadata.v1";

/// Persisted durable exclusion policy row from `session_exclusions`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSessionExclusion {
    pub workspace_id: String,
    pub session_id: String,
    pub source_identity_hash: String,
    pub status: String,
    pub reason: String,
    pub actor: Option<String>,
    pub excluded_at: String,
    pub excluded_audit_id: String,
    pub restored_at: Option<String>,
    pub restored_actor: Option<String>,
    pub restored_reason: Option<String>,
    pub restored_audit_id: Option<String>,
    pub updated_at: String,
}

impl StoredSessionExclusion {
    #[must_use]
    pub fn is_excluded(&self) -> bool {
        self.status == "excluded"
    }
}

/// Snapshot of active durable session exclusions for one workspace.
/// Loaded once per workspace scan to avoid per-row N+1 queries.
#[derive(Clone, Debug, Default)]
pub(crate) struct WorkspaceSessionExclusionSet {
    session_ids: BTreeSet<String>,
    source_hashes: BTreeSet<String>,
}

impl WorkspaceSessionExclusionSet {
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.session_ids.is_empty() && self.source_hashes.is_empty()
    }

    #[must_use]
    pub(crate) fn contains_session_id(&self, session_id: &str) -> bool {
        self.session_ids.contains(session_id)
    }

    #[must_use]
    pub(crate) fn contains_session(&self, session: &StoredSession) -> bool {
        if self.is_empty() {
            return false;
        }
        if self.session_ids.contains(&session.id) {
            return true;
        }
        let source_hash = stored_session_source_identity_hash(session);
        self.source_hashes.contains(&source_hash)
    }
}

/// Metadata from the exact source snapshot used for durable session exclusion.
#[derive(Debug)]
pub(crate) struct CassSessionExclusionDecision {
    pub session_id: String,
    pub source_identity_hash: String,
    pub session_present: bool,
    pub retained_evidence_count: usize,
    pub cass_evidence_count: usize,
    pub excluded_producer_count: usize,
    pub already_withdrawn_count: usize,
    pub would_withdraw_count: usize,
    pub already_excluded: bool,
    pub exclusion_would_change: bool,
    pub persisted: bool,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
}

/// Metadata from the exact source snapshot used for audited session restore.
#[derive(Debug)]
pub(crate) struct CassSessionRestoreDecision {
    pub session_id: String,
    pub source_identity_hash: Option<String>,
    pub was_excluded: bool,
    pub already_restored: bool,
    pub retained_evidence_count: usize,
    pub cass_evidence_count: usize,
    pub denied_cass_evidence_count: usize,
    pub persisted: bool,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
}

/// Canonical, privacy-preserving BLAKE3 identity of a CASS session source locator.
/// Matches `BackupCassSessionRecord::source_locator_hash` byte-for-byte so durable
/// exclusions survive portable backup and recovery without storing host paths.
#[must_use]
pub fn cass_session_source_identity_hash(source_path: &str) -> String {
    format!("blake3:{}", blake3::hash(source_path.as_bytes()).to_hex())
}

/// Canonical source identity hash for a stored session row, preserving the original
/// `sourceLocatorHash` recorded on portable backup restore.
#[must_use]
pub fn stored_session_source_identity_hash(session: &StoredSession) -> String {
    if session.source_path.is_none()
        && session.cass_session_id == format!("ee-session:{}", session.id)
        && let Some(raw_metadata) = session.metadata_json.as_deref()
        && let Ok(metadata) = serde_json::from_str::<serde_json::Value>(raw_metadata)
        && metadata["schema"].as_str() == Some(PORTABLE_SESSION_RESTORE_METADATA_SCHEMA_V1)
        && metadata["sourceLocatorPolicy"].as_str() == Some("omitted_host_local")
        && let Some(locator) = metadata["sourceLocatorHash"].as_str()
        && is_canonical_blake3_hash(locator)
    {
        return locator.to_owned();
    }
    cass_session_source_identity_hash(&session.cass_session_id)
}

fn exclusion_state_hasher() -> blake3::Hasher {
    let mut hash = blake3::Hasher::new();
    hash.update(b"ee.evidence.exclude_session.state.v1\0");
    hash
}

fn append_span_state(
    hash: &mut blake3::Hasher,
    span: &StoredEvidenceSpan,
) -> std::result::Result<(), CassEvidenceWithdrawalError> {
    let state = serde_json::to_vec(&stored_evidence_security_state_hash(span))
        .map_err(|_| CassEvidenceWithdrawalError::InvalidMetadata)?;
    for value in [span.id.as_bytes(), state.as_slice()] {
        hash.update(&(value.len() as u64).to_le_bytes());
        hash.update(value);
    }
    Ok(())
}

fn stored_session_exclusion_from_row(row: &sqlmodel_core::Row) -> Result<StoredSessionExclusion> {
    let status = required_text(row, 3, DbOperation::Query, "status")?.to_owned();
    if !matches!(status.as_str(), "excluded" | "restored") {
        return Err(DbError::MalformedRow {
            operation: DbOperation::Query,
            message: format!("session_exclusions row has invalid status `{status}`"),
        });
    }
    let source_identity_hash =
        required_text(row, 2, DbOperation::Query, "source_identity_hash")?.to_owned();
    if !is_canonical_blake3_hash(&source_identity_hash) {
        return Err(DbError::MalformedRow {
            operation: DbOperation::Query,
            message: "session_exclusions row has non-canonical source_identity_hash".to_owned(),
        });
    }
    Ok(StoredSessionExclusion {
        workspace_id: required_text(row, 0, DbOperation::Query, "workspace_id")?.to_owned(),
        session_id: required_text(row, 1, DbOperation::Query, "session_id")?.to_owned(),
        source_identity_hash,
        status,
        reason: required_text(row, 4, DbOperation::Query, "reason")?.to_owned(),
        actor: optional_text(row, 5)?.map(str::to_owned),
        excluded_at: required_text(row, 6, DbOperation::Query, "excluded_at")?.to_owned(),
        excluded_audit_id: required_text(row, 7, DbOperation::Query, "excluded_audit_id")?
            .to_owned(),
        restored_at: optional_text(row, 8)?.map(str::to_owned),
        restored_actor: optional_text(row, 9)?.map(str::to_owned),
        restored_reason: optional_text(row, 10)?.map(str::to_owned),
        restored_audit_id: optional_text(row, 11)?.map(str::to_owned),
        updated_at: required_text(row, 12, DbOperation::Query, "updated_at")?.to_owned(),
    })
}

const SESSION_EXCLUSION_COLUMNS: &str = "workspace_id, session_id, source_identity_hash, status, reason, actor, excluded_at, excluded_audit_id, restored_at, restored_actor, restored_reason, restored_audit_id, updated_at";

impl DbConnection {
    /// Check whether `session_exclusions` is available on this database.
    ///
    /// Pre-V137 databases (boundary-migration fixtures) legitimately lack the table
    /// and return `Ok(false)`. If `ee_schema_migrations` records V137+ yet the
    /// table is absent, fail closed with an error rather than silently disabling
    /// durable exclusions.
    pub(crate) fn session_exclusions_available(&self) -> Result<bool> {
        let present = !self
            .query_for(
                DbOperation::Query,
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'session_exclusions'",
                &[],
            )?
            .is_empty();
        if present {
            return Ok(true);
        }
        let migrations_present = !self
            .query_for(
                DbOperation::Query,
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'ee_schema_migrations'",
                &[],
            )?
            .is_empty();
        if !migrations_present {
            return Ok(false);
        }
        let rows = self.query_for(
            DbOperation::Query,
            "SELECT 1 FROM ee_schema_migrations WHERE version >= 137 LIMIT 1",
            &[],
        )?;
        if !rows.is_empty() {
            return Err(DbError::MalformedRow {
                operation: DbOperation::Query,
                message: "session_exclusions table is missing after V137 migration".to_owned(),
            });
        }
        Ok(false)
    }

    /// Return `true` when an active durable exclusion covers `(workspace_id, session_id)`
    /// or `(workspace_id, source_identity_hash)`.
    pub fn is_cass_session_excluded(
        &self,
        workspace_id: &str,
        session_id: &str,
        source_identity_hash: Option<&str>,
    ) -> Result<bool> {
        if !self.session_exclusions_available()? {
            return Ok(false);
        }
        let rows = if let Some(source_hash) = source_identity_hash {
            self.query_for(
                DbOperation::Query,
                "SELECT 1 FROM session_exclusions WHERE workspace_id = ?1 AND status = 'excluded' AND (session_id = ?2 OR source_identity_hash = ?3) LIMIT 1",
                &[
                    Value::Text(workspace_id.to_owned()),
                    Value::Text(session_id.to_owned()),
                    Value::Text(source_hash.to_owned()),
                ],
            )?
        } else {
            self.query_for(
                DbOperation::Query,
                "SELECT 1 FROM session_exclusions WHERE workspace_id = ?1 AND status = 'excluded' AND session_id = ?2 LIMIT 1",
                &[
                    Value::Text(workspace_id.to_owned()),
                    Value::Text(session_id.to_owned()),
                ],
            )?
        };
        Ok(!rows.is_empty())
    }

    /// Return `true` when an active durable exclusion covers this stored session.
    pub fn is_stored_session_excluded(
        &self,
        workspace_id: &str,
        session: &StoredSession,
    ) -> Result<bool> {
        if session.workspace_id != workspace_id {
            return Ok(false);
        }
        let source_hash = stored_session_source_identity_hash(session);
        self.is_cass_session_excluded(workspace_id, &session.id, Some(&source_hash))
    }

    /// Load all active durable exclusions for one workspace in one query.
    pub(crate) fn active_session_exclusions_for_workspace(
        &self,
        workspace_id: &str,
    ) -> Result<WorkspaceSessionExclusionSet> {
        if !self.session_exclusions_available()? {
            return Ok(WorkspaceSessionExclusionSet::default());
        }
        let rows = self.query_for(
            DbOperation::Query,
            "SELECT session_id, source_identity_hash FROM session_exclusions WHERE workspace_id = ?1 AND status = 'excluded' ORDER BY session_id ASC",
            &[Value::Text(workspace_id.to_owned())],
        )?;
        let mut set = WorkspaceSessionExclusionSet::default();
        for row in &rows {
            let session_id = required_text(row, 0, DbOperation::Query, "session_id")?.to_owned();
            let source_hash =
                required_text(row, 1, DbOperation::Query, "source_identity_hash")?.to_owned();
            set.session_ids.insert(session_id);
            set.source_hashes.insert(source_hash);
        }
        Ok(set)
    }

    /// Deterministic state digest of active durable exclusions for cache-key binding.
    /// Changes atomically on exclude or restore, independent of wall-clock timestamps.
    pub fn active_session_exclusions_state_hash(&self, workspace_id: &str) -> Result<String> {
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"ee.session_exclusions.state.v1\0");
        hasher.update(&(workspace_id.len() as u64).to_le_bytes());
        hasher.update(workspace_id.as_bytes());
        if self.session_exclusions_available()? {
            let rows = self.query_for(
                DbOperation::Query,
                "SELECT session_id, source_identity_hash, excluded_audit_id FROM session_exclusions WHERE workspace_id = ?1 AND status = 'excluded' ORDER BY session_id ASC",
                &[Value::Text(workspace_id.to_owned())],
            )?;
            hasher.update(&(rows.len() as u64).to_le_bytes());
            for row in &rows {
                for (col, name) in [
                    (0, "session_id"),
                    (1, "source_identity_hash"),
                    (2, "excluded_audit_id"),
                ] {
                    let value = required_text(row, col, DbOperation::Query, name)?;
                    hasher.update(&(value.len() as u64).to_le_bytes());
                    hasher.update(value.as_bytes());
                }
            }
        } else {
            hasher.update(&0_u64.to_le_bytes());
        }
        Ok(format!("blake3:{}", hasher.finalize().to_hex()))
    }

    /// Look up one session exclusion row by `(workspace_id, session_id)`.
    pub fn get_session_exclusion(
        &self,
        workspace_id: &str,
        session_id: &str,
    ) -> Result<Option<StoredSessionExclusion>> {
        if !self.session_exclusions_available()? {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {SESSION_EXCLUSION_COLUMNS} FROM session_exclusions WHERE workspace_id = ?1 AND session_id = ?2 LIMIT 1"
        );
        let rows = self.query_for(
            DbOperation::Query,
            &sql,
            &[
                Value::Text(workspace_id.to_owned()),
                Value::Text(session_id.to_owned()),
            ],
        )?;
        rows.first()
            .map(stored_session_exclusion_from_row)
            .transpose()
    }

    /// Look up one session exclusion row by exact `(workspace_id, source_identity_hash)`.
    pub(crate) fn get_session_exclusion_by_source_hash(
        &self,
        workspace_id: &str,
        source_identity_hash: &str,
    ) -> Result<Option<StoredSessionExclusion>> {
        if !self.session_exclusions_available()? {
            return Ok(None);
        }
        let sql = format!(
            "SELECT {SESSION_EXCLUSION_COLUMNS} FROM session_exclusions WHERE workspace_id = ?1 AND source_identity_hash = ?2 ORDER BY session_id ASC LIMIT 1"
        );
        let rows = self.query_for(
            DbOperation::Query,
            &sql,
            &[
                Value::Text(workspace_id.to_owned()),
                Value::Text(source_identity_hash.to_owned()),
            ],
        )?;
        rows.first()
            .map(stored_session_exclusion_from_row)
            .transpose()
    }

    /// List all session exclusion rows (active and restored) for a workspace in deterministic order.
    pub fn list_session_exclusions(
        &self,
        workspace_id: &str,
    ) -> Result<Vec<StoredSessionExclusion>> {
        if !self.session_exclusions_available()? {
            return Ok(Vec::new());
        }
        let sql = format!(
            "SELECT {SESSION_EXCLUSION_COLUMNS} FROM session_exclusions WHERE workspace_id = ?1 ORDER BY session_id ASC"
        );
        let rows = self.query_for(
            DbOperation::Query,
            &sql,
            &[Value::Text(workspace_id.to_owned())],
        )?;
        rows.iter().map(stored_session_exclusion_from_row).collect()
    }

    /// Restore one validated durable session exclusion row during backup recovery.
    pub(crate) fn insert_session_exclusion_for_recovery(
        &self,
        row: &StoredSessionExclusion,
    ) -> Result<()> {
        if !row.session_id.starts_with("sess_")
            || !is_canonical_blake3_hash(&row.source_identity_hash)
            || !matches!(row.status.as_str(), "excluded" | "restored")
            || row.reason.trim().is_empty()
            || row.excluded_audit_id.trim().is_empty()
        {
            return Err(DbError::MalformedRow {
                operation: DbOperation::Execute,
                message: "Refused invalid session_exclusions recovery row".to_owned(),
            });
        }
        self.execute_for(
            DbOperation::Execute,
            "INSERT INTO session_exclusions (workspace_id, session_id, source_identity_hash, status, reason, actor, excluded_at, excluded_audit_id, restored_at, restored_actor, restored_reason, restored_audit_id, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            &[
                Value::Text(row.workspace_id.clone()),
                Value::Text(row.session_id.clone()),
                Value::Text(row.source_identity_hash.clone()),
                Value::Text(row.status.clone()),
                Value::Text(row.reason.clone()),
                row.actor.clone().map_or(Value::Null, Value::Text),
                Value::Text(row.excluded_at.clone()),
                Value::Text(row.excluded_audit_id.clone()),
                row.restored_at.clone().map_or(Value::Null, Value::Text),
                row.restored_actor.clone().map_or(Value::Null, Value::Text),
                row.restored_reason.clone().map_or(Value::Null, Value::Text),
                row.restored_audit_id
                    .clone()
                    .map_or(Value::Null, Value::Text),
                Value::Text(row.updated_at.clone()),
            ],
        )?;
        Ok(())
    }

    /// Atomically persist durable session exclusion and deny any retained CASS sources
    /// in the caller's transaction (or preview without mutating in a read-only snapshot).
    pub(crate) fn exclude_cass_session_in_current_snapshot(
        &self,
        workspace_id: &str,
        session_id: &str,
        source_identity_hash_override: Option<&str>,
        reason: &str,
        actor: Option<&str>,
        dry_run: bool,
    ) -> std::result::Result<CassSessionExclusionDecision, CassEvidenceWithdrawalError> {
        if reason.trim().is_empty() || reason.len() > 4096 {
            return Err(CassEvidenceWithdrawalError::InvalidReason);
        }
        if let Some(hash) = source_identity_hash_override
            && !is_canonical_blake3_hash(hash)
        {
            return Err(CassEvidenceWithdrawalError::InvalidMetadata);
        }

        let stored_session = self
            .get_session(session_id)?
            .filter(|session| session.id == session_id && session.workspace_id == workspace_id);
        let existing_exclusion = match self.get_session_exclusion(workspace_id, session_id)? {
            Some(row) => Some(row),
            None => match source_identity_hash_override {
                Some(hash) => self.get_session_exclusion_by_source_hash(workspace_id, hash)?,
                None => None,
            },
        };

        let source_identity_hash = match (
            &stored_session,
            source_identity_hash_override,
            &existing_exclusion,
        ) {
            (Some(session), Some(override_hash), _) => {
                let stored_hash = stored_session_source_identity_hash(session);
                if stored_hash != override_hash {
                    return Err(CassEvidenceWithdrawalError::InvalidMetadata);
                }
                stored_hash
            }
            (Some(session), None, _) => stored_session_source_identity_hash(session),
            (None, Some(override_hash), _) => override_hash.to_owned(),
            (None, None, Some(existing)) => existing.source_identity_hash.clone(),
            (None, None, None) => return Err(CassEvidenceWithdrawalError::NotFound),
        };

        let effective_session_id = existing_exclusion
            .as_ref()
            .map_or_else(|| session_id.to_owned(), |row| row.session_id.clone());

        let mut spans = if stored_session.is_some() {
            self.list_evidence_spans_for_session(&effective_session_id)?
        } else {
            Vec::new()
        };
        spans.sort_by(|left, right| left.id.cmp(&right.id));

        let already_excluded = existing_exclusion
            .as_ref()
            .is_some_and(StoredSessionExclusion::is_excluded);
        let exclusion_would_change = !already_excluded;

        let mut decision = CassSessionExclusionDecision {
            session_id: effective_session_id.clone(),
            source_identity_hash: source_identity_hash.clone(),
            session_present: stored_session.is_some(),
            retained_evidence_count: spans.len(),
            cass_evidence_count: 0,
            excluded_producer_count: 0,
            already_withdrawn_count: 0,
            would_withdraw_count: 0,
            already_excluded,
            exclusion_would_change,
            persisted: false,
            audit_id: None,
            index_job_id: None,
        };

        let mut prepared = Vec::new();
        if let Some(session) = stored_session.as_ref() {
            for span in spans {
                if !span.is_bound_to_session(workspace_id, session) {
                    return Err(CassEvidenceWithdrawalError::InvalidMetadata);
                }
                match EvidenceProducerKind::parse(&span.producer_kind) {
                    Some(EvidenceProducerKind::CassImport) => {}
                    Some(_) => {
                        decision.excluded_producer_count += 1;
                        continue;
                    }
                    None => return Err(CassEvidenceWithdrawalError::InvalidMetadata),
                }
                let metadata = withdrawal_metadata(&span)?;
                decision.cass_evidence_count += 1;
                if span.search_eligibility == "denied" && span.pack_eligibility == "denied" {
                    decision.already_withdrawn_count += 1;
                } else {
                    decision.would_withdraw_count += 1;
                }
                prepared.push((span, metadata));
            }
        }

        let would_change = decision.exclusion_would_change || decision.would_withdraw_count != 0;
        if dry_run || !would_change {
            return Ok(decision);
        }

        let now = chrono::Utc::now().to_rfc3339();
        let redacted_reason = crate::policy::redact_public_replay_text(reason.trim()).content;
        let redacted_actor =
            actor.map(|value| crate::policy::redact_public_replay_text(value).content);

        let mut before = exclusion_state_hasher();
        let mut after = exclusion_state_hasher();
        before.update(if already_excluded {
            b"excluded\0"
        } else {
            b"eligible\0"
        });
        after.update(b"excluded\0");
        for (span, metadata) in prepared {
            append_span_state(&mut before, &span)?;
            let span = if span.search_eligibility == "denied" && span.pack_eligibility == "denied" {
                span
            } else {
                self.deny_cass_source(span, metadata, &now)?
            };
            append_span_state(&mut after, &span)?;
        }

        let audit_id = generate_audit_id();
        self.execute_for(
            DbOperation::Execute,
            "INSERT INTO session_exclusions (workspace_id, session_id, source_identity_hash, status, reason, actor, excluded_at, excluded_audit_id, restored_at, restored_actor, restored_reason, restored_audit_id, updated_at) VALUES (?1, ?2, ?3, 'excluded', ?4, ?5, ?6, ?7, NULL, NULL, NULL, NULL, ?6) ON CONFLICT(workspace_id, session_id) DO UPDATE SET source_identity_hash = excluded.source_identity_hash, status = 'excluded', reason = excluded.reason, actor = excluded.actor, excluded_at = excluded.excluded_at, excluded_audit_id = excluded.excluded_audit_id, restored_at = NULL, restored_actor = NULL, restored_reason = NULL, restored_audit_id = NULL, updated_at = excluded.updated_at",
            &[
                Value::Text(workspace_id.to_owned()),
                Value::Text(effective_session_id.clone()),
                Value::Text(source_identity_hash.clone()),
                Value::Text(redacted_reason.clone()),
                redacted_actor.clone().map_or(Value::Null, Value::Text),
                Value::Text(now.clone()),
                Value::Text(audit_id.clone()),
            ],
        )?;

        let index_job_id = self.enqueue_withdrawn_session(workspace_id, &effective_session_id)?;
        self.insert_audit(
            &audit_id,
            &CreateAuditInput {
                workspace_id: Some(workspace_id.to_owned()),
                actor: redacted_actor,
                action: audit_actions::EVIDENCE_SESSION_EXCLUDE.to_owned(),
                target_type: Some("session".to_owned()),
                target_id: Some(effective_session_id.clone()),
                details: Some(
                    serde_json::json!({
                        "schema": "ee.audit.evidence_exclude_session.v1",
                        "scope": "session_durable_exclusion",
                        "futureImports": "excluded",
                        "reason": redacted_reason,
                        "sessionId": effective_session_id,
                        "sourceIdentityHash": source_identity_hash,
                        "sessionPresent": decision.session_present,
                        "retainedEvidenceCount": decision.retained_evidence_count,
                        "cassEvidenceCount": decision.cass_evidence_count,
                        "excludedProducerCount": decision.excluded_producer_count,
                        "alreadyWithdrawnCount": decision.already_withdrawn_count,
                        "withdrawnCount": decision.would_withdraw_count,
                        "beforeStateHash": format!("blake3:{}", before.finalize().to_hex()),
                        "afterStateHash": format!("blake3:{}", after.finalize().to_hex()),
                        "indexJobId": index_job_id,
                        "indexStatus": "queued",
                        "sourceBytesRetained": true,
                    })
                    .to_string(),
                ),
            },
        )?;

        decision.persisted = true;
        decision.audit_id = Some(audit_id);
        decision.index_job_id = Some(index_job_id);
        Ok(decision)
    }

    /// Explicitly and auditably restore eligibility for a durably excluded session.
    ///
    /// Requires a non-empty `authorized_by` approver identity and non-empty `reason`.
    /// Lifting the durable exclusion permits future imports and refreshes to re-enter
    /// under normal ingestion screening without silently altering previously denied
    /// historical rows.
    pub(crate) fn restore_cass_session_eligibility_in_current_snapshot(
        &self,
        workspace_id: &str,
        session_id: &str,
        source_identity_hash_override: Option<&str>,
        reason: &str,
        actor: Option<&str>,
        authorized_by: &str,
        dry_run: bool,
    ) -> std::result::Result<CassSessionRestoreDecision, CassEvidenceWithdrawalError> {
        if reason.trim().is_empty() || reason.len() > 4096 {
            return Err(CassEvidenceWithdrawalError::InvalidReason);
        }
        if authorized_by.trim().is_empty() || authorized_by.len() > 256 {
            return Err(CassEvidenceWithdrawalError::UnauthorizedRestore);
        }
        if let Some(hash) = source_identity_hash_override
            && !is_canonical_blake3_hash(hash)
        {
            return Err(CassEvidenceWithdrawalError::InvalidMetadata);
        }

        let existing = match self.get_session_exclusion(workspace_id, session_id)? {
            Some(row) => Some(row),
            None => match source_identity_hash_override {
                Some(hash) => self.get_session_exclusion_by_source_hash(workspace_id, hash)?,
                None => None,
            },
        };

        let effective_session_id = existing
            .as_ref()
            .map_or_else(|| session_id.to_owned(), |row| row.session_id.clone());
        let spans = self.list_evidence_spans_for_session(&effective_session_id)?;
        let mut cass_evidence_count = 0_usize;
        let mut denied_cass_evidence_count = 0_usize;
        for span in &spans {
            if EvidenceProducerKind::parse(&span.producer_kind)
                == Some(EvidenceProducerKind::CassImport)
            {
                cass_evidence_count += 1;
                if span.search_eligibility == "denied" && span.pack_eligibility == "denied" {
                    denied_cass_evidence_count += 1;
                }
            }
        }

        let Some(existing) = existing else {
            return Ok(CassSessionRestoreDecision {
                session_id: effective_session_id,
                source_identity_hash: source_identity_hash_override.map(str::to_owned),
                was_excluded: false,
                already_restored: false,
                retained_evidence_count: spans.len(),
                cass_evidence_count,
                denied_cass_evidence_count,
                persisted: false,
                audit_id: None,
                index_job_id: None,
            });
        };

        if !existing.is_excluded() {
            return Ok(CassSessionRestoreDecision {
                session_id: existing.session_id,
                source_identity_hash: Some(existing.source_identity_hash),
                was_excluded: false,
                already_restored: true,
                retained_evidence_count: spans.len(),
                cass_evidence_count,
                denied_cass_evidence_count,
                persisted: false,
                audit_id: None,
                index_job_id: None,
            });
        }

        let mut decision = CassSessionRestoreDecision {
            session_id: existing.session_id.clone(),
            source_identity_hash: Some(existing.source_identity_hash.clone()),
            was_excluded: true,
            already_restored: false,
            retained_evidence_count: spans.len(),
            cass_evidence_count,
            denied_cass_evidence_count,
            persisted: false,
            audit_id: None,
            index_job_id: None,
        };

        if dry_run {
            return Ok(decision);
        }

        let now = chrono::Utc::now().to_rfc3339();
        let redacted_reason = crate::policy::redact_public_replay_text(reason.trim()).content;
        let redacted_actor =
            actor.map(|value| crate::policy::redact_public_replay_text(value).content);
        let redacted_authorizer =
            crate::policy::redact_public_replay_text(authorized_by.trim()).content;
        let stored_restored_actor = redacted_actor
            .clone()
            .unwrap_or_else(|| redacted_authorizer.clone());

        let audit_id = generate_audit_id();
        let affected = self.execute_for(
            DbOperation::Execute,
            "UPDATE session_exclusions SET status = 'restored', restored_at = ?1, restored_actor = ?2, restored_reason = ?3, restored_audit_id = ?4, updated_at = ?1 WHERE workspace_id = ?5 AND session_id = ?6 AND status = 'excluded'",
            &[
                Value::Text(now),
                Value::Text(stored_restored_actor),
                Value::Text(redacted_reason.clone()),
                Value::Text(audit_id.clone()),
                Value::Text(workspace_id.to_owned()),
                Value::Text(existing.session_id.clone()),
            ],
        )?;
        if affected != 1 {
            return Err(DbError::MalformedRow {
                operation: DbOperation::Execute,
                message: "Session exclusion restore did not update its active policy row"
                    .to_owned(),
            }
            .into());
        }

        let index_job_id = self.enqueue_withdrawn_session(workspace_id, &existing.session_id)?;
        self.insert_audit(
            &audit_id,
            &CreateAuditInput {
                workspace_id: Some(workspace_id.to_owned()),
                actor: redacted_actor,
                action: audit_actions::EVIDENCE_SESSION_RESTORE.to_owned(),
                target_type: Some("session".to_owned()),
                target_id: Some(existing.session_id.clone()),
                details: Some(
                    serde_json::json!({
                        "schema": "ee.audit.evidence_restore_session.v1",
                        "scope": "session_durable_exclusion",
                        "futureImports": "eligible",
                        "retainedSpansPolicy": "unchanged_future_imports_restored",
                        "reason": redacted_reason,
                        "authorizedBy": redacted_authorizer,
                        "sessionId": existing.session_id,
                        "sourceIdentityHash": existing.source_identity_hash,
                        "previousExcludedAuditId": existing.excluded_audit_id,
                        "retainedEvidenceCount": decision.retained_evidence_count,
                        "cassEvidenceCount": decision.cass_evidence_count,
                        "deniedCassEvidenceCount": decision.denied_cass_evidence_count,
                        "indexJobId": index_job_id,
                        "indexStatus": "queued",
                    })
                    .to_string(),
                ),
            },
        )?;

        decision.persisted = true;
        decision.audit_id = Some(audit_id);
        decision.index_job_id = Some(index_job_id);
        Ok(decision)
    }
}
