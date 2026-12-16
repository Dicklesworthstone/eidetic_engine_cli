//! Bulk withdrawal of the retained CASS sources in an addressed session.

use std::path::Path;

use serde::Serialize;

use super::{validate_reason, with_withdrawal_store, withdrawal_error};
use crate::models::{DomainError, SessionId};

pub const EVIDENCE_SESSION_WITHDRAW_SCHEMA_V1: &str = "ee.evidence.withdraw_session.v1";
pub const EVIDENCE_SESSION_EXCLUDE_SCHEMA_V1: &str = "ee.evidence.exclude_session.v1";
pub const EVIDENCE_SESSION_RESTORE_SCHEMA_V1: &str = "ee.evidence.restore_session.v1";

/// Target for durable session exclusion or audited eligibility restoration.
/// Supports either a canonical imported `sess_...` ID or a CASS source path
/// (enabling pre-emptive exclusion before first import or exact source-scoped restore).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EvidenceSessionTarget<'a> {
    SessionId(&'a str),
    SourcePath(&'a str),
}

#[derive(Clone, Debug)]
pub struct EvidenceSessionExcludeOptions<'a> {
    pub workspace_path: &'a Path,
    pub database_path: Option<&'a Path>,
    pub target: EvidenceSessionTarget<'a>,
    pub reason: &'a str,
    pub actor: Option<&'a str>,
    pub dry_run: bool,
}

/// Counts and receipts only: no transcript, reason or raw source locator.
/// Durable session exclusion denies currently retained CASS sources and persists
/// a workspace-scoped policy blocking future imports, reindexing, cached context
/// reuse, proof selection, explanations, answer validation, and recovery until
/// an explicit authorized restore runs.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceSessionExcludeReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub workspace_id: String,
    pub session_id: String,
    pub source_identity_hash: String,
    pub scope: &'static str,
    pub future_imports: &'static str,
    pub status: &'static str,
    pub dry_run: bool,
    pub persisted: bool,
    pub changed: bool,
    pub would_change: bool,
    pub session_present: bool,
    pub already_excluded: bool,
    pub exclusion_would_change: bool,
    pub exclusion_persisted: bool,
    pub retained_evidence_count: usize,
    pub cass_evidence_count: usize,
    pub excluded_producer_count: usize,
    pub already_withdrawn_count: usize,
    pub would_withdraw_count: usize,
    pub withdrawn_count: usize,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
    pub index_status: &'static str,
}

#[derive(Clone, Debug)]
pub struct EvidenceSessionRestoreOptions<'a> {
    pub workspace_path: &'a Path,
    pub database_path: Option<&'a Path>,
    pub target: EvidenceSessionTarget<'a>,
    pub reason: &'a str,
    pub actor: Option<&'a str>,
    pub authorized_by: &'a str,
    pub dry_run: bool,
}

/// Metadata-only receipt for an explicit audited restore of durable session eligibility.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceSessionRestoreReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub workspace_id: String,
    pub session_id: String,
    pub source_identity_hash: Option<String>,
    pub scope: &'static str,
    pub future_imports: &'static str,
    pub retained_spans_policy: &'static str,
    pub status: &'static str,
    pub dry_run: bool,
    pub persisted: bool,
    pub changed: bool,
    pub would_change: bool,
    pub retained_evidence_count: usize,
    pub cass_evidence_count: usize,
    pub denied_cass_evidence_count: usize,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
    pub index_status: &'static str,
}

#[derive(Clone, Debug)]
pub struct EvidenceSessionWithdrawOptions<'a> {
    pub workspace_path: &'a Path,
    pub database_path: Option<&'a Path>,
    pub session_id: &'a str,
    pub reason: &'a str,
    pub actor: Option<&'a str>,
    pub dry_run: bool,
}

