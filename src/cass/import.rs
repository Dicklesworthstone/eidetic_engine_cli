//! CASS import execution (EE-107).
//!
//! This module is the first executable import slice: discover sessions
//! through CASS' robot JSON surface, optionally persist imported session
//! rows, capture first-line evidence spans, and update the resumable
//! import ledger.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use blake3;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value as JsonValue, json};
use uuid::Uuid;

#[cfg(test)]
use super::process::CASS_STDOUT_LINE_MAX_BYTES;
use super::process::{CASS_VIEW_STDOUT_LINE_MAX_BYTES, CassStreamError, cass_request_checkpoint};
use super::{
    CassAgent, CassClient, CassError, CassExitClass, CassRole, CassSessionInfo, CassSpanKind,
    ImportCursor,
};
use crate::db::{
    CompleteImportLedgerInput, CreateAuditInput, CreateEvidenceSpanInput, CreateImportLedgerInput,
    CreateSearchIndexJobInput, CreateSessionInput, DatabaseConfig, DbConnection, DbError,
    DbOperation, EvidenceAdmissionTally, EvidenceProducerKind, SearchIndexJobType,
};
use crate::models::{
    AuditId, CASS_EVIDENCE_SPAN_SCHEMA_V1, CASS_SESSION_SCHEMA_V1, EvidenceId,
    IMPORT_CASS_SCHEMA_V1, IMPORT_LEDGER_CASS_SCHEMA_V1, SessionId,
};
use crate::policy::cass_source::{CassSourceCommitment, CassSourceIdentity};
use crate::policy::store_auth::{
    StoreAuthError, StoreAuthReadGuard, StoreAuthRoot, workspace_keys_dir,
};

#[cfg(test)]
const DEFAULT_DB_FILE: &str = "ee.db";
const DEFAULT_VIEW_CONTEXT: u32 = 4;
const PAGED_VIEW_CONTEXT: u32 = 64;
const IMPORT_SOURCE_KIND: &str = "cass";
const CASS_REDACTION_AUDIT_SCHEMA_V1: &str = "ee.cass.redaction_audit.v1";
const CASS_REDACTION_AUDIT_ACTION: &str = "cass.evidence.redacted";
const CASS_EXCERPT_PRODUCER_VERSION: u32 = 5;
const CASS_SUBPROCESS_DIAGNOSTICS_SCHEMA_V1: &str = "ee.cass.subprocess_diagnostics.v1";
/// Upper bound on the total `cass view --json` stdout we will buffer before
/// parsing. Real `cass` emits a single pretty-printed `{...,"lines":[...]}`
/// envelope (see [`parse_view_json_envelope`]), so the per-line read limit
/// (`CASS_VIEW_STDOUT_LINE_MAX_BYTES`, enforced in `process.rs`) is not by itself a
/// total bound — the whole object can span many lines. Mirror the buffered
/// `run` path's 100 MiB pipe cap so a pathological session can't make us hold
/// unbounded memory.
const CASS_VIEW_STDOUT_TOTAL_MAX_BYTES: usize = 100 * 1024 * 1024;
/// Bound retained evidence separately from wire bytes. Tiny JSONL records can
/// expand substantially through repeated source locators, hashes and row data.
/// This is conservative allocation accounting, not a process-RSS quota.
const CASS_VIEW_RETAINED_MAX_BYTES: usize = 100 * 1024 * 1024;
#[cfg(test)]
const CASS_VIEW_STREAM_MEMORY_BUDGET_BYTES: usize = 10 * 1024 * 1024;

#[cfg(test)]
static CASS_VIEW_STREAM_PEAK_SAMPLE_BYTES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Options for one `ee import cass` run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CassImportOptions {
    /// Workspace path passed to `cass sessions --workspace`.
    pub workspace_path: PathBuf,
    /// Database path to write; defaults to `<workspace>/.ee/ee.db`.
    pub database_path: Option<PathBuf>,
    /// Maximum sessions to ask CASS to return.
    pub limit: u32,
    /// Only import sessions with known activity at or after this UTC cutoff.
    pub since: Option<DateTime<Utc>>,
    /// If true, query CASS but do not create files or write the DB.
    pub dry_run: bool,
    /// If true, capture the complete bounded transcript and refresh known sessions.
    pub include_spans: bool,
}

impl CassImportOptions {
    /// Build options with the project defaults.
    #[must_use]
    pub fn new(workspace_path: impl Into<PathBuf>) -> Self {
        Self {
            workspace_path: workspace_path.into(),
            database_path: None,
            limit: 10,
            since: None,
            dry_run: false,
            include_spans: true,
        }
    }

    /// Stable identity of this selection's resumable import ledger.
    ///
    /// Maintenance uses the same identity to observe retained progress after
    /// failure or cancellation without reading unrelated import ledgers.
    pub(crate) fn ledger_id(&self) -> String {
        let workspace_path = normalize_path(&self.workspace_path);
        let since = self.since.map(format_since_cutoff);
        stable_import_id(&source_id(&workspace_path, self.limit, since.as_deref()))
    }
}

/// Per-session import result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportedCassSession {
    pub source_path: String,
    pub session_id: Option<String>,
    pub index_job_id: Option<String>,
    pub status: ImportSessionStatus,
    /// Committed source whose optional error recall still needs a retry.
    pub recall_deferred: bool,
    pub spans_imported: u32,
    pub message_count: Option<u32>,
    pub missing_metadata: Vec<String>,
}

/// Response-affecting degradation emitted when an import refuses individual
/// session histories or its derived search-index publication fails.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CassImportDegradation {
    pub code: &'static str,
    pub severity: &'static str,
    pub message: String,
    pub repair: String,
}

impl CassImportDegradation {
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        json!({
            "code": self.code,
            "severity": self.severity,
            "message": self.message,
            "repair": self.repair,
        })
    }
}

/// Stable per-session status string.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportSessionStatus {
    Imported,
    Skipped,
    Excluded,
    WouldImport,
    /// This session was left untouched; later sessions were still processed.
    Refused(CassHistoryRefusal),
}

/// A capture or history-integrity refusal is local to one session, not a
/// storage outage. Keep this vocabulary closed so unrelated failures still
/// abort the run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CassHistoryRefusal {
    Changed,
    Missing,
    Unverifiable,
    SourceKeyUnavailable,
    Unstable,
    Oversized,
}

impl CassHistoryRefusal {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Changed => "cass_refresh_history_changed",
            Self::Missing => "cass_refresh_history_missing",
            Self::Unverifiable => "cass_refresh_history_unverifiable",
            Self::SourceKeyUnavailable => "cass_source_commitment_key_unavailable",
            Self::Unstable => "cass_source_changed_during_import",
            Self::Oversized => "cass_view_oversized",
        }
    }

    #[must_use]
    pub const fn repair(self) -> &'static str {
        match self {
            Self::Changed | Self::Missing => {
                "Restore the original complete CASS transcript before retrying this session; its retained evidence was not changed."
            }
            Self::Unverifiable => {
                "Inspect the original import and source backup: this legacy excerpt has no complete-source commitment. Retain its historical evidence; use --since to exclude it when importing newer sessions."
            }
            Self::SourceKeyUnavailable => {
                "Recover the original workspace authentication key with ee backup keys before retrying. A replacement or evicted key cannot verify historical CASS source; retained evidence was not rewritten."
            }
            Self::Unstable => {
                "Retry after the live session stops changing. No evidence from this incomplete snapshot was written."
            }
            Self::Oversized => {
                "Inspect the oversized CASS transcript before retrying. A view line exceeded 8 MiB, or the session exceeded its 100 MiB output or retained-evidence budget. No partial evidence was written."
            }
        }
    }

    fn from_db_error(error: &DbError) -> Option<Self> {
        let DbError::MalformedRow {
            operation: DbOperation::Execute,
            message,
        } = error
        else {
            return None;
        };
        [
            Self::Changed,
            Self::Missing,
            Self::Unverifiable,
            Self::SourceKeyUnavailable,
        ]
        .into_iter()
        .find(|reason| message.starts_with(&format!("{}:", reason.code())))
    }
}

impl ImportSessionStatus {
    /// Stable machine string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Imported => "imported",
            Self::Skipped => "skipped",
            Self::Excluded => "excluded",
            Self::WouldImport => "would_import",
            Self::Refused(_) => "refused",
        }
    }
}

/// Summary returned by `ee import cass`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CassImportReport {
    pub schema: &'static str,
    pub workspace_path: String,
    pub database_path: Option<String>,
    pub source_id: String,
    pub ledger_id: Option<String>,
    pub dry_run: bool,
    pub since: Option<String>,
    pub sessions_discovered: u32,
    pub sessions_imported: u32,
    pub sessions_skipped: u32,
    pub spans_imported: u32,
    pub index_jobs_queued: u32,
    pub index_required_action: Option<String>,
    pub status: String,
    pub sessions: Vec<ImportedCassSession>,
    /// Admission of the spans this run wrote, by policy reason
    /// (bd-reality-core-convergence-1azkt.49).
    pub evidence_admission: EvidenceAdmissionTally,
}

impl CassImportReport {
    /// Partial progress remains visible in the normal response envelope.
    /// An unprovable legacy source must never be described as a successful
    /// reconciliation or hidden among ordinary already-imported sessions.
    #[must_use]
    pub fn history_degradation(&self) -> Option<CassImportDegradation> {
        let refused = self
            .sessions
            .iter()
            .filter(|session| matches!(session.status, ImportSessionStatus::Refused(_)))
            .count();
        (refused > 0).then(|| CassImportDegradation {
            code: "cass_import_history_refused",
            severity: "high",
            message: format!(
                "{refused} CASS sessions were refused because their source exceeded the bounded capture limit, changed during capture, retained history changed, is missing, or cannot be verified across screening versions. Their evidence was preserved and other sessions were processed."
            ),
            repair: "Inspect sessions[].refusalCode and sessions[].repair; restore original source evidence before retrying refused sessions.".to_owned(),
        })
    }

    /// Report optional error recall that a retry of the same selection can resume.
    #[must_use]
    pub fn recall_degradation(&self) -> Option<CassImportDegradation> {
        let deferred = self
            .sessions
            .iter()
            .filter(|row| row.recall_deferred)
            .count();
        (deferred > 0).then(|| CassImportDegradation {
            code: "cass_import_recall_deferred",
            severity: "medium",
            message: format!(
                "Error recall is incomplete for {deferred} CASS sessions. Their source evidence is committed, but fingerprints and repair cards may be missing."
            ),
            repair: "Repeat the same ee import cass selection and inspect sessions[].recallStatus. If the failure persists, inspect the store with ee doctor --json.".to_owned(),
        })
    }

    /// Mark every queued import job as published and remove the obsolete
    /// manual-rebuild action.
    pub fn record_index_publish_success(&mut self) {
        self.index_required_action = None;
    }

    /// Preserve the committed import while truthfully reporting that its
    /// derived search index still requires the exact advertised rebuild.
    pub fn record_index_publish_failure(
        &mut self,
        detail: impl Into<String>,
    ) -> CassImportDegradation {
        let repair = self.index_required_action.clone().unwrap_or_else(|| {
            index_required_action(
                Path::new(&self.workspace_path),
                self.database_path.as_deref().map(Path::new),
            )
        });
        self.index_required_action = Some(repair.clone());
        CassImportDegradation {
            code: "cass_import_index_publish_failed",
            severity: "medium",
            message: format!(
                "Search index is stale because CASS import committed successfully, but search-index publication failed: {}; imported rows may be omitted until the index is rebuilt.",
                detail.into()
            ),
            repair,
        }
    }

    /// Render the stable JSON data payload for the response envelope.
    #[must_use]
    pub fn data_json(&self) -> JsonValue {
        let source_id = redact_import_report_source_ref(&self.source_id);
        json!({
            "schema": self.schema,
            "command": "import cass",
            "workspacePath": self.workspace_path,
            "databasePath": self.database_path,
            "sourceId": source_id,
            "ledgerId": self.ledger_id,
            "dryRun": self.dry_run,
            "since": self.since,
            "sessionsDiscovered": self.sessions_discovered,
            "sessionsImported": self.sessions_imported,
            "sessionsSkipped": self.sessions_skipped,
            "spansImported": self.spans_imported,
            "indexJobsQueued": self.index_jobs_queued,
            "indexRequiredAction": self.index_required_action,
            "status": self.status,
            "evidenceAdmission": {
                "admitted": self.evidence_admission.admitted,
                "quarantined": self.evidence_admission.quarantined,
                "quarantineReasons": self.evidence_admission.quarantine_reasons,
            },
            "sessions": self.sessions.iter().map(|session| {
                let source_path = redact_import_report_source_ref(&session.source_path);
                let mut value = json!({
                    "sourcePath": source_path,
                    "sessionId": session.session_id,
                    "indexJobId": session.index_job_id,
                    "status": session.status.as_str(),
                    "spansImported": session.spans_imported,
                    "messageCount": session.message_count,
                    "missingMetadata": session.missing_metadata,
                });
                if session.recall_deferred {
                    value["recallStatus"] = "deferred".into();
                }
                if let ImportSessionStatus::Refused(reason) = session.status {
                    value["refusalCode"] = reason.code().into();
                    value["repair"] = reason.repair().into();
                }
                value
            }).collect::<Vec<_>>(),
        })
    }

    /// Render a compact human summary.
    #[must_use]
    pub fn human_summary(&self) -> String {
        let mode = if self.dry_run { "DRY RUN: " } else { "" };
        let since = self
            .since
            .as_deref()
            .map_or_else(String::new, |cutoff| format!(" since {cutoff}"));
        let mut summary = format!(
            "{mode}CASS import {status}{since}: {imported} imported, {skipped} skipped, {spans} spans, {index_jobs} index jobs from {discovered} discovered sessions\n",
            status = self.status,
            imported = self.sessions_imported,
            skipped = self.sessions_skipped,
            spans = self.spans_imported,
            index_jobs = self.index_jobs_queued,
            discovered = self.sessions_discovered,
        );
        let admission = &self.evidence_admission;
        if admission.quarantined > 0 {
            let mut reasons = admission.quarantine_reasons.iter().collect::<Vec<_>>();
            reasons.sort_by(|left, right| right.1.cmp(left.1).then_with(|| left.0.cmp(right.0)));
            let reasons = reasons
                .iter()
                .take(5)
                .map(|(reason, count)| format!("{reason} {count}"))
                .collect::<Vec<_>>()
                .join(", ");
            summary.push_str(&format!(
                "  {admitted} spans searchable; {quarantined} kept out of search and packs ({reasons})\n",
                admitted = admission.admitted,
                quarantined = admission.quarantined,
            ));
        }
        if let Some(degradation) = self.history_degradation() {
            summary.push_str(&format!(
                "  {}: {}\n",
                degradation.code, degradation.message
            ));
            for session in &self.sessions {
                if let ImportSessionStatus::Refused(reason) = session.status {
                    summary.push_str(&format!(
                        "    {}: {}. {}\n",
                        session.session_id.as_deref().unwrap_or("unknown session"),
                        reason.code(),
                        reason.repair(),
                    ));
                }
            }
        }
        if let Some(degradation) = self.recall_degradation() {
            summary.push_str(&format!(
                "  {}: {} {}\n",
                degradation.code, degradation.message, degradation.repair
            ));
        }
        summary
    }

    /// Render the human summary with an actual post-import publication
    /// degradation.
    #[must_use]
    pub fn human_summary_with_degradation(
        &self,
        degradation: Option<&CassImportDegradation>,
    ) -> String {
        let mut output = self.human_summary();
        if let Some(degradation) = degradation {
            output.push_str(&format!(
                "  Degraded:\n    - {}: {} Repair: {}\n",
                degradation.code, degradation.message, degradation.repair
            ));
        }
        output
    }
}

fn redact_import_report_source_ref(value: &str) -> String {
    // Redact paths before inserting secret placeholders. Otherwise a `]` in
    // a generated placeholder terminates the path scan early and leaves a
    // trailing filename fragment such as `].jsonl` in the public report.
    let path_redacted = redact_import_report_path_like_segments(value);
    crate::policy::redact_secret_like_content(&path_redacted).content
}

fn redact_import_report_path_like_segments(value: &str) -> String {
    const REDACTED_PATH: &str = "[REDACTED_PATH]";

    let mut output = String::with_capacity(value.len());
    let mut cursor = 0;
    while cursor < value.len() {
        let Some(start) = value[cursor..]
            .char_indices()
            .map(|(relative, _)| cursor + relative)
            .find(|start| import_report_path_starts_at(value, *start))
        else {
            output.push_str(&value[cursor..]);
            break;
        };

        output.push_str(&value[cursor..start]);
        output.push_str(REDACTED_PATH);
        cursor = value[start..]
            .char_indices()
            .skip(1)
            .find_map(|(index, ch)| import_report_source_path_boundary(ch).then_some(start + index))
            .unwrap_or(value.len());
    }
    output
}

fn import_report_path_starts_at(value: &str, start: usize) -> bool {
    let candidate = &value[start..];
    if candidate
        .get(.."file://".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
    {
        return true;
    }

    let token_boundary_before = value[..start].chars().next_back().is_none_or(|previous| {
        previous.is_whitespace() || matches!(previous, '"' | '\'' | '`' | '(' | '[' | '{' | '=')
    });
    if candidate.starts_with('/') && token_boundary_before {
        return true;
    }

    let bytes = candidate.as_bytes();
    if bytes.len() >= 3
        && token_boundary_before
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
    {
        return true;
    }

    let unc_prefix = candidate.starts_with(r"\\") || candidate.starts_with("//");
    unc_prefix && token_boundary_before
}

fn import_report_source_path_boundary(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '?' | '#' | '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';' | '&'
    )
}

fn bounded_public_cass_text(value: &str, max_chars: usize) -> String {
    const TRUNCATED: &str = "[TRUNCATED]";
    let redacted = redact_import_report_source_ref(value);
    if redacted.chars().count() <= max_chars {
        return redacted;
    }
    let mut bounded = redacted.chars().take(max_chars).collect::<String>();
    bounded.push_str(TRUNCATED);
    bounded
}

/// Error produced by CASS import.
#[derive(Debug)]
pub enum CassImportError {
    Cancelled(asupersync::CancelReason),
    Configuration(crate::core::config_surface::ConfigSurfaceError),
    Cass(CassError),
    CassCommand {
        command: String,
        exit_code: Option<i32>,
        stderr: String,
        timed_out: bool,
        stderr_truncated: bool,
        stdout_line_count: Option<usize>,
        peak_stdout_line_bytes: Option<usize>,
        peak_stdout_buffer_bytes: Option<usize>,
    },
    InvalidJson {
        source: &'static str,
        message: String,
    },
    InvalidSince {
        value: String,
        message: String,
    },
    ViewOutputTooLarge,
    ViewEvidenceTooLarge {
        limit_bytes: usize,
    },
    Io {
        path: PathBuf,
        message: String,
    },
    Storage(DbError),
}

impl CassImportError {
    /// Return a useful repair hint when one is known.
    #[must_use]
    pub fn repair_hint(&self) -> Option<&str> {
        match self {
            Self::Cancelled(_) => Some("rerun the import to resume committed sessions"),
            Self::Configuration(_) => {
                Some("check runtime.import_batch_size with ee config explain")
            }
            Self::Cass(error) => error.repair_hint(),
            Self::CassCommand { .. } => Some("run cass health --json"),
            Self::InvalidJson { .. } => Some("run cass api-version --json and cass doctor --json"),
            Self::InvalidSince { .. } => Some("use --since with a duration like 90d, 24h, or 7d3h"),
            Self::ViewOutputTooLarge | Self::ViewEvidenceTooLarge { .. } => {
                Some(CassHistoryRefusal::Oversized.repair())
            }
            Self::Io { .. } => Some("check workspace and database path permissions"),
            Self::Storage(_) => Some("ee init --workspace . --repair-plan"),
        }
    }

    /// Return the redacted upstream repair command/hint and rationale when a
    /// failed CASS subprocess payload supplies `error.hint` or `error.repair`
    /// (bd-reality-core-convergence-1azkt.69).
    #[must_use]
    pub fn upstream_repair_action(&self) -> Option<(String, String)> {
        match self {
            Self::CassCommand { stderr, .. } => extract_upstream_cass_repair_hint(stderr),
            _ => None,
        }
    }

    /// Return the best repair string for `ee.error.v2`, preferring a redacted
    /// upstream subprocess repair hint over the generic fallback when present.
    #[must_use]
    pub fn resolved_repair_hint(&self) -> Option<String> {
        if let Some((repair, _)) = self.upstream_repair_action() {
            return Some(repair);
        }
        self.repair_hint().map(str::to_owned)
    }

    /// Render redaction-safe subprocess supervision diagnostics for failures
    /// where the adapter has structured cleanup evidence.
    #[must_use]
    pub fn subprocess_diagnostics_json(&self) -> Option<JsonValue> {
        match self {
            Self::Cass(CassError::StdoutLineTooLong { limit_bytes }) => {
                Some(cass_stdout_line_cap_diagnostics_json(Some(*limit_bytes)))
            }
            Self::Cass(CassError::Io { message }) => cass_io_subprocess_diagnostics_json(message),
            Self::CassCommand {
                command,
                exit_code,
                stderr,
                timed_out,
                stderr_truncated,
                stdout_line_count,
                peak_stdout_line_bytes,
                peak_stdout_buffer_bytes,
            } => Some(cass_command_subprocess_diagnostics_json(
                command,
                *exit_code,
                stderr,
                *timed_out,
                *stderr_truncated,
                *stdout_line_count,
                *peak_stdout_line_bytes,
                *peak_stdout_buffer_bytes,
            )),
            _ => None,
        }
    }

    /// Preserve the request's exact cause on the CLI cancellation surface.
    #[must_use]
    pub const fn cancellation_reason(&self) -> Option<&asupersync::CancelReason> {
        match self {
            Self::Cancelled(reason) | Self::Cass(CassError::Cancelled(reason)) => Some(reason),
            _ => None,
        }
    }
}

impl fmt::Display for CassImportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled(reason) => formatter.write_str(&bounded_public_cass_text(
                &crate::core::outcome::cancel_message(reason),
                2_048,
            )),
            Self::Configuration(error) => {
                formatter.write_str(&bounded_public_cass_text(&error.to_string(), 2_048))
            }
            Self::Cass(error) => {
                formatter.write_str(&bounded_public_cass_text(&error.to_string(), 2_048))
            }
            Self::CassCommand {
                command,
                exit_code,
                stderr,
                ..
            } => {
                let command = bounded_public_cass_text(command, 512);
                let stderr = bounded_public_cass_text(stderr, 2_048);
                write!(
                    formatter,
                    "cass command `{command}` failed with exit {exit_code:?}: {stderr}",
                )
            }
            Self::InvalidJson { source, message } => {
                let message = bounded_public_cass_text(message, 2_048);
                write!(formatter, "invalid CASS {source} JSON: {message}")
            }
            Self::InvalidSince { value, message } => {
                let value = bounded_public_cass_text(value, 512);
                let message = bounded_public_cass_text(message, 2_048);
                write!(formatter, "invalid --since value `{value}`: {message}")
            }
            Self::ViewOutputTooLarge => write!(
                formatter,
                "CASS view output exceeds total session byte limit ({CASS_VIEW_STDOUT_TOTAL_MAX_BYTES} bytes)"
            ),
            Self::ViewEvidenceTooLarge { limit_bytes } => write!(
                formatter,
                "CASS view evidence exceeds retained session byte limit ({limit_bytes} bytes)"
            ),
            Self::Io { path, message } => {
                let path = bounded_public_cass_text(path.to_string_lossy().as_ref(), 1_024);
                let message = bounded_public_cass_text(message, 2_048);
                write!(formatter, "I/O error at {path}: {message}")
            }
            Self::Storage(error) => {
                formatter.write_str(&bounded_public_cass_text(&error.to_string(), 2_048))
            }
        }
    }
}

impl std::error::Error for CassImportError {}

impl From<CassError> for CassImportError {
    fn from(error: CassError) -> Self {
        match error {
            CassError::Cancelled(reason) => Self::Cancelled(reason),
            error => Self::Cass(error),
        }
    }
}

impl From<DbError> for CassImportError {
    fn from(error: DbError) -> Self {
        if let DbError::SqlModel { source, .. } = &error
            && (matches!(source.as_ref(), sqlmodel_core::Error::Cancelled)
                || matches!(source.as_ref(), sqlmodel_core::Error::Query(query)
                    if query.kind == sqlmodel_core::error::QueryErrorKind::Cancelled))
        {
            let reason = asupersync::Cx::current()
                .and_then(|cx| cx.cancel_reason())
                .unwrap_or_else(|| {
                    asupersync::CancelReason::user("CASS import storage operation cancelled")
                });
            return Self::Cancelled(reason);
        }
        Self::Storage(error)
    }
}

fn cass_stdout_line_cap_diagnostics_json(limit_bytes: Option<usize>) -> JsonValue {
    json!({
        "schema": CASS_SUBPROCESS_DIAGNOSTICS_SCHEMA_V1,
        "outcome": "cap_error",
        "command": null,
        "cap": {
            "stream": "stdout",
            "kind": "line",
            "limitBytes": limit_bytes,
        },
        "timeout": false,
        "killAttempted": true,
        "reapSucceeded": true,
        "stderrCapture": {
            "truncated": false,
            "captureCapExceeded": false,
        },
        "peakStreamedStdoutLineBufferBytes": null,
        "unavailable": {
            "command": "cap error surfaced before the higher-level command wrapper was built",
            "peakStreamedStdoutLineBufferBytes": "reader returned the cap error before a stream outcome was emitted",
        },
    })
}

fn cass_io_subprocess_diagnostics_json(message: &str) -> Option<JsonValue> {
    let lower = message.to_lowercase();
    if !lower.contains("cass subprocess") {
        return None;
    }

    if lower.contains("stdout line exceeded") {
        return Some(cass_stdout_line_cap_diagnostics_json(first_usize_in_text(
            message,
        )));
    }

    if lower.contains("stdout line was not valid utf-8") {
        return Some(json!({
            "schema": CASS_SUBPROCESS_DIAGNOSTICS_SCHEMA_V1,
            "outcome": "invalid_utf8",
            "command": null,
            "cap": null,
            "timeout": false,
            "killAttempted": true,
            "reapSucceeded": true,
            "stderrCapture": {
                "truncated": false,
                "captureCapExceeded": false,
            },
            "peakStreamedStdoutLineBufferBytes": null,
            "unavailable": {
                "command": "UTF-8 error surfaced before the higher-level command wrapper was built",
                "peakStreamedStdoutLineBufferBytes": "reader returned the UTF-8 error before a stream outcome was emitted",
            },
        }));
    }

    if lower.contains("exceeded") && lower.contains("byte capture limit") {
        let stream = if lower.contains(" stderr ") {
            "stderr"
        } else if lower.contains(" stdout ") {
            "stdout"
        } else {
            "unknown"
        };
        return Some(json!({
            "schema": CASS_SUBPROCESS_DIAGNOSTICS_SCHEMA_V1,
            "outcome": "cap_error",
            "command": null,
            "cap": {
                "stream": stream,
                "kind": "capture",
                "limitBytes": first_usize_in_text(message),
            },
            "timeout": false,
            "killAttempted": true,
            "reapSucceeded": true,
            "stderrCapture": {
                "truncated": false,
                "captureCapExceeded": stream == "stderr",
            },
            "peakStreamedStdoutLineBufferBytes": null,
            "unavailable": {
                "command": "capture-cap error surfaced before the higher-level command wrapper was built",
                "peakStreamedStdoutLineBufferBytes": "not available for whole-pipe capture mode",
            },
        }));
    }

    None
}

fn cass_command_subprocess_diagnostics_json(
    command: &str,
    exit_code: Option<i32>,
    stderr: &str,
    timed_out: bool,
    stderr_truncated: bool,
    stdout_line_count: Option<usize>,
    peak_stdout_line_bytes: Option<usize>,
    peak_stdout_buffer_bytes: Option<usize>,
) -> JsonValue {
    let command = bounded_public_cass_text(command, 512);
    json!({
        "schema": CASS_SUBPROCESS_DIAGNOSTICS_SCHEMA_V1,
        "outcome": if timed_out { "timeout" } else { "cass_command_failure" },
        "command": command,
        "exitCode": exit_code,
        "cap": null,
        "timeout": timed_out,
        "killAttempted": timed_out,
        "reapSucceeded": if timed_out { Some(true) } else { None },
        "reapUnavailableReason": if timed_out {
            None
        } else {
            Some("subprocess exited before adapter cleanup was required")
        },
        "stderrCapture": {
            "truncated": stderr_truncated,
            "captureCapExceeded": false,
            "capturedBytes": stderr.len(),
        },
        "stdoutLineCount": stdout_line_count,
        "peakStreamedStdoutLineBytes": peak_stdout_line_bytes,
        "peakStreamedStdoutLineBufferBytes": peak_stdout_buffer_bytes,
    })
}

fn first_usize_in_text(text: &str) -> Option<usize> {
    text.split(|ch: char| !ch.is_ascii_digit())
        .find(|token| !token.is_empty())
        .and_then(|token| token.parse().ok())
}

fn upstream_cass_repair_hint(value: &JsonValue) -> Option<&str> {
    [
        value.pointer("/error/repair"),
        value.pointer("/error/hint"),
        value.get("repair"),
        value.get("hint"),
    ]
    .into_iter()
    .flatten()
    .filter_map(JsonValue::as_str)
    .map(str::trim)
    .find(|hint| !hint.is_empty())
}

fn parse_upstream_cass_error_json(text: &str) -> Option<JsonValue> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<JsonValue>(trimmed)
        && upstream_cass_repair_hint(&value).is_some()
    {
        return Some(value);
    }
    for line in trimmed.lines() {
        let line = line.trim();
        if line.starts_with('{')
            && line.ends_with('}')
            && let Ok(value) = serde_json::from_str::<JsonValue>(line)
            && upstream_cass_repair_hint(&value).is_some()
        {
            return Some(value);
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    (start < end)
        .then(|| serde_json::from_str::<JsonValue>(&trimmed[start..=end]).ok())
        .flatten()
        .filter(|value| upstream_cass_repair_hint(value).is_some())
}

fn extract_actionable_cass_or_ee_command(redacted_hint: &str) -> Option<String> {
    let trimmed = redacted_hint.trim().trim_end_matches('.').trim();
    if trimmed.starts_with("cass ") || trimmed.starts_with("ee ") {
        return Some(trimmed.to_string());
    }
    if let Some(prefix) = trimmed.get(..4)
        && prefix.eq_ignore_ascii_case("run ")
        && let Some(command) = trimmed.get(4..)
    {
        let command = command.trim_start();
        if command.starts_with("cass ") || command.starts_with("ee ") {
            return Some(command.to_string());
        }
    }
    for quote in ['\'', '`', '"'] {
        let mut rest = redacted_hint;
        while let Some(open_idx) = rest.find(quote) {
            let after_open = &rest[open_idx + quote.len_utf8()..];
            let Some(close_idx) = after_open.find(quote) else {
                break;
            };
            let candidate = after_open[..close_idx].trim();
            if candidate.starts_with("cass ") || candidate.starts_with("ee ") {
                return Some(candidate.to_string());
            }
            rest = &after_open[close_idx + quote.len_utf8()..];
        }
    }
    None
}

fn extract_upstream_cass_repair_hint(stderr: &str) -> Option<(String, String)> {
    let value = parse_upstream_cass_error_json(stderr)?;
    let raw_hint = upstream_cass_repair_hint(&value)?;
    let redacted_hint = bounded_public_cass_text(raw_hint, 512);
    let redacted_trimmed = redacted_hint.trim();
    if redacted_trimmed.is_empty() {
        return None;
    }
    let repair = extract_actionable_cass_or_ee_command(redacted_trimmed)
        .unwrap_or_else(|| redacted_trimmed.to_string());
    Some((repair, redacted_trimmed.to_string()))
}

/// Bounded summary of CASS import parser output for fuzzing and parser
/// contract checks without exposing private storage-row construction types.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CassImportParseSummary {
    pub accepted_items: u32,
    pub max_line: u32,
    pub max_excerpt_bytes: usize,
}

/// Parse CASS `sessions --json` bytes through the same import parser used by
/// the real importer, returning bounded public facts for fuzz harnesses.
///
/// # Errors
///
/// Returns [`CassImportError::InvalidJson`] when CASS emits malformed or
/// structurally invalid session discovery JSON.
pub fn parse_sessions_json_summary(
    input: &[u8],
) -> Result<CassImportParseSummary, CassImportError> {
    let sessions = parse_sessions_json(input)?;
    Ok(CassImportParseSummary {
        accepted_items: saturating_len(sessions.len()),
        max_line: 0,
        max_excerpt_bytes: 0,
    })
}

/// Parse CASS `view --json` bytes through the same import parser used by the
/// real importer, returning bounded public facts for fuzz harnesses.
///
/// # Errors
///
/// Returns [`CassImportError::InvalidJson`] when CASS emits malformed or
/// structurally invalid view JSON.
pub fn parse_view_json_summary(
    input: &[u8],
    source_path: &str,
) -> Result<CassImportParseSummary, CassImportError> {
    let spans = parse_view_json(input, source_path)?;
    let max_line = spans
        .iter()
        .map(|span| span.end_line)
        .max()
        .unwrap_or_default();
    let max_excerpt_bytes = spans
        .iter()
        .map(|span| span.excerpt.len())
        .max()
        .unwrap_or_default();
    Ok(CassImportParseSummary {
        accepted_items: saturating_len(spans.len()),
        max_line,
        max_excerpt_bytes,
    })
}