/// Counts and receipts only: no transcript, reason or raw source locator.
/// `withdrawn_count` describes this commit; `would_withdraw_count` also
/// describes previews. This operation does not disable future imports.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceSessionWithdrawReport {
    pub schema: &'static str,
    pub command: &'static str,
    pub version: &'static str,
    pub workspace_id: String,
    pub session_id: String,
    pub scope: &'static str,
    pub future_imports: &'static str,
    pub status: &'static str,
    pub dry_run: bool,
    pub persisted: bool,
    pub changed: bool,
    pub would_change: bool,
    pub retained_evidence_count: usize,
    pub cass_evidence_count: usize,
    pub excluded_producer_count: usize,
    pub already_withdrawn_count: usize,
    pub would_withdraw_count: usize,
    pub withdrawn_count: usize,
    pub audit_id: Option<String>,
    pub index_job_id: Option<String>,
    pub index_status: &'static str,
}

/// Withdraw every currently retained CASS source in one session atomically.
/// Other producers, original bytes, historical packs and independently curated
/// memory remain unchanged. Existing source denials survive refresh; new
/// evidence imported later is not denied by this operation.
pub fn withdraw_cass_session_evidence(
    options: &EvidenceSessionWithdrawOptions<'_>,
) -> Result<EvidenceSessionWithdrawReport, DomainError> {
    validate_reason(options.reason)?;
    if !options
        .session_id
        .parse::<SessionId>()
        .is_ok_and(|id| id.to_string() == options.session_id)
    {
        return Err(DomainError::Usage {
            message: "Session withdrawal requires a canonical sess_ session ID.".to_owned(),
            repair: Some("Use the session ID from an imported evidence source.".to_owned()),
        });
    }
    with_withdrawal_store(
        options.workspace_path,
        options.database_path,
        options.dry_run,
        |connection, workspace_id| {
            let decision = connection
                .withdraw_cass_session_in_current_snapshot(
                    workspace_id,
                    options.session_id,
                    options.reason,
                    options.actor,
                    options.dry_run,
                )
                .map_err(|error| withdrawal_error(error, "session", options.session_id))?;
            let would_change = decision.would_withdraw_count != 0;
            Ok(EvidenceSessionWithdrawReport {
                schema: EVIDENCE_SESSION_WITHDRAW_SCHEMA_V1,
                command: "evidence withdraw",
                version: env!("CARGO_PKG_VERSION"),
                workspace_id: workspace_id.to_owned(),
                session_id: decision.session_id,
                scope: "retained_sources",
                future_imports: "unchanged",
                status: if decision.cass_evidence_count == 0 {
                    "no_cass_sources"
                } else if !would_change {
                    "already_withdrawn"
                } else if options.dry_run {
                    "would_withdraw"
                } else {
                    "withdrawn"
                },
                dry_run: options.dry_run,
                persisted: decision.persisted,
                changed: decision.persisted,
                would_change,
                retained_evidence_count: decision.retained_evidence_count,
                cass_evidence_count: decision.cass_evidence_count,
                excluded_producer_count: decision.excluded_producer_count,
                already_withdrawn_count: decision.already_withdrawn_count,
                would_withdraw_count: decision.would_withdraw_count,
                withdrawn_count: if decision.persisted {
                    decision.would_withdraw_count
                } else {
                    0
                },
                audit_id: decision.audit_id,
                index_job_id: decision.index_job_id,
                index_status: if decision.persisted {
                    "queued"
                } else if options.dry_run && would_change {
                    "dry_run_not_queued"
                } else {
                    "not_scheduled"
                },
            })
        },
    )
}

fn resolve_target_identity(
    workspace_id: &str,
    target: EvidenceSessionTarget<'_>,
) -> Result<(String, Option<String>), DomainError> {
    match target {
        EvidenceSessionTarget::SessionId(session_id) => {
            if !session_id
                .parse::<SessionId>()
                .is_ok_and(|id| id.to_string() == session_id)
            {
                return Err(DomainError::Usage {
                    message: "Session exclusion requires a canonical sess_ session ID.".to_owned(),
                    repair: Some("Use the session ID from an imported evidence source.".to_owned()),
                });
            }
            Ok((session_id.to_owned(), None))
        }
        EvidenceSessionTarget::SourcePath(source_path) => {
            if source_path.trim().is_empty() {
                return Err(DomainError::Usage {
                    message:
                        "Session exclusion by source path requires a nonempty CASS source path."
                            .to_owned(),
                    repair: Some("Pass the exact CASS session source path.".to_owned()),
                });
            }
            let session_id = crate::cass::import::stable_session_id(workspace_id, source_path);
            let source_hash = crate::db::cass_session_source_identity_hash(source_path);
            Ok((session_id, Some(source_hash)))
        }
    }
}

/// Durably exclude a CASS session identity within the addressed workspace.
///
/// Atomically denies all currently retained CASS spans in the session and records
/// a persistent `session_exclusions` policy keyed by stable `(workspace_id,
/// session_id, source_identity_hash)`. Future imports, extended transcripts,
/// reindexing, cached context reuse, proof selection, explanations, answer
/// validation, and recovery respect the exclusion until an explicit authorized
/// restore runs.
pub fn exclude_cass_session_durably(
    options: &EvidenceSessionExcludeOptions<'_>,
) -> Result<EvidenceSessionExcludeReport, DomainError> {
    validate_reason(options.reason)?;
    if let EvidenceSessionTarget::SessionId(session_id) = options.target
        && !session_id
            .parse::<SessionId>()
            .is_ok_and(|id| id.to_string() == session_id)
    {
        return Err(DomainError::Usage {
            message: "Durable session exclusion requires a canonical sess_ session ID.".to_owned(),
            repair: Some("Use the session ID from an imported evidence source.".to_owned()),
        });
    }
    if let EvidenceSessionTarget::SourcePath(source_path) = options.target
        && source_path.trim().is_empty()
    {
        return Err(DomainError::Usage {
            message: "Durable session exclusion requires a nonempty CASS source path.".to_owned(),
            repair: Some("Pass the exact CASS session source path.".to_owned()),
        });
    }
    with_withdrawal_store(
        options.workspace_path,
        options.database_path,
        options.dry_run,
        |connection, workspace_id| {
            let (session_id, source_hash) = resolve_target_identity(workspace_id, options.target)?;
            let decision = connection
                .exclude_cass_session_in_current_snapshot(
                    workspace_id,
                    &session_id,
                    source_hash.as_deref(),
                    options.reason,
                    options.actor,
                    options.dry_run,
                )
                .map_err(|error| withdrawal_error(error, "session", &session_id))?;
            let would_change =
                decision.exclusion_would_change || decision.would_withdraw_count != 0;
            Ok(EvidenceSessionExcludeReport {
                schema: EVIDENCE_SESSION_EXCLUDE_SCHEMA_V1,
                command: "evidence withdraw",
                version: env!("CARGO_PKG_VERSION"),
                workspace_id: workspace_id.to_owned(),
                session_id: decision.session_id,
                source_identity_hash: decision.source_identity_hash,
                scope: "session_durable_exclusion",
                future_imports: "excluded",
                status: if !would_change {
                    "already_excluded"
                } else if options.dry_run {
                    "would_exclude"
                } else {
                    "excluded"
                },
                dry_run: options.dry_run,
                persisted: decision.persisted,
                changed: decision.persisted,
                would_change,
                session_present: decision.session_present,
                already_excluded: decision.already_excluded,
                exclusion_would_change: decision.exclusion_would_change,
                exclusion_persisted: decision.persisted && decision.exclusion_would_change,
                retained_evidence_count: decision.retained_evidence_count,
                cass_evidence_count: decision.cass_evidence_count,
                excluded_producer_count: decision.excluded_producer_count,
                already_withdrawn_count: decision.already_withdrawn_count,
                would_withdraw_count: decision.would_withdraw_count,
                withdrawn_count: if decision.persisted {
                    decision.would_withdraw_count
                } else {
                    0
                },
                audit_id: decision.audit_id,
                index_job_id: decision.index_job_id,
                index_status: if decision.persisted {
                    "queued"
                } else if options.dry_run && would_change {
                    "dry_run_not_queued"
                } else {
                    "not_scheduled"
                },
            })
        },
    )
}