/// Run one CASS import operation.
///
/// # Errors
///
/// Returns [`CassImportError`] for CASS process failures, malformed JSON,
/// filesystem setup failures, or storage errors.
pub fn import_cass_sessions(
    client: &CassClient,
    options: &CassImportOptions,
) -> Result<CassImportReport, CassImportError> {
    cass_request_checkpoint()?;
    let workspace_path = normalize_path(&options.workspace_path);
    let import_batch_size = crate::core::config_surface::resolve_import_batch_size(&workspace_path)
        .map_err(CassImportError::Configuration)?;
    let since_cutoff = options.since.map(format_since_cutoff);
    let source_id = source_id(&workspace_path, options.limit, since_cutoff.as_deref());
    let sessions = filter_sessions_since(
        discover_sessions(client, &workspace_path, options.limit)?,
        options.since,
    )?;
    validate_session_workspaces(&sessions, &workspace_path)?;
    // CASS is an external producer: its --limit argument is not an enforced
    // import budget. Refuse an oversized positive-limit selection before any
    // store or ledger is created. Preserve the existing upstream-defined
    // zero-limit behavior; bounded maintenance jobs never submit zero.
    if options.limit > 0 && sessions.len() > options.limit as usize {
        return Err(CassImportError::InvalidJson {
            source: "sessions",
            message: format!(
                "CASS returned {} selected sessions, exceeding the requested limit of {}",
                sessions.len(),
                options.limit,
            ),
        });
    }
    cass_request_checkpoint()?;

    if options.dry_run {
        return Ok(dry_run_report(
            workspace_path,
            source_id,
            since_cutoff,
            sessions,
        ));
    }

    let database_path = resolve_database_path(options).map_err(CassImportError::Configuration)?;
    let import_batch_rows =
        crate::core::config_surface::resolve_runtime_import_batch_size_override(&workspace_path)
            .map_err(CassImportError::Configuration)?
            .unwrap_or(refresh::REFRESH_WRITE_BATCH_ROWS);
    ensure_database_parent(&database_path)?;
    let connection = DbConnection::open(DatabaseConfig::file(database_path.clone()))?;
    connection.migrate()?;
    let workspace_id = ensure_workspace(&connection, &workspace_path)?;
    let ledger_id = ensure_running_ledger(&connection, &workspace_id, &source_id)?;

    let mut cursor = ImportCursor::new();
    // Discovery already returned the complete selection. A cancellation
    // between sessions must not describe the committed prefix as complete.
    cursor.sessions_discovered = saturating_len(sessions.len());
    let mut session_reports = Vec::with_capacity(sessions.len());
    let mut imported = 0_u32;
    let mut skipped = 0_u32;
    let mut spans_imported = 0_u32;
    let mut index_jobs_queued = 0_u32;
    let mut evidence_admission = EvidenceAdmissionTally::default();
    let mut first_history_refusal = None;
    let mut first_recall_failure = None;

    let import_result: Result<(), CassImportError> = (|| {
        for session in sessions {
            cass_request_checkpoint()?;
            let candidate_session_id = stable_session_id(&workspace_id, &session.source_path);
            let candidate_source_hash =
                crate::db::cass_session_source_identity_hash(&session.source_path);
            if connection.is_cass_session_excluded(
                &workspace_id,
                &candidate_session_id,
                Some(&candidate_source_hash),
            )? {
                cursor.record_skipped();
                skipped = skipped.saturating_add(1);
                session_reports.push(ImportedCassSession {
                    source_path: session.source_path,
                    session_id: Some(candidate_session_id),
                    index_job_id: None,
                    status: ImportSessionStatus::Excluded,
                    recall_deferred: false,
                    spans_imported: 0,
                    message_count: session.message_count,
                    missing_metadata: session.missing_metadata,
                });
                continue;
            }
            let spans = if options.include_spans {
                match view_session_spans(client, &session.source_path, import_batch_size) {
                    Ok(spans) => spans,
                    Err(error) => {
                        let Some(reason) = view_session_refusal(&error) else {
                            return Err(error);
                        };
                        first_history_refusal.get_or_insert(error);
                        cursor.record_skipped();
                        skipped = skipped.saturating_add(1);
                        session_reports.push(ImportedCassSession {
                            source_path: session.source_path,
                            session_id: None,
                            index_job_id: None,
                            status: ImportSessionStatus::Refused(reason),
                            recall_deferred: false,
                            spans_imported: 0,
                            message_count: session.message_count,
                            missing_metadata: session.missing_metadata,
                        });
                        continue;
                    }
                }
            } else {
                Vec::new()
            };
            cass_request_checkpoint()?;

            // CASS subprocesses run before this bounded key lease. Keep one
            // durable key window through the session transaction so rotation
            // cannot evict the key between source verification and commit.
            let source_key = if spans.is_empty() {
                None
            } else {
                Some(open_cass_source_key(
                    &connection,
                    &workspace_id,
                    &workspace_path,
                )?)
            };
            let source_root = source_key.as_deref();
            match persist_session_import_with_source_key(
                &connection,
                &workspace_id,
                &session,
                &spans,
                source_root,
                import_batch_rows,
            )? {
                SessionImportPersistResult::Excluded { session_id } => {
                    drop(source_key);
                    cursor.record_skipped();
                    skipped = skipped.saturating_add(1);
                    session_reports.push(ImportedCassSession {
                        source_path: session.source_path,
                        session_id: Some(session_id),
                        index_job_id: None,
                        status: ImportSessionStatus::Excluded,
                        recall_deferred: false,
                        spans_imported: 0,
                        message_count: session.message_count,
                        missing_metadata: session.missing_metadata,
                    });
                    continue;
                }
                SessionImportPersistResult::Skipped { session_id } => {
                    // A known session may have grown, or its first import may
                    // have omitted evidence. Revisit only when the caller has
                    // explicitly requested spans and obtained a complete view.
                    let refreshed = if options.include_spans {
                        match refresh::refresh_session_with_source_key_and_batch_rows(
                            &connection,
                            &workspace_id,
                            &session_id,
                            &session,
                            &spans,
                            source_root,
                            import_batch_rows,
                        ) {
                            Ok(report) => Some(report),
                            Err(error) => {
                                let Some(reason) = CassHistoryRefusal::from_db_error(&error) else {
                                    return Err(error.into());
                                };
                                first_history_refusal
                                    .get_or_insert(CassImportError::Storage(error));
                                cursor.record_skipped();
                                skipped = skipped.saturating_add(1);
                                session_reports.push(ImportedCassSession {
                                    source_path: session.source_path,
                                    session_id: Some(session_id),
                                    index_job_id: None,
                                    status: ImportSessionStatus::Refused(reason),
                                    recall_deferred: false,
                                    spans_imported: 0,
                                    message_count: session.message_count,
                                    missing_metadata: session.missing_metadata,
                                });
                                continue;
                            }
                        }
                    } else {
                        None
                    };
                    drop(source_key);
                    if refreshed.as_ref().is_some_and(|report| report.excluded) {
                        cursor.record_skipped();
                        skipped = skipped.saturating_add(1);
                        session_reports.push(ImportedCassSession {
                            source_path: session.source_path,
                            session_id: Some(session_id),
                            index_job_id: None,
                            status: ImportSessionStatus::Excluded,
                            recall_deferred: false,
                            spans_imported: 0,
                            message_count: session.message_count,
                            missing_metadata: session.missing_metadata,
                        });
                        continue;
                    }
                    let changed = refreshed.as_ref().is_some_and(|report| report.changed);
                    let mut session_spans = 0;
                    let index_job_id = if let Some(report) = refreshed {
                        session_spans = saturating_len(report.added_lines.len());
                        evidence_admission.merge(&report.admission);
                        for line in report.added_lines {
                            cursor.record_span(&session.source_path, line);
                        }
                        report.index_job_id
                    } else {
                        refresh::reconcile_session_publication(
                            &connection,
                            &workspace_id,
                            &session_id,
                        )?
                    };
                    // These source changes have committed independently of
                    // optional derivation. Save their progress before the next
                    // checkpoint so resume cannot lose or double count them.
                    if changed {
                        cursor.record_imported(&session.source_path);
                        imported = imported.saturating_add(1);
                        spans_imported = spans_imported.saturating_add(session_spans);
                    } else {
                        cursor.record_skipped();
                        skipped = skipped.saturating_add(1);
                    }
                    cass_request_checkpoint()?;
                    // A recovered derivation can add searchable evidence after
                    // the source snapshot's job has already completed. Prefer
                    // its publication obligation; the coalesced publisher also
                    // drains any pending source jobs for this session.
                    let (index_job_id, recall_deferred) = import_recall_publication(
                        &connection,
                        &workspace_id,
                        &session_id,
                        index_job_id,
                        &mut first_recall_failure,
                    );
                    cass_request_checkpoint()?;
                    if index_job_id.is_some() {
                        index_jobs_queued = index_jobs_queued.saturating_add(1);
                    }
                    session_reports.push(ImportedCassSession {
                        source_path: session.source_path,
                        session_id: Some(session_id),
                        index_job_id,
                        status: if changed {
                            ImportSessionStatus::Imported
                        } else {
                            ImportSessionStatus::Skipped
                        },
                        recall_deferred,
                        spans_imported: session_spans,
                        message_count: session.message_count,
                        missing_metadata: session.missing_metadata,
                    });
                    continue;
                }
                SessionImportPersistResult::Imported {
                    session_id,
                    index_job_id,
                    admission,
                } => {
                    drop(source_key);
                    evidence_admission.merge(&admission);
                    for span in &spans {
                        cursor.record_span(&session.source_path, span.end_line);
                    }
                    let session_spans = saturating_len(spans.len());
                    spans_imported = spans_imported.saturating_add(session_spans);
                    cursor.record_imported(&session.source_path);
                    imported = imported.saturating_add(1);
                    cass_request_checkpoint()?;
                    let (index_job_id, recall_deferred) = import_recall_publication(
                        &connection,
                        &workspace_id,
                        &session_id,
                        Some(index_job_id),
                        &mut first_recall_failure,
                    );
                    cass_request_checkpoint()?;

                    index_jobs_queued = index_jobs_queued.saturating_add(1);
                    session_reports.push(ImportedCassSession {
                        source_path: session.source_path,
                        session_id: Some(session_id),
                        index_job_id,
                        status: ImportSessionStatus::Imported,
                        recall_deferred,
                        spans_imported: session_spans,
                        message_count: session.message_count,
                        missing_metadata: session.missing_metadata,
                    });
                }
            }
        }
        cass_request_checkpoint()?;
        Ok(())
    })();

    if let Err(error) = import_result {
        let finalized = complete_ledger(
            &connection,
            &ledger_id,
            &cursor,
            imported,
            spans_imported,
            Some(&error),
        );
        if let Err(finalization_error) = finalized {
            if error.cancellation_reason().is_none() {
                return Err(finalization_error.into());
            }
            // Cleanup failure must not replace the caller's cancellation.
            // Source transactions and pending publication jobs stay durable.
            tracing::warn!(
                ledger_id,
                error = %finalization_error,
                "could not finalize the cancelled CASS import ledger"
            );
        }
        return Err(error);
    }

    complete_ledger(
        &connection,
        &ledger_id,
        &cursor,
        imported,
        spans_imported,
        first_history_refusal
            .as_ref()
            .or(first_recall_failure.as_ref()),
    )?;

    Ok(CassImportReport {
        schema: IMPORT_CASS_SCHEMA_V1,
        workspace_path: workspace_path.to_string_lossy().into_owned(),
        database_path: Some(database_path.to_string_lossy().into_owned()),
        source_id,
        ledger_id: Some(ledger_id),
        dry_run: false,
        since: since_cutoff,
        sessions_discovered: cursor.sessions_discovered,
        sessions_imported: imported,
        sessions_skipped: skipped,
        spans_imported,
        index_jobs_queued,
        index_required_action: Some(index_required_action(&workspace_path, Some(&database_path))),
        status: if first_history_refusal.is_some() {
            "completed_with_refusals"
        } else if first_recall_failure.is_some() {
            "completed_with_deferred_recall"
        } else {
            "completed"
        }
        .to_string(),
        sessions: session_reports,
        evidence_admission,
    })
}

/// Import under the caller's request budget, preserving that context through
/// subprocess supervision, storage retries, and derived evidence writes.
///
/// # Errors
///
/// Returns the same failures as [`import_cass_sessions`], including the exact
/// caller cancellation reason. Completed session transactions remain durable.
pub fn import_cass_sessions_with_cx(
    cx: &asupersync::Cx,
    client: &CassClient,
    options: &CassImportOptions,
) -> Result<CassImportReport, CassImportError> {
    let _ambient = asupersync::Cx::set_current(Some(cx.clone()));
    import_cass_sessions(client, options)
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SessionImportPersistResult {
    Imported {
        session_id: String,
        index_job_id: String,
        admission: EvidenceAdmissionTally,
    },
    Skipped {
        session_id: String,
    },
    Excluded {
        session_id: String,
    },
}

fn persist_session_import_with_source_key(
    connection: &DbConnection,
    workspace_id: &str,
    session: &CassSessionInfo,
    spans: &[CassViewSpanForImport],
    source_root: Option<&StoreAuthRoot>,
    max_batch_rows: usize,
) -> Result<SessionImportPersistResult, DbError> {
    let session_id = stable_session_id(workspace_id, &session.source_path);
    let source_hash = crate::db::cass_session_source_identity_hash(&session.source_path);
    let index_job_id = stable_search_index_job_id(workspace_id, &session_id);

    with_import_session_transaction(connection, || {
        if connection.is_cass_session_excluded(workspace_id, &session_id, Some(&source_hash))? {
            return Ok(SessionImportPersistResult::Excluded {
                session_id: session_id.clone(),
            });
        }
        if let Some(existing) =
            connection.get_session_by_cass_id(workspace_id, &session.source_path)?
        {
            if connection.is_stored_session_excluded(workspace_id, &existing)? {
                return Ok(SessionImportPersistResult::Excluded {
                    session_id: existing.id,
                });
            }
            return Ok(SessionImportPersistResult::Skipped {
                session_id: existing.id,
            });
        }

        connection.insert_session(&session_id, &session_input(workspace_id, session))?;
        let stored_session =
            connection
                .get_session(&session_id)?
                .ok_or_else(|| DbError::MalformedRow {
                    operation: DbOperation::Query,
                    message: "imported session row is missing inside its own transaction"
                        .to_owned(),
                })?;
        // The complete source is retained for history checks, but preparing
        // another session-sized copy (then another in the DB writer) defeats
        // the streaming capture's memory bound. Initial and growing imports
        // share bounded preparation inside this one session transaction.
        let admission = refresh::insert_initial_spans_with_batch_rows(
            connection,
            workspace_id,
            &stored_session,
            spans,
            source_root,
            max_batch_rows,
        )?;
        connection.insert_search_index_job(
            &index_job_id,
            &search_index_job_input(workspace_id, &session_id),
        )?;
        Ok(SessionImportPersistResult::Imported {
            session_id: session_id.clone(),
            index_job_id: index_job_id.clone(),
            admission,
        })
    })
}

fn with_import_session_transaction<T>(
    connection: &DbConnection,
    mut operation: impl FnMut() -> Result<T, DbError>,
) -> Result<T, DbError> {
    const MAX_ATTEMPTS: usize = 16;
    let mut last_retryable_error = None;

    for attempt in 0..MAX_ATTEMPTS {
        crate::db::sleep_retry_delay_or_cancel(DbOperation::BeginTransaction, Duration::ZERO)?;
        // Keep the database writer fence for the entire read/check/write
        // transaction. Locking individual statements lets a competing importer
        // exhaust its busy retries while the first transaction is still open.
        match connection.with_transaction(|| {
            let result = operation()?;
            crate::db::sleep_retry_delay_or_cancel(DbOperation::CommitTransaction, Duration::ZERO)?;
            Ok(result)
        }) {
            Ok(result) => return Ok(result),
            Err(error) if import_session_transaction_error_is_retryable(&error) => {
                last_retryable_error = Some(error);
            }
            Err(error) => return Err(error),
        }

        if attempt + 1 < MAX_ATTEMPTS {
            crate::db::sleep_retry_delay_or_cancel(
                DbOperation::BeginTransaction,
                import_session_transaction_retry_delay(attempt),
            )?;
        }
    }

    match last_retryable_error {
        Some(error) => Err(error),
        None => Err(DbError::MalformedRow {
            operation: DbOperation::CommitTransaction,
            message: "import session transaction retry loop exhausted without a retryable error"
                .to_string(),
        }),
    }
}

fn import_session_transaction_error_is_retryable(error: &DbError) -> bool {
    let DbError::SqlModel { source, .. } = error else {
        return false;
    };

    match source.as_ref() {
        sqlmodel_core::Error::Connection(connection) => {
            matches!(
                connection.kind,
                sqlmodel_core::error::ConnectionErrorKind::Connect
            ) && sqlite_contention_message_is_retryable(&connection.message)
        }
        sqlmodel_core::Error::Query(query) => match query.kind {
            sqlmodel_core::error::QueryErrorKind::Deadlock
            | sqlmodel_core::error::QueryErrorKind::Serialization => true,
            // SQLModel maps FrankenSQLite Busy/BusyRecovery to Timeout.
            // Only contention timeouts are retryable; an ordinary query
            // deadline must still terminate the import.
            sqlmodel_core::error::QueryErrorKind::Database
            | sqlmodel_core::error::QueryErrorKind::Timeout => {
                sqlite_contention_message_is_retryable(&query.message)
            }
            sqlmodel_core::error::QueryErrorKind::Syntax
            | sqlmodel_core::error::QueryErrorKind::Constraint
            | sqlmodel_core::error::QueryErrorKind::NotFound
            | sqlmodel_core::error::QueryErrorKind::Permission
            | sqlmodel_core::error::QueryErrorKind::DataTruncation
            | sqlmodel_core::error::QueryErrorKind::Cancelled => false,
        },
        sqlmodel_core::Error::Type(_)
        | sqlmodel_core::Error::Transaction(_)
        | sqlmodel_core::Error::Protocol(_)
        | sqlmodel_core::Error::Pool(_)
        | sqlmodel_core::Error::Schema(_)
        | sqlmodel_core::Error::Config(_)
        | sqlmodel_core::Error::Validation(_)
        | sqlmodel_core::Error::Io(_)
        | sqlmodel_core::Error::Timeout
        | sqlmodel_core::Error::Cancelled
        | sqlmodel_core::Error::Serde(_)
        | sqlmodel_core::Error::Custom(_) => false,
    }
}

fn sqlite_contention_message_is_retryable(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("database is busy") || message.contains("snapshot conflict")
}

fn import_session_transaction_retry_delay(attempt: usize) -> Duration {
    const BASE_DELAY_MS: u64 = 1;
    const MAX_DELAY_MS: u64 = 50;

    let multiplier = 1_u64 << attempt.min(6);
    Duration::from_millis(BASE_DELAY_MS.saturating_mul(multiplier).min(MAX_DELAY_MS))
}

fn discover_sessions(
    client: &CassClient,
    workspace_path: &Path,
    limit: u32,
) -> Result<Vec<CassSessionInfo>, CassImportError> {
    let invocation = client.import_sessions_invocation(workspace_path, limit)?;
    let outcome = client.run(&invocation)?;
    ensure_successful_outcome(&outcome, "cass sessions")?;
    parse_sessions_json(outcome.stdout_bytes())
}

/// CASS intentionally includes sessions recorded in parent or child working
/// directories. Preserve that contract, but never relabel an unrelated
/// repository's history with the selected workspace's durable identity.
/// Legacy producers may omit the optional workspace observation altogether.
fn validate_session_workspaces(
    sessions: &[CassSessionInfo],
    workspace_path: &Path,
) -> Result<(), CassImportError> {
    let selected = canonical_cass_workspace_path(workspace_path)?;
    for session in sessions {
        let Some(reported) = session.workspace_dir.as_deref() else {
            continue;
        };
        let observed = canonical_reported_workspace(reported)?;
        if !observed.starts_with(&selected) && !selected.starts_with(&observed) {
            return Err(CassImportError::InvalidJson {
                source: "sessions",
                message: "CASS returned a session outside the requested workspace ancestry"
                    .to_owned(),
            });
        }
    }
    Ok(())
}

fn canonical_reported_workspace(reported: &str) -> Result<PathBuf, CassImportError> {
    let reported = Path::new(reported);
    if !reported.is_absolute() {
        return Err(CassImportError::InvalidJson {
            source: "sessions",
            message: "session workspace must be an absolute path when present".to_owned(),
        });
    }
    canonical_cass_workspace_path(reported)
}

/// Resolve the existing prefix before normalizing an absent historical suffix.
/// Falling back to the entire lexical path would hide an existing escape link
/// in `/selected/link/missing-child` and reject equivalent workspace aliases.
fn canonical_cass_workspace_path(path: &Path) -> Result<PathBuf, CassImportError> {
    let unresolved = || CassImportError::InvalidJson {
        source: "sessions",
        message: "session workspace could not be resolved without ambiguity".to_owned(),
    };
    let boundary = crate::util::fs_boundary().map_err(|_| unresolved())?;
    let absolute = if let Some(boundary) = &boundary {
        boundary.ensure_within(path).map_err(|_| unresolved())?
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| unresolved())?
            .join(path)
    };
    let resolve_existing = |candidate: &Path| -> Result<Option<PathBuf>, CassImportError> {
        match crate::util::canonicalize_path(candidate) {
            Ok(canonical) => Ok(Some(canonical)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A dangling symlink is not a missing directory. Do not erase
                // its unresolved target by appending the link name lexically.
                match std::fs::symlink_metadata(candidate) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                    _ => Err(unresolved()),
                }
            }
            Err(_) => Err(unresolved()),
        }
    };
    let mut ancestor = absolute.as_path();
    let mut suffix: Vec<Component<'_>> = Vec::new();
    loop {
        match resolve_existing(ancestor)? {
            Some(mut canonical) => {
                for component in suffix.iter().rev() {
                    match component {
                        Component::Normal(name) => canonical.push(name),
                        Component::ParentDir => {
                            canonical.pop();
                        }
                        _ => return Err(unresolved()),
                    }
                    // A parent step can cancel a missing directory and enter
                    // an existing subtree again. Resolve its links rather
                    // than treating `missing/../escape/child` as all lexical.
                    if let Some(resolved) = resolve_existing(&canonical)? {
                        canonical = resolved;
                    }
                }
                if let Some(boundary) = &boundary {
                    boundary
                        .ensure_within(&canonical)
                        .map_err(|_| unresolved())?;
                }
                return Ok(canonical);
            }
            None => {
                let component = ancestor.components().next_back().ok_or_else(unresolved)?;
                if !matches!(component, Component::Normal(_) | Component::ParentDir) {
                    return Err(unresolved());
                }
                suffix.push(component);
                ancestor = ancestor.parent().ok_or_else(unresolved)?;
                if boundary
                    .as_ref()
                    .is_some_and(|boundary| !ancestor.starts_with(boundary.root()))
                {
                    return Err(unresolved());
                }
            }
        }
    }
}