/// Explicitly and auditably restore eligibility for a durably excluded CASS session.
///
/// Requires a non-empty `reason` and non-empty `authorized_by` approver identity.
/// Previews (`dry_run = true`) open the store read-only and never mutate state.
pub fn restore_cass_session_eligibility(
    options: &EvidenceSessionRestoreOptions<'_>,
) -> Result<EvidenceSessionRestoreReport, DomainError> {
    validate_reason(options.reason)?;
    if options.authorized_by.trim().is_empty() || options.authorized_by.len() > 256 {
        return Err(DomainError::PolicyDenied {
            message: "Restoring a durably excluded session requires an explicit non-empty authorizer identity."
                .to_owned(),
            repair: Some(
                "Pass --authorized-by <approver> and --reason <reason> to auditably restore session eligibility."
                    .to_owned(),
            ),
        });
    }
    if let EvidenceSessionTarget::SessionId(session_id) = options.target
        && !session_id
            .parse::<SessionId>()
            .is_ok_and(|id| id.to_string() == session_id)
    {
        return Err(DomainError::Usage {
            message: "Session eligibility restore requires a canonical sess_ session ID."
                .to_owned(),
            repair: Some("Use the session ID of an excluded session.".to_owned()),
        });
    }
    if let EvidenceSessionTarget::SourcePath(source_path) = options.target
        && source_path.trim().is_empty()
    {
        return Err(DomainError::Usage {
            message: "Session eligibility restore requires a nonempty CASS source path.".to_owned(),
            repair: Some("Pass the exact CASS session source path.".to_owned()),
        });
    }
    with_withdrawal_store(
        options.workspace_path,
        options.database_path,
        options.dry_run,
        |connection, workspace_id| {
            let (session_id, source_hash) = resolve_target_identity(workspace_id, options.target)?;
            let decision = connection
                .restore_cass_session_eligibility_in_current_snapshot(
                    workspace_id,
                    &session_id,
                    source_hash.as_deref(),
                    options.reason,
                    options.actor,
                    options.authorized_by,
                    options.dry_run,
                )
                .map_err(|error| withdrawal_error(error, "session", &session_id))?;
            let would_change = decision.was_excluded;
            Ok(EvidenceSessionRestoreReport {
                schema: EVIDENCE_SESSION_RESTORE_SCHEMA_V1,
                command: "evidence withdraw",
                version: env!("CARGO_PKG_VERSION"),
                workspace_id: workspace_id.to_owned(),
                session_id: decision.session_id,
                source_identity_hash: decision.source_identity_hash,
                scope: "session_durable_exclusion",
                future_imports: if decision.was_excluded && options.dry_run {
                    "would_be_eligible"
                } else {
                    "eligible"
                },
                retained_spans_policy: "unchanged_future_imports_restored",
                status: if decision.persisted {
                    "restored"
                } else if decision.was_excluded && options.dry_run {
                    "would_restore"
                } else if decision.already_restored {
                    "already_restored"
                } else {
                    "not_excluded"
                },
                dry_run: options.dry_run,
                persisted: decision.persisted,
                changed: decision.persisted,
                would_change,
                retained_evidence_count: decision.retained_evidence_count,
                cass_evidence_count: decision.cass_evidence_count,
                denied_cass_evidence_count: decision.denied_cass_evidence_count,
                audit_id: decision.audit_id,
                index_job_id: decision.index_job_id,
                index_status: if decision.persisted {
                    "queued"
                } else if options.dry_run && would_change {
                    "dry_run_not_queued"
                } else {
                    "not_scheduled"
                },
            })
        },
    )
}

#[cfg(test)]
#[path = "evidence_session_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "evidence_session_exclusion_tests.rs"]
mod exclusion_tests;