/// Parse an `ee import cass --since <duration>` value into a UTC cutoff.
///
/// Supported units are seconds, minutes, hours, days, and weeks. Adjacent
/// units are allowed, so `7d3h` and `7d 3h` are equivalent.
///
/// # Errors
///
/// Returns [`CassImportError::InvalidSince`] when the value is empty, uses an
/// unsupported unit, overflows the supported duration range, or would produce a
/// cutoff outside Chrono's representable range.
pub fn parse_import_since_duration(
    value: &str,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>, CassImportError> {
    let duration = parse_since_duration(value)?;
    now.checked_sub_signed(duration)
        .ok_or_else(|| CassImportError::InvalidSince {
            value: value.to_string(),
            message: "duration is too large".to_string(),
        })
}

fn filter_sessions_since(
    sessions: Vec<CassSessionInfo>,
    since: Option<DateTime<Utc>>,
) -> Result<Vec<CassSessionInfo>, CassImportError> {
    let Some(cutoff) = since else {
        return Ok(sessions);
    };

    let mut filtered = Vec::with_capacity(sessions.len());
    for session in sessions {
        let Some(session_time) = session_time_for_since_filter(&session)? else {
            continue;
        };
        if session_time >= cutoff {
            filtered.push(session);
        }
    }
    Ok(filtered)
}

fn session_time_for_since_filter(
    session: &CassSessionInfo,
) -> Result<Option<DateTime<Utc>>, CassImportError> {
    // A resumed session may have started before the import window. Compare
    // instants, not RFC3339 strings: offsets can reverse lexical ordering.
    // Use only CASS's observed timestamps, never the local file's mtime.
    let mut latest: Option<DateTime<Utc>> = None;
    for raw_timestamp in [
        session.started_at.as_deref(),
        session.ended_at.as_deref(),
        session.modified_at.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        let timestamp = DateTime::parse_from_rfc3339(raw_timestamp).map_err(|error| {
            CassImportError::InvalidJson {
                source: "sessions",
                message: format!("invalid session timestamp `{raw_timestamp}`: {error}"),
            }
        })?;
        let timestamp = timestamp.with_timezone(&Utc);
        latest = Some(latest.map_or(timestamp, |current| current.max(timestamp)));
    }
    Ok(latest)
}

fn view_session_spans(
    client: &CassClient,
    source_path: &str,
    import_batch_size: usize,
) -> Result<Vec<CassViewSpanForImport>, CassImportError> {
    collect_cass_view_snapshot(
        source_path,
        CASS_VIEW_RETAINED_MAX_BYTES,
        import_batch_size,
        |line, context| read_cass_view_page(client, source_path, line, context),
    )
}

/// Assemble the complete view before the caller starts its session transaction.
/// Envelope windows and EOF-terminated JSONL must obey the same contiguous line
/// contract. EOF supplies a JSONL endpoint, not permission to omit earlier lines.
fn collect_cass_view_snapshot(
    source_path: &str,
    retained_limit: usize,
    import_batch_size: usize,
    mut read_page: impl FnMut(u32, u32) -> Result<CassViewStdoutBuffer, CassImportError>,
) -> Result<Vec<CassViewSpanForImport>, CassImportError> {
    let mut spans = Vec::new();
    let mut first_line = 1;
    let mut target_line = 1;
    // CASS uses symmetric windows, so an even batch limit leaves one spare
    // slot. Keep the established native page cap for larger configured values.
    let page_context = u32::try_from(import_batch_size.saturating_sub(1) / 2)
        .unwrap_or(PAGED_VIEW_CONTEXT)
        .min(PAGED_VIEW_CONTEXT);
    let mut context = DEFAULT_VIEW_CONTEXT.min(page_context);
    let mut expected_total = None;
    let mut total_bytes = 0_usize;
    let mut retained_bytes = 0_usize;
    let mut memory_sample = CassViewStreamMemorySample::default();
    loop {
        let buffer = read_page(target_line, context)?;
        total_bytes = charge_cass_view_output(total_bytes, buffer.as_bytes().len())?;
        let total_lines = cass_view_total_lines(buffer.as_bytes())?;
        if expected_total.is_some() && total_lines.is_none() {
            return Err(invalid_view_page(
                "view response format changed during import",
            ));
        }
        if expected_total.is_some() && total_lines != expected_total {
            return Err(invalid_view_page(UNSTABLE_VIEW_MESSAGE));
        }
        let page = parse_view_json(buffer.as_bytes(), source_path)?;
        if total_lines.is_some() && page.len() > import_batch_size {
            return Err(invalid_view_page(
                "view page exceeds configured runtime.import_batch_size",
            ));
        }
        // A JSONL stream is read to EOF in one invocation. Validate its line
        // coverage too; a sparse or reordered stream is not a complete import.
        let total = total_lines.unwrap_or_else(|| page.last().map_or(0, |span| span.end_line));
        let next = next_cass_view_page(&page, first_line, total)?.map(|(first, _, context)| {
            let context = context.min(page_context);
            (first, first + context, context)
        });
        // A per-page bound cannot protect a paginated session. Charge every
        // retained row before making the complete snapshot available to import.
        for span in &page {
            retained_bytes = charge_cass_view_retention(
                retained_bytes,
                retained_cass_view_span_bytes(span),
                retained_limit,
            )?;
            memory_sample.record_span(span);
        }
        spans.extend(page);
        let Some((next_first, next_target, next_context)) = next else {
            return Ok(spans);
        };
        first_line = next_first;
        target_line = next_target;
        context = next_context;
        expected_total = total_lines;
    }
}

fn invalid_view_page(message: &str) -> CassImportError {
    CassImportError::InvalidJson {
        source: "view",
        message: message.to_owned(),
    }
}

const UNSTABLE_VIEW_MESSAGE: &str = "view total_lines changed during import";

// Refuse an incomplete snapshot before any session transaction. A physical
// stdout line can be only part of a pretty-printed JSON record, so dropping or
// truncating it cannot safely quarantine a span or prove its complete source.
// Only typed view capture limits and a changing endpoint are session-local;
// malformed JSON/UTF-8, subprocess failures and storage errors still fail.
fn view_session_refusal(error: &CassImportError) -> Option<CassHistoryRefusal> {
    match error {
        CassImportError::ViewOutputTooLarge | CassImportError::ViewEvidenceTooLarge { .. } => {
            Some(CassHistoryRefusal::Oversized)
        }
        CassImportError::Cass(CassError::StdoutLineTooLong { limit_bytes })
            if *limit_bytes == CASS_VIEW_STDOUT_LINE_MAX_BYTES =>
        {
            Some(CassHistoryRefusal::Oversized)
        }
        CassImportError::InvalidJson {
            source: "view",
            message,
        } if message == UNSTABLE_VIEW_MESSAGE => Some(CassHistoryRefusal::Unstable),
        _ => None,
    }
}

fn cass_view_total_lines(input: &[u8]) -> Result<Option<u32>, CassImportError> {
    let Ok(value) = serde_json::from_slice::<JsonValue>(input) else {
        return Ok(None);
    };
    if value.get("lines").is_none() {
        return Ok(None);
    }
    value
        .get("total_lines")
        .and_then(JsonValue::as_u64)
        .and_then(|total| u32::try_from(total).ok())
        .map(Some)
        .ok_or_else(|| invalid_view_page("view envelope requires a valid total_lines count"))
}

/// Require contiguous progress, then center the next window so its first line
/// is exactly the successor of this page. Shrink context at EOF to keep the
/// target in range without overlapping or dropping a tail line.
fn next_cass_view_page(
    spans: &[CassViewSpanForImport],
    first_line: u32,
    total_lines: u32,
) -> Result<Option<(u32, u32, u32)>, CassImportError> {
    for (index, span) in spans.iter().enumerate() {
        if u64::from(span.start_line) != u64::from(first_line) + index as u64
            || span.end_line != span.start_line
            || span.end_line > total_lines
        {
            return Err(invalid_view_page(
                "view page has missing, repeated, or out-of-range lines",
            ));
        }
    }
    let Some(last) = spans.last() else {
        return if total_lines == 0 && first_line == 1 {
            Ok(None)
        } else {
            Err(invalid_view_page(
                "view page made no progress before total_lines",
            ))
        };
    };
    if last.end_line == total_lines {
        return Ok(None);
    }
    let next = last.end_line + 1; // last < total_lines, so this cannot overflow.
    let context = PAGED_VIEW_CONTEXT.min(total_lines - next);
    Ok(Some((next, next + context, context)))
}

fn read_cass_view_page(
    client: &CassClient,
    source_path: &str,
    line: u32,
    context: u32,
) -> Result<CassViewStdoutBuffer, CassImportError> {
    let invocation = client.import_view_invocation(source_path, line, context)?;
    // `cass view --json` emits ONE pretty-printed `{...,"lines":[...]}` envelope
    // (the first stdout line is just `{`), not a per-line `{"line",..}` JSONL
    // stream. So we cannot `serde_json::from_str` each line in isolation (the
    // bare `{` yields "EOF while parsing an object" and imports zero spans —
    // issue #11). Instead, stream stdout with a fixed 8 MiB view-line limit,
    // accumulate the raw bytes within the total cap, then hand the
    // whole buffer to `parse_view_json`, which understands the real envelope
    // shape via `parse_view_json_envelope` (and still tolerates true JSONL).
    // Complete content over the policy's 1 MiB scan budget is quarantined by
    // parse_view_line_value without changing JSON or losing its source hash.
    let mut buffer = CassViewStdoutBuffer::default();
    let outcome = match invocation.run_view_stdout_lines(|line| buffer.accept_line(&line)) {
        Ok(outcome) => outcome,
        Err(CassStreamError::Cass(error)) => return Err(CassImportError::Cass(error)),
        Err(CassStreamError::Handler(error)) => return Err(error),
    };
    tracing::debug!(
        command = "cass view",
        stdout_lines = outcome.stdout_line_count(),
        stdout_bytes_seen = outcome.stdout_bytes_seen(),
        peak_stdout_line_bytes = outcome.peak_stdout_line_bytes(),
        peak_stdout_buffer_bytes = outcome.peak_stdout_buffer_bytes(),
        "streamed CASS view stdout"
    );
    ensure_successful_stream_outcome(&outcome, "cass view")?;
    Ok(buffer)
}

/// Accumulates `cass view --json` stdout while streaming so the full envelope
/// can be parsed in one pass (see [`view_session_spans`]). Preserves the
/// streaming safety posture: each line is already bounded by the read-side
/// `CASS_VIEW_STDOUT_LINE_MAX_BYTES` limit, and the running total is capped here at
/// [`CASS_VIEW_STDOUT_TOTAL_MAX_BYTES`] so pathological output cannot pin
/// unbounded memory.
#[derive(Default)]
struct CassViewStdoutBuffer {
    bytes: Vec<u8>,
}

impl CassViewStdoutBuffer {
    fn accept_line(&mut self, line: &str) -> Result<(), CassImportError> {
        // Charge the normalized delimiter for every physical line, including
        // blank lines. Page and session accounting use these same bytes.
        charge_cass_view_output(self.bytes.len(), line.len().saturating_add(1))?;
        self.bytes.extend_from_slice(line.as_bytes());
        self.bytes.push(b'\n');
        record_cass_view_stream_peak_sample(self.bytes.len());
        Ok(())
    }

    fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

fn charge_cass_view_output(previous: usize, additional: usize) -> Result<usize, CassImportError> {
    previous
        .checked_add(additional)
        .filter(|total| *total <= CASS_VIEW_STDOUT_TOTAL_MAX_BYTES)
        .ok_or(CassImportError::ViewOutputTooLarge)
}

fn ensure_successful_outcome(
    outcome: &super::CassOutcome,
    command: &str,
) -> Result<(), CassImportError> {
    if matches!(
        outcome.class(),
        CassExitClass::Success | CassExitClass::Degraded
    ) && !outcome.stdout_is_empty()
    {
        return Ok(());
    }
    Err(CassImportError::CassCommand {
        command: command.to_string(),
        exit_code: outcome.exit_code(),
        stderr: outcome.stderr_utf8_lossy().trim().to_string(),
        timed_out: outcome.timed_out(),
        stderr_truncated: false,
        stdout_line_count: None,
        peak_stdout_line_bytes: None,
        peak_stdout_buffer_bytes: None,
    })
}

fn ensure_successful_stream_outcome(
    outcome: &super::process::CassStreamOutcome,
    command: &str,
) -> Result<(), CassImportError> {
    if matches!(
        outcome.class(),
        CassExitClass::Success | CassExitClass::Degraded
    ) && !outcome.stdout_is_empty()
    {
        return Ok(());
    }
    Err(CassImportError::CassCommand {
        command: command.to_string(),
        exit_code: outcome.exit_code(),
        stderr: outcome.stderr_utf8_lossy().trim().to_string(),
        timed_out: outcome.timed_out(),
        stderr_truncated: false,
        stdout_line_count: Some(outcome.stdout_line_count()),
        peak_stdout_line_bytes: Some(outcome.peak_stdout_line_bytes()),
        peak_stdout_buffer_bytes: Some(outcome.peak_stdout_buffer_bytes()),
    })
}

fn parse_sessions_json(input: &[u8]) -> Result<Vec<CassSessionInfo>, CassImportError> {
    let value: JsonValue =
        serde_json::from_slice(input).map_err(|error| CassImportError::InvalidJson {
            source: "sessions",
            message: error.to_string(),
        })?;
    let Some(sessions) = value.get("sessions").and_then(JsonValue::as_array) else {
        if let Some(hits) = value.get("hits").and_then(JsonValue::as_array) {
            return parse_legacy_search_hits_as_sessions(hits);
        }
        return Err(CassImportError::InvalidJson {
            source: "sessions",
            message: "missing sessions array".to_string(),
        });
    };

    let mut parsed = Vec::with_capacity(sessions.len());
    for item in sessions {
        let path = required_string(item, "path", "sessions")?;
        validate_reported_session_path(&path)?;
        let mut session = CassSessionInfo::new(path.clone());
        if let Some(agent) = item.get("agent").and_then(JsonValue::as_str) {
            session.agent = agent.parse().unwrap_or(CassAgent::Unknown);
        }
        session.workspace_dir = optional_session_workspace(item)?;
        session.started_at = optional_rfc3339_timestamp(
            item,
            &["started_at", "started"],
            "sessions",
            "session start timestamp",
        )?;
        session.modified_at = optional_rfc3339_timestamp_field(
            item,
            "modified",
            "sessions",
            "session modification timestamp",
        )?;
        session.ended_at = optional_rfc3339_timestamp_field(
            item,
            "ended_at",
            "sessions",
            "session end timestamp",
        )?
        .or_else(|| session.modified_at.clone());
        session.message_count = optional_u32(item, "message_count", "sessions")?;
        session.token_count = optional_u32(item, "token_count", "sessions")?;
        if session.message_count.is_none() {
            push_missing_metadata(&mut session.missing_metadata, "message_count");
        }
        let content_hash = content_hash_for_session(item, &path);
        session.content_hash = Some(content_hash.value);
        session.content_hash_source = Some(content_hash.source);
        for field in content_hash.missing_metadata {
            push_missing_metadata(&mut session.missing_metadata, field);
        }
        parsed.push(session);
    }
    Ok(parsed)
}

fn parse_legacy_search_hits_as_sessions(
    hits: &[JsonValue],
) -> Result<Vec<CassSessionInfo>, CassImportError> {
    let mut sessions = std::collections::BTreeMap::<
        String,
        (CassSessionInfo, Option<String>, Option<String>),
    >::new();
    for hit in hits {
        let path = required_string(hit, "source_path", "sessions")?;
        validate_reported_session_path(&path)?;
        let created_at = legacy_hit_created_at_rfc3339(hit)?;
        let reported_workspace = optional_session_workspace(hit)?;
        let entry = sessions.entry(path.clone()).or_insert_with(|| {
            let mut session = CassSessionInfo::new(path.clone());
            let content_hash = content_hash_for_session(hit, &path);
            session.content_hash = Some(content_hash.value);
            session.content_hash_source = Some(content_hash.source);
            for field in content_hash.missing_metadata {
                push_missing_metadata(&mut session.missing_metadata, field);
            }
            (session, None, None)
        });
        if let Some(agent) = hit.get("agent").and_then(JsonValue::as_str) {
            entry.0.agent = agent.parse().unwrap_or(CassAgent::Unknown);
        }
        if let (Some(previous), Some(reported)) = (
            entry.0.workspace_dir.as_deref(),
            reported_workspace.as_deref(),
        ) && previous != reported
            && canonical_reported_workspace(previous)? != canonical_reported_workspace(reported)?
        {
            return Err(CassImportError::InvalidJson {
                source: "sessions",
                message: "CASS returned conflicting workspaces for the same session".to_owned(),
            });
        }
        if entry.0.workspace_dir.is_none() {
            entry.0.workspace_dir = reported_workspace;
        }
        entry.0.message_count = Some(entry.0.message_count.unwrap_or(0).saturating_add(1));
        if let Some(timestamp) = created_at.as_deref() {
            entry.1 = Some(match entry.1.as_deref() {
                Some(existing) if existing <= timestamp => existing.to_owned(),
                _ => timestamp.to_owned(),
            });
            entry.2 = Some(match entry.2.as_deref() {
                Some(existing) if existing >= timestamp => existing.to_owned(),
                _ => timestamp.to_owned(),
            });
        }
    }

    let mut parsed = Vec::with_capacity(sessions.len());
    for (_, (mut session, started_at, ended_at)) in sessions {
        session.started_at = started_at;
        session.ended_at = ended_at;
        parsed.push(session);
    }
    Ok(parsed)
}

fn optional_session_workspace(item: &JsonValue) -> Result<Option<String>, CassImportError> {
    let Some(value) = item.get("workspace").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let Some(workspace) = value.as_str().filter(|workspace| {
        !workspace.is_empty()
            && workspace.trim() == *workspace
            && !workspace.chars().any(char::is_control)
    }) else {
        return Err(CassImportError::InvalidJson {
            source: "sessions",
            message: "session workspace must be a non-empty path string or null".to_owned(),
        });
    };
    Ok(Some(workspace.to_owned()))
}

fn legacy_hit_created_at_rfc3339(hit: &JsonValue) -> Result<Option<String>, CassImportError> {
    let Some(value) = hit.get("created_at") else {
        return Ok(None);
    };
    if let Some(timestamp) = value.as_i64() {
        return Ok(millis_to_rfc3339(timestamp));
    }
    if let Some(timestamp) = value
        .as_str()
        .filter(|timestamp| !timestamp.is_empty() && timestamp.trim().len() == timestamp.len())
    {
        let parsed = DateTime::parse_from_rfc3339(timestamp).map_err(|error| {
            CassImportError::InvalidJson {
                source: "sessions",
                message: format!("invalid created_at RFC3339 timestamp `{timestamp}`: {error}"),
            }
        })?;
        return Ok(Some(
            parsed
                .with_timezone(&Utc)
                .to_rfc3339_opts(SecondsFormat::Secs, true),
        ));
    }
    Err(CassImportError::InvalidJson {
        source: "sessions",
        message: "created_at must be an integer epoch milliseconds or non-empty RFC3339 timestamp"
            .to_string(),
    })
}

fn optional_u32(
    item: &JsonValue,
    field: &'static str,
    source: &'static str,
) -> Result<Option<u32>, CassImportError> {
    let Some(value) = item.get(field) else {
        return Ok(None);
    };
    let Some(value) = value.as_u64().and_then(|value| u32::try_from(value).ok()) else {
        return Err(CassImportError::InvalidJson {
            source,
            message: format!("{field} must be a non-negative integer within u32 range"),
        });
    };
    Ok(Some(value))
}

fn optional_rfc3339_timestamp(
    item: &JsonValue,
    fields: &[&'static str],
    source: &'static str,
    label: &'static str,
) -> Result<Option<String>, CassImportError> {
    // Walk the candidate fields in priority order and use the first one that
    // carries a usable timestamp. A present-but-null or empty/whitespace-only
    // value is treated identically to an absent field (`Ok(None)`), so we keep
    // falling through to the next candidate instead of committing to a hole.
    // This lets `started` supply the start when `started_at` is null.
    for field in fields {
        if let Some(timestamp) = optional_rfc3339_timestamp_field(item, field, source, label)? {
            return Ok(Some(timestamp));
        }
    }
    Ok(None)
}

fn optional_rfc3339_timestamp_field(
    item: &JsonValue,
    field: &'static str,
    source: &'static str,
    label: &'static str,
) -> Result<Option<String>, CassImportError> {
    let Some(value) = item.get(field) else {
        return Ok(None);
    };
    // cass emits `"modified": null` for ongoing / never-finalized sessions (the
    // live session never has a finalized end timestamp). serde surfaces JSON
    // `null` as `Some(Value::Null)`, so it slips past a bare presence check and
    // would otherwise reach `as_str() == None` and hard-error — aborting the
    // whole batch import (issue #13). A present-null timestamp carries no
    // information, so treat it exactly like an absent field: the session still
    // imports, just with this timestamp left as `None`.
    if value.is_null() {
        return Ok(None);
    }
    let Some(raw) = value.as_str() else {
        // A non-null, non-string value (number, bool, object, ...) is a genuine
        // type error in the emitter's output — fail loudly rather than guess.
        return Err(CassImportError::InvalidJson {
            source,
            message: format!("{field} must be a string RFC3339 {label}"),
        });
    };
    // Empty or whitespace-only strings likewise carry no timestamp; treat them
    // as absent so a blank `modified` can never zero an otherwise-valid import.
    if raw.trim().is_empty() {
        return Ok(None);
    }
    // A value with real content but surrounding whitespace is malformed: we
    // store timestamps verbatim (they participate in ordering/dedup), so reject
    // padded values rather than silently trimming and changing the stored key.
    if raw.trim().len() != raw.len() {
        return Err(CassImportError::InvalidJson {
            source,
            message: format!("{field} must be a non-empty RFC3339 {label}"),
        });
    }
    DateTime::parse_from_rfc3339(raw).map_err(|error| CassImportError::InvalidJson {
        source,
        message: format!("invalid {field} RFC3339 {label} `{raw}`: {error}"),
    })?;
    Ok(Some(raw.to_owned()))
}

fn millis_to_rfc3339(value: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp_millis(value)
        .map(|timestamp| timestamp.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn validate_reported_session_path(path: &str) -> Result<(), CassImportError> {
    if path.trim() != path {
        return Err(CassImportError::InvalidJson {
            source: "sessions",
            message: "session path has leading or trailing whitespace".to_string(),
        });
    }
    if path.starts_with('-') {
        return Err(CassImportError::InvalidJson {
            source: "sessions",
            message: "session path must not begin with '-'".to_string(),
        });
    }
    if path.contains('\0') {
        return Err(CassImportError::InvalidJson {
            source: "sessions",
            message: "session path must not contain NUL bytes".to_string(),
        });
    }
    Ok(())
}

#[path = "ingestion.rs"]
mod ingestion;

// bd-v9okn / bd-l6h3g. 5374d5563 added src/cass/backfill.rs (413 lines,
// 7 #[test]) and touched no module file, so nothing compiled or formatted it
// and the reachability gate reds main by name.
//
// IT BELONGS HERE, NOT IN src/cass/mod.rs, AND RUSTC SAID SO. Declared as
// `cass::backfill`, `super::` means `cass`, which re-exports none of what the
// file imports; every missing name's help pointer resolves into THIS file --
// CassViewSpanForImport, SessionImportPersistResult, stable_session_id.
// backfill.rs also opens its own `mod tests`, so `super::super::` inside that
// block is one level higher again and lands on `cass::import` as written.
// bd-4aw2d. SUPERSEDED, NOT UNWIRED -- and that distinction decides the fix.
// `refresh::refresh_session` at :715 is this module's successor: the same five
// parameters in the same order, the same `with_import_session_transaction`
// wrapper, and a return type that is a strict superset (`RefreshReport` carries
// `added_lines` and `index_job_id` exactly as `BackfillResult` did, plus
// `changed`). It occupies the call position `backfill_session` would have held.
// Chronology agrees: 5374d5563 added backfill.rs at 2026-09-20 22:25 UTC and
// 33a9e157c wired refresh four hours later at 2026-09-21 02:24 UTC.
//
// So DO NOT "wire it up" -- that would duplicate refresh.rs, and the earlier
// note in backfill.rs saying otherwise is withdrawn. Retirement is the likely
// end state, but a deletion needs explicit written authorisation nobody holds,
// so this `allow` is the declared interim and the whole of the concession.
//
// `allow`, NOT `expect`, and the reason is measured rather than stylistic:
// backfill.rs's own `#[cfg(test)] mod tests` exercises `backfill_session` and
// `BackfillResult`, so in the lib TEST build these symbols ARE used and
// `dead_code` never fires there. `#[expect(dead_code)]` -- which clippy's help
// suggests -- would therefore go UNFULFILLED in that target and raise a fresh
// `unfulfilled_lint_expectation`, trading six lib errors for a new test-target
// one. Scoped to this module so anything else that dies still reds the gate.
#[cfg(test)]
#[allow(dead_code)]
#[path = "backfill.rs"]
mod backfill;
#[cfg(test)]
#[path = "recall_publication_tests.rs"]
mod recall_publication_tests;
#[path = "refresh.rs"]
mod refresh;

#[derive(Clone, Debug, Eq, PartialEq)]
struct CassViewSpanForImport {
    cass_span_id: String,
    span_kind: CassSpanKind,
    start_line: u32,
    end_line: u32,
    role: Option<CassRole>,
    excerpt: String,
    content_hash: String,
    /// Commitment to the complete CASS line before decoding, redaction or
    /// bounding. This never retains rejected source bytes.
    source_hash: blake3::Hash,
    source_bytes: usize,
    redacted: bool,
    redacted_reasons: Vec<String>,
}

fn parse_view_json(
    input: &[u8],
    source_path: &str,
) -> Result<Vec<CassViewSpanForImport>, CassImportError> {
    let text = std::str::from_utf8(input).map_err(|error| CassImportError::InvalidJson {
        source: "view",
        message: error.to_string(),
    })?;
    // The envelope fallback must enforce the same physical-line cap as JSONL,
    // including direct parser/fuzz callers that bypass the subprocess reader.
    if text
        .lines()
        .any(|line| line.len() > CASS_VIEW_STDOUT_LINE_MAX_BYTES)
    {
        return Err(invalid_view_page(&format!(
            "view JSON line exceeds {CASS_VIEW_STDOUT_LINE_MAX_BYTES} byte limit"
        )));
    }

    match parse_view_json_lines(text, source_path) {
        Ok(spans) => Ok(spans),
        Err(error @ CassImportError::ViewEvidenceTooLarge { .. }) => Err(error),
        Err(error) if cass_view_line_error_is_size_limit(&error) => Err(error),
        Err(line_error) => {
            if let Some(spans) = parse_view_json_envelope(input, source_path)? {
                Ok(spans)
            } else {
                Err(line_error)
            }
        }
    }
}

fn cass_view_line_error_is_size_limit(error: &CassImportError) -> bool {
    matches!(
        error,
        CassImportError::InvalidJson { source: "view", message }
            if message.starts_with("view JSON line exceeds ")
    )
}

fn parse_view_json_envelope(
    input: &[u8],
    source_path: &str,
) -> Result<Option<Vec<CassViewSpanForImport>>, CassImportError> {
    if let Ok(value) = serde_json::from_slice::<JsonValue>(input) {
        if let Some(lines) = value.get("lines").and_then(JsonValue::as_array) {
            validate_cass_view_source(&value, source_path)?;
            let mut collector = CassViewLineCollector::new(source_path);
            for line in lines {
                collector.accept_value(line)?;
            }
            return Ok(Some(collector.into_spans()));
        }
    }

    Ok(None)
}

fn parse_view_json_lines(
    input: &str,
    source_path: &str,
) -> Result<Vec<CassViewSpanForImport>, CassImportError> {
    let mut collector = CassViewLineCollector::new(source_path);
    for line in input.lines() {
        collector.accept_line(line)?;
    }
    Ok(collector.into_spans())
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct CassViewStreamMemorySample {
    retained_span_bytes: usize,
    peak_sampled_bytes: usize,
}

impl CassViewStreamMemorySample {
    fn record_line(&mut self, line_bytes: usize) {
        self.peak_sampled_bytes = self
            .peak_sampled_bytes
            .max(self.retained_span_bytes.saturating_add(line_bytes));
        record_cass_view_stream_peak_sample(self.peak_sampled_bytes);
    }

    fn record_span(&mut self, span: &CassViewSpanForImport) {
        self.retained_span_bytes = self
            .retained_span_bytes
            .saturating_add(estimated_span_retained_bytes(span));
        self.peak_sampled_bytes = self.peak_sampled_bytes.max(self.retained_span_bytes);
        record_cass_view_stream_peak_sample(self.peak_sampled_bytes);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct CassViewLineCollector {
    source_path: String,
    spans: Vec<CassViewSpanForImport>,
    seen_lines: BTreeSet<u32>,
    memory_sample: CassViewStreamMemorySample,
    retained_bytes: usize,
}

impl CassViewLineCollector {
    fn new(source_path: &str) -> Self {
        Self {
            source_path: source_path.to_string(),
            spans: Vec::new(),
            seen_lines: BTreeSet::new(),
            memory_sample: CassViewStreamMemorySample::default(),
            retained_bytes: 0,
        }
    }

    fn accept_line(&mut self, line: &str) -> Result<(), CassImportError> {
        if line.trim().is_empty() {
            return Ok(());
        }
        if line.len() > CASS_VIEW_STDOUT_LINE_MAX_BYTES {
            return Err(CassImportError::InvalidJson {
                source: "view",
                message: format!(
                    "view JSON line exceeds {CASS_VIEW_STDOUT_LINE_MAX_BYTES} byte limit"
                ),
            });
        }
        self.memory_sample.record_line(line.len());
        let value: JsonValue =
            serde_json::from_str(line).map_err(|error| CassImportError::InvalidJson {
                source: "view",
                message: error.to_string(),
            })?;
        self.accept_value(&value)
    }

    fn accept_value(&mut self, value: &JsonValue) -> Result<(), CassImportError> {
        let span = parse_view_line_value(value, &self.source_path)?;
        if self.seen_lines.contains(&span.start_line) {
            return Err(CassImportError::InvalidJson {
                source: "view",
                message: format!("duplicate line {}", span.start_line),
            });
        }
        let retained_bytes = charge_cass_view_retention(
            self.retained_bytes,
            retained_cass_view_span_bytes(&span),
            CASS_VIEW_RETAINED_MAX_BYTES,
        )?;
        // Refusal must not occupy this line identity or retain a partial row.
        self.seen_lines.insert(span.start_line);
        self.retained_bytes = retained_bytes;
        self.memory_sample.record_span(&span);
        self.spans.push(span);
        Ok(())
    }

    fn into_spans(self) -> Vec<CassViewSpanForImport> {
        self.spans
    }
}

/// Do not attach another session's returned bytes to the requested identity.
/// Older JSONL emitters omit locators; when either supported locator is present
/// it must agree. Compare paths lexically, without probing a host-private file.
/// Diagnostics deliberately contain neither path nor transcript content.
fn validate_cass_view_source(value: &JsonValue, source_path: &str) -> Result<(), CassImportError> {
    for field in ["path", "source_path"] {
        let Some(reported) = value.get(field) else {
            continue;
        };
        let Some(reported) = reported.as_str() else {
            return Err(invalid_view_page("view source locator must be a string"));
        };
        if reported.is_empty()
            || reported.trim() != reported
            || reported.contains('\0')
            || !Path::new(reported)
                .components()
                .filter(|component| *component != std::path::Component::CurDir)
                .eq(Path::new(source_path)
                    .components()
                    .filter(|component| *component != std::path::Component::CurDir))
        {
            return Err(invalid_view_page(
                "view source locator does not match the requested session",
            ));
        }
    }
    Ok(())
}

fn parse_view_line_value(
    line: &JsonValue,
    source_path: &str,
) -> Result<CassViewSpanForImport, CassImportError> {
    validate_cass_view_source(line, source_path)?;
    let line_number = line
        .get("line")
        .and_then(JsonValue::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| CassImportError::InvalidJson {
            source: "view",
            message: "line entry missing positive numeric line".to_string(),
        })?;
    let content = required_string(line, "content", "view")?;
    let (span_kind, role) = classify_line(&content);
    // Scan the complete upstream line before truncation can split a credential.
    let screen = ingestion::screen_excerpt(&content);
    let redacted = screen.redacted;
    let redacted_reasons = screen.redacted_reasons;
    let safe_excerpt = screen.content;
    Ok(CassViewSpanForImport {
        cass_span_id: format!("{source_path}:{line_number}"),
        span_kind,
        start_line: line_number,
        end_line: line_number,
        role,
        // Evidence-span content hashes must be canonical `blake3:<64-hex>` so the
        // derivation-source-package validation (curate::is_canonical_blake3_content_hash)
        // accepts them on the persist path (`ee review session --propose`). `blake3_hex`
        // returns a BARE hex digest, so prefix it here. See issue #10.
        content_hash: format!("blake3:{}", blake3_hex(&safe_excerpt)),
        source_hash: blake3::hash(content.as_bytes()),
        source_bytes: content.len(),
        excerpt: safe_excerpt,
        redacted,
        redacted_reasons,
    })
}

/// Account allocated string/vector capacity, not just visible text length.
/// The additional row slot covers `Vec` growth; the per-row allowance covers
/// line deduplication and ordinary allocation overhead conservatively. Wire
/// buffers, the JSON parser and transient screening allocations remain subject
/// to their separate input bounds, not this retained-evidence allowance.
fn retained_cass_view_span_bytes(span: &CassViewSpanForImport) -> usize {
    const ROW_OVERHEAD_ALLOWANCE: usize = 256;
    let reasons = span.redacted_reasons.iter().fold(0_usize, |bytes, reason| {
        bytes.saturating_add(reason.capacity())
    });
    span.cass_span_id
        .capacity()
        .saturating_add(span.excerpt.capacity())
        .saturating_add(span.content_hash.capacity())
        .saturating_add(reasons)
        .saturating_add(
            span.redacted_reasons
                .capacity()
                .saturating_mul(std::mem::size_of::<String>()),
        )
        .saturating_add(std::mem::size_of::<CassViewSpanForImport>().saturating_mul(2))
        .saturating_add(ROW_OVERHEAD_ALLOWANCE)
}

fn charge_cass_view_retention(
    retained: usize,
    additional: usize,
    limit: usize,
) -> Result<usize, CassImportError> {
    retained
        .checked_add(additional)
        .filter(|projected| *projected <= limit)
        .ok_or(CassImportError::ViewEvidenceTooLarge { limit_bytes: limit })
}

fn estimated_span_retained_bytes(span: &CassViewSpanForImport) -> usize {
    span.cass_span_id
        .len()
        .saturating_add(span.excerpt.len())
        .saturating_add(span.content_hash.len())
        .saturating_add(span.redacted_reasons.iter().map(String::len).sum::<usize>())
        .saturating_add(std::mem::size_of::<CassViewSpanForImport>())
}

#[cfg(test)]
fn record_cass_view_stream_peak_sample(bytes: usize) {
    use std::sync::atomic::Ordering;

    let mut current = CASS_VIEW_STREAM_PEAK_SAMPLE_BYTES.load(Ordering::Relaxed);
    while bytes > current {
        match CASS_VIEW_STREAM_PEAK_SAMPLE_BYTES.compare_exchange_weak(
            current,
            bytes,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => break,
            Err(observed) => current = observed,
        }
    }
}

#[cfg(not(test))]
fn record_cass_view_stream_peak_sample(_bytes: usize) {}

#[cfg(test)]
fn reset_cass_view_stream_peak_sample() {
    CASS_VIEW_STREAM_PEAK_SAMPLE_BYTES.store(0, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
fn cass_view_stream_peak_sample_bytes() -> usize {
    CASS_VIEW_STREAM_PEAK_SAMPLE_BYTES.load(std::sync::atomic::Ordering::Relaxed)
}

fn classify_line(content: &str) -> (CassSpanKind, Option<CassRole>) {
    let class = crate::policy::classify_transcript_record(content);
    (
        CassSpanKind::parse_lossy(class.span_kind),
        class.role.map(CassRole::parse_lossy),
    )
}

fn dry_run_report(
    workspace_path: PathBuf,
    source_id: String,
    since: Option<String>,
    sessions: Vec<CassSessionInfo>,
) -> CassImportReport {
    CassImportReport {
        schema: IMPORT_CASS_SCHEMA_V1,
        workspace_path: workspace_path.to_string_lossy().into_owned(),
        database_path: None,
        source_id,
        ledger_id: None,
        dry_run: true,
        since,
        sessions_discovered: saturating_len(sessions.len()),
        sessions_imported: 0,
        sessions_skipped: 0,
        spans_imported: 0,
        index_jobs_queued: 0,
        index_required_action: None,
        status: "dry_run".to_string(),
        sessions: sessions
            .into_iter()
            .map(|session| ImportedCassSession {
                source_path: session.source_path,
                session_id: None,
                index_job_id: None,
                status: ImportSessionStatus::WouldImport,
                recall_deferred: false,
                spans_imported: 0,
                message_count: session.message_count,
                missing_metadata: session.missing_metadata,
            })
            .collect(),
        evidence_admission: EvidenceAdmissionTally::default(),
    }
}

fn search_index_job_input(workspace_id: &str, session_id: &str) -> CreateSearchIndexJobInput {
    CreateSearchIndexJobInput {
        workspace_id: workspace_id.to_string(),
        job_type: SearchIndexJobType::SingleDocument,
        document_source: Some("session".to_string()),
        document_id: Some(session_id.to_string()),
        documents_total: 1,
    }
}

fn ensure_workspace(connection: &DbConnection, workspace_path: &Path) -> Result<String, DbError> {
    crate::core::workspace::ensure_bound_workspace(
        connection,
        &crate::core::workspace::stable_workspace_id(workspace_path),
        &[workspace_path],
    )
    .map_err(|error| DbError::MalformedRow {
        operation: DbOperation::Execute,
        message: error.message(),
    })
}

fn ensure_running_ledger(
    connection: &DbConnection,
    workspace_id: &str,
    source_id: &str,
) -> Result<String, DbError> {
    let now = Utc::now().to_rfc3339();
    let id = stable_import_id(source_id);
    let ledger = connection.upsert_running_import_ledger(
        &id,
        &CreateImportLedgerInput {
            workspace_id: workspace_id.to_string(),
            source_kind: IMPORT_SOURCE_KIND.to_string(),
            source_id: source_id.to_string(),
            status: "running".to_string(),
            cursor_json: Some(json!({"sessionsDiscovered": 0}).to_string()),
            imported_session_count: 0,
            imported_span_count: 0,
            attempt_count: 1,
            error_code: None,
            error_message: None,
            started_at: Some(now),
            completed_at: None,
            metadata_json: Some(json!({"schema": IMPORT_LEDGER_CASS_SCHEMA_V1}).to_string()),
        },
    )?;
    Ok(ledger.id)
}

fn complete_ledger(
    connection: &DbConnection,
    ledger_id: &str,
    cursor: &ImportCursor,
    imported_sessions: u32,
    imported_spans: u32,
    error: Option<&CassImportError>,
) -> Result<(), DbError> {
    let finalize = || {
        complete_ledger_unmasked(
            connection,
            ledger_id,
            cursor,
            imported_sessions,
            imported_spans,
            error,
        )
    };
    // Only this final, bounded metadata write ignores cancellation. Source
    // import and derivation transactions never enter the masked region.
    match asupersync::Cx::current() {
        Some(cx) => cx.masked(|| {
            let _ambient = asupersync::Cx::set_current(Some(cx.clone()));
            finalize()
        }),
        None => finalize(),
    }
}

fn complete_ledger_unmasked(
    connection: &DbConnection,
    ledger_id: &str,
    cursor: &ImportCursor,
    imported_sessions: u32,
    imported_spans: u32,
    error: Option<&CassImportError>,
) -> Result<(), DbError> {
    let status = if error.is_some() {
        "failed"
    } else {
        "completed"
    };
    let now = Utc::now().to_rfc3339();
    let _ = connection.complete_import_ledger_attempt(
        ledger_id,
        &CompleteImportLedgerInput {
            status: status.to_string(),
            cursor_json: Some(import_cursor_json(cursor, error).to_string()),
            imported_session_delta: imported_sessions,
            imported_span_delta: imported_spans,
            error_code: error.map(|err| error_code(err).to_string()),
            error_message: error.map(ToString::to_string),
            completed_at: Some(now),
        },
    )?;
    Ok(())
}

fn import_cursor_json(cursor: &ImportCursor, error: Option<&CassImportError>) -> JsonValue {
    let last_source_path = cursor
        .last_source_path
        .as_deref()
        .map(redact_import_report_source_ref);
    let mut cursor_json = json!({
        "lastSourcePath": last_source_path,
        "lastLine": cursor.last_line,
        "sessionsDiscovered": cursor.sessions_discovered,
        "sessionsImported": cursor.sessions_imported,
        "sessionsSkipped": cursor.sessions_skipped,
        "spansImported": cursor.spans_imported,
        "complete": cursor.is_complete(),
    });
    if let Some(diagnostics) = error.and_then(CassImportError::subprocess_diagnostics_json)
        && let Some(object) = cursor_json.as_object_mut()
    {
        object.insert("subprocessDiagnostics".to_string(), diagnostics);
    }
    cursor_json
}

fn error_code(error: &CassImportError) -> &'static str {
    match error {
        CassImportError::Cancelled(_) | CassImportError::Cass(CassError::Cancelled(_)) => {
            "cancelled"
        }
        CassImportError::Cass(_) => "cass",
        CassImportError::Configuration(_) => "configuration",
        CassImportError::CassCommand { .. } => "cass_command",
        CassImportError::InvalidJson { .. } => "invalid_json",
        CassImportError::InvalidSince { .. } => "invalid_since",
        CassImportError::ViewOutputTooLarge | CassImportError::ViewEvidenceTooLarge { .. } => {
            CassHistoryRefusal::Oversized.code()
        }
        CassImportError::Io { .. } => "io",
        CassImportError::Storage(_) => "storage",
    }
}

fn session_input(workspace_id: &str, session: &CassSessionInfo) -> CreateSessionInput {
    let mut missing_metadata = session.missing_metadata.clone();
    if session.message_count.is_none() {
        push_missing_metadata(&mut missing_metadata, "message_count");
    }
    let (content_hash, content_hash_source) = match session.content_hash.as_deref() {
        Some(hash) if !hash.trim().is_empty() => (
            // Trim before storing so a whitespace-padded hash like "  abc123  "
            // dedupes against the same hash without the padding. The match
            // guard already trims for the empty-check, but storing the raw
            // value would let one upstream cass emitter that pads with
            // newlines silently fail dedup against another that doesn't.
            hash.trim().to_owned(),
            session.content_hash_source.as_deref().unwrap_or("provided"),
        ),
        Some(_) | None => {
            push_missing_metadata(&mut missing_metadata, "content_hash");
            (
                blake3_hex(&format!(
                    "cass-session-missing-content-hash-v1\n{}",
                    session.source_path
                )),
                "derived_from_path_missing_content_hash",
            )
        }
    };
    CreateSessionInput {
        workspace_id: workspace_id.to_string(),
        cass_session_id: session.source_path.clone(),
        source_path: Some(session.source_path.clone()),
        agent_name: Some(session.agent.as_str().to_string()),
        model: None,
        started_at: session.started_at.clone(),
        ended_at: session.ended_at.clone(),
        message_count: session.message_count.unwrap_or(0),
        token_count: session.token_count,
        content_hash,
        metadata_json: Some(
            json!({
                "schema": CASS_SESSION_SCHEMA_V1,
                "workspaceDir": session.workspace_dir,
                "missingCassMetadata": missing_metadata,
                "messageCountObserved": session.message_count.is_some(),
                "contentHashSource": content_hash_source,
            })
            .to_string(),
        ),
    }
}

fn evidence_input_with_source_key(
    workspace_id: &str,
    session_id: &str,
    span: &CassViewSpanForImport,
    source_root: Option<&StoreAuthRoot>,
) -> Result<CreateEvidenceSpanInput, DbError> {
    let source = capture_source_commitment(source_root, session_id, span)?;
    Ok(CreateEvidenceSpanInput {
        workspace_id: workspace_id.to_string(),
        session_id: session_id.to_string(),
        memory_id: None,
        producer_kind: EvidenceProducerKind::CassImport,
        cass_span_id: span.cass_span_id.clone(),
        span_kind: span.span_kind.as_str().to_string(),
        start_line: span.start_line,
        end_line: span.end_line,
        start_byte: None,
        end_byte: None,
        role: span.role.map(|role| role.as_str().to_string()),
        excerpt: span.excerpt.clone(),
        content_hash: span.content_hash.clone(),
        metadata_json: Some(
            json!({
                "schema": CASS_EVIDENCE_SPAN_SCHEMA_V1,
                "redactionStatus": if span.redacted { "redacted" } else { "clean" },
                "redactionClasses": span.redacted_reasons,
                "cassSource": source,
            })
            .to_string(),
        ),
        inherited_redaction_classes: span.redacted_reasons.clone(),
    })
}

fn source_key_unavailable() -> DbError {
    DbError::MalformedRow {
        operation: DbOperation::Execute,
        message: "cass_source_commitment_key_unavailable: restore the original workspace authentication key before retrying".to_owned(),
    }
}

fn open_cass_source_key(
    connection: &DbConnection,
    workspace_id: &str,
    workspace_path: &Path,
) -> Result<StoreAuthReadGuard, DbError> {
    let keys = workspace_keys_dir(workspace_path);
    match StoreAuthRoot::open(&keys) {
        Ok(_) => {}
        Err(StoreAuthError::NotInitialized { .. }) => {
            // Do not silently replace a lost key for an established V2 store.
            // Decode claims, including escaped schema names; a textual LIKE
            // hint cannot prove that no historical private commitment exists.
            if workspace_has_private_source_commitments(connection, workspace_id)? {
                return Err(source_key_unavailable());
            }
            StoreAuthRoot::open_or_create(&keys).map_err(|_| source_key_unavailable())?;
        }
        Err(_) => return Err(source_key_unavailable()),
    }
    StoreAuthRoot::open_read_locked(&keys).map_err(|_| source_key_unavailable())
}

fn workspace_has_private_source_commitments(
    connection: &DbConnection,
    workspace_id: &str,
) -> Result<bool, DbError> {
    connection.begin_read_snapshot()?;
    let scanned = (|| {
        let mut cursor = String::new();
        loop {
            // Only bounded metadata pages are read; no transcript excerpts
            // enter this key-loss check. Malformed claims fail closed too.
            let rows = connection.query(
                "SELECT id, metadata_json FROM evidence_spans WHERE workspace_id = ?1 AND id > ?2 AND metadata_json IS NOT NULL ORDER BY id ASC LIMIT 128",
                &[
                    sqlmodel_core::Value::Text(workspace_id.to_owned()),
                    sqlmodel_core::Value::Text(cursor.clone()),
                ],
            )?;
            if rows.is_empty() {
                return Ok(false);
            }
            for row in &rows {
                cursor = row
                    .get(0)
                    .and_then(|value| value.as_str())
                    .ok_or_else(source_key_unavailable)?
                    .to_owned();
                let metadata = row
                    .get(1)
                    .and_then(|value| value.as_str())
                    .ok_or_else(source_key_unavailable)?;
                if CassSourceCommitment::from_metadata(Some(metadata))
                    .map_err(|_| source_key_unavailable())?
                    .is_some_and(|source| source.is_keyed())
                {
                    return Ok(true);
                }
            }
        }
    })();
    match scanned {
        Ok(found) => {
            if let Err(error) = connection.commit_read_snapshot() {
                let _ = connection.rollback_read_snapshot();
                return Err(error);
            }
            Ok(found)
        }
        Err(error) => {
            let _ = connection.rollback_read_snapshot();
            Err(error)
        }
    }
}

fn capture_source_commitment(
    source_root: Option<&StoreAuthRoot>,
    session_id: &str,
    span: &CassViewSpanForImport,
) -> Result<CassSourceCommitment, DbError> {
    let root = source_root.ok_or_else(source_key_unavailable)?;
    let reference = format!(
        "blake3:{}",
        blake3::hash(span.cass_span_id.as_bytes()).to_hex()
    );
    CassSourceCommitment::capture(
        root,
        CassSourceIdentity {
            session_id,
            upstream_ref_hash: &reference,
        },
        &span.source_hash,
        span.source_bytes as u64,
        CASS_EXCERPT_PRODUCER_VERSION,
    )
    .map_err(|_| source_key_unavailable())
}

#[cfg(test)]
fn test_source_root() -> StoreAuthRoot {
    static KEYS: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    let keys = KEYS.get_or_init(|| tempfile::tempdir().expect("CASS fixture key directory"));
    StoreAuthRoot::open_or_create(keys.path()).expect("protected CASS fixture root")
}

#[cfg(test)]
fn stored_source_commitment_matches(
    root: &StoreAuthRoot,
    row: &crate::db::StoredEvidenceSpan,
    source: &str,
) -> bool {
    CassSourceCommitment::from_metadata(row.metadata_json.as_deref()).is_ok_and(|claim| {
        claim.is_some_and(|claim| {
            claim.is_keyed()
                && claim.verify(
                    Some(root),
                    CassSourceIdentity {
                        session_id: &row.session_id,
                        upstream_ref_hash: &row.cass_span_id,
                    },
                    &blake3::hash(source.as_bytes()),
                    source.len() as u64,
                ) == Ok(crate::policy::cass_source::CassSourceVerification::Match)
        })
    })
}

#[cfg(test)]
fn evidence_input(
    workspace_id: &str,
    session_id: &str,
    span: &CassViewSpanForImport,
) -> CreateEvidenceSpanInput {
    evidence_input_with_source_key(workspace_id, session_id, span, Some(&test_source_root()))
        .expect("CASS fixture evidence")
}

#[cfg(test)]
fn persist_session_import_if_absent(
    connection: &DbConnection,
    workspace_id: &str,
    session: &CassSessionInfo,
    spans: &[CassViewSpanForImport],
) -> Result<SessionImportPersistResult, DbError> {
    persist_session_import_with_source_key(
        connection,
        workspace_id,
        session,
        spans,
        Some(&test_source_root()),
        refresh::REFRESH_WRITE_BATCH_ROWS,
    )
}

fn cass_redaction_audit_input(
    workspace_id: &str,
    session_id: &str,
    evidence_id: &str,
    span: &CassViewSpanForImport,
) -> CreateAuditInput {
    CreateAuditInput {
        workspace_id: Some(workspace_id.to_string()),
        actor: Some("ee import cass".to_string()),
        action: CASS_REDACTION_AUDIT_ACTION.to_string(),
        target_type: Some("evidence_span".to_string()),
        target_id: Some(evidence_id.to_string()),
        details: Some(
            json!({
                "schema": CASS_REDACTION_AUDIT_SCHEMA_V1,
                "sessionId": session_id,
                "evidenceSpanId": evidence_id,
                "provenanceUri": format!(
                    "cass-session://{session_id}#L{}-{}",
                    span.start_line,
                    span.end_line
                ),
                "upstreamRefHash": format!(
                    "blake3:{}",
                    blake3::hash(span.cass_span_id.as_bytes()).to_hex()
                ),
                "redactionClasses": span.redacted_reasons,
            })
            .to_string(),
        ),
    }
}

fn required_string(
    value: &JsonValue,
    field: &'static str,
    source: &'static str,
) -> Result<String, CassImportError> {
    value
        .get(field)
        .and_then(JsonValue::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| CassImportError::InvalidJson {
            source,
            message: format!("missing non-empty {field}"),
        })
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SessionContentHash {
    value: String,
    source: String,
    missing_metadata: Vec<&'static str>,
}

fn content_hash_for_session(item: &JsonValue, path: &str) -> SessionContentHash {
    if let Some(content_hash) = item
        .get("content_hash")
        .and_then(JsonValue::as_str)
        .filter(|hash| !hash.trim().is_empty())
    {
        return SessionContentHash {
            // Trim before storing — symmetric with the trim in
            // session_input() above. A whitespace-padded hash from a noisy
            // cass emitter must dedupe against the same hash without the
            // padding; storing the raw value silently breaks dedup.
            value: content_hash.trim().to_owned(),
            source: "provided".to_owned(),
            missing_metadata: Vec::new(),
        };
    }

    let modified = item.get("modified").and_then(JsonValue::as_str);
    let size = item.get("size_bytes").and_then(JsonValue::as_u64);
    let mut missing_metadata = vec!["content_hash"];
    if modified.is_none() {
        missing_metadata.push("modified");
    }
    if size.is_none() {
        missing_metadata.push("size_bytes");
    }

    let source = if missing_metadata.len() == 1 {
        "derived_from_path_modified_size"
    } else {
        "derived_from_path_with_missing_metadata"
    };
    SessionContentHash {
        value: blake3_hex(&format!(
            "cass-session-fallback-v1\npath={path}\nmodified={}\nsize_bytes={}",
            modified.unwrap_or("<missing>"),
            size.map_or_else(|| "<missing>".to_owned(), |value| value.to_string())
        )),
        source: source.to_owned(),
        missing_metadata,
    }
}

fn push_missing_metadata(fields: &mut Vec<String>, field: &'static str) {
    if !fields.iter().any(|existing| existing == field) {
        fields.push(field.to_owned());
    }
}

/// Resolve the store an import writes with full precedence
/// (`--database` > `EE_DATABASE_PATH` > `[storage].database_path` > `<workspace>/.ee/ee.db`).
pub(crate) fn resolve_database_path(
    options: &CassImportOptions,
) -> Result<PathBuf, crate::core::config_surface::ConfigSurfaceError> {
    crate::core::config_surface::resolve_workspace_database_path(
        &options.workspace_path,
        options.database_path.as_deref(),
    )
}

/// The store an import writes, with the infallible fallback the CLI preflight
/// used before it switched to `resolve_database_path` (which surfaces a
/// configuration error instead). Only tests still need the fallback form.
#[cfg(test)]
pub(crate) fn database_path(options: &CassImportOptions) -> PathBuf {
    resolve_database_path(options).unwrap_or_else(|_| {
        options.database_path.clone().unwrap_or_else(|| {
            options
                .workspace_path
                .join(crate::config::WORKSPACE_MARKER)
                .join(DEFAULT_DB_FILE)
        })
    })
}

fn ensure_database_parent(path: &Path) -> Result<(), CassImportError> {
    ensure_database_path_has_no_symlink_components(path)?;
    ensure_database_path_is_regular_or_missing(path)?;
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent).map_err(|error| CassImportError::Io {
        path: parent.to_path_buf(),
        message: error.to_string(),
    })?;
    ensure_database_path_has_no_symlink_components(path)?;
    ensure_database_path_is_regular_or_missing(path)
}

fn ensure_database_path_has_no_symlink_components(path: &Path) -> Result<(), CassImportError> {
    match database_path_has_symlink_component(path) {
        Ok(false) => Ok(()),
        Ok(true) => Err(CassImportError::Io {
            path: path.to_path_buf(),
            message: "refusing CASS import database path with symlink component".to_string(),
        }),
        Err(error) => Err(CassImportError::Io {
            path: path.to_path_buf(),
            message: format!("failed to inspect CASS import database path: {error}"),
        }),
    }
}

fn ensure_database_path_is_regular_or_missing(path: &Path) -> Result<(), CassImportError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => Ok(()),
        Ok(_) => Err(CassImportError::Io {
            path: path.to_path_buf(),
            message: "refusing CASS import database path because it is not a regular file"
                .to_string(),
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CassImportError::Io {
            path: path.to_path_buf(),
            message: format!("failed to inspect CASS import database path: {error}"),
        }),
    }
}

fn database_path_has_symlink_component(path: &Path) -> io::Result<bool> {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Ok(true),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

fn normalize_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn source_id(workspace_path: &Path, limit: u32, since: Option<&str>) -> String {
    let mut id = format!(
        "cass://sessions?workspace={}&limit={limit}",
        workspace_path.to_string_lossy()
    );
    if let Some(cutoff) = since {
        id.push_str("&since=");
        id.push_str(cutoff);
    }
    id
}

fn format_since_cutoff(since: DateTime<Utc>) -> String {
    since.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_since_duration(value: &str) -> Result<chrono::Duration, CassImportError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid_since(value, "duration must not be empty"));
    }

    let bytes = trimmed.as_bytes();
    let mut index = 0_usize;
    let mut total_seconds = 0_u64;
    while index < bytes.len() {
        while byte_at(bytes, index).is_some_and(|byte| byte.is_ascii_whitespace()) {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }

        let number_start = index;
        while byte_at(bytes, index).is_some_and(|byte| byte.is_ascii_digit()) {
            index += 1;
        }
        if number_start == index {
            return Err(invalid_since(value, "expected a positive number"));
        }
        let amount_text = trimmed
            .get(number_start..index)
            .ok_or_else(|| invalid_since(value, "invalid duration number"))?;
        let amount: u64 = amount_text
            .parse()
            .map_err(|_| invalid_since(value, "duration number is too large"))?;

        while byte_at(bytes, index).is_some_and(|byte| byte.is_ascii_whitespace()) {
            index += 1;
        }
        let unit_start = index;
        while byte_at(bytes, index).is_some_and(|byte| byte.is_ascii_alphabetic()) {
            index += 1;
        }
        if unit_start == index {
            return Err(invalid_since(value, "missing duration unit"));
        }

        let unit = trimmed
            .get(unit_start..index)
            .ok_or_else(|| invalid_since(value, "invalid duration unit"))?
            .to_ascii_lowercase();
        let multiplier = since_unit_seconds(&unit)
            .ok_or_else(|| invalid_since(value, "unsupported duration unit"))?;
        let seconds = amount
            .checked_mul(multiplier)
            .ok_or_else(|| invalid_since(value, "duration is too large"))?;
        total_seconds = total_seconds
            .checked_add(seconds)
            .ok_or_else(|| invalid_since(value, "duration is too large"))?;
    }

    if total_seconds == 0 {
        return Err(invalid_since(value, "duration must be greater than zero"));
    }

    let total_seconds =
        i64::try_from(total_seconds).map_err(|_| invalid_since(value, "duration is too large"))?;
    chrono::Duration::try_seconds(total_seconds)
        .ok_or_else(|| invalid_since(value, "duration is too large"))
}

fn byte_at(bytes: &[u8], index: usize) -> Option<u8> {
    bytes.get(index).copied()
}

fn since_unit_seconds(unit: &str) -> Option<u64> {
    match unit {
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(60 * 60),
        "d" | "day" | "days" => Some(24 * 60 * 60),
        "w" | "week" | "weeks" => Some(7 * 24 * 60 * 60),
        _ => None,
    }
}

fn invalid_since(value: &str, message: &str) -> CassImportError {
    CassImportError::InvalidSince {
        value: value.to_string(),
        message: message.to_string(),
    }
}

pub(crate) fn stable_session_id(workspace_id: &str, source_path: &str) -> String {
    SessionId::from_uuid(stable_uuid(&format!(
        "session:{workspace_id}:{source_path}"
    )))
    .to_string()
}

fn stable_evidence_id(session_id: &str, span_id: &str) -> String {
    EvidenceId::from_uuid(stable_uuid(&format!("evidence:{session_id}:{span_id}"))).to_string()
}

fn import_recall_publication(
    connection: &DbConnection,
    workspace_id: &str,
    session_id: &str,
    source_job: Option<String>,
    first_failure: &mut Option<CassImportError>,
) -> (Option<String>, bool) {
    match derive_session_error_recall(connection, workspace_id, session_id) {
        Ok(job) => (job.or(source_job), false),
        Err(error) => {
            tracing::warn!(
                target: "ee::cass::import",
                session_id,
                error = %error,
                "error recall is deferred for the imported session"
            );
            first_failure.get_or_insert(CassImportError::Storage(error));
            (source_job, true)
        }
    }
}

/// Record one session's failure->fix arcs in the error-fingerprint store
/// (bd-reality-core-convergence-1azkt.60), once per derivation revision.
///
/// Successful derivation belongs to a committed import snapshot, not merely
/// its session. A crash or failure after a growing refresh commits must leave
/// that snapshot retryable even when an older snapshot was already derived.
/// The transcript is already durable here, so failure never fails the import.
fn derive_session_error_recall(
    connection: &DbConnection,
    workspace_id: &str,
    session_id: &str,
) -> Result<Option<String>, DbError> {
    // Commit derived evidence, its completion marker and its publication job
    // together. A failed publisher handoff must never leave searchable source
    // at a new generation with no durable obligation to publish it.
    with_import_session_transaction(connection, || {
        let publication_id =
            refresh::committed_session_publication_id(connection, workspace_id, session_id)?;
        let marker_id = stable_cass_error_recall_snapshot_audit_id(session_id, &publication_id);
        if let Some(marker) = connection.get_audit(&marker_id)? {
            return reconcile_error_recall_publication(
                connection,
                workspace_id,
                session_id,
                &publication_id,
                &marker,
            );
        }
        #[cfg(all(test, unix))]
        recall_publication_tests::before_recorder();
        let report =
            crate::core::cass_error_recall::record_session_error_recall_in_current_snapshot(
                connection,
                workspace_id,
                session_id,
            )?;
        record_session_error_recall_completion(
            connection,
            workspace_id,
            session_id,
            &publication_id,
            &report,
        )
    })
}

/// Recover the publication obligation from the durable completion marker.
/// The caller holds the writer fence. Submission counts remain nonzero when a
/// retry reuses cards committed before an earlier marker failure.
fn reconcile_error_recall_publication(
    connection: &DbConnection,
    workspace_id: &str,
    session_id: &str,
    publication_id: &str,
    marker: &crate::db::StoredAuditEntry,
) -> Result<Option<String>, DbError> {
    let invalid_marker = || DbError::MalformedRow {
        operation: DbOperation::Query,
        message: "cass_error_recall_marker_invalid: cannot verify derived publication".to_owned(),
    };
    let details: JsonValue = marker
        .details
        .as_deref()
        .and_then(|details| serde_json::from_str(details).ok())
        .ok_or_else(invalid_marker)?;
    if marker.workspace_id.as_deref() != Some(workspace_id)
        || marker.action != crate::db::audit_actions::CASS_ERROR_RECALL_DERIVE
        || marker.target_type.as_deref() != Some("session")
        || marker.target_id.as_deref() != Some(session_id)
        || details["committedPublicationId"].as_str() != Some(publication_id)
    {
        return Err(invalid_marker());
    }
    let mut has_source_writes = false;
    for counter in [
        "fingerprintsRecorded",
        "repairLinksRecorded",
        "incidentCardsRecorded",
    ] {
        let count = details[counter].as_u64().ok_or_else(invalid_marker)?;
        has_source_writes |= count > 0;
    }
    if !has_source_writes {
        return Ok(None);
    }
    refresh::pending_job(
        connection,
        workspace_id,
        session_id,
        &stable_cass_error_recall_index_job_id(&marker.id),
        true,
    )
}

fn record_session_error_recall_completion(
    connection: &DbConnection,
    workspace_id: &str,
    session_id: &str,
    publication_id: &str,
    report: &crate::core::cass_error_recall::CassErrorRecallReport,
) -> Result<Option<String>, DbError> {
    // The caller owns the derivation transaction. A stale report must roll
    // back its effects, even if another caller supplies a mismatched token.
    if refresh::committed_session_publication_id(connection, workspace_id, session_id)?
        != publication_id
    {
        return Err(DbError::MalformedRow {
            operation: DbOperation::Execute,
            message: "CASS recall completion does not match the current source snapshot".to_owned(),
        });
    }
    let marker_id = stable_cass_error_recall_snapshot_audit_id(session_id, publication_id);
    let index_job_id = if report.fingerprints_recorded > 0
        || report.repair_links_recorded > 0
        || report.incident_cards_recorded > 0
    {
        refresh::pending_job(
            connection,
            workspace_id,
            session_id,
            &stable_cass_error_recall_index_job_id(&marker_id),
            true,
        )?
    } else {
        None
    };
    connection.insert_audit(
        &marker_id,
        &CreateAuditInput {
            workspace_id: Some(workspace_id.to_owned()),
            actor: Some(crate::core::cass_error_recall::CASS_ERROR_RECALL_ACTOR.to_owned()),
            action: crate::db::audit_actions::CASS_ERROR_RECALL_DERIVE.to_owned(),
            target_type: Some("session".to_owned()),
            target_id: Some(session_id.to_owned()),
            details: Some(
                json!({
                    "committedPublicationId": publication_id,
                    "failuresSeen": report.failures_seen,
                    "resolvedFailures": report.resolved_failures,
                    "fingerprintsRecorded": report.fingerprints_recorded,
                    "repairLinksRecorded": report.repair_links_recorded,
                    "incidentCardsRecorded": report.incident_cards_recorded,
                    "incidentCardDerivation":
                        crate::core::incident_card::INCIDENT_CARD_DERIVATION,
                    "errorRecallDerivation":
                        crate::core::cass_error_recall::CASS_ERROR_RECALL_DERIVATION,
                })
                .to_string(),
            ),
        },
    )?;
    Ok(index_job_id)
}

/// Recall extraction and card rendering evolve independently. A session
/// imported under either older version is derived once more on its next import,
/// even when its source transcript has not changed.
fn stable_cass_error_recall_audit_id(session_id: &str) -> String {
    AuditId::from_uuid(stable_uuid(&format!(
        "audit:{}:{}:{}:{session_id}",
        crate::db::audit_actions::CASS_ERROR_RECALL_DERIVE,
        crate::core::cass_error_recall::CASS_ERROR_RECALL_DERIVATION,
        crate::core::incident_card::INCIDENT_CARD_DERIVATION
    )))
    .to_string()
}

fn stable_cass_error_recall_snapshot_audit_id(session_id: &str, publication_id: &str) -> String {
    AuditId::from_uuid(stable_uuid(&format!(
        "audit:cass-error-recall-snapshot:{}:{publication_id}",
        stable_cass_error_recall_audit_id(session_id),
    )))
    .to_string()
}

/// A derived publication is bound to the snapshot and both derivation
/// revisions through its marker. It must never replace the source checkpoint:
/// doing so would change the marker identity on every unchanged retry.
fn stable_cass_error_recall_index_job_id(marker_id: &str) -> String {
    let hash = blake3_hex(&format!("search-index-job:cass-error-recall:{marker_id}"));
    format!("sidx_{}", &hash[..26])
}

fn stable_cass_redaction_audit_id(evidence_id: &str) -> String {
    AuditId::from_uuid(stable_uuid(&format!("audit:cass-redaction:{evidence_id}"))).to_string()
}

fn stable_search_index_job_id(workspace_id: &str, session_id: &str) -> String {
    let hash = blake3_hex(&format!("search-index-job:{workspace_id}:{session_id}"));
    format!("sidx_{}", &hash[..26])
}

fn stable_import_id(source_id: &str) -> String {
    let hash = blake3_hex(&format!("import:{source_id}"));
    format!("imp_{}", &hash[..26])
}

fn index_required_action(workspace_path: &Path, database_path: Option<&Path>) -> String {
    let workspace_text = workspace_path.to_string_lossy();
    let workspace = shell_quote_command_arg(workspace_text.as_ref());
    let Some(database_path) = database_path else {
        return format!("ee index rebuild --workspace {workspace}");
    };
    let database_text = database_path.to_string_lossy();
    let database = shell_quote_command_arg(database_text.as_ref());
    format!("ee index rebuild --workspace {workspace} --database {database}")
}

fn shell_quote_command_arg(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    if value.bytes().all(|byte| {
        matches!(
            byte,
            b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'_'
                | b'-'
                | b'.'
                | b'/'
                | b':'
                | b'@'
                | b'+'
                | b'='
        )
    }) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn stable_uuid(input: &str) -> Uuid {
    let hash = blake3::hash(input.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&hash.as_bytes()[..16]);
    Uuid::from_bytes(bytes)
}

fn blake3_hex(input: &str) -> String {
    blake3::hash(input.as_bytes()).to_hex().to_string()
}

fn truncate_excerpt(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    let mut end = 0;
    for (index, ch) in input.char_indices() {
        let next = index + ch.len_utf8();
        if next > max_bytes {
            break;
        }
        end = next;
    }
    input[..end].to_string()
}

fn saturating_len(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    // de27bdab removed the production wrapper as unused; these four test call
    // sites remain and need the str->Path coercion it performed, so the
    // wrapper lives on strictly inside the test module.
    fn stable_workspace_id(path: &str) -> String {
        crate::core::workspace::stable_workspace_id(std::path::Path::new(path))
    }
    #[cfg(unix)]
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::sync::{Arc, Barrier};
    #[cfg(unix)]
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::*;

    // bd-v9okn / bd-l6h3g. 1eb449fbd added src/cass/backfill_public_tests.rs
    // and declared nothing, so its one #[test] was compiled by no target. It is
    // a FRAGMENT, not a module: it opens on an indented doc comment with a bare
    // `#[test] fn`, and uses TestResult, unique_test_dir and write_fake_cass
    // unqualified -- all defined in THIS module. A `#[path] mod` would not
    // inherit that scope (the file has no `use super::*`), so include! is the
    // mechanism it was authored for. Trade-off recorded rather than hidden:
    // rustfmt does not follow include!, so the file compiles but stays
    // unformatted, which the reachability gate reports on its own non-failing
    // line.
    include!("backfill_public_tests.rs");

    type TestResult = Result<(), String>;

    fn ensure(condition: bool, message: impl Into<String>) -> TestResult {
        if condition {
            Ok(())
        } else {
            Err(message.into())
        }
    }

    fn ensure_equal<T>(actual: &T, expected: &T, context: &str) -> TestResult
    where
        T: std::fmt::Debug + PartialEq,
    {
        if actual == expected {
            Ok(())
        } else {
            Err(format!("{context}: expected {expected:?}, got {actual:?}"))
        }
    }

    #[test]
    fn unchanged_import_rederives_structured_errors_after_extractor_upgrade() -> TestResult {
        let db = DbConnection::open_memory().map_err(|error| error.to_string())?;
        db.migrate().map_err(|error| error.to_string())?;
        let workspace_id = ensure_workspace(&db, Path::new("/tmp/cass-recall-upgrade"))
            .map_err(|error| error.to_string())?;
        let source = "/sessions/structured-recall-upgrade.jsonl";
        let session_id = stable_session_id(&workspace_id, source);
        db.insert_session(
            &session_id,
            &CreateSessionInput {
                workspace_id: workspace_id.clone(),
                cass_session_id: source.to_owned(),
                source_path: None,
                agent_name: Some("claude_code".to_owned()),
                model: None,
                started_at: None,
                ended_at: None,
                message_count: 2,
                token_count: None,
                content_hash: blake3_hex(source),
                metadata_json: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let failure = json!({
            "schema": "ee.error.v2",
            "error": {"code": "migration_required", "message": "Run the migration first"},
        });
        for (index, record) in [
            json!({"type": "assistant", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_upgrade", "name": "Bash",
                 "input": {"command": "ee search widget --json"}}
            ]}}),
            json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_upgrade",
                 "is_error": true, "content": failure.to_string()}
            ]}}),
        ]
        .into_iter()
        .enumerate()
        {
            let span = parse_view_line_value(
                &json!({"line": index + 1, "content": record.to_string()}),
                source,
            )
            .map_err(|error| error.to_string())?;
            db.insert_evidence_span(
                &stable_evidence_id(&session_id, &span.cass_span_id),
                &evidence_input(&workspace_id, &session_id, &span),
            )
            .map_err(|error| error.to_string())?;
        }

        // The previous importer already marked this exact, unchanged session.
        // Its card version has not changed; only recall extraction has.
        let old_marker = AuditId::from_uuid(stable_uuid(&format!(
            "audit:{}:{}:{session_id}",
            crate::db::audit_actions::CASS_ERROR_RECALL_DERIVE,
            crate::core::incident_card::INCIDENT_CARD_DERIVATION,
        )))
        .to_string();
        let legacy_session_marker = stable_cass_error_recall_audit_id(&session_id);
        for marker in [&old_marker, &legacy_session_marker] {
            db.insert_audit(
                marker,
                &CreateAuditInput {
                    workspace_id: Some(workspace_id.clone()),
                    actor: Some(crate::core::cass_error_recall::CASS_ERROR_RECALL_ACTOR.to_owned()),
                    action: crate::db::audit_actions::CASS_ERROR_RECALL_DERIVE.to_owned(),
                    target_type: Some("session".to_owned()),
                    target_id: Some(session_id.clone()),
                    details: None,
                },
            )
            .map_err(|error| error.to_string())?;
        }

        let _ = derive_session_error_recall(&db, &workspace_id, &session_id);
        ensure(
            db.get_error_fingerprint(&workspace_id, "ee:migration_required")
                .map_err(|error| error.to_string())?
                .is_some(),
            "unchanged source must acquire newly supported error classes",
        )?;
        let marker_id = stable_cass_error_recall_snapshot_audit_id(
            &session_id,
            &stable_search_index_job_id(&workspace_id, &session_id),
        );
        let marker = db
            .get_audit(&marker_id)
            .map_err(|error| error.to_string())?
            .ok_or("upgraded derivation marker missing")?;
        let _ = derive_session_error_recall(&db, &workspace_id, &session_id);
        ensure_equal(
            &db.get_audit(&marker_id)
                .map_err(|error| error.to_string())?,
            &Some(marker),
            "repeated unchanged import preserves its derivation marker",
        )?;
        ensure(
            db.get_audit(&old_marker)
                .map_err(|error| error.to_string())?
                .is_some(),
            "upgrade preserves historical derivation audit",
        )?;
        ensure(
            db.get_audit(&legacy_session_marker)
                .map_err(|error| error.to_string())?
                .is_some(),
            "snapshot recovery preserves the previous session-only marker",
        )
    }

    mod recall_snapshot_retries {
        #![allow(clippy::expect_used, clippy::unwrap_used)]

        use super::*;

        struct Fixture {
            db: DbConnection,
            workspace: String,
            session_id: String,
            session: CassSessionInfo,
            spans: Vec<CassViewSpanForImport>,
        }

        impl Fixture {
            fn new(initial_spans: usize) -> Self {
                Self::with_repair(
                    initial_spans,
                    "Updated the workspace schema by applying the pending migrations, which fixes opening the evidence tables during search.",
                )
            }

            fn with_repair(initial_spans: usize, repair: &str) -> Self {
                let db = DbConnection::open_memory().unwrap();
                db.migrate().unwrap();
                let workspace =
                    ensure_workspace(&db, Path::new("/tmp/cass-recall-snapshot")).unwrap();
                let mut session = CassSessionInfo::new("/sessions/recall-snapshot.jsonl")
                    .with_agent(CassAgent::Codex);
                session.message_count = Some(saturating_len(initial_spans));
                let failure = json!({"schema":"ee.error.v2","error":{
                    "code":"migration_required", "message":"Schema migration required"
                }});
                let records = [
                    json!({"type":"assistant", "content":"Starting the release checks."}),
                    json!({"type":"assistant", "message":{"role":"assistant", "content":[{
                        "type":"tool_use", "id":"failed", "name":"Bash",
                        "input":{"command":"ee search release --json"}
                    }]}}),
                    json!({"type":"user", "message":{"role":"user", "content":[{
                        "type":"tool_result", "tool_use_id":"failed", "is_error":true,
                        "content":failure.to_string()
                    }]}}),
                    json!({"type":"assistant", "message":{"role":"assistant", "content":[{
                        "type":"text", "text":repair
                    }]}}),
                    json!({"type":"assistant", "message":{"role":"assistant", "content":[{
                        "type":"tool_use", "id":"verified", "name":"Bash",
                        "input":{"command":"ee search release --json"}
                    }]}}),
                    json!({"type":"user", "message":{"role":"user", "content":[{
                        "type":"tool_result", "tool_use_id":"verified", "is_error":false,
                        "content":r#"{"schema":"ee.response.v2","success":true,"data":{"results":[]}}"#
                    }]}}),
                ];
                let spans = records
                    .iter()
                    .enumerate()
                    .map(|(index, record)| {
                        parse_view_line_value(
                            &json!({"line":index + 1, "content":record.to_string()}),
                            &session.source_path,
                        )
                        .unwrap()
                    })
                    .collect::<Vec<_>>();
                assert!(matches!(
                    persist_session_import_if_absent(
                        &db,
                        &workspace,
                        &session,
                        &spans[..initial_spans]
                    )
                    .unwrap(),
                    SessionImportPersistResult::Imported { .. }
                ));
                let session_id = stable_session_id(&workspace, &session.source_path);
                Self {
                    db,
                    workspace,
                    session_id,
                    session,
                    spans,
                }
            }

            fn derive(&self) {
                let _ = derive_session_error_recall(&self.db, &self.workspace, &self.session_id);
            }

            fn publication_id(&self) -> String {
                refresh::committed_session_publication_id(
                    &self.db,
                    &self.workspace,
                    &self.session_id,
                )
                .unwrap()
            }

            fn marker_id(&self) -> String {
                stable_cass_error_recall_snapshot_audit_id(&self.session_id, &self.publication_id())
            }

            fn refresh(&mut self) -> refresh::RefreshReport {
                self.session.message_count = Some(saturating_len(self.spans.len()));
                refresh::refresh_session(
                    &self.db,
                    &self.workspace,
                    &self.session_id,
                    &self.session,
                    &self.spans,
                )
                .unwrap()
            }

            fn assert_derived(&self) {
                assert!(
                    self.db
                        .get_error_fingerprint(&self.workspace, "ee:migration_required")
                        .unwrap()
                        .is_some()
                );
                let links = self
                    .db
                    .list_error_repair_links(&self.workspace, "ee:migration_required")
                    .unwrap();
                assert_eq!(
                    links.len(),
                    3,
                    "repair, successful proof, and incident card"
                );
                let repair = stable_evidence_id(&self.session_id, &self.spans[3].cass_span_id);
                let proof = stable_evidence_id(&self.session_id, &self.spans[5].cass_span_id);
                assert!(links.iter().any(|link| link.target_id == repair));
                assert!(links.iter().any(|link| link.target_id == proof));
                assert!(self.db.get_audit(&self.marker_id()).unwrap().is_some());
            }
        }

        #[test]
        fn unchanged_import_replaces_a_fragmented_v23_card_with_a_complete_revision() {
            const REPAIR: &str = "I fixed migration_required by running `cd . && ee migrate`.";
            let fixture = Fixture::with_repair(6, REPAIR);
            let publication = fixture.publication_id();
            let source_rows = fixture
                .db
                .list_evidence_spans_for_session(&fixture.session_id)
                .unwrap();
            let session = fixture
                .db
                .get_session(&fixture.session_id)
                .unwrap()
                .unwrap();
            let arcs = crate::core::cass_error_recall::session_failure_arcs(
                &fixture.workspace,
                &session,
                &source_rows,
            );
            assert_eq!(arcs.len(), 1);
            let complete = crate::core::incident_card::draft_incident_card(
                &fixture.workspace,
                &fixture.session_id,
                &source_rows,
                &arcs[0],
            )
            .unwrap();
            let expected = complete.revision_draft();
            let mut old = complete;
            old.input.excerpt = old.input.excerpt.replacen(
                REPAIR,
                "I fixed migration_required by running `cd .",
                1,
            );
            old.input.content_hash = format!(
                "blake3:{}",
                blake3::hash(old.input.excerpt.as_bytes()).to_hex()
            );
            fixture
                .db
                .insert_evidence_span(&old.id, &old.input)
                .unwrap();
            let original = fixture.db.get_evidence_span(&old.id).unwrap().unwrap();
            crate::core::error_diagnosis::record_error_repair_links(
                &fixture.db,
                &fixture.workspace,
                &crate::core::error_recall::from_ee_error(
                    "migration_required",
                    "Schema migration required",
                ),
                &crate::core::error_diagnosis::ErrorRepairLinkRecording {
                    helpful_repairs: vec![old.id.clone()],
                    created_by: Some(crate::core::incident_card::INCIDENT_CARD_ACTOR.to_owned()),
                    evidence_ref: Some(arcs[0].failure_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
            let previous_session_marker = AuditId::from_uuid(stable_uuid(&format!(
                "audit:{}:cass_error_recall.v23:{}:{}",
                crate::db::audit_actions::CASS_ERROR_RECALL_DERIVE,
                crate::core::incident_card::INCIDENT_CARD_DERIVATION,
                fixture.session_id,
            )))
            .to_string();
            let previous_marker = AuditId::from_uuid(stable_uuid(&format!(
                "audit:cass-error-recall-snapshot:{previous_session_marker}:{publication}"
            )))
            .to_string();
            fixture
                .db
                .insert_audit(
                    &previous_marker,
                    &CreateAuditInput {
                        workspace_id: Some(fixture.workspace.clone()),
                        actor: Some(crate::core::cass_error_recall::CASS_ERROR_RECALL_ACTOR.to_owned()),
                        action: crate::db::audit_actions::CASS_ERROR_RECALL_DERIVE.to_owned(),
                        target_type: Some("session".to_owned()),
                        target_id: Some(fixture.session_id.clone()),
                        details: Some(
                            json!({
                                "committedPublicationId": publication,
                                "fingerprintsRecorded": 1,
                                "repairLinksRecorded": 1,
                                "incidentCardsRecorded": 1,
                                "incidentCardDerivation": crate::core::incident_card::INCIDENT_CARD_DERIVATION,
                                "errorRecallDerivation": "cass_error_recall.v23",
                            })
                            .to_string(),
                        ),
                    },
                )
                .unwrap();
            let previous_audit = fixture.db.get_audit(&previous_marker).unwrap().unwrap();

            fixture.derive();
            let current = fixture.db.get_evidence_span(&expected.id).unwrap().unwrap();
            assert!(current.matches_screened_input(&expected.input).unwrap());
            assert!(current.reader_body().contains(REPAIR));
            assert_eq!(fixture.publication_id(), publication);
            assert_ne!(fixture.marker_id(), previous_marker);
            assert!(
                fixture
                    .db
                    .get_audit(&fixture.marker_id())
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                fixture.db.get_audit(&previous_marker).unwrap(),
                Some(previous_audit)
            );
            assert_eq!(
                fixture.db.get_evidence_span(&old.id).unwrap(),
                Some(original)
            );
            for source in &source_rows {
                assert_eq!(
                    fixture.db.get_evidence_span(&source.id).unwrap().as_ref(),
                    Some(source)
                );
            }
            let after = fixture
                .db
                .list_evidence_spans_for_session(&fixture.session_id)
                .unwrap();
            fixture.derive();
            assert_eq!(
                fixture
                    .db
                    .list_evidence_spans_for_session(&fixture.session_id)
                    .unwrap(),
                after
            );
        }

        #[test]
        fn unchanged_retry_recovers_lost_or_failed_post_commit_derivation() {
            for interruption in ["before_derivation", "during_derivation", "before_marker"] {
                let mut fixture = Fixture::new(1);
                fixture.derive();
                let original_marker_id = fixture.marker_id();
                let original_marker = fixture.db.get_audit(&original_marker_id).unwrap();
                assert!(original_marker.is_some());
                let first_source = fixture
                    .db
                    .list_evidence_spans_for_session(&fixture.session_id)
                    .unwrap();
                let refresh = fixture.refresh();
                assert!(refresh.changed);
                assert_eq!(refresh.added_lines.len(), 5);
                let marker_id = fixture.marker_id();
                assert_ne!(marker_id, original_marker_id);
                if interruption != "before_derivation" {
                    let trigger = if interruption == "during_derivation" {
                        "CREATE TRIGGER reject_recall_snapshot BEFORE INSERT ON error_fingerprints BEGIN SELECT RAISE(ABORT, 'recall_snapshot_failure'); END;"
                    } else {
                        "CREATE TRIGGER reject_recall_snapshot BEFORE INSERT ON audit_log WHEN NEW.action = 'cass.error_recall_derive.v1' BEGIN SELECT RAISE(ABORT, 'recall_snapshot_marker_failure'); END;"
                    };
                    fixture.db.execute_raw(trigger).unwrap();
                    fixture.derive();
                    fixture
                        .db
                        .execute_raw("DROP TRIGGER reject_recall_snapshot")
                        .unwrap();
                }
                assert!(fixture.db.get_audit(&marker_id).unwrap().is_none());
                assert!(
                    fixture
                        .db
                        .get_error_fingerprint(&fixture.workspace, "ee:migration_required")
                        .unwrap()
                        .is_none()
                );
                fixture
                    .db
                    .execute_raw("UPDATE search_index_jobs SET status = 'completed'")
                    .unwrap();
                let retry = fixture.refresh();
                assert!(!retry.changed);
                assert!(retry.index_job_id.is_none());
                fixture.derive();
                fixture.assert_derived();
                assert_eq!(
                    fixture.db.get_audit(&original_marker_id).unwrap(),
                    original_marker
                );
                let retained = fixture
                    .db
                    .list_evidence_spans_for_session(&fixture.session_id)
                    .unwrap();
                assert!(first_source.iter().all(|source| retained.contains(source)));
                let fingerprint = fixture
                    .db
                    .get_error_fingerprint(&fixture.workspace, "ee:migration_required")
                    .unwrap();
                let links = fixture
                    .db
                    .list_error_repair_links(&fixture.workspace, "ee:migration_required")
                    .unwrap();
                let audits = fixture
                    .db
                    .list_audit_entries(Some(&fixture.workspace), None)
                    .unwrap();
                fixture.derive();
                assert_eq!(
                    fixture
                        .db
                        .list_evidence_spans_for_session(&fixture.session_id)
                        .unwrap(),
                    retained
                );
                assert_eq!(
                    fixture
                        .db
                        .get_error_fingerprint(&fixture.workspace, "ee:migration_required")
                        .unwrap(),
                    fingerprint
                );
                assert_eq!(
                    fixture
                        .db
                        .list_error_repair_links(&fixture.workspace, "ee:migration_required")
                        .unwrap(),
                    links
                );
                assert_eq!(
                    fixture
                        .db
                        .list_audit_entries(Some(&fixture.workspace), None)
                        .unwrap(),
                    audits
                );
            }
        }

        #[test]
        fn metadata_only_retry_recovers_a_previously_committed_backfill() {
            let mut fixture = Fixture::new(0);
            fixture.derive();
            let empty_marker = fixture.marker_id();
            assert!(fixture.db.get_audit(&empty_marker).unwrap().is_some());
            let report = fixture.refresh();
            assert_eq!(report.added_lines.len(), fixture.spans.len());
            // Simulate interruption before derivation, followed by a run that
            // does not capture spans. Publication reconciliation is unchanged.
            assert_eq!(
                refresh::reconcile_session_publication(
                    &fixture.db,
                    &fixture.workspace,
                    &fixture.session_id
                )
                .unwrap(),
                report.index_job_id
            );
            fixture.derive();
            fixture.assert_derived();
            assert_ne!(fixture.marker_id(), empty_marker);
            assert!(fixture.db.get_audit(&empty_marker).unwrap().is_some());
        }

        #[test]
        fn a_newer_committed_snapshot_cannot_be_certified_by_older_derived_work() {
            let mut fixture = Fixture::new(1);
            let original_publication = fixture.publication_id();
            let report = crate::core::cass_error_recall::record_session_error_recall(
                &fixture.db,
                &fixture.workspace,
                &fixture.session_id,
            )
            .unwrap();
            assert_eq!(report.failures_seen, 0);
            fixture.refresh();
            let stale = fixture.db.with_transaction(|| {
                record_session_error_recall_completion(
                    &fixture.db,
                    &fixture.workspace,
                    &fixture.session_id,
                    &original_publication,
                    &report,
                )
            });
            assert!(stale.is_err());
            assert!(
                fixture
                    .db
                    .get_audit(&fixture.marker_id())
                    .unwrap()
                    .is_none()
            );
            let original_marker = stable_cass_error_recall_snapshot_audit_id(
                &fixture.session_id,
                &original_publication,
            );
            assert!(fixture.db.get_audit(&original_marker).unwrap().is_none());
            fixture.derive();
            fixture.assert_derived();
        }

        #[test]
        fn invalid_scope_or_checkpoint_cannot_authorize_a_derivation_marker() {
            let fixture = Fixture::new(6);
            let foreign =
                ensure_workspace(&fixture.db, Path::new("/tmp/foreign-recall-snapshot")).unwrap();
            let error = refresh::committed_session_publication_id(
                &fixture.db,
                &foreign,
                &fixture.session_id,
            )
            .unwrap_err();
            assert!(error.to_string().contains("cass_refresh_scope_mismatch"));
            let _ = derive_session_error_recall(&fixture.db, &foreign, &fixture.session_id);
            fixture
                .db
                .execute_raw(
                    "UPDATE sessions SET metadata_json = '{\"eeCassImportCheckpoint\":null}'",
                )
                .unwrap();
            let error = refresh::committed_session_publication_id(
                &fixture.db,
                &fixture.workspace,
                &fixture.session_id,
            )
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("cass_refresh_checkpoint_invalid")
            );
            fixture.derive();
            assert_eq!(
                fixture.db.count_table_rows("error_fingerprints").unwrap(),
                0
            );
            assert_eq!(
                fixture.db.count_table_rows("error_repair_links").unwrap(),
                0
            );
            assert_eq!(fixture.db.count_table_rows("audit_log").unwrap(), 0);
        }
    }

    fn collect_view_fixture(
        pages: &[String],
    ) -> Result<Vec<CassViewSpanForImport>, CassImportError> {
        let mut pages = pages.iter();
        collect_cass_view_snapshot(
            "session.jsonl",
            CASS_VIEW_RETAINED_MAX_BYTES,
            200,
            |_, _| {
                let page = pages
                    .next()
                    .ok_or_else(|| invalid_view_page("fixture exhausted before complete view"))?;
                Ok(CassViewStdoutBuffer {
                    bytes: page.as_bytes().to_vec(),
                })
            },
        )
    }

    fn view_window_fixture(first: u32, last: u32, total: u32) -> String {
        json!({
            "path": "session.jsonl",
            "total_lines": total,
            "lines": (first..=last)
                .map(|line| json!({"line": line, "content": format!("Build observation {line}")}))
                .collect::<Vec<_>>(),
        })
        .to_string()
    }

    #[test]
    fn complete_jsonl_view_rejects_missing_reordered_and_duplicate_lines() -> TestResult {
        for lines in [vec![2], vec![1, 3], vec![2, 1], vec![1, 1], vec![1, 2, 4]] {
            let page = lines
                .iter()
                .map(|line| json!({"line": line, "content": "Build completed"}).to_string())
                .collect::<Vec<_>>()
                .join("\n");
            ensure(
                collect_view_fixture(&[page]).is_err(),
                format!("incomplete JSONL line sequence was accepted: {lines:?}"),
            )?;
        }
        let rows = collect_view_fixture(&[
            "{\"line\":1,\"content\":\"First observation\"}\n\n{\"line\":2,\"content\":\"Final observation\"}\n".to_owned(),
        ])
        .map_err(|error| error.to_string())?;
        ensure_equal(&rows.len(), &2, "complete JSONL row count")?;
        ensure_equal(
            &rows[1].cass_span_id,
            &"session.jsonl:2".to_owned(),
            "tail identity",
        )?;
        ensure_equal(
            &rows[1].excerpt,
            &"Final observation".to_owned(),
            "tail content",
        )
    }

    #[test]
    fn complete_view_reads_all_windows_and_preserves_exact_tail() -> TestResult {
        let mut calls = Vec::new();
        let rows = collect_cass_view_snapshot(
            "session.jsonl",
            CASS_VIEW_RETAINED_MAX_BYTES,
            200,
            |target, context| {
                calls.push((target, context));
                if calls.len() > 3 {
                    return Err(invalid_view_page(
                        "fixture received an unexpected extra page request",
                    ));
                }
                let first = target.saturating_sub(context).max(1);
                let last = target.saturating_add(context).min(140);
                Ok(CassViewStdoutBuffer {
                    bytes: view_window_fixture(first, last, 140).into_bytes(),
                })
            },
        )
        .map_err(|error| error.to_string())?;
        ensure_equal(
            &calls,
            &vec![(1, 4), (70, 64), (140, 5)],
            "page request sequence",
        )?;
        ensure_equal(&rows.len(), &140, "complete envelope row count")?;
        for (index, row) in rows.iter().enumerate() {
            let line = u32::try_from(index + 1).map_err(|error| error.to_string())?;
            ensure_equal(&row.start_line, &line, "contiguous source line")?;
            ensure_equal(&row.end_line, &line, "single-line source range")?;
            ensure_equal(
                &row.cass_span_id,
                &format!("session.jsonl:{line}"),
                "stable source identity",
            )?;
            ensure_equal(
                &row.excerpt,
                &format!("Build observation {line}"),
                "exact source text",
            )?;
        }
        Ok(())
    }

    #[test]
    fn configured_import_batch_size_bounds_cass_pages_without_changing_evidence() -> TestResult {
        let directory = tempfile::tempdir().map_err(|error| error.to_string())?;
        std::fs::create_dir_all(directory.path().join(".ee")).map_err(|error| error.to_string())?;
        let mut previous = None;
        let mut request_counts = Vec::new();
        for batch_size in [1, 3, 200] {
            std::fs::write(
                directory.path().join(".ee/config.toml"),
                format!("[runtime]\nimport_batch_size = {batch_size}\n"),
            )
            .map_err(|error| error.to_string())?;
            let configured =
                crate::core::config_surface::resolve_import_batch_size(directory.path())
                    .map_err(|error| error.to_string())?;
            let mut requests = 0;
            let rows = collect_cass_view_snapshot(
                "session.jsonl",
                CASS_VIEW_RETAINED_MAX_BYTES,
                configured,
                |target, context| {
                    requests += 1;
                    let first = target.saturating_sub(context).max(1);
                    let last = target.saturating_add(context).min(17);
                    let line_count =
                        usize::try_from(last - first + 1).expect("view line count fits usize");
                    assert!(line_count <= configured);
                    Ok(CassViewStdoutBuffer {
                        bytes: view_window_fixture(first, last, 17).into_bytes(),
                    })
                },
            )
            .map_err(|error| error.to_string())?;
            let evidence = rows
                .into_iter()
                .map(|row| (row.cass_span_id, row.content_hash, row.excerpt))
                .collect::<Vec<_>>();
            assert_eq!(evidence.len(), 17);
            if let Some(previous) = previous.as_ref() {
                assert_eq!(previous, &evidence);
            }
            previous = Some(evidence);
            request_counts.push(requests);
        }
        assert_eq!(request_counts[0], 17);
        assert!(request_counts[0] > request_counts[1]);
        assert!(request_counts[1] > request_counts[2]);
        Ok(())
    }

    #[test]
    fn cass_refuses_a_producer_page_larger_than_the_configured_batch() -> TestResult {
        let result =
            collect_cass_view_snapshot("session.jsonl", CASS_VIEW_RETAINED_MAX_BYTES, 1, |_, _| {
                Ok(CassViewStdoutBuffer {
                    bytes: view_window_fixture(1, 2, 2).into_bytes(),
                })
            });
        let error = result.err().ok_or("oversized producer page was accepted")?;
        ensure(
            error.to_string().contains("runtime.import_batch_size"),
            "page bound failure names the configured key",
        )
    }

    #[test]
    fn complete_view_refuses_late_gaps_total_changes_and_format_changes() -> TestResult {
        for final_page in [
            view_window_fixture(7, 8, 8),
            view_window_fixture(6, 9, 9),
            "{\"line\":6,\"content\":\"Build completed\"}".to_owned(),
        ] {
            ensure(
                collect_view_fixture(&[view_window_fixture(1, 5, 8), final_page]).is_err(),
                "invalid later page must not return a partially complete snapshot",
            )?;
        }
        Ok(())
    }

    #[test]
    fn live_view_changes_are_retryable_but_malformed_pages_are_not() -> TestResult {
        for total in [7, 9] {
            let error = collect_view_fixture(&[
                view_window_fixture(1, 5, 8),
                view_window_fixture(6, total, total),
            ])
            .expect_err("changed endpoint must discard the complete snapshot");
            ensure(
                view_session_refusal(&error) == Some(CassHistoryRefusal::Unstable),
                "live growth or truncation is retryable",
            )?;
        }
        for page in [
            view_window_fixture(7, 8, 8),
            "invalid JSON".to_owned(),
            "{\"line\":6,\"content\":\"Build completed\"}".to_owned(),
        ] {
            let error = collect_view_fixture(&[view_window_fixture(1, 5, 8), page])
                .expect_err("malformed page");
            ensure(
                view_session_refusal(&error).is_none(),
                "malformed source still fails the batch",
            )?;
        }
        Ok(())
    }

    #[test]
    fn complete_view_accepts_empty_transcripts_in_both_formats() -> TestResult {
        for page in [String::new(), "{\"total_lines\":0,\"lines\":[]}".to_owned()] {
            let rows = collect_view_fixture(&[page]).map_err(|error| error.to_string())?;
            ensure(
                rows.is_empty(),
                "empty transcript unexpectedly produced evidence",
            )?;
        }
        Ok(())
    }

    #[test]
    fn view_locators_refuse_foreign_sources_without_echoing_private_values() -> TestResult {
        for field in ["path", "source_path"] {
            for locator in [
                json!("private-source-canary.jsonl"),
                JsonValue::Null,
                json!(7),
                json!(""),
                json!(" session.jsonl"),
                json!("session.jsonl\u{0000}"),
            ] {
                let mut line = json!({"line": 1, "content": "Build completed"});
                line[field] = locator.clone();
                let mut envelope = json!({
                    "total_lines": 1,
                    "lines": [{"line": 1, "content": "Build completed"}],
                });
                envelope[field] = locator;
                for page in [line.to_string(), envelope.to_string()] {
                    let error = collect_view_fixture(&[page])
                        .err()
                        .ok_or_else(|| "foreign or malformed locator was accepted".to_owned())?;
                    ensure(
                        !error.to_string().contains("private-source-canary"),
                        "source locator leaked through import error",
                    )?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn view_locators_allow_absent_matching_and_lexically_equivalent_paths() -> TestResult {
        for fields in [
            json!({}),
            json!({"path": "session.jsonl"}),
            json!({"source_path": "./session.jsonl"}),
            json!({"path": "session.jsonl", "source_path": "session.jsonl"}),
        ] {
            let mut line = json!({"line": 1, "content": "Build completed"});
            let object = fields
                .as_object()
                .ok_or_else(|| "locator fixture is not an object".to_owned())?;
            for (key, value) in object {
                line[key.as_str()] = value.clone();
            }
            let rows =
                collect_view_fixture(&[line.to_string()]).map_err(|error| error.to_string())?;
            ensure_equal(&rows.len(), &1, "matching locator row count")?;
            ensure_equal(
                &rows[0].cass_span_id,
                &"session.jsonl:1".to_owned(),
                "requested identity",
            )?;
        }
        Ok(())
    }

    #[test]
    fn view_progress_rejects_a_row_claiming_multiple_source_lines() -> TestResult {
        let mut row = parse_view_line_value(
            &json!({"line": 1, "content": "Build completed"}),
            "session.jsonl",
        )
        .map_err(|error| error.to_string())?;
        row.end_line = 2;
        ensure(
            next_cass_view_page(&[row], 1, 2).is_err(),
            "one row must not certify two source lines",
        )
    }

    #[test]
    fn view_retention_budget_checks_exact_boundary_and_integer_overflow() -> TestResult {
        let limit = CASS_VIEW_RETAINED_MAX_BYTES;
        ensure_equal(
            &charge_cass_view_retention(limit - 1, 1, limit).map_err(|error| error.to_string())?,
            &limit,
            "exact retained byte boundary",
        )?;
        for (retained, additional, limit) in [
            (limit, 1, limit),
            (0, limit + 1, limit),
            (usize::MAX, 1, usize::MAX),
            (1, usize::MAX, usize::MAX),
        ] {
            ensure(
                charge_cass_view_retention(retained, additional, limit).is_err(),
                "over-budget or overflowing retention must fail",
            )?;
        }
        Ok(())
    }

    #[test]
    fn view_retention_charge_counts_spare_capacity_and_redaction_reasons() -> TestResult {
        let mut row = parse_view_line_value(
            &json!({"line": 1, "content": "Build completed"}),
            "session.jsonl",
        )
        .map_err(|error| error.to_string())?;
        let before = retained_cass_view_span_bytes(&row);
        row.cass_span_id.reserve(4096);
        row.excerpt.reserve(2048);
        row.content_hash.reserve(1024);
        row.redacted_reasons.reserve(8);
        let mut reason = String::with_capacity(512);
        reason.push_str("fixture_redaction_class");
        row.redacted_reasons.push(reason);
        let allocated = row.cass_span_id.capacity()
            + row.excerpt.capacity()
            + row.content_hash.capacity()
            + row.redacted_reasons.capacity() * std::mem::size_of::<String>()
            + row.redacted_reasons[0].capacity();
        let charged = retained_cass_view_span_bytes(&row);
        ensure(charged > before, "spare capacity must increase the charge")?;
        ensure(
            charged >= allocated + std::mem::size_of::<CassViewSpanForImport>(),
            "allocated strings, reason slots and the retained row must all be charged",
        )
    }

    #[test]
    fn view_retention_refusal_does_not_occupy_a_line_or_keep_partial_evidence() -> TestResult {
        let mut collector = CassViewLineCollector::new("session.jsonl");
        collector.retained_bytes = CASS_VIEW_RETAINED_MAX_BYTES;
        let line = json!({"line": 1, "content": "Build completed"});
        let error = collector
            .accept_value(&line)
            .err()
            .ok_or_else(|| "full collector unexpectedly accepted another row".to_owned())?;
        ensure(
            error.to_string().contains("retained session byte limit"),
            "retention rejection must explain the applicable bound",
        )?;
        ensure(collector.spans.is_empty(), "rejected row was retained")?;
        ensure(
            collector.seen_lines.is_empty(),
            "rejected line identity was occupied",
        )?;
        ensure_equal(
            &collector.retained_bytes,
            &CASS_VIEW_RETAINED_MAX_BYTES,
            "refusal preserves the previous charge",
        )?;
        collector.retained_bytes = 0;
        collector
            .accept_value(&line)
            .map_err(|error| error.to_string())?;
        ensure_equal(&collector.spans.len(), &1, "retry captures the row once")?;
        ensure(
            collector.accept_value(&line).is_err(),
            "normal duplicate rejection still applies",
        )
    }

    #[test]
    fn view_retention_is_one_session_budget_not_a_fresh_budget_per_page() -> TestResult {
        let pages = [view_window_fixture(1, 1, 2), view_window_fixture(2, 2, 2)];
        let mut charge = 0;
        for page in &pages {
            let rows = parse_view_json(page.as_bytes(), "session.jsonl")
                .map_err(|error| error.to_string())?;
            charge += retained_cass_view_span_bytes(&rows[0]);
        }
        for (limit, accepted) in [(charge, true), (charge - 1, false)] {
            let mut calls = 0;
            let result = collect_cass_view_snapshot("session.jsonl", limit, 200, |_, _| {
                let page = pages
                    .get(calls)
                    .ok_or_else(|| invalid_view_page("unexpected extra page request"))?;
                calls += 1;
                Ok(CassViewStdoutBuffer {
                    bytes: page.as_bytes().to_vec(),
                })
            });
            ensure_equal(&calls, &2, "both pages were read")?;
            ensure_equal(&result.is_ok(), &accepted, "aggregate retention verdict")?;
            match result {
                Ok(rows) => ensure_equal(&rows.len(), &2, "complete accepted snapshot")?,
                Err(error) => {
                    ensure_equal(
                        &view_session_refusal(&error),
                        &Some(CassHistoryRefusal::Oversized),
                        "later-page refusal leaves subsequent sessions eligible",
                    )?;
                    ensure(
                        error.to_string().contains("retained session byte limit"),
                        "later-page refusal must identify the retained byte limit",
                    )?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn view_retention_refuses_long_locator_amplification_with_small_wire_input() -> TestResult {
        let source = format!("{}.jsonl", "source".repeat(256));
        let page = "{\"line\":1,\"content\":\"Build completed\"}";
        let row = parse_view_line_value(&json!({"line": 1, "content": "Build completed"}), &source)
            .map_err(|error| error.to_string())?;
        let charge = retained_cass_view_span_bytes(&row);
        ensure(
            charge > page.len() * 10,
            "fixture must expand beyond wire bytes",
        )?;
        for (limit, accepted) in [(charge, true), (charge - 1, false)] {
            let result = collect_cass_view_snapshot(&source, limit, 200, |_, _| {
                Ok(CassViewStdoutBuffer {
                    bytes: page.as_bytes().to_vec(),
                })
            });
            ensure_equal(&result.is_ok(), &accepted, "expanded-row retention verdict")?;
            if let Err(error) = result {
                ensure(
                    !error.to_string().contains(&source),
                    "retention failure must not expose the private source locator",
                )?;
            }
        }
        Ok(())
    }

    #[test]
    fn view_output_budget_counts_blank_lines_and_is_session_local() -> TestResult {
        let mut page = CassViewStdoutBuffer::default();
        page.accept_line("").map_err(|error| error.to_string())?;
        page.accept_line("a").map_err(|error| error.to_string())?;
        assert_eq!(page.as_bytes(), b"\na\n");

        let previous = CASS_VIEW_STDOUT_TOTAL_MAX_BYTES - page.as_bytes().len();
        assert_eq!(
            charge_cass_view_output(previous, page.as_bytes().len()).map_err(|e| e.to_string())?,
            CASS_VIEW_STDOUT_TOTAL_MAX_BYTES,
        );
        for additional in [page.as_bytes().len() + 1, usize::MAX] {
            let error = charge_cass_view_output(previous, additional)
                .err()
                .ok_or("accepted over-budget CASS view output")?;
            assert_eq!(
                view_session_refusal(&error),
                Some(CassHistoryRefusal::Oversized)
            );
        }
        Ok(())
    }

    #[test]
    fn only_typed_view_capture_limits_are_recoverable_size_refusals() {
        for error in [
            CassImportError::ViewOutputTooLarge,
            CassImportError::ViewEvidenceTooLarge { limit_bytes: 17 },
        ] {
            assert_eq!(
                view_session_refusal(&error),
                Some(CassHistoryRefusal::Oversized)
            );
            assert_eq!(error_code(&error), "cass_view_oversized");
        }
        assert_eq!(
            view_session_refusal(&CassImportError::Cass(CassError::StdoutLineTooLong {
                limit_bytes: CASS_VIEW_STDOUT_LINE_MAX_BYTES,
            })),
            Some(CassHistoryRefusal::Oversized),
        );
        for error in [
            CassImportError::Cass(CassError::StdoutLineTooLong {
                limit_bytes: CASS_STDOUT_LINE_MAX_BYTES,
            }),
            CassImportError::Cass(CassError::Io {
                message: format!(
                    "cass subprocess stdout line exceeded {CASS_VIEW_STDOUT_LINE_MAX_BYTES} byte limit"
                ),
            }),
            CassImportError::Cass(CassError::Io {
                message: "cass subprocess stdout line was not valid UTF-8".to_owned(),
            }),
            invalid_view_page("view JSON output exceeds total session byte limit"),
            invalid_view_page("view source locator does not match the requested session"),
        ] {
            assert_eq!(view_session_refusal(&error), None, "{error}");
        }
    }

    #[test]
    fn cass_import_repair_hints_accept_unicode_and_mixed_diagnostics() -> TestResult {
        let command_hint = "Run 'cass index --full' to rebuild the index.";
        let cases = [
            (
                json!({"error": {"hint": "修復: `cass index --full`"}}).to_string(),
                "cass index --full",
            ),
            (
                json!({"error": {"hint": "🛠️ 'ee doctor --json'"}}).to_string(),
                "ee doctor --json",
            ),
            (
                json!({"error": {"hint": "修復してください"}}).to_string(),
                "修復してください",
            ),
            (
                json!({"error": {"hint": "RUN cass index --full."}}).to_string(),
                "cass index --full",
            ),
            (
                format!(
                    "{}\n{}\n{}",
                    json!({"level": "info", "message": "opening index"}),
                    json!({"error": {"kind": "search-db-missing"}}),
                    json!({"error": {"hint": command_hint}}),
                ),
                "cass index --full",
            ),
            (
                json!({"error": {"repair": "  ", "hint": command_hint}}).to_string(),
                "cass index --full",
            ),
            (
                json!({"error": {"repair": null, "hint": false}, "repair": command_hint})
                    .to_string(),
                "cass index --full",
            ),
            (
                format!(
                    "diagnostic preamble\n{}\ndiagnostic trailer",
                    serde_json::to_string_pretty(&json!({"error": {"hint": command_hint}}))
                        .map_err(|error| error.to_string())?,
                ),
                "cass index --full",
            ),
            (
                json!({"error": {"repair": "ee doctor --json", "hint": command_hint}}).to_string(),
                "ee doctor --json",
            ),
            (
                json!({"error": {"kind": "internal", "hint": "  "}}).to_string(),
                "run cass health --json",
            ),
            (
                "unstructured failure without a repair hint".to_string(),
                "run cass health --json",
            ),
        ];
        for (stderr, expected) in cases {
            let error = CassImportError::CassCommand {
                command: "cass sessions".to_string(),
                exit_code: Some(3),
                stderr,
                timed_out: false,
                stderr_truncated: false,
                stdout_line_count: None,
                peak_stdout_line_bytes: None,
                peak_stdout_buffer_bytes: None,
            };
            assert_eq!(
                error.resolved_repair_hint().as_deref(),
                Some(expected),
                "{error}",
            );
        }
        Ok(())
    }

    #[test]
    fn subprocess_diagnostics_classifies_stdout_line_cap() -> TestResult {
        let error = CassImportError::Cass(CassError::StdoutLineTooLong {
            limit_bytes: CASS_VIEW_STDOUT_LINE_MAX_BYTES,
        });
        let diagnostics = error
            .subprocess_diagnostics_json()
            .ok_or_else(|| "stdout line cap should produce diagnostics".to_string())?;

        ensure_equal(
            &diagnostics["schema"],
            &json!("ee.cass.subprocess_diagnostics.v1"),
            "diagnostics schema",
        )?;
        ensure_equal(
            &diagnostics["outcome"],
            &json!("cap_error"),
            "diagnostics outcome",
        )?;
        ensure_equal(
            &diagnostics["cap"]["stream"],
            &json!("stdout"),
            "cap stream",
        )?;
        ensure_equal(&diagnostics["cap"]["kind"], &json!("line"), "cap kind")?;
        ensure_equal(
            &diagnostics["cap"]["limitBytes"],
            &json!(CASS_VIEW_STDOUT_LINE_MAX_BYTES),
            "typed view cap",
        )?;
        ensure_equal(&diagnostics["timeout"], &json!(false), "timeout flag")?;
        ensure_equal(
            &diagnostics["killAttempted"],
            &json!(true),
            "kill attempted",
        )?;
        ensure_equal(
            &diagnostics["reapSucceeded"],
            &json!(true),
            "reap succeeded",
        )
    }

    #[test]
    fn subprocess_diagnostics_records_timeout_stream_metrics() -> TestResult {
        let error = CassImportError::CassCommand {
            command: "cass view".to_string(),
            exit_code: None,
            stderr: String::new(),
            timed_out: true,
            stderr_truncated: false,
            stdout_line_count: Some(1),
            peak_stdout_line_bytes: Some(128),
            peak_stdout_buffer_bytes: Some(256),
        };
        let diagnostics = error
            .subprocess_diagnostics_json()
            .ok_or_else(|| "timeout command should produce diagnostics".to_string())?;

        ensure_equal(
            &diagnostics["outcome"],
            &json!("timeout"),
            "diagnostics outcome",
        )?;
        ensure_equal(&diagnostics["command"], &json!("cass view"), "command")?;
        ensure_equal(&diagnostics["timeout"], &json!(true), "timeout flag")?;
        ensure_equal(
            &diagnostics["killAttempted"],
            &json!(true),
            "kill attempted",
        )?;
        ensure_equal(
            &diagnostics["reapSucceeded"],
            &json!(true),
            "reap succeeded",
        )?;
        ensure_equal(
            &diagnostics["stdoutLineCount"],
            &json!(1),
            "stdout line count",
        )?;
        ensure_equal(
            &diagnostics["peakStreamedStdoutLineBufferBytes"],
            &json!(256),
            "peak buffer bytes",
        )
    }

    #[test]
    fn public_cass_source_ref_redaction_covers_unix_windows_unc_and_file_uris() -> TestResult {
        for (raw, forbidden) in [
            ("/Users/Alice/private/session.jsonl", "/Users/Alice"),
            ("/mnt/cass/private/session.jsonl", "/mnt/cass"),
            ("/opt/ee/private/session.jsonl", "/opt/ee"),
            ("/root/.cass/session.jsonl", "/root/.cass"),
            ("/srv/cass/session.jsonl", "/srv/cass"),
            ("/usr/local/share/cass/session.jsonl", "/usr/local"),
            (
                r"C:\Users\Alice\.codex\sessions\session.jsonl",
                r"C:\Users\Alice",
            ),
            (
                r"\\fileserver\profiles\Alice\session.jsonl",
                r"\\fileserver\profiles",
            ),
            (
                "file:///C:/Users/Alice/.codex/sessions/session.jsonl",
                "C:/Users/Alice",
            ),
            (
                "file://fileserver/profiles/Alice/session.jsonl",
                "fileserver/profiles/Alice",
            ),
        ] {
            let redacted = redact_import_report_source_ref(raw);
            ensure(
                redacted.contains("[REDACTED_PATH]"),
                format!("expected path placeholder for {raw:?}, got {redacted:?}"),
            )?;
            ensure(
                !redacted.contains(forbidden),
                format!("forbidden path {forbidden:?} escaped as {redacted:?}"),
            )?;
        }

        ensure_equal(
            &redact_import_report_source_ref("cass://safe-source"),
            &"cass://safe-source".to_owned(),
            "non-file URI remains intact",
        )?;
        ensure_equal(
            &redact_import_report_source_ref("https://example.test/session"),
            &"https://example.test/session".to_owned(),
            "multi-letter URI schemes are not mistaken for drive paths",
        )?;
        ensure_equal(
            &redact_import_report_source_ref(r"source=C:\Users\Alice\session.jsonl"),
            &"source=[REDACTED_PATH]".to_owned(),
            "embedded drive path at a token boundary is redacted",
        )
    }

    #[test]
    fn public_cass_source_ref_redacts_secret_bearing_filenames_as_one_path() -> TestResult {
        let token = format!("sk_live_{}", "1234567890abcdef1234567890abcdef");
        for path in [
            format!("/tmp/cass/session-{token}.jsonl"),
            format!(r"C:\Users\Alice\session-{token}.jsonl"),
            format!("file:///tmp/cass/session-{token}.jsonl"),
        ] {
            ensure_equal(
                &redact_import_report_source_ref(&path),
                &"[REDACTED_PATH]".to_owned(),
                "secret-bearing filename must not leave placeholder or suffix fragments",
            )?;
        }
        let redacted =
            redact_import_report_source_ref(&format!("source=/tmp/session.jsonl token={token}"));
        ensure(
            redacted.contains("source=[REDACTED_PATH]"),
            "path redaction",
        )?;
        ensure(
            !redacted.contains(&token),
            "separate secrets must still be redacted",
        )
    }

    #[test]
    fn cass_command_public_error_diagnostics_and_cursor_are_path_secret_safe() -> TestResult {
        let secret = format!("sk_live_{}", "1234567890abcdef1234567890abcdef");
        let command_path = r"C:\Users\Alice\private\session.jsonl";
        let stderr_path = r"\\fileserver\profiles\Alice\private\trace.jsonl";
        let error = CassImportError::CassCommand {
            command: format!(r#"cass view "{command_path}" --api-key {secret}"#),
            exit_code: Some(2),
            stderr: format!(
                "failed to read {stderr_path}\nsecondary source file:///C:/Users/Alice/private/fallback.jsonl token={secret}"
            ),
            timed_out: false,
            stderr_truncated: false,
            stdout_line_count: Some(0),
            peak_stdout_line_bytes: Some(0),
            peak_stdout_buffer_bytes: Some(0),
        };

        let public_message = error.to_string();
        let diagnostics = error
            .subprocess_diagnostics_json()
            .ok_or_else(|| "command failure should expose safe diagnostics".to_owned())?;
        let diagnostics_text =
            serde_json::to_string(&diagnostics).map_err(|error| error.to_string())?;
        for rendered in [&public_message, &diagnostics_text] {
            ensure(
                !rendered.contains(command_path),
                format!("Windows drive path escaped public error surface: {rendered}"),
            )?;
            ensure(
                !rendered.contains(stderr_path),
                format!("UNC path escaped public error surface: {rendered}"),
            )?;
            ensure(
                !rendered.contains("C:/Users/Alice"),
                format!("file URI path escaped public error surface: {rendered}"),
            )?;
            ensure(
                !rendered.contains(&secret),
                format!("secret escaped public error surface: {rendered}"),
            )?;
        }
        ensure(
            public_message.contains("[REDACTED_PATH]"),
            "public error message should retain a path-redaction marker",
        )?;
        ensure(
            diagnostics_text.contains("[REDACTED_PATH]"),
            "diagnostics command should retain a path-redaction marker",
        )?;

        let mut cursor = ImportCursor::new();
        cursor.record_discovered();
        cursor.record_imported(stderr_path);
        let cursor_text = import_cursor_json(&cursor, Some(&error)).to_string();
        ensure(
            !cursor_text.contains(stderr_path) && !cursor_text.contains(&secret),
            format!("import ledger cursor leaked private source material: {cursor_text}"),
        )?;
        ensure(
            cursor_text.contains("[REDACTED_PATH]"),
            "import ledger cursor should retain a path-redaction marker",
        )
    }

    #[test]
    fn failed_import_cursor_includes_subprocess_diagnostics_only_when_available() -> TestResult {
        let cursor = ImportCursor::new();
        let clean_cursor = import_cursor_json(&cursor, None);
        ensure(
            clean_cursor.get("subprocessDiagnostics").is_none(),
            "successful cursor should not include subprocess diagnostics",
        )?;

        let error = CassImportError::Cass(CassError::Io {
            message: "cass subprocess stderr exceeded 104857600 byte capture limit".to_string(),
        });
        let failed_cursor = import_cursor_json(&cursor, Some(&error));
        ensure_equal(
            &failed_cursor["subprocessDiagnostics"]["cap"]["stream"],
            &json!("stderr"),
            "diagnostic cap stream",
        )?;
        ensure_equal(
            &failed_cursor["subprocessDiagnostics"]["stderrCapture"]["captureCapExceeded"],
            &json!(true),
            "stderr cap exceeded",
        )
    }

    #[cfg(unix)]
    type TestResultWith<T> = Result<T, String>;

    #[cfg(unix)]
    fn unique_test_dir(prefix: &str) -> TestResultWith<PathBuf> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| format!("clock moved backwards: {error}"))?
            .as_nanos();
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target"));
        let target_dir = target_dir
            .canonicalize()
            .map_err(|error| format!("canonicalize CASS import test root: {error}"))?;
        Ok(target_dir
            .join("ee-cass-import-tests")
            .join(format!("{prefix}-{}-{now}", std::process::id())))
    }

    #[cfg(unix)]
    fn write_fake_cass_binary(
        path: &Path,
        workspace_path: &Path,
        session_path: &Path,
    ) -> TestResult {
        write_fake_cass_binary_with_view_lines(path, workspace_path, session_path, 1)
    }

    #[cfg(unix)]
    fn write_fake_cass_binary_with_view_lines(
        path: &Path,
        workspace_path: &Path,
        session_path: &Path,
        view_line_count: u32,
    ) -> TestResult {
        let sessions = json!({
            "sessions": [{
                "path": session_path.to_string_lossy(),
                "workspace": workspace_path.to_string_lossy(),
                "agent": "codex",
                "modified": "2026-05-05T00:00:00Z",
                "message_count": 1,
                "token_count": 8
            }]
        });
        // Emit the SAME multi-line `{...,"lines":[...],"total_lines":N}`
        // envelope that real `cass view --json` produces (the first stdout line
        // is just `{`). Emitting per-line JSONL here — which `cass` never does —
        // previously masked issue #11, where the streaming import parsed each
        // stdout line in isolation and choked on the bare `{`.
        //
        // Answer only the requested window, as `cass view -n <line> -C
        // <context>` does: lines `line - context ..= line + context`, clamped
        // to the session. The importer pages through a long session and refuses
        // a page larger than `runtime.import_batch_size`, so a fake that
        // returned every line whatever the window no longer stands in for cass.
        let mut lines = String::new();
        for line_number in 1..=view_line_count {
            let content = json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": format!("index me {line_number}"),
                }
            });
            lines.push_str(
                &json!({
                    "line": line_number,
                    "content": content.to_string(),
                    "highlighted": line_number == 1,
                })
                .to_string(),
            );
            lines.push('\n');
        }
        let mut lines_path = path.as_os_str().to_owned();
        lines_path.push(".view-lines.jsonl");
        fs::write(&lines_path, lines).map_err(|error| error.to_string())?;
        let session_path_json = serde_json::to_string(&session_path.to_string_lossy())
            .map_err(|error| error.to_string())?;
        let script = format!(
            r#"#!/bin/sh
case "$1" in
  sessions) cat <<'EE_CASS_SESSIONS'
{sessions}
EE_CASS_SESSIONS
;;
  view)
    if [ "$2" != -n ] || [ "$4" != -C ]; then
      printf 'unexpected cass view arguments: %s\n' "$*" >&2; exit 2
    fi
    first=$(($3 - $5)); if [ "$first" -lt 1 ]; then first=1; fi
    last=$(($3 + $5)); if [ "$last" -gt {view_line_count} ]; then last={view_line_count}; fi
    cat <<'EE_CASS_VIEW_HEAD'
{{
  "path": {session_path_json},
EE_CASS_VIEW_HEAD
    printf '  "target_line": %s,\n  "context": %s,\n  "lines": [\n' "$3" "$5"
    sed -n "$first,$last"p "$0.view-lines.jsonl" | sed '$!s/$/,/'
    printf '  ],\n  "total_lines": %s\n}}\n' {view_line_count}
;;
  *) printf 'unexpected cass command: %s\n' "$1" >&2; exit 2;;
esac
"#
        );
        fs::write(path, script).map_err(|error| error.to_string())?;
        let mut permissions = fs::metadata(path)
            .map_err(|error| error.to_string())?
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).map_err(|error| error.to_string())
    }

    #[test]
    fn parses_cass_sessions_json_contract() -> TestResult {
        let input = br#"{
          "sessions": [
            {
              "path": "/tmp/session.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "modified": "2026-04-30T00:00:00Z",
              "size_bytes": 4096,
              "message_count": 12,
              "token_count": 345,
              "content_hash": "cass-content-hash"
            }
          ]
        }"#;

        let sessions = parse_sessions_json(input).map_err(|error| error.to_string())?;
        ensure_equal(&sessions.len(), &1, "session count")?;
        let first = sessions
            .first()
            .ok_or_else(|| "missing parsed session".to_string())?;
        ensure_equal(&first.source_path.as_str(), &"/tmp/session.jsonl", "path")?;
        ensure_equal(&first.agent, &CassAgent::Codex, "agent")?;
        ensure_equal(
            &first.workspace_dir.as_deref(),
            &Some("/tmp/project"),
            "workspace",
        )?;
        ensure_equal(&first.message_count, &Some(12), "message_count")?;
        ensure_equal(
            &first.content_hash.as_deref(),
            &Some("cass-content-hash"),
            "content hash",
        )?;
        ensure_equal(
            &first.content_hash_source.as_deref(),
            &Some("provided"),
            "content hash source",
        )?;
        ensure_equal(
            &first.missing_metadata,
            &Vec::<String>::new(),
            "missing metadata",
        )
    }

    #[test]
    fn new_connector_identity_survives_discovery_and_storage_projection() -> TestResult {
        for agent in ["opencode", "pi_agent", "aider", "future-harness_42"] {
            for discovery in [
                json!({"sessions": [{
                    "path": "/tmp/session.jsonl",
                    "agent": agent,
                    "content_hash": "connector-session-hash",
                    "message_count": 1
                }]}),
                json!({"hits": [{
                    "source_path": "/tmp/session.jsonl",
                    "agent": agent,
                    "content_hash": "connector-session-hash"
                }]}),
            ] {
                let sessions = parse_sessions_json(discovery.to_string().as_bytes())
                    .map_err(|error| error.to_string())?;
                ensure_equal(&sessions.len(), &1, "one discovered session")?;
                let input = session_input("wsp_01234567890123456789012345", &sessions[0]);
                ensure_equal(
                    &input.agent_name.as_deref(),
                    &Some(agent),
                    "stored agent identity",
                )?;
            }
        }
        Ok(())
    }

    #[test]
    fn missing_cass_session_metadata_is_observable() -> TestResult {
        let input = br#"{
          "sessions": [
            {
              "path": "/tmp/session.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex"
            }
          ]
        }"#;

        let sessions = parse_sessions_json(input).map_err(|error| error.to_string())?;
        ensure_equal(&sessions.len(), &1, "session count")?;
        let first = sessions
            .first()
            .ok_or_else(|| "missing parsed session".to_string())?;
        let expected_missing = vec![
            "message_count".to_string(),
            "content_hash".to_string(),
            "modified".to_string(),
            "size_bytes".to_string(),
        ];
        ensure_equal(&first.message_count, &None::<u32>, "missing message count")?;
        ensure_equal(
            &first.missing_metadata,
            &expected_missing,
            "missing metadata",
        )?;
        ensure_equal(
            &first.content_hash_source.as_deref(),
            &Some("derived_from_path_with_missing_metadata"),
            "content hash source",
        )?;

        let input = session_input("wsp_abc", first);
        ensure_equal(&input.message_count, &0, "stored message count fallback")?;
        let metadata = input
            .metadata_json
            .as_ref()
            .ok_or_else(|| "session metadata json should be present".to_string())
            .and_then(|metadata| {
                serde_json::from_str::<JsonValue>(metadata).map_err(|error| error.to_string())
            })?;
        ensure_equal(
            &metadata["missingCassMetadata"],
            &json!(expected_missing),
            "stored missing metadata",
        )?;
        ensure_equal(
            &metadata["messageCountObserved"],
            &json!(false),
            "message count observed",
        )?;
        ensure_equal(
            &metadata["contentHashSource"],
            &json!("derived_from_path_with_missing_metadata"),
            "stored content hash source",
        )?;

        let report = dry_run_report(
            PathBuf::from("/tmp/project"),
            "cass://x".to_string(),
            None,
            sessions,
        );
        let json = report.data_json();
        ensure_equal(
            &json["sessions"][0]["missingMetadata"],
            &json!(expected_missing),
            "reported missing metadata",
        )
    }

    #[test]
    fn null_cass_session_modified_imports_with_none_end(/* issue #13 */) -> TestResult {
        // cass emits `"modified": null` for the live / never-finalized session.
        // A null end timestamp on one session must NOT abort the whole batch:
        // both sessions must parse, the null one with `ended_at = None`.
        let input = br#"{
          "sessions": [
            {
              "path": "/tmp/finished.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "modified": "2026-04-30T00:00:00Z"
            },
            {
              "path": "/tmp/live.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "modified": null
            }
          ]
        }"#;

        let sessions = parse_sessions_json(input).map_err(|error| error.to_string())?;
        ensure_equal(&sessions.len(), &2, "both sessions import")?;

        let finished = sessions
            .iter()
            .find(|session| session.source_path.as_str() == "/tmp/finished.jsonl")
            .ok_or_else(|| "missing finished session".to_string())?;
        ensure_equal(
            &finished.ended_at.as_deref(),
            &Some("2026-04-30T00:00:00Z"),
            "finished session keeps its end timestamp",
        )?;

        let live = sessions
            .iter()
            .find(|session| session.source_path.as_str() == "/tmp/live.jsonl")
            .ok_or_else(|| "missing live session".to_string())?;
        ensure_equal(
            &live.ended_at,
            &None::<String>,
            "null modified imports as ended_at = None",
        )?;
        // The fallback content hash records `modified` as missing metadata so the
        // hole stays observable rather than silently swallowed.
        ensure(
            live.missing_metadata
                .iter()
                .any(|field| field == "modified"),
            format!(
                "null modified should be observable in missing_metadata, got {:?}",
                live.missing_metadata
            ),
        )
    }

    #[test]
    fn null_cass_session_started_at_imports_with_none_start(/* issue #13 */) -> TestResult {
        let input = br#"{
          "sessions": [
            {
              "path": "/tmp/live.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "started_at": null,
              "modified": "2026-04-30T00:00:00Z"
            }
          ]
        }"#;

        let sessions = parse_sessions_json(input).map_err(|error| error.to_string())?;
        ensure_equal(&sessions.len(), &1, "session imports")?;
        let first = sessions
            .first()
            .ok_or_else(|| "missing parsed session".to_string())?;
        ensure_equal(
            &first.started_at,
            &None::<String>,
            "null started_at imports as None",
        )?;
        ensure_equal(
            &first.ended_at.as_deref(),
            &Some("2026-04-30T00:00:00Z"),
            "end timestamp still parses",
        )
    }

    #[test]
    fn empty_and_fallthrough_cass_session_timestamps(/* issue #13 */) -> TestResult {
        // An empty/whitespace-only end timestamp is treated as absent, and a
        // null leading candidate falls through to the next usable field.
        let input = br#"{
          "sessions": [
            {
              "path": "/tmp/blank.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "modified": "   "
            },
            {
              "path": "/tmp/fallthrough.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "ended_at": null,
              "modified": "2026-05-01T12:00:00Z"
            }
          ]
        }"#;

        let sessions = parse_sessions_json(input).map_err(|error| error.to_string())?;
        ensure_equal(&sessions.len(), &2, "both sessions import")?;

        let blank = sessions
            .iter()
            .find(|session| session.source_path.as_str() == "/tmp/blank.jsonl")
            .ok_or_else(|| "missing blank session".to_string())?;
        ensure_equal(
            &blank.ended_at,
            &None::<String>,
            "whitespace-only modified imports as None",
        )?;

        let fallthrough = sessions
            .iter()
            .find(|session| session.source_path.as_str() == "/tmp/fallthrough.jsonl")
            .ok_or_else(|| "missing fallthrough session".to_string())?;
        ensure_equal(
            &fallthrough.ended_at.as_deref(),
            &Some("2026-05-01T12:00:00Z"),
            "null ended_at falls through to modified",
        )
    }

    #[test]
    fn cass_view_span_content_hash_is_canonical_blake3(/* issue #10 */) -> TestResult {
        let excerpt = "assistant: applied the patch and verified the build";
        let line = json!({
            "line": 7,
            "content": excerpt,
        });

        let span = parse_view_line_value(&line, "/tmp/session.jsonl")
            .map_err(|error| error.to_string())?;

        ensure(
            span.content_hash.starts_with("blake3:"),
            format!(
                "evidence-span content_hash must carry the blake3: prefix, got {:?}",
                span.content_hash
            ),
        )?;
        // 7-char prefix + 64 hex chars.
        ensure_equal(
            &span.content_hash.len(),
            &71,
            "canonical content_hash length",
        )?;
        // Lossless: the prefix wraps the bare blake3 hex of the stored excerpt.
        let expected = format!("blake3:{}", blake3_hex(&span.excerpt));
        ensure_equal(
            &span.content_hash,
            &expected,
            "content_hash equals blake3:<hex(excerpt)>",
        )?;
        let bare = span
            .content_hash
            .strip_prefix("blake3:")
            .ok_or_else(|| "content_hash missing blake3: prefix".to_string())?;
        ensure(
            bare.len() == 64 && bare.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "stripped content_hash must be 64 lowercase hex chars",
        )
    }

    #[test]
    fn parse_sessions_rejects_malformed_required_metadata() -> TestResult {
        let input = br#"{
          "sessions": [
            {
              "path": 123,
              "workspace": "/tmp/project",
              "agent": "codex"
            }
          ]
        }"#;

        let error = match parse_sessions_json(input) {
            Ok(_) => return Err("malformed path should fail".to_string()),
            Err(error) => error.to_string(),
        };
        ensure(
            error.contains("missing non-empty path"),
            format!("error should mention path requirement, got {error}"),
        )
    }

    #[test]
    fn parse_sessions_rejects_malformed_numeric_metadata() -> TestResult {
        let input = br#"{
          "sessions": [
            {
              "path": "/tmp/session.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "message_count": "twelve"
            }
          ]
        }"#;

        let error = match parse_sessions_json(input) {
            Ok(_) => return Err("malformed message_count should fail".to_string()),
            Err(error) => error.to_string(),
        };
        ensure(
            error.contains("message_count must be a non-negative integer within u32 range"),
            format!("error should mention malformed message_count, got {error}"),
        )
    }

    #[test]
    fn parse_sessions_rejects_invalid_optional_timestamps() -> TestResult {
        for (field, value) in [
            ("started_at", json!("not-a-timestamp")),
            ("started", json!(" 2026-05-07T06:00:01Z")),
            ("ended_at", json!(123)),
            ("modified", json!("2026-99-99T99:99:99Z")),
        ] {
            let input = format!(
                r#"{{
                  "sessions": [
                    {{
                      "path": "/tmp/session.jsonl",
                      "workspace": "/tmp/project",
                      "agent": "codex",
                      "{field}": {value}
                    }}
                  ]
                }}"#
            );

            let error = match parse_sessions_json(input.as_bytes()) {
                Ok(_) => return Err(format!("invalid {field} should fail")),
                Err(error) => error.to_string(),
            };
            ensure(
                error.contains(field) && error.contains("RFC3339"),
                format!("error should mention {field} RFC3339 requirement, got {error}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn parses_legacy_cass_search_hits_as_session_discovery() -> TestResult {
        let input = br#"{
          "count": 2,
          "hits": [
            {
              "source_path": "/tmp/session.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "created_at": 1778133601000
            },
            {
              "source_path": "/tmp/session.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "created_at": 1778133603000
            }
          ]
        }"#;

        let sessions = parse_sessions_json(input).map_err(|error| error.to_string())?;
        ensure_equal(&sessions.len(), &1, "session count")?;
        let first = sessions
            .first()
            .ok_or_else(|| "missing parsed session".to_string())?;
        ensure_equal(&first.source_path.as_str(), &"/tmp/session.jsonl", "path")?;
        ensure_equal(
            &first.workspace_dir.as_deref(),
            &Some("/tmp/project"),
            "workspace",
        )?;
        ensure_equal(&first.message_count, &Some(2), "message_count")?;
        ensure_equal(
            &first.started_at.as_deref(),
            &Some("2026-05-07T06:00:01Z"),
            "started_at",
        )?;
        ensure_equal(
            &first.ended_at.as_deref(),
            &Some("2026-05-07T06:00:03Z"),
            "ended_at",
        )
    }

    #[test]
    fn parses_legacy_cass_search_hits_with_rfc3339_created_at() -> TestResult {
        let input = br#"{
          "count": 2,
          "hits": [
            {
              "source_path": "/tmp/session.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "created_at": "2026-05-07T06:00:03Z"
            },
            {
              "source_path": "/tmp/session.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "created_at": "2026-05-07T06:00:01Z"
            }
          ]
        }"#;

        let sessions = parse_sessions_json(input).map_err(|error| error.to_string())?;
        ensure_equal(&sessions.len(), &1, "session count")?;
        let first = sessions
            .first()
            .ok_or_else(|| "missing parsed session".to_string())?;
        ensure_equal(&first.message_count, &Some(2), "message_count")?;
        ensure_equal(
            &first.started_at.as_deref(),
            &Some("2026-05-07T06:00:01Z"),
            "started_at",
        )?;
        ensure_equal(
            &first.ended_at.as_deref(),
            &Some("2026-05-07T06:00:03Z"),
            "ended_at",
        )
    }

    #[test]
    fn parse_import_since_duration_accepts_compound_windows() -> TestResult {
        let now = DateTime::parse_from_rfc3339("2026-05-05T12:00:00Z")
            .map_err(|error| error.to_string())?
            .with_timezone(&Utc);

        let cutoff = parse_import_since_duration("7d3h", now).map_err(|error| error.to_string())?;

        ensure_equal(
            &format_since_cutoff(cutoff),
            &"2026-04-28T09:00:00Z".to_string(),
            "compound cutoff",
        )?;
        let cutoff =
            parse_import_since_duration("90 days", now).map_err(|error| error.to_string())?;
        ensure_equal(
            &format_since_cutoff(cutoff),
            &"2026-02-04T12:00:00Z".to_string(),
            "spaced cutoff",
        )
    }

    #[test]
    fn parse_import_since_duration_rejects_invalid_windows() -> TestResult {
        for value in ["", "0d", "90", "forever", "1month", "-7d"] {
            let now = DateTime::parse_from_rfc3339("2026-05-05T12:00:00Z")
                .map_err(|error| error.to_string())?
                .with_timezone(&Utc);
            let error = match parse_import_since_duration(value, now) {
                Ok(_) => return Err(format!("since value {value:?} should fail")),
                Err(error) => error.to_string(),
            };
            ensure(
                error.contains("invalid --since value"),
                format!("error for {value:?} should mention --since, got {error}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn since_filter_keeps_sessions_at_or_after_cutoff() -> TestResult {
        let cutoff = DateTime::parse_from_rfc3339("2026-04-01T00:00:00Z")
            .map_err(|error| error.to_string())?
            .with_timezone(&Utc);
        let mut recent = CassSessionInfo::new("/tmp/recent.jsonl");
        recent.started_at = Some("2026-04-30T00:00:00Z".to_string());
        let mut old = CassSessionInfo::new("/tmp/old.jsonl");
        old.started_at = Some("2026-03-01T00:00:00Z".to_string());
        let mut modified_fallback = CassSessionInfo::new("/tmp/modified.jsonl");
        modified_fallback.ended_at = Some("2026-04-02T00:00:00Z".to_string());
        let missing_time = CassSessionInfo::new("/tmp/missing.jsonl");

        let filtered = filter_sessions_since(
            vec![recent, old, modified_fallback, missing_time],
            Some(cutoff),
        )
        .map_err(|error| error.to_string())?;
        let paths: Vec<&str> = filtered
            .iter()
            .map(|session| session.source_path.as_str())
            .collect();

        ensure_equal(
            &paths,
            &vec!["/tmp/recent.jsonl", "/tmp/modified.jsonl"],
            "filtered sessions",
        )
    }

    #[test]
    fn since_filter_uses_latest_activity_and_preserves_source_timestamps() -> TestResult {
        let input = json!({
            "sessions": [
                {
                    "path": "/tmp/long-running.jsonl",
                    "started_at": "2026-03-01T00:00:00Z",
                    "ended_at": "2026-03-31T20:00:00-04:00"
                },
                {
                    "path": "/tmp/resumed.jsonl",
                    "started_at": "2026-03-01T00:00:00Z",
                    "ended_at": "2026-03-02T00:00:00Z",
                    "modified": "2026-03-31T20:00:00-04:00"
                },
                {
                    "path": "/tmp/recent-start.jsonl",
                    "started_at": "2026-04-01T00:00:00Z",
                    "ended_at": "2026-03-02T00:00:00Z",
                    "modified": "2026-03-03T00:00:00Z"
                },
                {
                    "path": "/tmp/before-cutoff-with-offset.jsonl",
                    "started_at": "2026-03-01T00:00:00Z",
                    "modified": "2026-04-01T01:00:00+02:00"
                },
                {
                    "path": "/tmp/old.jsonl",
                    "started_at": "2026-03-01T00:00:00Z",
                    "ended_at": "2026-03-02T00:00:00Z",
                    "modified": "2026-03-03T00:00:00Z"
                },
                {"path": "/tmp/unknown.jsonl", "modified": null}
            ]
        });
        let cutoff = DateTime::parse_from_rfc3339("2026-04-01T00:00:00Z")
            .map_err(|error| error.to_string())?
            .with_timezone(&Utc);
        let sessions =
            parse_sessions_json(input.to_string().as_bytes()).map_err(|error| error.to_string())?;
        let expected = sessions[..3].to_vec();
        ensure_equal(
            &expected[1].ended_at.as_deref(),
            &Some("2026-03-02T00:00:00Z"),
            "modification must not replace an explicit source end timestamp",
        )?;
        ensure_equal(
            &expected[1].modified_at.as_deref(),
            &Some("2026-03-31T20:00:00-04:00"),
            "retain the separately reported source modification",
        )?;
        let filtered =
            filter_sessions_since(sessions, Some(cutoff)).map_err(|error| error.to_string())?;
        ensure_equal(
            &filtered,
            &expected,
            "latest activity includes the cutoff and preserves source timestamps",
        )
    }

    #[test]
    fn since_filter_rejects_invalid_activity_even_with_a_valid_start() -> TestResult {
        let cutoff = DateTime::parse_from_rfc3339("2026-04-01T00:00:00Z")
            .map_err(|error| error.to_string())?
            .with_timezone(&Utc);
        for invalid in ["not-a-timestamp", "2026-04-01T99:00:00Z"] {
            for invalid_end in [false, true] {
                let mut session = CassSessionInfo::new("/tmp/invalid-activity.jsonl");
                session.started_at = Some("2026-04-02T00:00:00Z".to_owned());
                if invalid_end {
                    session.ended_at = Some(invalid.to_owned());
                } else {
                    session.modified_at = Some(invalid.to_owned());
                }
                ensure(
                    filter_sessions_since(vec![session], Some(cutoff)).is_err(),
                    "a valid start cannot hide malformed activity metadata",
                )?;
            }
            let input = json!({"sessions": [{
                "path": "/tmp/invalid-activity.jsonl",
                "started_at": "2026-04-02T00:00:00Z",
                "ended_at": "2026-04-03T00:00:00Z",
                "modified": invalid
            }]});
            ensure(
                parse_sessions_json(input.to_string().as_bytes()).is_err(),
                "a valid end cannot hide a malformed modification timestamp",
            )?;
        }
        Ok(())
    }

    #[test]
    fn since_filter_keeps_legacy_rfc3339_created_at_sessions() -> TestResult {
        let input = br#"{
          "count": 3,
          "hits": [
            {
              "source_path": "/tmp/recent.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "created_at": "2026-05-07T06:00:01Z"
            },
            {
              "source_path": "/tmp/recent.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "created_at": "2026-03-07T06:00:01Z"
            },
            {
              "source_path": "/tmp/old.jsonl",
              "workspace": "/tmp/project",
              "agent": "codex",
              "created_at": "2026-03-07T06:00:01Z"
            }
          ]
        }"#;
        let cutoff = DateTime::parse_from_rfc3339("2026-04-01T00:00:00Z")
            .map_err(|error| error.to_string())?
            .with_timezone(&Utc);

        let sessions = parse_sessions_json(input).map_err(|error| error.to_string())?;
        let filtered =
            filter_sessions_since(sessions, Some(cutoff)).map_err(|error| error.to_string())?;
        let paths: Vec<&str> = filtered
            .iter()
            .map(|session| session.source_path.as_str())
            .collect();

        ensure_equal(
            &paths,
            &vec!["/tmp/recent.jsonl"],
            "legacy RFC3339 since filter",
        )
    }

    #[test]
    fn parse_sessions_rejects_malicious_prefix_paths() -> TestResult {
        for path in ["--config=/tmp/evil", "-n", "  --hidden"] {
            let input = format!(
                r#"{{
                  "sessions": [
                    {{
                      "path": {path:?},
                      "workspace": "/tmp/project",
                      "agent": "codex"
                    }}
                  ]
                }}"#
            );

            let error = match parse_sessions_json(input.as_bytes()) {
                Ok(_) => return Err(format!("malicious session path {path:?} should fail")),
                Err(error) => error.to_string(),
            };
            ensure(
                error.contains("session path"),
                format!("error for {path:?} should mention session path, got {error}"),
            )?;
        }
        Ok(())
    }

    #[test]
    fn parses_view_lines_into_import_spans() -> TestResult {
        let input = br#"{
          "path": "/tmp/session.jsonl",
          "lines": [
            {"line": 3, "content": "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hello\"}}"},
            {"line": 4, "content": "{\"type\":\"tool_result\",\"role\":\"tool\"}"}
          ]
        }"#;

        let spans =
            parse_view_json(input, "/tmp/session.jsonl").map_err(|error| error.to_string())?;
        ensure_equal(&spans.len(), &2, "span count")?;
        ensure_equal(&spans[0].start_line, &3, "first line")?;
        ensure_equal(&spans[0].role, &Some(CassRole::User), "user role")?;
        ensure_equal(
            &spans[1].span_kind,
            &CassSpanKind::ToolResult,
            "tool result kind",
        )?;
        ensure_equal(&spans[1].role, &Some(CassRole::Tool), "tool role")
    }

    #[test]
    fn view_pagination_covers_tail_and_checks_contiguous_progress() -> TestResult {
        let page = |first: u32, last: u32| {
            let lines = (first..=last)
                .map(|line| json!({"line":line, "content":"build output"}))
                .collect::<Vec<_>>();
            parse_view_json(
                json!({"lines":lines}).to_string().as_bytes(),
                "/tmp/session.jsonl",
            )
            .map_err(|error| error.to_string())
        };
        ensure_equal(
            &next_cass_view_page(&page(1, 5)?, 1, 7).map_err(|e| e.to_string())?,
            &Some((6, 7, 1)),
            "tail target stays in range",
        )?;
        ensure_equal(
            &next_cass_view_page(&page(6, 7)?, 6, 7).map_err(|e| e.to_string())?,
            &None,
            "tail completes the session",
        )?;
        ensure_equal(
            &next_cass_view_page(&page(1, 5)?, 1, 1000).map_err(|e| e.to_string())?,
            &Some((6, 70, 64)),
            "full bounded next page",
        )?;
        ensure_equal(
            &next_cass_view_page(&page(u32::MAX - 2, u32::MAX - 1)?, u32::MAX - 2, u32::MAX)
                .map_err(|e| e.to_string())?,
            &Some((u32::MAX, u32::MAX, 0)),
            "maximum line number",
        )?;
        for (spans, first, total) in [
            (page(1, 5)?, 6, 7),
            (page(7, 7)?, 6, 7),
            (page(6, 8)?, 6, 7),
            (Vec::new(), 6, 7),
        ] {
            ensure(
                next_cass_view_page(&spans, first, total).is_err(),
                "repeated, missing, out-of-range, and empty pages must fail",
            )?;
        }
        ensure_equal(
            &next_cass_view_page(&[], 1, 0).map_err(|e| e.to_string())?,
            &None,
            "empty session",
        )
    }

    #[test]
    fn view_pagination_requires_total_lines_on_window_envelopes() -> TestResult {
        ensure_equal(
            &cass_view_total_lines(br#"{"lines":[],"total_lines":0}"#)
                .map_err(|e| e.to_string())?,
            &Some(0),
            "empty window total",
        )?;
        ensure_equal(
            &cass_view_total_lines(
                b"{\"line\":1,\"content\":\"a\"}\n{\"line\":2,\"content\":\"b\"}",
            )
            .map_err(|e| e.to_string())?,
            &None,
            "complete JSONL stream",
        )?;
        for input in [
            br#"{"lines":[]}"#.as_slice(),
            br#"{"lines":[],"total_lines":-1}"#,
            br#"{"lines":[],"total_lines":4294967296}"#,
        ] {
            ensure(
                cass_view_total_lines(input).is_err(),
                "window total must be valid",
            )?;
        }
        Ok(())
    }

    #[test]
    fn parses_nested_transcript_roles_without_promoting_unknown_roles() -> TestResult {
        let lines = [
            (
                r#"{"type":"response_item","payload":{"type":"message","role":"assistant","content":"build output"}}"#,
                CassSpanKind::Message,
                Some(CassRole::Assistant),
            ),
            (
                r#"{"type":"response_item","payload":{"type":"message","role":"developer","content":"build configuration"}}"#,
                CassSpanKind::Message,
                Some(CassRole::Developer),
            ),
            (
                r#"{"type":"assistant","message":{"role":"system","content":"build configuration"}}"#,
                CassSpanKind::Message,
                Some(CassRole::Unknown),
            ),
            (
                r#"{"type":"message","role":"future_role","content":"build configuration"}"#,
                CassSpanKind::Message,
                Some(CassRole::Unknown),
            ),
            (
                r#"{"type":"response_item","payload":{"type":"function_call_output","output":"build output"}}"#,
                CassSpanKind::ToolResult,
                None,
            ),
            (
                r#"{"type":"session_meta","payload":{"cwd":"/private/workspace"}}"#,
                CassSpanKind::Summary,
                None,
            ),
        ];
        for (index, (content, kind, role)) in lines.into_iter().enumerate() {
            let document = serde_json::json!({"line": index + 1, "content": content});
            let spans = parse_view_json(document.to_string().as_bytes(), "/tmp/session.jsonl")
                .map_err(|error| error.to_string())?;
            ensure_equal(&spans.len(), &1, "one durable transcript line")?;
            ensure_equal(&spans[0].span_kind, &kind, "coarse storage kind")?;
            ensure_equal(&spans[0].role, &role, "authoritative envelope role")?;
            ensure_equal(
                &spans[0].excerpt.as_str(),
                &content,
                "raw provenance retained",
            )?;
        }
        Ok(())
    }

    #[test]
    fn parses_view_line_type_spelling_variants() -> TestResult {
        let input = br#"{
          "path": "/tmp/session.jsonl",
          "lines": [
            {"line": 3, "content": "{\"type\":\"ToolCall\",\"role\":\"assistant\"}"},
            {"line": 4, "content": "{\"type\":\"toolResult\",\"role\":\"tool\"}"},
            {"line": 5, "content": "{\"type\":\"fileHistorySnapshot\"}"},
            {"line": 6, "content": "{\"type\":\"summary\"}"}
          ]
        }"#;

        let spans =
            parse_view_json(input, "/tmp/session.jsonl").map_err(|error| error.to_string())?;
        ensure_equal(
            &spans.iter().map(|span| span.span_kind).collect::<Vec<_>>(),
            &vec![
                CassSpanKind::ToolCall,
                CassSpanKind::ToolResult,
                CassSpanKind::File,
                CassSpanKind::Summary,
            ],
            "line type variants",
        )?;
        ensure_equal(&spans[0].role, &Some(CassRole::Assistant), "tool call role")?;
        ensure_equal(&spans[1].role, &Some(CassRole::Tool), "tool result role")
    }

    #[test]
    fn parse_view_json_rejects_zero_line_numbers() -> TestResult {
        let input = br#"{"line": 0, "content": "zero"}"#;

        let error = match parse_view_json(input, "/tmp/session.jsonl") {
            Ok(_) => return Err("line 0 should fail before span construction".to_string()),
            Err(error) => error.to_string(),
        };
        ensure(
            error.contains("positive numeric line"),
            format!("error should mention positive line numbers, got {error}"),
        )
    }

    #[test]
    fn parse_view_json_rejects_duplicate_line_numbers() -> TestResult {
        let input = br#"{
          "path": "/tmp/session.jsonl",
          "lines": [
            {"line": 3, "content": "first"},
            {"line": 3, "content": "second"}
          ]
        }"#;

        let error = match parse_view_json(input, "/tmp/session.jsonl") {
            Ok(_) => return Err("duplicate line numbers should fail".to_string()),
            Err(error) => error.to_string(),
        };
        ensure(
            error.contains("duplicate line 3"),
            format!("error should mention duplicate line, got {error}"),
        )
    }

    #[test]
    fn parse_view_jsonl_rejects_oversized_lines() -> TestResult {
        let oversized_content = "x".repeat(CASS_VIEW_STDOUT_LINE_MAX_BYTES);
        let input = json!({
            "line": 1,
            "content": oversized_content,
        })
        .to_string();

        let error = match parse_view_json(input.as_bytes(), "/tmp/session.jsonl") {
            Ok(_) => return Err("oversized CASS view JSONL line should fail".to_string()),
            Err(error) => error.to_string(),
        };
        ensure(
            error.contains("line exceeds"),
            format!("error should mention line limit, got {error}"),
        )
    }

    #[test]
    fn parse_view_json_rejects_pretty_envelope_over_line_cap() -> TestResult {
        let input = serde_json::to_string_pretty(&json!({
            "lines": [{"line": 1, "content": "x".repeat(CASS_VIEW_STDOUT_LINE_MAX_BYTES)}],
            "total_lines": 1,
        }))
        .map_err(|error| error.to_string())?;
        ensure(
            matches!(
                parse_view_json(input.as_bytes(), "/tmp/session.jsonl"),
                Err(error) if cass_view_line_error_is_size_limit(&error)
            ),
            "pretty-printed envelopes must not bypass the physical-line limit",
        )
    }

    #[test]
    fn parse_view_json_rejects_single_line_envelope_over_line_cap() -> TestResult {
        let oversized_content = "x".repeat(CASS_VIEW_STDOUT_LINE_MAX_BYTES);
        let input = json!({
            "lines": [{
                "line": 1,
                "content": oversized_content,
            }],
        })
        .to_string();

        let error = match parse_view_json(input.as_bytes(), "/tmp/session.jsonl") {
            Ok(_) => {
                return Err(
                    "single-line CASS view envelope over the line cap should fail".to_string(),
                );
            }
            Err(error) => error.to_string(),
        };
        ensure(
            error.contains("line exceeds"),
            format!("error should mention line limit, got {error}"),
        )
    }

    #[test]
    fn dry_run_report_has_no_side_effect_targets() -> TestResult {
        let sessions = vec![CassSessionInfo::new("/tmp/a.jsonl")];
        let report = dry_run_report(
            PathBuf::from("/tmp/work"),
            "cass://x".to_string(),
            Some("2026-04-01T00:00:00Z".to_string()),
            sessions,
        );

        ensure_equal(&report.dry_run, &true, "dry run")?;
        ensure_equal(&report.database_path, &None, "no database path")?;
        ensure_equal(
            &report.since.as_deref(),
            &Some("2026-04-01T00:00:00Z"),
            "since cutoff",
        )?;
        ensure_equal(&report.sessions_discovered, &1, "discovered")?;
        ensure_equal(&report.index_jobs_queued, &0, "dry-run index jobs")?;
        ensure_equal(&report.index_required_action, &None, "dry-run index action")?;
        ensure_equal(
            &report.sessions[0].status,
            &ImportSessionStatus::WouldImport,
            "would import",
        )
    }

    #[test]
    fn report_json_identifies_import_command_and_session_status() -> TestResult {
        let mut report = CassImportReport {
            schema: IMPORT_CASS_SCHEMA_V1,
            evidence_admission: Default::default(),
            workspace_path: "/tmp/work".to_string(),
            database_path: Some("/tmp/work/.ee/ee.db".to_string()),
            source_id: "cass://safe-source".to_string(),
            ledger_id: Some("imp_abc".to_string()),
            dry_run: false,
            since: Some("2026-04-01T00:00:00Z".to_string()),
            sessions_discovered: 1,
            sessions_imported: 1,
            sessions_skipped: 0,
            spans_imported: 2,
            index_jobs_queued: 1,
            index_required_action: Some(
                "ee index rebuild --workspace /tmp/work --database /tmp/work/.ee/ee.db".to_string(),
            ),
            status: "completed".to_string(),
            sessions: vec![ImportedCassSession {
                source_path: "cass-session://safe-session".to_string(),
                session_id: Some("sess_abc".to_string()),
                index_job_id: Some("sidx_abc".to_string()),
                status: ImportSessionStatus::Imported,
                recall_deferred: false,
                spans_imported: 2,
                message_count: Some(3),
                missing_metadata: Vec::new(),
            }],
        };

        let json = report.data_json();
        ensure_equal(&json["command"], &json!("import cass"), "command")?;
        ensure_equal(&json["schema"], &json!("ee.import.cass.v1"), "schema")?;
        ensure_equal(
            &json["since"],
            &json!("2026-04-01T00:00:00Z"),
            "since cutoff",
        )?;
        ensure_equal(&json["indexJobsQueued"], &json!(1), "index jobs")?;
        ensure_equal(&json["sourceId"], &json!("cass://safe-source"), "source id")?;
        ensure_equal(
            &json["sessions"][0]["sourcePath"],
            &json!("cass-session://safe-session"),
            "safe source path",
        )?;
        ensure_equal(
            &json["indexRequiredAction"],
            &json!("ee index rebuild --workspace /tmp/work --database /tmp/work/.ee/ee.db"),
            "index action",
        )?;
        ensure_equal(&json["sessions"][0]["status"], &json!("imported"), "status")?;
        ensure_equal(
            &json["sessions"][0]["indexJobId"],
            &json!("sidx_abc"),
            "session index job",
        )?;

        let exact_repair = report
            .index_required_action
            .clone()
            .ok_or_else(|| "fixture rebuild action is missing".to_owned())?;
        let degradation = report.record_index_publish_failure("injected staged publisher failure");
        ensure_equal(
            &report.index_required_action.as_deref(),
            &Some(exact_repair.as_str()),
            "publish failure preserves exact repair",
        )?;
        ensure_equal(
            &degradation.code,
            &"cass_import_index_publish_failed",
            "publish failure degradation code",
        )?;
        ensure(
            degradation
                .message
                .contains("CASS import committed successfully"),
            "publish failure distinguishes committed import from derived-index failure",
        )?;
        let degraded_json = degradation.data_json();
        ensure_equal(
            &degraded_json["severity"],
            &json!("medium"),
            "publish failure degradation severity",
        )?;
        ensure_equal(
            &degraded_json["repair"],
            &json!(exact_repair),
            "publish failure degradation exact repair",
        )?;

        report.record_index_publish_success();
        ensure_equal(
            &report.index_required_action,
            &None,
            "publish success removes rebuild action",
        )?;
        Ok(())
    }

    #[test]
    fn report_json_redacts_sensitive_source_refs() -> TestResult {
        let source_secret = format!("sk_live_{}", "1234567890abcdef");
        let session_token = format!("ghp_{}", "1234567890abcdef1234567890abcdef1234");
        let report = CassImportReport {
            schema: IMPORT_CASS_SCHEMA_V1,
            evidence_admission: Default::default(),
            workspace_path: "/Users/alice/project".to_string(),
            database_path: Some("/Users/alice/project/.ee/ee.db".to_string()),
            source_id: format!(
                "cass://sessions?workspace=/Users/alice/private&api_key={source_secret}"
            ),
            ledger_id: Some("imp_abc".to_string()),
            dry_run: false,
            since: None,
            sessions_discovered: 1,
            sessions_imported: 1,
            sessions_skipped: 0,
            spans_imported: 2,
            index_jobs_queued: 1,
            index_required_action: None,
            status: "completed".to_string(),
            sessions: vec![ImportedCassSession {
                source_path: format!(
                    "file:///Users/alice/.codex/sessions/session.jsonl?token={session_token}"
                ),
                session_id: Some("sess_abc".to_string()),
                index_job_id: None,
                status: ImportSessionStatus::Imported,
                recall_deferred: false,
                spans_imported: 2,
                message_count: Some(3),
                missing_metadata: Vec::new(),
            }],
        };

        let json = report.data_json();
        let source_id = json["sourceId"]
            .as_str()
            .ok_or_else(|| "expected sourceId string".to_string())?;
        let source_path = json["sessions"][0]["sourcePath"]
            .as_str()
            .ok_or_else(|| "expected session sourcePath string".to_string())?;
        let rendered_source_refs = format!("{source_id}\n{source_path}");

        ensure(
            rendered_source_refs.contains("[REDACTED_PATH]"),
            "sensitive paths should be redacted",
        )?;
        ensure(
            !rendered_source_refs.contains("/Users/alice"),
            "raw user path must not appear in public source refs",
        )?;
        ensure(
            !rendered_source_refs.contains(&source_secret),
            "source id secret must not appear in public import report JSON",
        )?;
        ensure(
            !rendered_source_refs.contains(&session_token),
            "session path token must not appear in public import report JSON",
        )
    }

    #[test]
    fn search_index_job_input_targets_imported_session_document() -> TestResult {
        let input = search_index_job_input("wsp_abc", "sess_abc");

        ensure_equal(&input.workspace_id.as_str(), &"wsp_abc", "workspace")?;
        ensure_equal(
            &input.job_type,
            &SearchIndexJobType::SingleDocument,
            "job type",
        )?;
        ensure_equal(
            &input.document_source.as_deref(),
            &Some("session"),
            "document source",
        )?;
        ensure_equal(
            &input.document_id.as_deref(),
            &Some("sess_abc"),
            "document id",
        )?;
        ensure_equal(&input.documents_total, &1, "document count")
    }

    #[cfg(unix)]
    #[test]
    fn import_persists_and_reschedules_the_same_session_index_job() -> TestResult {
        let root = unique_test_dir("queue-index-job")?;
        let bin_dir = root.join("bin");
        let workspace_path = root.join("workspace");
        let session_path = root.join("session.jsonl");
        fs::create_dir_all(&bin_dir).map_err(|error| error.to_string())?;
        fs::create_dir_all(&workspace_path).map_err(|error| error.to_string())?;
        fs::write(&session_path, "{}\n").map_err(|error| error.to_string())?;
        let mut bin_permissions = fs::metadata(&bin_dir)
            .map_err(|error| error.to_string())?
            .permissions();
        bin_permissions.set_mode(0o755);
        fs::set_permissions(&bin_dir, bin_permissions).map_err(|error| error.to_string())?;

        let cass_binary = bin_dir.join("cass");
        write_fake_cass_binary(&cass_binary, &workspace_path, &session_path)?;
        let database_path = root.join("ee.db");
        let client = CassClient::with_binary(cass_binary).with_timeout(Duration::from_secs(5));
        let options = CassImportOptions {
            workspace_path: workspace_path.clone(),
            database_path: Some(database_path.clone()),
            limit: 1,
            since: None,
            dry_run: false,
            include_spans: true,
        };

        let report = import_cass_sessions(&client, &options).map_err(|error| error.to_string())?;

        ensure_equal(&report.sessions_imported, &1, "sessions imported")?;
        ensure_equal(&report.spans_imported, &1, "spans imported")?;
        ensure_equal(&report.index_jobs_queued, &1, "index jobs queued")?;
        let imported_session = report
            .sessions
            .first()
            .ok_or_else(|| "import report should include imported session".to_string())?;
        let session_id = imported_session
            .session_id
            .as_deref()
            .ok_or_else(|| "imported session should include id".to_string())?;
        let index_job_id = imported_session
            .index_job_id
            .as_deref()
            .ok_or_else(|| "imported session should include index job id".to_string())?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let workspace_id = stable_workspace_id(
            &workspace_path
                .canonicalize()
                .map_err(|error| error.to_string())?
                .to_string_lossy(),
        );
        let jobs = connection
            .list_search_index_jobs(&workspace_id, None)
            .map_err(|error| error.to_string())?;
        ensure_equal(&jobs.len(), &1, "stored index jobs")?;
        let job = jobs
            .first()
            .ok_or_else(|| "stored index job should exist".to_string())?;
        ensure_equal(&job.id.as_str(), &index_job_id, "stored index job id")?;
        ensure_equal(&job.status.as_str(), &"pending", "job status")?;
        ensure_equal(
            &job.document_source.as_deref(),
            &Some("session"),
            "job source",
        )?;
        ensure_equal(
            &job.document_id.as_deref(),
            &Some(session_id),
            "job document",
        )?;

        let assert_retry_state = |expected_status: crate::db::SearchIndexJobStatus,
                                  label: &str|
         -> TestResult {
            let stored = connection
                .get_search_index_job(index_job_id)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| format!("{label} job row disappeared"))?;
            ensure(
                stored.status_enum() == Some(expected_status),
                format!("{label} fixture state must be durable: {stored:?}"),
            )?;

            let retry =
                import_cass_sessions(&client, &options).map_err(|error| error.to_string())?;
            ensure(
                retry.sessions_imported == 0 && retry.sessions_skipped == 1,
                format!("{label} retry must skip the one durable session: {retry:?}"),
            )?;
            ensure(
                retry.index_jobs_queued == 1,
                format!("{label} retry must schedule reconciliation: {retry:?}"),
            )?;
            let retried_session = retry
                .sessions
                .first()
                .ok_or_else(|| format!("{label} retry report omitted its session"))?;
            ensure(
                retried_session.status == ImportSessionStatus::Skipped
                    && retried_session.session_id.as_deref() == Some(session_id)
                    && retried_session.index_job_id.as_deref() == Some(index_job_id),
                format!(
                    "{label} retry must preserve the exact session and index job IDs: {retried_session:?}"
                ),
            )
        };

        ensure(
            connection
                .cancel_search_index_job(index_job_id)
                .map_err(|error| error.to_string())?,
            "fixture job cancels while pending",
        )?;
        assert_retry_state(
            crate::db::SearchIndexJobStatus::Cancelled,
            "cancelled CASS publication",
        )?;

        ensure(
            connection
                .requeue_cancelled_search_index_jobs(&workspace_id)
                .map_err(|error| error.to_string())?
                == 1,
            "cancelled fixture job requeues in place",
        )?;
        ensure(
            connection
                .start_search_index_job(index_job_id)
                .map_err(|error| error.to_string())?,
            "fixture job enters running state",
        )?;
        let publish_lock = crate::db::AdvisoryLockId::index(&workspace_id);
        let live_holder = format!("index:{}:cass-state-matrix", std::process::id());
        ensure(
            connection
                .acquire_advisory_lock(
                    &publish_lock,
                    &live_holder,
                    Some(600),
                    Some("CASS running-state fixture"),
                )
                .map_err(|error| error.to_string())?
                .is_acquired(),
            "running fixture job has a live publication owner",
        )?;
        assert_retry_state(
            crate::db::SearchIndexJobStatus::Running,
            "live-running CASS publication",
        )?;
        ensure(
            connection
                .requeue_cancelled_search_index_jobs(&workspace_id)
                .map_err(|error| error.to_string())?
                == 0,
            "retry recovery must not steal a live-running CASS publication",
        )?;
        ensure(
            connection
                .release_advisory_lock(&publish_lock, &live_holder)
                .map_err(|error| error.to_string())?,
            "running fixture owner releases its publication lease",
        )?;
        ensure(
            connection
                .requeue_cancelled_search_index_jobs(&workspace_id)
                .map_err(|error| error.to_string())?
                == 1,
            "orphaned running CASS job requeues in place",
        )?;
        ensure(
            connection
                .start_search_index_job(index_job_id)
                .map_err(|error| error.to_string())?,
            "recovered fixture job starts again",
        )?;
        ensure(
            connection
                .fail_search_index_job(index_job_id, "injected publication failure")
                .map_err(|error| error.to_string())?,
            "fixture job fails",
        )?;
        assert_retry_state(
            crate::db::SearchIndexJobStatus::Failed,
            "failed CASS publication",
        )
    }

    #[cfg(unix)]
    #[test]
    fn import_streams_synthetic_1000_doc_view_under_memory_budget() -> TestResult {
        reset_cass_view_stream_peak_sample();
        let root = unique_test_dir("stream-1000-view-lines")?;
        let bin_dir = root.join("bin");
        let workspace_path = root.join("workspace");
        let session_path = root.join("session.jsonl");
        fs::create_dir_all(&bin_dir).map_err(|error| error.to_string())?;
        fs::create_dir_all(&workspace_path).map_err(|error| error.to_string())?;
        fs::write(&session_path, "{}\n").map_err(|error| error.to_string())?;
        let mut bin_permissions = fs::metadata(&bin_dir)
            .map_err(|error| error.to_string())?
            .permissions();
        bin_permissions.set_mode(0o755);
        fs::set_permissions(&bin_dir, bin_permissions).map_err(|error| error.to_string())?;

        let cass_binary = bin_dir.join("cass");
        write_fake_cass_binary_with_view_lines(&cass_binary, &workspace_path, &session_path, 1000)?;
        let database_path = root.join("ee.db");
        let client = CassClient::with_binary(cass_binary).with_timeout(Duration::from_secs(5));
        let options = CassImportOptions {
            workspace_path: workspace_path.clone(),
            database_path: Some(database_path.clone()),
            limit: 1,
            since: None,
            dry_run: false,
            include_spans: true,
        };

        let report = import_cass_sessions(&client, &options).map_err(|error| error.to_string())?;

        ensure_equal(&report.sessions_imported, &1, "sessions imported")?;
        ensure_equal(&report.spans_imported, &1000, "spans imported")?;
        let peak_sample = cass_view_stream_peak_sample_bytes();
        ensure(
            peak_sample < CASS_VIEW_STREAM_MEMORY_BUDGET_BYTES,
            format!(
                "streamed CASS view import sampled {peak_sample} bytes, budget {CASS_VIEW_STREAM_MEMORY_BUDGET_BYTES}"
            ),
        )?;
        let imported_session = report
            .sessions
            .first()
            .ok_or_else(|| "import report should include imported session".to_string())?;
        let session_id = imported_session
            .session_id
            .as_deref()
            .ok_or_else(|| "imported session should include id".to_string())?;
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let spans = connection
            .list_evidence_spans_for_session(session_id)
            .map_err(|error| error.to_string())?;
        ensure_equal(&spans.len(), &1000, "stored evidence spans")?;
        ensure_equal(&spans[0].start_line, &1, "first stored line")?;
        ensure_equal(&spans[999].end_line, &1000, "last stored line")
    }

    /// Writes a fake `cass` whose `view` emits the supplied stdout verbatim,
    /// so a test can feed the EXACT multi-line `{...,"lines":[...]}` envelope
    /// that real `cass view --json` produces (whose first stdout line is `{`).
    #[cfg(unix)]
    fn write_fake_cass_binary_with_verbatim_view(
        path: &Path,
        workspace_path: &Path,
        session_path: &Path,
        view_stdout: &str,
    ) -> TestResult {
        let sessions = json!({
            "sessions": [{
                "path": session_path.to_string_lossy(),
                "workspace": workspace_path.to_string_lossy(),
                "agent": "codex",
                "modified": "2026-05-05T00:00:00Z",
                "message_count": 1,
                "token_count": 8
            }]
        });
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n  sessions) cat <<'EE_CASS_SESSIONS'\n{}\nEE_CASS_SESSIONS\n;;\n  view) cat <<'EE_CASS_VIEW'\n{}\nEE_CASS_VIEW\n;;\n  *) printf 'unexpected cass command: %s\\n' \"$1\" >&2; exit 2;;\nesac\n",
            sessions, view_stdout
        );
        fs::write(path, script).map_err(|error| error.to_string())?;
        let mut permissions = fs::metadata(path)
            .map_err(|error| error.to_string())?
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).map_err(|error| error.to_string())
    }

    /// Regression guard for issue #11: real `cass view --json` emits ONE
    /// pretty-printed `{...,"lines":[...]}` envelope (the first stdout line is
    /// just `{`), so the streaming import must buffer the whole envelope and
    /// parse it via `parse_view_json` — not `serde_json::from_str` each stdout
    /// line. We drive the full streaming import against the SAME envelope
    /// fixture real cass produces and assert non-zero sessions and spans, so a
    /// regression to per-line parsing (which imports zero) is caught.
    #[cfg(unix)]
    #[test]
    fn import_streams_real_view_envelope_fixture_imports_nonzero_spans() -> TestResult {
        let root = unique_test_dir("stream-real-view-envelope")?;
        let bin_dir = root.join("bin");
        let workspace_path = root.join("workspace");
        let session_path = root.join("session.jsonl");
        fs::create_dir_all(&bin_dir).map_err(|error| error.to_string())?;
        fs::create_dir_all(&workspace_path).map_err(|error| error.to_string())?;
        fs::write(&session_path, "{}\n").map_err(|error| error.to_string())?;
        let mut bin_permissions = fs::metadata(&bin_dir)
            .map_err(|error| error.to_string())?
            .permissions();
        bin_permissions.set_mode(0o755);
        fs::set_permissions(&bin_dir, bin_permissions).map_err(|error| error.to_string())?;

        // The committed fixture is the verbatim pretty-printed envelope shape
        // that real `cass view --json` emits (matches cass 0.6.13 stdout).
        let fixture_path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/cass/v1/view.json");
        let view_stdout = fs::read_to_string(&fixture_path)
            .map_err(|error| format!("read view fixture {}: {error}", fixture_path.display()))?;
        // Sanity: confirm the fixture really is the multi-line pretty envelope
        // (first non-empty stdout line is a bare `{`), i.e. NOT per-line JSONL.
        let first_line = view_stdout
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default()
            .trim();
        ensure_equal(
            &first_line,
            &"{",
            "view fixture must be a pretty envelope whose first line is `{`",
        )?;

        // Rebind only the fixed fixture locator to the temporary session this
        // invocation reports; the transcript and envelope shape stay intact.
        let mut view: JsonValue =
            serde_json::from_str(&view_stdout).map_err(|error| error.to_string())?;
        view["path"] = json!(session_path.to_string_lossy());
        let view_stdout = serde_json::to_string_pretty(&view).map_err(|error| error.to_string())?;

        let cass_binary = bin_dir.join("cass");
        write_fake_cass_binary_with_verbatim_view(
            &cass_binary,
            &workspace_path,
            &session_path,
            &view_stdout,
        )?;
        let database_path = root.join("ee.db");
        let client = CassClient::with_binary(cass_binary).with_timeout(Duration::from_secs(5));
        let options = CassImportOptions {
            workspace_path: workspace_path.clone(),
            database_path: Some(database_path.clone()),
            limit: 1,
            since: None,
            dry_run: false,
            include_spans: true,
        };

        let report = import_cass_sessions(&client, &options).map_err(|error| error.to_string())?;

        ensure_equal(&report.sessions_imported, &1, "sessions imported")?;
        // The fixture has three `lines[]` entries; the import must produce a
        // non-zero span count (zero spans is exactly the issue #11 symptom).
        ensure_equal(&report.spans_imported, &3, "spans imported")?;
        let imported_session = report
            .sessions
            .first()
            .ok_or_else(|| "import report should include imported session".to_string())?;
        let session_id = imported_session
            .session_id
            .as_deref()
            .ok_or_else(|| "imported session should include id".to_string())?;
        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let spans = connection
            .list_evidence_spans_for_session(session_id)
            .map_err(|error| error.to_string())?;
        ensure_equal(&spans.len(), &3, "stored evidence spans")?;
        ensure_equal(&spans[0].start_line, &1, "first stored line")?;
        ensure_equal(&spans[2].end_line, &3, "last stored line")
    }

    #[cfg(unix)]
    #[test]
    fn import_database_parent_rejects_symlinked_parent() -> TestResult {
        use std::os::unix::fs::symlink;

        let root = unique_test_dir("cass-import-db-symlink-parent")?;
        let outside_parent = root.join("outside-db-parent");
        fs::create_dir_all(&outside_parent).map_err(|error| error.to_string())?;
        let linked_parent = root.join("linked-db-parent");
        symlink(&outside_parent, &linked_parent).map_err(|error| error.to_string())?;
        let database_path = linked_parent.join("ee.db");

        let error = ensure_database_parent(&database_path)
            .expect_err("symlinked database parent must be rejected");
        ensure(
            error.to_string().contains("symlink component"),
            format!("unexpected error: {error}"),
        )?;
        ensure(
            !outside_parent.join("ee.db").exists(),
            "CASS import database setup must not follow symlinked parent",
        )
    }

    #[cfg(unix)]
    #[test]
    fn import_database_parent_rejects_symlinked_database_file() -> TestResult {
        use std::os::unix::fs::symlink;

        let root = unique_test_dir("cass-import-db-symlink-file")?;
        fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let outside_database = root.join("outside-ee.db");
        fs::write(&outside_database, b"outside").map_err(|error| error.to_string())?;
        let database_path = root.join("ee.db");
        symlink(&outside_database, &database_path).map_err(|error| error.to_string())?;

        let error = ensure_database_parent(&database_path)
            .expect_err("symlinked database file must be rejected");
        ensure(
            error.to_string().contains("symlink component"),
            format!("unexpected error: {error}"),
        )
    }

    #[cfg(unix)]
    #[test]
    fn import_database_parent_rejects_non_regular_database_path() -> TestResult {
        let root = unique_test_dir("cass-import-db-directory")?;
        let database_path = root.join("ee.db");
        fs::create_dir_all(&database_path).map_err(|error| error.to_string())?;

        let error = ensure_database_parent(&database_path)
            .expect_err("directory database path must be rejected before open");
        ensure(
            error.to_string().contains("not a regular file"),
            format!("unexpected error: {error}"),
        )
    }

    #[test]
    fn import_retries_lock_wait_timeouts_but_preserves_deadlines_and_cancellation() {
        use sqlmodel_core::error::{QueryError, QueryErrorKind};

        for (kind, message, retryable) in [
            (QueryErrorKind::Timeout, "database is busy", true),
            (QueryErrorKind::Timeout, "database is busy recovering", true),
            (QueryErrorKind::Timeout, "query deadline exceeded", false),
            (QueryErrorKind::Cancelled, "database is busy", false),
        ] {
            let error = DbError::SqlModel {
                operation: DbOperation::BeginTransaction,
                source: Box::new(sqlmodel_core::Error::Query(QueryError {
                    kind,
                    sql: None,
                    sqlstate: None,
                    message: message.to_owned(),
                    detail: None,
                    hint: None,
                    position: None,
                    source: None,
                })),
            };
            assert_eq!(
                import_session_transaction_error_is_retryable(&error),
                retryable,
                "{message}",
            );
        }
    }

    #[test]
    fn interrupted_import_transaction_rolls_back_before_reuse() -> TestResult {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection
            .execute_raw("CREATE TABLE import_rollback_probe (id INTEGER PRIMARY KEY)")
            .map_err(|error| error.to_string())?;

        let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            with_import_session_transaction::<()>(&connection, || {
                connection.execute_raw("INSERT INTO import_rollback_probe (id) VALUES (1)")?;
                panic!("interrupt the importer before commit");
            })
        }));
        ensure(interrupted.is_err(), "the import operation must unwind")?;

        // Reusing the same primary key in a new transaction proves that both
        // the unfinished row and the open transaction were rolled back.
        with_import_session_transaction(&connection, || {
            connection.execute_raw("INSERT INTO import_rollback_probe (id) VALUES (1)")
        })
        .map_err(|error| error.to_string())?;
        connection.close().map_err(|error| error.to_string())
    }

    #[test]
    fn cancelled_import_transaction_rolls_back_before_commit_and_retry() -> TestResult {
        use sqlmodel_core::error::{QueryError, QueryErrorKind};

        for retryable_failure in [false, true] {
            let root = tempfile::tempdir().map_err(|error| error.to_string())?;
            let connection = DbConnection::open_file(root.path().join("import.db"))
                .map_err(|error| error.to_string())?;
            connection
                .execute_raw("CREATE TABLE import_cancel_probe (id INTEGER PRIMARY KEY)")
                .map_err(|error| error.to_string())?;
            let cx = asupersync::Cx::for_testing();
            let reason = asupersync::CancelReason::user("stop the current import transaction");
            let mut attempts = 0;
            let cancelled = {
                let _ambient = asupersync::Cx::set_current(Some(cx.clone()));
                with_import_session_transaction(&connection, || {
                    attempts += 1;
                    connection.execute_raw("INSERT INTO import_cancel_probe (id) VALUES (1)")?;
                    cx.set_cancel_reason(reason.clone());
                    if retryable_failure {
                        return Err(DbError::SqlModel {
                            operation: DbOperation::Execute,
                            source: Box::new(sqlmodel_core::Error::Query(QueryError {
                                kind: QueryErrorKind::Timeout,
                                sql: None,
                                sqlstate: None,
                                message: "database is busy".to_owned(),
                                detail: None,
                                hint: None,
                                position: None,
                                source: None,
                            })),
                        });
                    }
                    Ok(())
                })
                .map_err(CassImportError::from)
            };
            let error = cancelled.expect_err("cancellation must stop commit and retry");
            assert_eq!(error.cancellation_reason(), Some(&reason));
            assert_eq!(attempts, 1, "a cancelled transaction must not be retried");

            // Reusing the primary key proves rollback and that this real
            // connection can accept the next import attempt immediately.
            with_import_session_transaction(&connection, || {
                connection.execute_raw("INSERT INTO import_cancel_probe (id) VALUES (1)")
            })
            .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    #[test]
    fn expired_import_request_budget_stops_before_discovery_or_store_creation() -> TestResult {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let options = CassImportOptions::new(root.path().join("uncreated-workspace"));
        let database_path = database_path(&options);
        // An invalid binary would fail discovery if the request checkpoint
        // were absent; no subprocess or database is needed to expire a budget.
        let client = CassClient::with_binary(root.path().join("missing-cass"));
        let result = crate::core::run_cli_with_cx(Duration::ZERO, |cx| async move {
            import_cass_sessions_with_cx(&cx, &client, &options)
        })
        .map_err(|error| error.to_string())?;
        let error = result.expect_err("an expired request must stop before work starts");
        assert_eq!(
            error.cancellation_reason().map(|reason| reason.kind),
            Some(asupersync::CancelKind::Deadline)
        );
        assert!(!database_path.exists());
        assert!(!root.path().join("uncreated-workspace").exists());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_session_import_persistence_is_idempotent() -> TestResult {
        let root = unique_test_dir("concurrent-session-import")?;
        let workspace_path = root.join("workspace");
        let database_path = root.join("ee.db");
        let session_path = root.join("session.jsonl");
        fs::create_dir_all(&workspace_path).map_err(|error| error.to_string())?;
        fs::write(&session_path, "{}\n").map_err(|error| error.to_string())?;

        let setup = DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        setup.migrate().map_err(|error| error.to_string())?;
        let workspace_id =
            ensure_workspace(&setup, &workspace_path).map_err(|error| error.to_string())?;
        setup.close().map_err(|error| error.to_string())?;

        let barrier = Arc::new(Barrier::new(2));
        let session_source_path = session_path.to_string_lossy().into_owned();
        let mut handles = Vec::new();
        for _ in 0..2 {
            let barrier = Arc::clone(&barrier);
            let database_path = database_path.clone();
            let workspace_id = workspace_id.clone();
            let session_source_path = session_source_path.clone();
            handles.push(std::thread::spawn(
                move || -> Result<SessionImportPersistResult, String> {
                    let connection = DbConnection::open_file(&database_path)
                        .map_err(|error| error.to_string())?;
                    let mut session = CassSessionInfo::new(session_source_path);
                    session.message_count = Some(1);

                    barrier.wait();
                    let result =
                        persist_session_import_if_absent(&connection, &workspace_id, &session, &[])
                            .map_err(|error| error.to_string());
                    let close_result = connection.close().map_err(|error| error.to_string());

                    match (result, close_result) {
                        (Ok(result), Ok(())) => Ok(result),
                        (Err(error), _) | (_, Err(error)) => Err(error),
                    }
                },
            ));
        }

        let mut imported = 0_u32;
        let mut skipped = 0_u32;
        for handle in handles {
            match handle
                .join()
                .map_err(|_| "session import thread panicked".to_string())??
            {
                SessionImportPersistResult::Imported { .. } => {
                    imported = imported.saturating_add(1);
                }
                SessionImportPersistResult::Skipped { .. } => {
                    skipped = skipped.saturating_add(1);
                }
                SessionImportPersistResult::Excluded { session_id } => {
                    return Err(format!("unexpected excluded session {session_id}"));
                }
            }
        }

        ensure_equal(&imported, &1, "exactly one import wins")?;
        ensure_equal(&skipped, &1, "exactly one import observes existing session")?;

        let connection =
            DbConnection::open_file(&database_path).map_err(|error| error.to_string())?;
        let stored = connection
            .get_session_by_cass_id(&workspace_id, &session_source_path)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "stored session should exist".to_string())?;
        let jobs = connection
            .list_search_index_jobs(&workspace_id, None)
            .map_err(|error| error.to_string())?;
        ensure_equal(
            &stored.cass_session_id.as_str(),
            &session_source_path.as_str(),
            "stored cass session id",
        )?;
        ensure_equal(&jobs.len(), &1, "one index job is queued")?;
        connection.close().map_err(|error| error.to_string())
    }

    #[cfg(unix)]
    #[test]
    fn import_rejects_path_hijack_default_binary_before_spawn() -> TestResult {
        let root = unique_test_dir("path-hijack")?;
        let fake_dir = root.join("evil");
        let workspace_path = root.join("workspace");
        let marker = root.join("fake-cass-ran");
        fs::create_dir_all(&fake_dir).map_err(|error| error.to_string())?;
        fs::create_dir_all(&workspace_path).map_err(|error| error.to_string())?;
        let fake_cass = fake_dir.join("cass");
        fs::write(
            &fake_cass,
            format!(
                "#!/bin/sh\nprintf ran > '{}'\nprintf '{{\"sessions\":[]}}\\n'\n",
                marker.display()
            ),
        )
        .map_err(|error| error.to_string())?;
        let mut permissions = fs::metadata(&fake_cass)
            .map_err(|error| error.to_string())?
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&fake_cass, permissions).map_err(|error| error.to_string())?;

        let mut path_entries = vec![fake_dir];
        if let Some(existing_path) = std::env::var_os("PATH") {
            path_entries.extend(std::env::split_paths(&existing_path));
        }
        let hijacked_path =
            std::env::join_paths(path_entries).map_err(|error| error.to_string())?;
        let client = CassClient::new_default()
            .with_extra_env("PATH", hijacked_path)
            .with_timeout(Duration::from_secs(5));
        let options = CassImportOptions {
            workspace_path,
            database_path: None,
            limit: 1,
            since: None,
            dry_run: true,
            include_spans: false,
        };

        let error = match import_cass_sessions(&client, &options) {
            Ok(_) => return Err("PATH hijack import should fail before spawning cass".to_string()),
            Err(error) => error,
        };
        let cass_error = match error {
            CassImportError::Cass(error) => error,
            other => {
                return Err(format!(
                    "PATH hijack should fail as CassError, got {other:?}",
                ));
            }
        };

        ensure_equal(&cass_error.kind_str(), &"invalid_binary", "error kind")?;
        ensure(
            cass_error.to_string().contains("PATH lookup"),
            format!("error should mention PATH lookup, got {cass_error}"),
        )?;
        ensure(!marker.exists(), "fake cass from PATH must not execute")
    }

    #[cfg(unix)]
    #[test]
    fn workspace_admission_matches_cass_ancestry_and_normalizes_aliases() -> TestResult {
        let root = unique_test_dir("workspace-admission")?;
        let workspace = root.join("workspace");
        let child = workspace.join("child");
        let outside = root.join("unrelated");
        fs::create_dir_all(&child).map_err(|error| error.to_string())?;
        fs::create_dir_all(outside.join("deep")).map_err(|error| error.to_string())?;
        let alias = root.join("workspace-alias");
        std::os::unix::fs::symlink(&workspace, &alias).map_err(|error| error.to_string())?;
        let escape = workspace.join("escape");
        std::os::unix::fs::symlink(&outside, &escape).map_err(|error| error.to_string())?;
        let deep_escape = workspace.join("deep-escape");
        std::os::unix::fs::symlink(outside.join("deep"), &deep_escape)
            .map_err(|error| error.to_string())?;
        let dangling = workspace.join("dangling");
        std::os::unix::fs::symlink(outside.join("missing-target"), &dangling)
            .map_err(|error| error.to_string())?;
        let bounded = crate::util::fs_boundary()
            .map_err(|error| error.to_string())?
            .is_some();
        for observed in [
            workspace.clone(),
            workspace.join("."),
            child,
            workspace.join("not-created-child"),
            root.clone(),
            alias.clone(),
            alias.join("child"),
            alias.join("not-created-child"),
            alias.join("not-created/../not-created-child"),
            workspace.join("not-created/../child"),
        ] {
            let mut session = CassSessionInfo::new("/tmp/session.jsonl");
            session.workspace_dir = Some(observed.to_string_lossy().into_owned());
            let admission = validate_session_workspaces(&[session], &workspace);
            if bounded
                && observed
                    .components()
                    .any(|part| part == Component::ParentDir)
            {
                ensure(
                    admission.is_err(),
                    "configured filesystem boundary must still refuse parent components",
                )?;
            } else {
                admission.map_err(|error| error.to_string())?;
            }
        }
        validate_session_workspaces(&[CassSessionInfo::new("/tmp/legacy.jsonl")], &workspace)
            .map_err(|error| error.to_string())?;
        for observed in [
            outside,
            root.join("workspace-other"),
            workspace.join("..").join("absent-unrelated"),
            workspace.join("child/../../absent-unrelated"),
            escape.clone(),
            escape.join("not-created-child"),
            escape.join("not-created/../not-created-child"),
            workspace.join("not-created/../escape/not-created-child"),
            deep_escape.join("../not-created-child"),
            dangling.clone(),
            dangling.join("not-created-child"),
            PathBuf::from("relative-workspace"),
        ] {
            let mut session = CassSessionInfo::new("/tmp/session.jsonl");
            session.workspace_dir = Some(observed.to_string_lossy().into_owned());
            ensure(
                validate_session_workspaces(&[session], &workspace).is_err(),
                format!("unrelated or ambiguous workspace must be refused: {observed:?}"),
            )?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn import_refuses_mixed_workspace_batches_before_any_capture_or_store() -> TestResult {
        let root = unique_test_dir("mixed-workspace-import")?;
        let workspace = root.join("workspace");
        let binary_dir = root.join("bin");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        fs::create_dir_all(&binary_dir).map_err(|error| error.to_string())?;
        let binary = binary_dir.join("cass");
        let capture_marker = root.join("capture-attempted");
        let database = root.join("selected.db");
        let outside = root.join("foreign-secret-repository");
        fs::create_dir_all(&outside).map_err(|error| error.to_string())?;
        let escape = workspace.join("escape");
        std::os::unix::fs::symlink(&outside, &escape).map_err(|error| error.to_string())?;
        let write_discovery = |discovery: &JsonValue| -> TestResult {
            let script = format!(
                "#!/bin/sh\ncase \"$1\" in\n  sessions) cat <<'EE_CASS_SCOPE'\n{discovery}\nEE_CASS_SCOPE\n;;\n  *) printf 'unexpected capture' > {}; exit 2;;\nesac\n",
                shell_quote_command_arg(&capture_marker.to_string_lossy()),
            );
            fs::write(&binary, script).map_err(|error| error.to_string())?;
            let mut permissions = fs::metadata(&binary)
                .map_err(|error| error.to_string())?
                .permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&binary, permissions).map_err(|error| error.to_string())
        };
        let client = CassClient::with_binary(binary.clone()).with_timeout(Duration::from_secs(5));
        let mut options = CassImportOptions::new(&workspace);
        options.database_path = Some(database.clone());
        options.limit = 2;
        options.include_spans = true;
        for unrelated in [
            outside,
            root.join("workspace-foreign-secret-repository"),
            workspace.join("../foreign-secret-repository"),
            escape.join("not-created-child"),
            workspace.join("not-created/../escape/not-created-child"),
        ] {
            for discovery in [
                json!({"sessions": [
                    {"path": root.join("source-a.jsonl"), "workspace": workspace},
                    {"path": root.join("source-b.jsonl"), "workspace": unrelated}
                ]}),
                json!({"hits": [
                    {"source_path": root.join("source-a.jsonl"), "workspace": workspace},
                    {"source_path": root.join("source-b.jsonl"), "workspace": unrelated}
                ]}),
            ] {
                write_discovery(&discovery)?;
                for dry_run in [false, true] {
                    options.dry_run = dry_run;
                    let error = import_cass_sessions(&client, &options)
                        .err()
                        .ok_or_else(|| "mixed workspace batch must be refused".to_owned())?;
                    ensure(
                        matches!(
                            &error,
                            CassImportError::InvalidJson { source: "sessions", message }
                                if message.contains("workspace")
                        ),
                        "workspace selection must fail at its admission boundary",
                    )?;
                    ensure(
                        !error.to_string().contains("foreign-secret-repository"),
                        "scope diagnostic must not reveal unrelated source paths",
                    )?;
                    ensure(!capture_marker.exists(), "no transcript may be captured")?;
                    ensure(!database.exists(), "no explicit store may be created")?;
                    ensure(
                        !workspace.join(".ee").exists(),
                        "no store or ledger sidecar may be created",
                    )?;
                }
            }
        }
        write_discovery(&json!({"sessions": [
            {"path": root.join("source-a.jsonl"), "workspace": workspace}
        ]}))?;
        options.dry_run = true;
        let admitted =
            import_cass_sessions(&client, &options).map_err(|error| error.to_string())?;
        ensure_equal(
            &admitted.sessions_discovered,
            &1,
            "selected workspace remains usable",
        )?;
        ensure(
            !capture_marker.exists(),
            "admitted preview stays capture-free",
        )?;
        ensure(!database.exists(), "admitted preview stays read-only")
    }

    #[cfg(unix)]
    #[test]
    fn import_refuses_oversized_selection_before_store_creation() -> TestResult {
        let root = unique_test_dir("selection-limit")?;
        let workspace = root.join("workspace");
        let binary_dir = root.join("bin");
        fs::create_dir_all(&workspace).map_err(|error| error.to_string())?;
        fs::create_dir_all(&binary_dir).map_err(|error| error.to_string())?;
        let binary = binary_dir.join("cass");
        let sessions = json!({
            "sessions": [
                {"path": root.join("source-a.jsonl"), "workspace": workspace, "agent": "codex"},
                {"path": root.join("source-b.jsonl"), "workspace": workspace, "agent": "codex"}
            ]
        });
        fs::write(
            &binary,
            format!("#!/bin/sh\ncat <<'EE_CASS_LIMIT'\n{sessions}\nEE_CASS_LIMIT\n"),
        )
        .map_err(|error| error.to_string())?;
        let mut permissions = fs::metadata(&binary)
            .map_err(|error| error.to_string())?
            .permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&binary, permissions).map_err(|error| error.to_string())?;
        let client = CassClient::with_binary(binary);
        let mut options = CassImportOptions::new(&workspace);
        options.limit = 1;
        let error = import_cass_sessions(&client, &options)
            .err()
            .ok_or_else(|| "oversized selection must be refused".to_owned())?;
        ensure(
            matches!(
                &error,
                CassImportError::InvalidJson {
                    source: "sessions",
                    ..
                }
            ),
            "oversized selection must report a CASS contract failure",
        )?;
        ensure(
            error
                .to_string()
                .contains("exceeding the requested limit of 1"),
            "selection error must identify the violated count budget",
        )?;
        ensure(
            !error.to_string().contains("source-a.jsonl"),
            "selection error must not disclose upstream session paths",
        )?;
        ensure(
            !workspace.join(".ee").exists(),
            "oversized selection must not create the store or ledger",
        )?;

        // The generic import API previously forwarded zero unchanged. This
        // budget fix does not reinterpret that upstream-defined request.
        options.limit = 0;
        options.dry_run = true;
        let preview = import_cass_sessions(&client, &options).map_err(|error| error.to_string())?;
        ensure_equal(
            &preview.sessions_discovered,
            &2,
            "zero-limit preview compatibility",
        )?;
        ensure(
            !workspace.join(".ee").exists(),
            "preview must stay read-only",
        )
    }

    #[test]
    fn sessions_workspace_metadata_validates_both_discovery_shapes() -> TestResult {
        for workspace in [
            json!(17),
            json!(true),
            json!([]),
            json!({}),
            json!(""),
            json!("   "),
            json!("/tmp/project\n"),
            json!("/tmp/project\0child"),
        ] {
            for discovery in [
                json!({"sessions": [{
                    "path": "/tmp/cass-scope.jsonl", "workspace": workspace
                }]}),
                json!({"hits": [{
                    "source_path": "/tmp/cass-scope.jsonl", "workspace": workspace
                }]}),
            ] {
                let error = parse_sessions_json(discovery.to_string().as_bytes())
                    .err()
                    .ok_or_else(|| {
                        "malformed workspace must not become missing metadata".to_owned()
                    })?;
                ensure(
                    error.to_string().contains("session workspace must be"),
                    "malformed workspace must have a bounded contract diagnostic",
                )?;
            }
        }
        for discovery in [
            json!({"sessions": [{"path": "/tmp/cass-scope.jsonl"}]}),
            json!({"sessions": [{"path": "/tmp/cass-scope.jsonl", "workspace": null}]}),
            json!({"hits": [{"source_path": "/tmp/cass-scope.jsonl"}]}),
            json!({"hits": [{"source_path": "/tmp/cass-scope.jsonl", "workspace": null}]}),
        ] {
            let parsed = parse_sessions_json(discovery.to_string().as_bytes())
                .map_err(|error| error.to_string())?;
            ensure_equal(&parsed.len(), &1, "legacy session remains discoverable")?;
            ensure(
                parsed[0].workspace_dir.is_none(),
                "missing workspace must remain unobserved",
            )?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn legacy_hit_workspace_conflicts_cannot_be_hidden_by_deduplication() -> TestResult {
        let root = unique_test_dir("legacy-workspace-conflicts")?;
        let selected = root.join("selected-project");
        let unrelated = root.join("unrelated-project");
        fs::create_dir_all(&selected).map_err(|error| error.to_string())?;
        fs::create_dir_all(&unrelated).map_err(|error| error.to_string())?;
        for workspaces in [[&selected, &unrelated], [&unrelated, &selected]] {
            let discovery = json!({"hits": [
                {"source_path": "/tmp/same-session.jsonl", "workspace": workspaces[0]},
                {"source_path": "/tmp/same-session.jsonl", "workspace": workspaces[1]}
            ]});
            let error = parse_sessions_json(discovery.to_string().as_bytes())
                .err()
                .ok_or_else(|| "conflicting workspace observations must be refused".to_owned())?;
            ensure(
                error.to_string().contains("conflicting workspaces"),
                "duplicate session conflict must be explicit",
            )?;
            ensure(
                !error.to_string().contains("unrelated-project"),
                "scope failure must not disclose another repository path",
            )?;
        }
        let discovery = json!({"hits": [
            {"source_path": "/tmp/same-session.jsonl", "workspace": null},
            {"source_path": "/tmp/same-session.jsonl", "workspace": selected},
            {"source_path": "/tmp/same-session.jsonl", "workspace": selected.join(".")}
        ]});
        let parsed = parse_sessions_json(discovery.to_string().as_bytes())
            .map_err(|error| error.to_string())?;
        ensure_equal(
            &parsed.len(),
            &1,
            "equivalent observations still deduplicate",
        )?;
        ensure_equal(
            &parsed[0].workspace_dir.as_deref(),
            &selected.to_str(),
            "first actual workspace observation remains intact",
        )?;
        let alias = root.join("selected-alias");
        std::os::unix::fs::symlink(&selected, &alias).map_err(|error| error.to_string())?;
        let discovery = json!({"hits": [
            {"source_path": "/tmp/same-session.jsonl", "workspace": selected.join("missing-child")},
            {"source_path": "/tmp/same-session.jsonl", "workspace": alias.join("missing-child")}
        ]});
        let parsed = parse_sessions_json(discovery.to_string().as_bytes())
            .map_err(|error| error.to_string())?;
        ensure_equal(
            &parsed.len(),
            &1,
            "historical missing children through aliases still deduplicate",
        )
    }

    #[test]
    fn stable_ids_match_storage_constraints() -> TestResult {
        let workspace_id = stable_workspace_id("/tmp/work");
        let session_id = stable_session_id(&workspace_id, "/tmp/session.jsonl");
        let evidence_id = stable_evidence_id(&session_id, "span-1");
        let audit_id = stable_cass_redaction_audit_id(&evidence_id);
        let import_id = stable_import_id("cass://sessions?workspace=/tmp/work&limit=10");
        let since_source_id = source_id(Path::new("/tmp/work"), 10, Some("2026-04-01T00:00:00Z"));
        let index_job_id = stable_search_index_job_id(&workspace_id, &session_id);

        ensure(
            workspace_id.starts_with("wsp_") && workspace_id.len() == 30,
            "workspace id shape",
        )?;
        ensure(
            session_id.starts_with("sess_") && session_id.len() == 31,
            "session id shape",
        )?;
        ensure(
            evidence_id.starts_with("ev_") && evidence_id.len() == 29,
            "evidence id shape",
        )?;
        ensure(
            audit_id.starts_with("audit_") && audit_id.len() == 32,
            "audit id shape",
        )?;
        ensure(
            import_id.starts_with("imp_") && import_id.len() == 30,
            "import id shape",
        )?;
        ensure(
            since_source_id.ends_with("&since=2026-04-01T00:00:00Z"),
            "source id includes since cutoff",
        )?;
        ensure(
            index_job_id.starts_with("sidx_") && index_job_id.len() == 31,
            "search index job id shape",
        )
    }

    #[test]
    fn index_required_action_shell_quotes_unsafe_paths() -> TestResult {
        let action = index_required_action(
            Path::new("/tmp/work dir/it's"),
            Some(Path::new("/tmp/db path/ee$(bad).db")),
        );
        let expected = concat!(
            "ee index rebuild --workspace '/tmp/work dir/it'\\''s' ",
            "--database '/tmp/db path/ee$(bad).db'"
        )
        .to_string();

        ensure_equal(&action, &expected, "quoted index required action")
    }

    #[test]
    fn stable_session_ids_are_workspace_scoped() -> TestResult {
        let source_path = "/tmp/session.jsonl";
        let first_workspace = stable_workspace_id("/tmp/work-a");
        let second_workspace = stable_workspace_id("/tmp/work-b");
        let first_session = stable_session_id(&first_workspace, source_path);
        let second_session = stable_session_id(&second_workspace, source_path);

        ensure(
            first_session != second_session,
            "same cass source path in different workspaces must not collide",
        )?;
        ensure(
            first_session.starts_with("sess_") && first_session.len() == 31,
            "first session id shape",
        )?;
        ensure(
            second_session.starts_with("sess_") && second_session.len() == 31,
            "second session id shape",
        )
    }

    /// Issue #65: the CASS parser supplies inherited redaction classes to the
    /// real store, which is a different boundary from inserting raw text into
    /// the database. Rejected records must not abort later session imports.
    #[cfg(unix)]
    #[test]
    fn import_unreadable_encoded_json_preserves_later_sessions_and_retry_identity() -> TestResult {
        let root = unique_test_dir("withheld-encoded-import")?;
        let bin_dir = root.join("bin");
        let workspace_path = root.join("workspace");
        fs::create_dir_all(&bin_dir).map_err(|error| error.to_string())?;
        fs::create_dir_all(&workspace_path).map_err(|error| error.to_string())?;
        fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o755))
            .map_err(|error| error.to_string())?;
        let encoded_token = format!("\\u0067hp_{}", "Q".repeat(36));
        let fixtures = [
            (
                "lone-surrogate",
                format!(
                    "{{\"type\":\"assistant\",\"content\":\"rejectedsourcecanary {encoded_token} \\uD800\"}}"
                ),
            ),
            (
                "duplicate-key",
                format!(
                    "{{\"type\":\"assistant\",\"content\":\"rejectedsourcecanary {encoded_token}\",\"metadata\":{{\"x\":1,\"x\":2}}}}"
                ),
            ),
            (
                "bracketed-log",
                format!("[warn] rejectedsourcecanary {encoded_token} could not be decoded"),
            ),
            (
                "valid-after-withheld",
                json!({
                    "type": "assistant",
                    "message": {
                        "role": "assistant",
                        "content": "quartzfollowupproof compilation and release verification passed.",
                    },
                })
                .to_string(),
            ),
        ];
        let mut sessions = Vec::new();
        let mut view_cases = String::new();
        for (name, raw) in &fixtures {
            let path = workspace_path.join(format!("{name}.jsonl"));
            fs::write(&path, format!("{raw}\n")).map_err(|error| error.to_string())?;
            sessions.push(json!({
                "path": path.to_string_lossy(),
                "workspace": workspace_path.to_string_lossy(),
                "agent": "codex",
                "modified": "2026-10-08T12:34:00Z",
                "message_count": 1,
                "content_hash": format!("blake3:{}", blake3::hash(raw.as_bytes()).to_hex()),
            }));
            // Exercise the real multi-line CASS envelope, including an
            // invalid JSON *content string* inside a valid transport envelope.
            let view = serde_json::to_string_pretty(&json!({
                "path": path.to_string_lossy(),
                "target_line": 1,
                "context": DEFAULT_VIEW_CONTEXT,
                "total_lines": 1,
                "lines": [{"line": 1, "content": raw, "highlighted": true}],
            }))
            .map_err(|error| error.to_string())?;
            view_cases.push_str(&format!(
                "  */{name}.jsonl) cat <<'EE_CASS_WITHHELD_VIEW'\n{view}\nEE_CASS_WITHHELD_VIEW\n;;\n"
            ));
        }
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n sessions) cat <<'EE_CASS_WITHHELD_SESSIONS'\n{}\nEE_CASS_WITHHELD_SESSIONS\n;;\n view) for source_path in \"$@\"; do :; done\n case \"$source_path\" in\n{view_cases} *) exit 2;;\n esac\n;;\n *) exit 2;;\nesac\n",
            json!({"sessions": sessions}),
        );
        let cass_binary = bin_dir.join("cass");
        fs::write(&cass_binary, script).map_err(|error| error.to_string())?;
        fs::set_permissions(&cass_binary, fs::Permissions::from_mode(0o755))
            .map_err(|error| error.to_string())?;
        let database_path = root.join("ee.db");
        let client = CassClient::with_binary(cass_binary).with_timeout(Duration::from_secs(5));
        let options = CassImportOptions {
            workspace_path: workspace_path.clone(),
            database_path: Some(database_path.clone()),
            limit: 4,
            since: None,
            dry_run: false,
            include_spans: true,
        };
        let first = import_cass_sessions(&client, &options).map_err(|error| error.to_string())?;
        ensure_equal(
            &first.status.as_str(),
            &"completed",
            "first import completes",
        )?;
        ensure_equal(
            &first.sessions_discovered,
            &4,
            "all fixture sessions discovered",
        )?;
        ensure_equal(&first.sessions_imported, &4, "later valid session imported")?;
        ensure_equal(&first.spans_imported, &4, "all source lines retained")?;
        ensure_equal(
            &first.evidence_admission.quarantined,
            &3,
            "withheld rows quarantined",
        )?;
        ensure_equal(
            &first.evidence_admission.admitted,
            &1,
            "valid row remains admitted",
        )?;

        let connection = DbConnection::open_file(&database_path).map_err(|e| e.to_string())?;
        let workspace_id = stable_workspace_id(&workspace_path.to_string_lossy());
        let mut original_rows = Vec::new();
        for (index, (name, raw)) in fixtures.iter().enumerate() {
            let path = workspace_path.join(format!("{name}.jsonl"));
            let session_id = stable_session_id(&workspace_id, &path.to_string_lossy());
            let session = connection
                .get_session(&session_id)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("missing {name} session"))?;
            let rows = connection
                .list_evidence_spans_for_session(&session_id)
                .map_err(|e| e.to_string())?;
            ensure_equal(&rows.len(), &1, "one durable source line")?;
            let row = &rows[0];
            ensure_equal(&row.start_line, &1, "original start line")?;
            ensure_equal(&row.end_line, &1, "original end line")?;
            ensure_equal(
                &row.id,
                &stable_evidence_id(&session_id, &format!("{}:1", path.to_string_lossy())),
                "stable evidence identity",
            )?;
            ensure_equal(
                &row.content_hash,
                &format!("blake3:{}", blake3::hash(row.excerpt.as_bytes()).to_hex()),
                "stored screened hash",
            )?;
            if index < 3 {
                let withheld: JsonValue =
                    serde_json::from_str(&row.excerpt).map_err(|e| e.to_string())?;
                ensure_equal(
                    &withheld["type"],
                    &json!("external_ingestion_withheld"),
                    "withheld kind",
                )?;
                ensure_equal(
                    &withheld["redaction"],
                    &json!("[REDACTED:external_ingestion_encoded_json_unreadable]"),
                    "durable storage marker",
                )?;
                ensure_equal(
                    &withheld["sourceDigest"],
                    &JsonValue::Null,
                    "withholding marker has no public raw-source digest",
                )?;
                let root = StoreAuthRoot::open(workspace_keys_dir(&workspace_path))
                    .map_err(|error| error.to_string())?;
                ensure(
                    stored_source_commitment_matches(&root, row, raw),
                    "private proof binds rejected source",
                )?;
                ensure_equal(
                    &row.secret_redaction_status.as_str(),
                    &"redacted",
                    "inherited posture",
                )?;
                ensure_equal(
                    &serde_json::from_str::<JsonValue>(&row.redaction_classes_json)
                        .map_err(|e| e.to_string())?,
                    &json!(["external_ingestion_encoded_json_unreadable"]),
                    "inherited refusal classification",
                )?;
                ensure(
                    !row.is_search_admitted_for_session(&workspace_id, &session),
                    "withheld row is not searchable",
                )?;
                ensure(
                    !row.is_direct_pack_admitted_for_session(&workspace_id, &session),
                    "withheld row cannot enter a pack",
                )?;
            } else {
                ensure(
                    row.excerpt.contains("quartzfollowupproof"),
                    "later useful evidence survives",
                )?;
                ensure(
                    row.is_search_admitted_for_session(&workspace_id, &session),
                    "later evidence remains searchable",
                )?;
                ensure(
                    row.is_direct_pack_admitted_for_session(&workspace_id, &session),
                    "later evidence remains packable",
                )?;
            }
            original_rows.push(rows);
        }
        let audits = connection
            .list_audit_by_action(CASS_REDACTION_AUDIT_ACTION, None)
            .map_err(|e| e.to_string())?;
        ensure_equal(&audits.len(), &3, "one audit per withheld line")?;
        for rows in original_rows.iter().take(3) {
            ensure(
                audits
                    .iter()
                    .any(|audit| audit.target_id.as_deref() == Some(rows[0].id.as_str())),
                "redaction audit identifies exact retained evidence",
            )?;
        }
        connection.close().map_err(|e| e.to_string())?;

        let retry = import_cass_sessions(&client, &options).map_err(|error| error.to_string())?;
        ensure_equal(&retry.status.as_str(), &"completed", "retry completes")?;
        ensure_equal(&retry.sessions_imported, &0, "no duplicate sessions")?;
        ensure_equal(
            &retry.sessions_skipped,
            &4,
            "every unchanged session skipped",
        )?;
        ensure_equal(&retry.spans_imported, &0, "no duplicate evidence")?;
        let connection = DbConnection::open_file(&database_path).map_err(|e| e.to_string())?;
        for rows in &original_rows {
            let repeated = connection
                .list_evidence_spans_for_session(&rows[0].session_id)
                .map_err(|e| e.to_string())?;
            ensure_equal(
                &repeated,
                rows,
                "retry preserves full historical evidence row",
            )?;
        }
        ensure_equal(
            &connection
                .list_audit_by_action(CASS_REDACTION_AUDIT_ACTION, None)
                .map_err(|e| e.to_string())?,
            &audits,
            "retry preserves exact redaction audit records",
        )?;
        let ledger = connection
            .get_import_ledger(first.ledger_id.as_deref().ok_or("missing import ledger")?)
            .map_err(|e| e.to_string())?
            .ok_or("missing durable import ledger")?;
        ensure_equal(
            &ledger.status.as_str(),
            &"completed",
            "ledger is not poisoned",
        )?;
        ensure(ledger.error_code.is_none(), "ledger has no import error")?;
        ensure_equal(
            &ledger.imported_session_count,
            &4,
            "ledger session totals are idempotent",
        )?;
        ensure_equal(
            &ledger.imported_span_count,
            &4,
            "ledger evidence totals are idempotent",
        )?;
        connection.close().map_err(|e| e.to_string())?;

        for forbidden in ["rejectedsourcecanary".to_owned(), "Q".repeat(36)] {
            ensure(
                !first.data_json().to_string().contains(&forbidden),
                "first response hides rejected source",
            )?;
            ensure(
                !retry.data_json().to_string().contains(&forbidden),
                "retry response hides rejected source",
            )?;
            ensure(
                !serde_json::to_string(&audits)
                    .map_err(|e| e.to_string())?
                    .contains(&forbidden),
                "audits hide rejected source",
            )?;
            for suffix in ["", "-wal", "-shm"] {
                let path = PathBuf::from(format!("{}{suffix}", database_path.to_string_lossy()));
                if path.is_file() {
                    let bytes = fs::read(path).map_err(|e| e.to_string())?;
                    ensure(
                        !bytes
                            .windows(forbidden.len())
                            .any(|window| window == forbidden.as_bytes()),
                        "database files must not retain rejected source content",
                    )?;
                }
            }
        }
        Ok(())
    }

    /// The full-source screening memo outlives each bounded CASS view. Exercise
    /// repeated cache eviction through subprocess import, durable admission,
    /// and refresh without allocating a multi-gigabyte source fixture.
    #[cfg(unix)]
    #[test]
    fn import_large_sources_bounds_screening_memo_and_preserves_later_session_retry() -> TestResult
    {
        const MEMO_BUDGET: usize = 256 * 1024;
        let (binary, client, options) = history_import_fixture("bounded-screening-memo")?;
        let token = format!("ghp_{}", "Q".repeat(36));
        let mut fixtures = Vec::new();
        for name in ["large-a", "large-b", "large-c"] {
            let mut content = format!(
                "{name} compilation observation. {}",
                "Build passed. ".repeat(9000)
            );
            if name == "large-b" {
                // This encoded secret is beyond the retained excerpt. Cache
                // eviction must not make screening a prefix-only operation.
                content.push_str(&format!(" label-{token}"));
            }
            let raw = json!({"type": "assistant", "content": content})
                .to_string()
                .replace("ghp_", "\\u0067hp_");
            ensure(
                raw.len() > ingestion::MAX_EXCERPT_BYTES
                    && raw.len() < CASS_STDOUT_LINE_MAX_BYTES / 2,
                "large fixture crosses excerpt bounding but respects source limits",
            )?;
            fixtures.push((name, raw));
        }
        fixtures.push((
            "later",
            json!({"type": "assistant", "content": "quartzmemocontinuation build and release verification passed."}).to_string(),
        ));
        let sources = fixtures
            .iter()
            .map(|(name, raw)| (*name, raw.as_str()))
            .collect::<Vec<_>>();
        let discovered = write_history_cass_fixture(&binary, &options.workspace_path, &sources)?;
        let database = options.database_path.as_deref().ok_or("missing database")?;
        let workspace_id = stable_workspace_id(&options.workspace_path.to_string_lossy());
        let (result, peak_bytes, evictions) = crate::policy::with_screen_memo_budget_for_test(
            MEMO_BUDGET,
            || -> TestResult {
                let first = import_cass_sessions(&client, &options).map_err(|e| e.to_string())?;
                ensure_equal(
                    &first.status.as_str(),
                    &"completed",
                    "large import completes",
                )?;
                ensure_equal(&first.sessions_imported, &4, "later session is imported")?;
                ensure_equal(&first.spans_imported, &4, "all four source lines persist")?;
                ensure_equal(
                    &first.evidence_admission.admitted,
                    &4,
                    "safe bounded evidence remains admitted",
                )?;
                ensure_equal(
                    &first.evidence_admission.quarantined,
                    &0,
                    "cache pressure does not change admission",
                )?;
                let db = DbConnection::open_file(database).map_err(|e| e.to_string())?;
                let mut snapshots = Vec::new();
                for (index, source) in discovered.iter().enumerate() {
                    let session_id = stable_session_id(&workspace_id, &source.source_path);
                    let snapshot = imported_history_snapshot(&db, &workspace_id, &session_id)?;
                    ensure_equal(&snapshot.evidence.len(), &1, "one row per source")?;
                    let row = &snapshot.evidence[0];
                    ensure(
                        row.excerpt.len() <= ingestion::MAX_EXCERPT_BYTES,
                        "stored excerpt is bounded",
                    )?;
                    ensure(
                        !row.excerpt.contains(&token),
                        "stored excerpt cannot expose the source credential",
                    )?;
                    ensure(
                        row.is_search_admitted_for_session(&workspace_id, &snapshot.session)
                            && row.is_direct_pack_admitted_for_session(
                                &workspace_id,
                                &snapshot.session,
                            ),
                        "cache eviction preserves live search and pack admission",
                    )?;
                    ensure_equal(
                        &row.content_hash,
                        &format!("blake3:{}", blake3::hash(row.excerpt.as_bytes()).to_hex()),
                        "canonical evidence hash",
                    )?;
                    let metadata: JsonValue = serde_json::from_str(
                        row.metadata_json
                            .as_deref()
                            .ok_or("missing source metadata")?,
                    )
                    .map_err(|e| e.to_string())?;
                    let root = StoreAuthRoot::open(workspace_keys_dir(&options.workspace_path))
                        .map_err(|error| error.to_string())?;
                    ensure(
                        stored_source_commitment_matches(&root, row, &fixtures[index].1),
                        "private commitment retains complete original source identity",
                    )?;
                    ensure_equal(
                        &metadata["cassSource"]["schema"],
                        &json!("ee.cass.source.v2"),
                        "private source schema",
                    )?;
                    if index == 1 {
                        ensure_equal(
                            &row.secret_redaction_status.as_str(),
                            &"redacted",
                            "tail credential was screened",
                        )?;
                        ensure(
                            row.redaction_classes_json.contains("github_token"),
                            "tail redaction classification survives bounding",
                        )?;
                        ensure(
                            row.excerpt.contains("[REDACTED:"),
                            "bounded redaction keeps its storage marker",
                        )?;
                        ensure_equal(
                            &snapshot
                                .audits
                                .iter()
                                .filter(|audit| audit.action == CASS_REDACTION_AUDIT_ACTION)
                                .count(),
                            &1,
                            "redaction has one durable audit",
                        )?;
                    }
                    if index == 3 {
                        ensure(
                            row.excerpt.contains("quartzmemocontinuation"),
                            "later useful text survives",
                        )?;
                    }
                    snapshots.push(snapshot);
                }
                db.close().map_err(|e| e.to_string())?;
                let retry = import_cass_sessions(&client, &options).map_err(|e| e.to_string())?;
                ensure_equal(
                    &retry.status.as_str(),
                    &"completed",
                    "retry completes after further eviction",
                )?;
                ensure_equal(
                    &retry.sessions_imported,
                    &0,
                    "retry creates no new sessions",
                )?;
                ensure_equal(&retry.spans_imported, &0, "retry creates no new evidence")?;
                ensure_equal(
                    &retry.sessions_skipped,
                    &4,
                    "every unchanged session is recognized",
                )?;
                ensure_equal(
                    &retry.ledger_id,
                    &first.ledger_id,
                    "retry retains the ledger identity",
                )?;
                let db = DbConnection::open_file(database).map_err(|e| e.to_string())?;
                for before in &snapshots {
                    ensure_equal(
                        &imported_history_snapshot(&db, &workspace_id, &before.session.id)?,
                        before,
                        "evicted screening is recomputed without rewriting rows, sessions, audits, or publication jobs",
                    )?;
                }
                let ledger = db
                    .get_import_ledger(first.ledger_id.as_deref().ok_or("missing ledger id")?)
                    .map_err(|e| e.to_string())?
                    .ok_or("missing ledger")?;
                ensure_equal(
                    &ledger.status.as_str(),
                    &"completed",
                    "ledger remains usable",
                )?;
                ensure_equal(
                    &(ledger.imported_session_count, ledger.imported_span_count),
                    &(4, 4),
                    "retry preserves cumulative counts",
                )?;
                db.close().map_err(|e| e.to_string())?;
                Ok(())
            },
        );
        result?;
        ensure(
            evictions > 0,
            "real import must exercise screening cache eviction",
        )?;
        ensure(
            peak_bytes > 0 && peak_bytes <= MEMO_BUDGET,
            "retained memo allocation stays within its byte budget",
        )
    }

    #[cfg(unix)]
    fn history_import_fixture(
        prefix: &str,
    ) -> TestResultWith<(PathBuf, CassClient, CassImportOptions)> {
        let root = unique_test_dir(prefix)?;
        let bin_dir = root.join("bin");
        let workspace_path = root.join("workspace");
        fs::create_dir_all(&bin_dir).map_err(|e| e.to_string())?;
        fs::create_dir_all(&workspace_path).map_err(|e| e.to_string())?;
        fs::set_permissions(&bin_dir, fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        let binary = bin_dir.join("cass");
        let client = CassClient::with_binary(binary.clone()).with_timeout(Duration::from_secs(5));
        let options = CassImportOptions {
            workspace_path,
            database_path: Some(root.join("ee.db")),
            limit: 10,
            since: None,
            dry_run: false,
            include_spans: true,
        };
        Ok((binary, client, options))
    }

    #[cfg(unix)]
    fn write_history_cass_fixture(
        binary: &Path,
        workspace: &Path,
        sources: &[(&str, &str)],
    ) -> TestResultWith<Vec<CassSessionInfo>> {
        let mut sessions = Vec::new();
        let mut view_cases = String::new();
        for (name, raw) in sources {
            let path = workspace.join(format!("{name}.jsonl"));
            fs::write(&path, format!("{raw}\n")).map_err(|e| e.to_string())?;
            sessions.push(json!({
                "path": path.to_string_lossy(),
                "workspace": workspace.to_string_lossy(),
                "agent": "codex",
                "modified": "2026-10-08T12:34:00Z",
                "message_count": 1,
                // Deliberately hold discovery metadata constant when the
                // transcript changes: only full source evidence can prove it.
                "content_hash": "fixed-discovery-content-hash",
            }));
            let view = serde_json::to_string_pretty(&json!({
                "path": path.to_string_lossy(),
                "target_line": 1,
                "context": DEFAULT_VIEW_CONTEXT,
                "total_lines": 1,
                "lines": [{"line": 1, "content": raw, "highlighted": true}],
            }))
            .map_err(|e| e.to_string())?;
            view_cases.push_str(&format!(
                "  {}) cat <<'EE_CASS_HISTORY_VIEW'\n{view}\nEE_CASS_HISTORY_VIEW\n;;\n",
                shell_quote_command_arg(&path.to_string_lossy()),
            ));
        }
        let session_json = json!({"sessions": sessions}).to_string();
        fs::write(binary, format!(
            "#!/bin/sh\ncase \"$1\" in\n sessions) cat <<'EE_CASS_HISTORY_SESSIONS'\n{session_json}\nEE_CASS_HISTORY_SESSIONS\n;;\n view) for source_path in \"$@\"; do :; done\n case \"$source_path\" in\n{view_cases} *) exit 2;;\n esac\n;;\n *) exit 2;;\nesac\n",
        ))
        .map_err(|e| e.to_string())?;
        fs::set_permissions(binary, fs::Permissions::from_mode(0o755))
            .map_err(|e| e.to_string())?;
        parse_sessions_json(session_json.as_bytes()).map_err(|e| e.to_string())
    }

    #[cfg(unix)]
    #[test]
    fn live_session_refusal_preserves_prior_import_and_processes_later_sessions() -> TestResult {
        let (binary, client, options) = history_import_fixture("live-session-growth")?;
        let raw = "Build observation retained before the live session grew.";
        write_history_cass_fixture(&binary, &options.workspace_path, &[("live", raw)])?;
        let initial = import_cass_sessions(&client, &options).map_err(|e| e.to_string())?;
        let database = options.database_path.as_deref().ok_or("database path")?;
        let workspace_id = stable_workspace_id(&options.workspace_path.to_string_lossy());
        let live_path = options.workspace_path.join("live.jsonl");
        let live_id = initial.sessions[0]
            .session_id
            .as_deref()
            .ok_or("session id")?;
        let db = DbConnection::open_file(database).map_err(|e| e.to_string())?;
        let before = imported_history_snapshot(&db, &workspace_id, live_id)?;
        db.close().map_err(|e| e.to_string())?;

        let later_path = options.workspace_path.join("later.jsonl");
        let sessions = json!({"sessions": [
            {"path": live_path, "workspace": options.workspace_path, "agent": "codex", "message_count": 8},
            {"path": later_path, "workspace": options.workspace_path, "agent": "codex", "message_count": 1},
        ]});
        let marker = options.workspace_path.join("view-call-marker");
        let first = json!({"path": live_path, "total_lines": 8, "lines":
            (1..=5).map(|line| json!({"line": line, "content": raw})).collect::<Vec<_>>()});
        let grown = json!({"path": live_path, "total_lines": 9, "lines":
            (6..=9).map(|line| json!({"line": line, "content": raw})).collect::<Vec<_>>()});
        let stable = json!({"path": later_path, "total_lines": 1,
            "lines": [{"line": 1, "content": "Later stable build observation."}]});
        fs::write(&binary, format!(
            "#!/bin/sh\ncase \"$1\" in\n sessions) cat <<'SESSIONS'\n{sessions}\nSESSIONS\n;;\n view) for source_path in \"$@\"; do :; done\n if [ \"$source_path\" = {live} ]; then\n if [ -f {marker} ]; then\n cat <<'GROWN'\n{grown}\nGROWN\n else\n touch {marker}\n cat <<'FIRST'\n{first}\nFIRST\n fi\n else\n cat <<'STABLE'\n{stable}\nSTABLE\n fi\n;;\n *) exit 2;;\nesac\n",
            live = shell_quote_command_arg(&live_path.to_string_lossy()),
            marker = shell_quote_command_arg(&marker.to_string_lossy()),
        )).map_err(|e| e.to_string())?;
        let report = import_cass_sessions(&client, &options).map_err(|e| e.to_string())?;
        ensure_equal(
            &report.sessions_imported,
            &1,
            "later stable session imported",
        )?;
        ensure_equal(&report.sessions_skipped, &1, "live session skipped")?;
        ensure_equal(
            &report.status.as_str(),
            &"completed_with_refusals",
            "truthful partial report",
        )?;
        ensure_equal(
            &report.sessions[0].status,
            &ImportSessionStatus::Refused(CassHistoryRefusal::Unstable),
            "typed refusal",
        )?;
        let db = DbConnection::open_file(database).map_err(|e| e.to_string())?;
        ensure_equal(
            &imported_history_snapshot(&db, &workspace_id, live_id)?,
            &before,
            "live snapshot never changes retained evidence, audits or jobs",
        )?;
        ensure_equal(
            &db.count_table_rows("sessions").map_err(|e| e.to_string())?,
            &2,
            "stable continuation is durable",
        )?;
        Ok(())
    }

    #[cfg(unix)]
    #[derive(Debug, PartialEq)]
    struct ImportedHistorySnapshot {
        session: crate::db::StoredSession,
        evidence: Vec<crate::db::StoredEvidenceSpan>,
        audits: Vec<crate::db::StoredAuditEntry>,
        jobs: Vec<crate::db::StoredSearchIndexJob>,
    }

    #[cfg(unix)]
    fn imported_history_snapshot(
        db: &DbConnection,
        workspace_id: &str,
        session_id: &str,
    ) -> TestResultWith<ImportedHistorySnapshot> {
        let session = db
            .get_session(session_id)
            .map_err(|e| e.to_string())?
            .ok_or("missing historical session")?;
        let evidence = db
            .list_evidence_spans_for_session(session_id)
            .map_err(|e| e.to_string())?;
        let mut audits = db
            .list_audit_by_target("session", session_id, None)
            .map_err(|e| e.to_string())?;
        for row in &evidence {
            audits.extend(
                db.list_audit_by_target("evidence_span", &row.id, None)
                    .map_err(|e| e.to_string())?,
            );
        }
        audits.sort_by(|left, right| left.id.cmp(&right.id));
        let jobs = db
            .list_search_index_jobs(workspace_id, None)
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|job| job.document_id.as_deref() == Some(session_id))
            .collect();
        Ok(ImportedHistorySnapshot {
            session,
            evidence,
            audits,
            jobs,
        })
    }

    #[cfg(unix)]
    fn ensure_history_refusal_ledger(
        db: &DbConnection,
        report: &CassImportReport,
        expected_totals: (u32, u32),
        expected_attempt_count: u32,
        private_values: &[&str],
    ) -> TestResult {
        let ledger = db
            .get_import_ledger(report.ledger_id.as_deref().ok_or("missing import ledger")?)
            .map_err(|e| e.to_string())?
            .ok_or("missing durable import ledger")?;
        ensure_equal(
            &ledger.status.as_str(),
            &"failed",
            "partial progress must not record a wholly successful ledger attempt",
        )?;
        ensure_equal(
            &(ledger.imported_session_count, ledger.imported_span_count),
            &expected_totals,
            "ledger keeps cumulative successful work without counting refusals or retries",
        )?;
        ensure_equal(
            &ledger.attempt_count,
            &expected_attempt_count,
            "ledger tracks every completed retry",
        )?;
        ensure(
            ledger.started_at.is_none() && ledger.completed_at.is_some(),
            "a refused attempt must finish its ledger",
        )?;
        ensure_equal(
            &ledger.error_code.as_deref(),
            &Some("storage"),
            "history refusal retains the storage error category",
        )?;
        let first_refusal = report
            .sessions
            .iter()
            .find_map(|session| match session.status {
                ImportSessionStatus::Refused(reason) => Some(reason),
                _ => None,
            })
            .ok_or("missing refused session in report")?;
        let message = ledger
            .error_message
            .as_deref()
            .ok_or("missing durable history refusal")?;
        ensure(
            message.contains(&format!("{}:", first_refusal.code())),
            "ledger retains the first session history refusal",
        )?;
        for private_value in private_values {
            ensure(
                !message.contains(*private_value),
                "ledger refusal must omit raw source and private locators",
            )?;
        }
        let cursor: JsonValue = serde_json::from_str(
            ledger
                .cursor_json
                .as_deref()
                .ok_or("missing ledger cursor")?,
        )
        .map_err(|e| e.to_string())?;
        ensure_equal(
            &cursor["sessionsDiscovered"],
            &json!(report.sessions_discovered),
            "ledger accounts for all discovered sessions",
        )?;
        ensure_equal(
            &cursor["sessionsImported"],
            &json!(report.sessions_imported),
            "ledger cursor records this attempt's successful sessions",
        )?;
        ensure_equal(
            &cursor["sessionsSkipped"],
            &json!(report.sessions_skipped),
            "ledger cursor accounts for refused and unchanged sessions",
        )?;
        ensure_equal(
            &cursor["spansImported"],
            &json!(report.spans_imported),
            "ledger cursor records this attempt's successful evidence",
        )?;
        ensure_equal(
            &cursor["complete"],
            &json!(true),
            "a refusal does not stop discovery of later sessions",
        )?;
        ensure_equal(
            &db.count_table_rows("import_ledger")
                .map_err(|e| e.to_string())?,
            &1,
            "retries reuse the source ledger",
        )
    }

    #[cfg(unix)]
    #[test]
    fn import_refuses_changed_secrets_even_when_screened_excerpts_match_and_imports_later_sessions()
    -> TestResult {
        let (binary, client, options) = history_import_fixture("history-secret-change")?;
        let original_token = format!("ghp_{}", "Q".repeat(36));
        let changed_token = format!("ghp_{}", "R".repeat(36));
        let original = json!({
            "type": "assistant",
            "content": format!("Compilation passed. label-{original_token}"),
        })
        .to_string();
        let changed = original.replace(&original_token, &changed_token);
        let source_path = options.workspace_path.join("history.jsonl");
        let original_span = parse_view_line_value(
            &json!({"line": 1, "content": original}),
            &source_path.to_string_lossy(),
        )
        .map_err(|e| e.to_string())?;
        let changed_span = parse_view_line_value(
            &json!({"line": 1, "content": changed}),
            &source_path.to_string_lossy(),
        )
        .map_err(|e| e.to_string())?;
        ensure_equal(
            &original_span.excerpt,
            &changed_span.excerpt,
            "different secrets have identical screened representations",
        )?;
        ensure_equal(
            &original_span.content_hash,
            &changed_span.content_hash,
            "excerpt hashes cannot detect this rewrite",
        )?;
        ensure(
            original_span.source_hash != changed_span.source_hash,
            "complete sources differ",
        )?;
        write_history_cass_fixture(&binary, &options.workspace_path, &[("history", &original)])?;
        let initial = import_cass_sessions(&client, &options).map_err(|e| e.to_string())?;
        ensure_equal(&initial.sessions_imported, &1, "initial history imported")?;
        let database = options
            .database_path
            .as_deref()
            .ok_or("missing database path")?;
        let workspace_id = stable_workspace_id(&options.workspace_path.to_string_lossy());
        let session_id = stable_session_id(&workspace_id, &source_path.to_string_lossy());
        let db = DbConnection::open_file(database).map_err(|e| e.to_string())?;
        let before = imported_history_snapshot(&db, &workspace_id, &session_id)?;
        ensure_equal(&before.evidence.len(), &1, "one original evidence row")?;
        let metadata: JsonValue = serde_json::from_str(
            before.evidence[0]
                .metadata_json
                .as_deref()
                .ok_or("missing evidence metadata")?,
        )
        .map_err(|e| e.to_string())?;
        let root = StoreAuthRoot::open(workspace_keys_dir(&options.workspace_path))
            .map_err(|error| error.to_string())?;
        ensure(
            stored_source_commitment_matches(&root, &before.evidence[0], &original),
            "stored private proof describes original complete source",
        )?;
        ensure_equal(
            &metadata["cassSource"]["schema"],
            &json!("ee.cass.source.v2"),
            "private source schema",
        )?;
        db.close().map_err(|e| e.to_string())?;

        let valid = json!({"type": "assistant", "content": "quartzcontinuationproof build and release checks passed."}).to_string();
        write_history_cass_fixture(
            &binary,
            &options.workspace_path,
            &[("history", &changed), ("later", &valid)],
        )?;
        let mut later_snapshot = None;
        for attempt in 0..2 {
            let report = import_cass_sessions(&client, &options).map_err(|e| e.to_string())?;
            ensure_equal(
                &report.status.as_str(),
                &"completed_with_refusals",
                "history refusal remains visible",
            )?;
            ensure_equal(
                &report.sessions_imported,
                &u32::from(attempt == 0),
                "later session imported once",
            )?;
            ensure_equal(
                &report.spans_imported,
                &u32::from(attempt == 0),
                "later evidence imported once",
            )?;
            ensure_equal(
                &report.sessions[0].status,
                &ImportSessionStatus::Refused(CassHistoryRefusal::Changed),
                "changed raw secret is refused",
            )?;
            ensure_equal(
                &report.data_json()["sessions"][0]["refusalCode"],
                &json!("cass_refresh_history_changed"),
                "machine-readable refusal",
            )?;
            ensure(
                report.history_degradation().is_some(),
                "partial progress carries a degradation",
            )?;
            ensure_equal(
                &report.sessions[1].status,
                &if attempt == 0 {
                    ImportSessionStatus::Imported
                } else {
                    ImportSessionStatus::Skipped
                },
                "unaffected later session processed",
            )?;
            for token in [&original_token, &changed_token] {
                ensure(
                    !report.data_json().to_string().contains(token),
                    "report omits raw secret",
                )?;
                ensure(
                    !report.human_summary().contains(token),
                    "human refusal omits raw secret",
                )?;
            }
            let db = DbConnection::open_file(database).map_err(|e| e.to_string())?;
            ensure_equal(
                &report.ledger_id,
                &initial.ledger_id,
                "history refusal retains the original import ledger identity",
            )?;
            ensure_history_refusal_ledger(
                &db,
                &report,
                (2, 2),
                attempt + 2,
                &[
                    &original_token,
                    &changed_token,
                    &source_path.to_string_lossy(),
                ],
            )?;
            ensure_equal(
                &imported_history_snapshot(&db, &workspace_id, &session_id)?,
                &before,
                "refusal preserves session, rows, audits and jobs",
            )?;
            let later_id = stable_session_id(
                &workspace_id,
                &options.workspace_path.join("later.jsonl").to_string_lossy(),
            );
            let observed = imported_history_snapshot(&db, &workspace_id, &later_id)?;
            ensure_equal(&observed.evidence.len(), &1, "later evidence is durable")?;
            ensure(
                observed.evidence[0]
                    .is_search_admitted_for_session(&workspace_id, &observed.session),
                "later evidence remains admitted",
            )?;
            if let Some(previous) = &later_snapshot {
                ensure_equal(&observed, previous, "retry leaves later history unchanged")?;
            } else {
                later_snapshot = Some(observed);
            }
            ensure_equal(
                &db.count_table_rows("sessions").map_err(|e| e.to_string())?,
                &2,
                "no duplicate sessions",
            )?;
            ensure_equal(
                &db.count_table_rows("evidence_spans")
                    .map_err(|e| e.to_string())?,
                &2,
                "no duplicate evidence",
            )?;
            db.close().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn import_preserves_unverifiable_v017_redacted_and_truncated_history_while_importing_later_sessions()
    -> TestResult {
        let (binary, client, options) = history_import_fixture("history-v017-unverifiable")?;
        let token = format!("ghp_{}", "Q".repeat(36));
        // v0.17.0's policy/ingestion.rs screened these original JSON bytes
        // without decoding Unicode; the redactor replaced only the bearer.
        let encoded = format!(
            "{{\"type\":\"assistant\",\"content\":\"Build passed. \\u0043ase label-{token}\"}}"
        );
        let old_encoded = encoded.replace(&token, "[REDACTED:github_token]");
        // v0.17.0's cass/ingestion.rs fell back to a 64 KiB raw prefix for
        // unsupported structured input. The current policy withholds the
        // complete record instead. The missing tail cannot be authenticated.
        let oversized =
            json!({"type": "future_record", "content": "Build observation. ".repeat(5000)})
                .to_string();
        let old_oversized = truncate_excerpt(&oversized, ingestion::MAX_EXCERPT_BYTES);
        let valid = json!({"type": "assistant", "content": "quartzupgradeproof release verification passed."}).to_string();
        let discovered = write_history_cass_fixture(
            &binary,
            &options.workspace_path,
            &[
                ("old-encoded", &encoded),
                ("old-oversized", &oversized),
                ("later", &valid),
            ],
        )?;
        let database = options
            .database_path
            .as_deref()
            .ok_or("missing database path")?;
        let db = DbConnection::open_file(database).map_err(|e| e.to_string())?;
        db.migrate().map_err(|e| e.to_string())?;
        let workspace_id =
            ensure_workspace(&db, &options.workspace_path).map_err(|e| e.to_string())?;
        let mut historical = Vec::new();
        for (index, (raw, old_excerpt, classes)) in [
            (
                encoded.as_str(),
                old_encoded.as_str(),
                vec!["github_token".to_owned()],
            ),
            (oversized.as_str(), old_oversized.as_str(), Vec::new()),
        ]
        .into_iter()
        .enumerate()
        {
            let source = &discovered[index];
            let session_id = stable_session_id(&workspace_id, &source.source_path);
            db.insert_session(&session_id, &session_input(&workspace_id, source))
                .map_err(|e| e.to_string())?;
            let mut legacy_span =
                parse_view_line_value(&json!({"line": 1, "content": raw}), &source.source_path)
                    .map_err(|e| e.to_string())?;
            ensure(
                legacy_span.excerpt != old_excerpt,
                "fixture must cross an actual screening representation change",
            )?;
            legacy_span.excerpt = old_excerpt.to_owned();
            legacy_span.content_hash =
                format!("blake3:{}", blake3::hash(old_excerpt.as_bytes()).to_hex());
            legacy_span.redacted = !classes.is_empty();
            legacy_span.redacted_reasons = classes;
            let mut input = evidence_input(&workspace_id, &session_id, &legacy_span);
            // Recreate exactly the pre-source-commitment input metadata. Do
            // not label a current digest as one observed by the old importer.
            let mut metadata: JsonValue = serde_json::from_str(
                input
                    .metadata_json
                    .as_deref()
                    .ok_or("missing fixture metadata")?,
            )
            .map_err(|e| e.to_string())?;
            metadata
                .as_object_mut()
                .ok_or("metadata is not an object")?
                .remove("cassSource");
            input.metadata_json = Some(metadata.to_string());
            let evidence_id = stable_evidence_id(&session_id, &legacy_span.cass_span_id);
            db.insert_evidence_span(&evidence_id, &input)
                .map_err(|e| e.to_string())?;
            if legacy_span.redacted {
                db.insert_audit(
                    &stable_cass_redaction_audit_id(&evidence_id),
                    &cass_redaction_audit_input(
                        &workspace_id,
                        &session_id,
                        &evidence_id,
                        &legacy_span,
                    ),
                )
                .map_err(|e| e.to_string())?;
            }
            let job_id = stable_search_index_job_id(&workspace_id, &session_id);
            db.insert_search_index_job(
                &job_id,
                &search_index_job_input(&workspace_id, &session_id),
            )
            .map_err(|e| e.to_string())?;
            let before = imported_history_snapshot(&db, &workspace_id, &session_id)?;
            ensure_equal(
                &before.evidence[0].excerpt.as_str(),
                &old_excerpt,
                "fixture retains the v0.17 excerpt bytes",
            )?;
            let stored_metadata: JsonValue = serde_json::from_str(
                before.evidence[0]
                    .metadata_json
                    .as_deref()
                    .ok_or("missing legacy metadata")?,
            )
            .map_err(|e| e.to_string())?;
            ensure(
                stored_metadata.get("cassSource").is_none(),
                "historical provenance has no fabricated source commitment",
            )?;
            historical.push(before);
        }
        db.close().map_err(|e| e.to_string())?;

        let mut later_snapshot = None;
        for attempt in 0..2 {
            let report = import_cass_sessions(&client, &options).map_err(|e| e.to_string())?;
            ensure_equal(
                &report.status.as_str(),
                &"completed_with_refusals",
                "legacy uncertainty is explicit",
            )?;
            ensure_equal(
                &report.sessions_imported,
                &u32::from(attempt == 0),
                "later session imported exactly once",
            )?;
            ensure_equal(
                &report.spans_imported,
                &u32::from(attempt == 0),
                "later evidence imported exactly once",
            )?;
            for index in 0..2 {
                ensure_equal(
                    &report.sessions[index].status,
                    &ImportSessionStatus::Refused(CassHistoryRefusal::Unverifiable),
                    "lossy legacy evidence cannot prove complete source equality",
                )?;
                ensure_equal(
                    &report.data_json()["sessions"][index]["refusalCode"],
                    &json!("cass_refresh_history_unverifiable"),
                    "legacy refusal code",
                )?;
            }
            ensure_equal(
                &report.sessions[2].status,
                &if attempt == 0 {
                    ImportSessionStatus::Imported
                } else {
                    ImportSessionStatus::Skipped
                },
                "unaffected later session processed",
            )?;
            ensure(
                report.history_degradation().is_some(),
                "legacy refusal carries degradation",
            )?;
            ensure(
                !report.data_json().to_string().contains(&token),
                "upgrade report omits source token",
            )?;
            let db = DbConnection::open_file(database).map_err(|e| e.to_string())?;
            ensure_history_refusal_ledger(
                &db,
                &report,
                (1, 1),
                attempt + 1,
                &[
                    &token,
                    &encoded,
                    &oversized,
                    &discovered[0].source_path,
                    &discovered[1].source_path,
                ],
            )?;
            for before in &historical {
                ensure_equal(
                    &imported_history_snapshot(&db, &workspace_id, &before.session.id)?,
                    before,
                    "upgrade refusal preserves every historical field and audit",
                )?;
            }
            let later_id = stable_session_id(&workspace_id, &discovered[2].source_path);
            let observed = imported_history_snapshot(&db, &workspace_id, &later_id)?;
            ensure_equal(
                &observed.evidence.len(),
                &1,
                "unaffected evidence persisted",
            )?;
            ensure(
                observed.evidence[0]
                    .is_search_admitted_for_session(&workspace_id, &observed.session),
                "unaffected evidence remains searchable",
            )?;
            if let Some(previous) = &later_snapshot {
                ensure_equal(
                    &observed,
                    previous,
                    "retry preserves later imported history",
                )?;
            } else {
                later_snapshot = Some(observed);
            }
            ensure(
                db.list_audit_by_action("cass.evidence.screening_reconciled", None)
                    .map_err(|e| e.to_string())?
                    .is_empty(),
                "unproven source never receives a reconciliation audit",
            )?;
            ensure_equal(
                &db.count_table_rows("sessions").map_err(|e| e.to_string())?,
                &3,
                "upgrade creates no duplicate sessions",
            )?;
            ensure_equal(
                &db.count_table_rows("evidence_spans")
                    .map_err(|e| e.to_string())?,
                &3,
                "upgrade creates no duplicate evidence",
            )?;
            db.close().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
