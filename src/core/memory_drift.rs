//! Provenance snapshots and explicit audited maintenance for memory drift.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{Deserialize, Serialize};

#[cfg(test)]
use super::workspace::stable_workspace_id;
use crate::db::{
    DbConnection, DbError, PackLedgerStatus, ParsedPackLedger, StoredMemory, StoredPackRecord,
    parse_stored_pack_ledger,
};
use crate::models::memory_anchor::MemoryAnchorFreshnessTransition;
use crate::models::{
    DomainError, ExtractedAnchorSurface, MemoryAnchorFreshnessState, MemoryAnchorKind,
    MemoryAnchorSource, StoredMemoryAnchor, extract_memory_anchor_surfaces,
};

#[path = "memory_drift_git.rs"]
mod maintenance_git;

pub const MEMORY_DRIFT_SNAPSHOT_SCHEMA_V1: &str = "ee.memory_drift.snapshot.v1";
pub const MEMORY_DRIFT_QUEUE_SCHEMA_V1: &str = "ee.memory_drift.queue.v1";
pub const MEMORY_DRIFT_REPORT_SCHEMA_V1: &str = "ee.memory_drift.report.v1";
pub const MEMORY_DRIFT_SUPPORT_SUMMARY_SCHEMA_V1: &str =
    "ee.support_bundle.memory_drift_summary.v1";
pub const DEFAULT_MEMORY_DRIFT_SOURCE_WINDOW_BYTES: usize = 4096;
pub const MAX_MEMORY_DRIFT_SUPPORT_SUMMARY_ITEMS: usize = 8;
/// Fixed claim-authority horizon for persisted pack selections.
///
/// A selection exactly seven days old remains in scope. Only selections
/// strictly older than this horizon are excluded from claim authority.
pub const RECENT_PACK_MEMORY_DRIFT_HORIZON_DAYS: i64 = 7;
/// Maximum pack-record/ledger selection units inspected for one claim-authority report.
/// Reaching this cap emits an unverifiable finding instead of silently
/// treating an incomplete scan as authoritative.
pub const RECENT_PACK_MEMORY_DRIFT_SCAN_CAP: u32 = 10_000;
pub const MEMORY_FRESHNESS_SWEEP_SCHEMA_V1: &str = "ee.steward.freshness_sweep.v1";
const FRESHNESS_SWEEP_MAX_ANCHORS_PER_MEMORY: usize = 256;
const FRESHNESS_SWEEP_MAX_SOURCE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryDriftAnchorKind {
    FilePath,
    Symbol,
    LineSpanHash,
    CommandHash,
    SchemaId,
    BeadId,
    CommitHash,
    SessionFragmentHash,
}

impl MemoryDriftAnchorKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::FilePath => "file_path",
            Self::Symbol => "symbol",
            Self::LineSpanHash => "line_span_hash",
            Self::CommandHash => "command_hash",
            Self::SchemaId => "schema_id",
            Self::BeadId => "bead_id",
            Self::CommitHash => "commit_hash",
            Self::SessionFragmentHash => "session_fragment_hash",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryDriftAnchorStatus {
    Captured,
    MissingSource,
    BinarySource,
    TooLarge,
    Unavailable,
    Redacted,
}

impl MemoryDriftAnchorStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Captured => "captured",
            Self::MissingSource => "missing_source",
            Self::BinarySource => "binary_source",
            Self::TooLarge => "too_large",
            Self::Unavailable => "unavailable",
            Self::Redacted => "redacted",
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryDriftSnapshotRedactionStatus {
    RedactionSafe,
    Redacted,
    Mixed,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftSourceWindow {
    pub start_byte: u64,
    pub end_byte: u64,
    pub byte_len: u64,
    pub truncated: bool,
}

impl MemoryDriftSourceWindow {
    #[must_use]
    pub fn new(start_byte: usize, end_byte: usize, total_byte_len: usize) -> Self {
        Self {
            start_byte: start_byte as u64,
            end_byte: end_byte as u64,
            byte_len: total_byte_len as u64,
            truncated: end_byte < total_byte_len,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftWindowDigest {
    pub content_hash: String,
    pub source_window: MemoryDriftSourceWindow,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftFreshness {
    pub observed_at: Option<String>,
    pub source_modified_at: Option<String>,
    pub source_byte_len: Option<u64>,
    pub unavailable_reason: Option<String>,
}

impl MemoryDriftFreshness {
    #[must_use]
    pub fn observed(observed_at: Option<&str>) -> Self {
        Self {
            observed_at: normalized_non_empty(observed_at),
            source_modified_at: None,
            source_byte_len: None,
            unavailable_reason: None,
        }
    }

    #[must_use]
    pub fn for_source(
        observed_at: Option<&str>,
        source_modified_at: Option<&str>,
        source_byte_len: usize,
    ) -> Self {
        Self {
            observed_at: normalized_non_empty(observed_at),
            source_modified_at: normalized_non_empty(source_modified_at),
            source_byte_len: Some(source_byte_len as u64),
            unavailable_reason: None,
        }
    }

    #[must_use]
    pub fn unavailable(observed_at: Option<&str>, reason: &str) -> Self {
        Self {
            observed_at: normalized_non_empty(observed_at),
            source_modified_at: None,
            source_byte_len: None,
            unavailable_reason: normalized_non_empty(Some(reason)),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftAnchor {
    pub kind: MemoryDriftAnchorKind,
    pub label: String,
    pub status: MemoryDriftAnchorStatus,
    pub content_hash: Option<String>,
    pub metadata_hash: String,
    pub source_window: Option<MemoryDriftSourceWindow>,
    pub freshness: MemoryDriftFreshness,
    pub metadata: BTreeMap<String, String>,
}

impl MemoryDriftAnchor {
    #[must_use]
    pub fn new(
        kind: MemoryDriftAnchorKind,
        label: &str,
        status: MemoryDriftAnchorStatus,
        content_hash: Option<String>,
        source_window: Option<MemoryDriftSourceWindow>,
        freshness: MemoryDriftFreshness,
        metadata: BTreeMap<String, String>,
    ) -> Self {
        let label = normalized_non_empty(Some(label)).unwrap_or_else(|| "unknown".to_owned());
        let metadata_hash =
            memory_drift_metadata_hash(kind, &label, status, &source_window, &freshness, &metadata);
        Self {
            kind,
            label,
            status,
            content_hash,
            metadata_hash,
            source_window,
            freshness,
            metadata,
        }
    }

    #[must_use]
    pub fn identifier(kind: MemoryDriftAnchorKind, value: &str, observed_at: Option<&str>) -> Self {
        let label = redacted_anchor_label(kind, value);
        let value_hash = memory_drift_content_hash(value.as_bytes());
        let mut metadata = BTreeMap::new();
        metadata.insert("valueHash".to_owned(), value_hash.clone());
        Self::new(
            kind,
            &label,
            MemoryDriftAnchorStatus::Captured,
            Some(value_hash),
            None,
            MemoryDriftFreshness::observed(observed_at),
            metadata,
        )
    }

    #[must_use]
    pub fn source_bytes(
        path: &Path,
        bytes: &[u8],
        max_window_bytes: usize,
        observed_at: Option<&str>,
        source_modified_at: Option<&str>,
    ) -> Self {
        let digest = hash_bounded_source_window(bytes, max_window_bytes);
        let status = classify_source_bytes(bytes, max_window_bytes);
        let mut freshness =
            MemoryDriftFreshness::for_source(observed_at, source_modified_at, bytes.len());
        if status != MemoryDriftAnchorStatus::Captured {
            freshness.unavailable_reason = Some(status.as_str().to_owned());
        }

        let mut metadata = BTreeMap::new();
        metadata.insert("pathHash".to_owned(), memory_drift_path_hash(path));
        metadata.insert("sourceKind".to_owned(), "file_path".to_owned());

        Self::new(
            MemoryDriftAnchorKind::FilePath,
            &redacted_path_label(path),
            status,
            Some(digest.content_hash),
            Some(digest.source_window),
            freshness,
            metadata,
        )
    }

    #[must_use]
    pub fn missing_file(path: &Path, reason: &str, observed_at: Option<&str>) -> Self {
        let mut metadata = BTreeMap::new();
        metadata.insert("pathHash".to_owned(), memory_drift_path_hash(path));
        metadata.insert("sourceKind".to_owned(), "file_path".to_owned());
        Self::new(
            MemoryDriftAnchorKind::FilePath,
            &redacted_path_label(path),
            MemoryDriftAnchorStatus::MissingSource,
            None,
            None,
            MemoryDriftFreshness::unavailable(observed_at, reason),
            metadata,
        )
    }

    #[must_use]
    pub fn line_span(
        path: &Path,
        source: &str,
        start_line: usize,
        end_line: usize,
        max_window_bytes: usize,
        observed_at: Option<&str>,
    ) -> Self {
        let selected = select_line_span(source, start_line, end_line);
        let digest = hash_bounded_source_window(selected.as_bytes(), max_window_bytes);
        let normalized_start = start_line.max(1);
        let normalized_end = end_line.max(normalized_start);
        let mut metadata = BTreeMap::new();
        metadata.insert("lineEnd".to_owned(), normalized_end.to_string());
        metadata.insert("lineStart".to_owned(), normalized_start.to_string());
        metadata.insert("pathHash".to_owned(), memory_drift_path_hash(path));
        Self::new(
            MemoryDriftAnchorKind::LineSpanHash,
            &format!(
                "{}:{normalized_start}-{normalized_end}",
                redacted_path_label(path)
            ),
            MemoryDriftAnchorStatus::Captured,
            Some(digest.content_hash),
            Some(digest.source_window),
            MemoryDriftFreshness::for_source(observed_at, None, selected.len()),
            metadata,
        )
    }

    fn sort_key(&self) -> String {
        format!(
            "{}|{}|{}|{}",
            self.kind.as_str(),
            self.label,
            self.status.as_str(),
            self.metadata_hash
        )
    }

    fn identity_key(&self) -> String {
        format!("{}|{}", self.kind.as_str(), self.label)
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftDegradation {
    pub code: String,
    pub severity: String,
    pub message: String,
}

impl MemoryDriftDegradation {
    #[must_use]
    pub fn new(code: &str, severity: &str, message: &str) -> Self {
        Self {
            code: code.to_owned(),
            severity: severity.to_owned(),
            message: message.to_owned(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftSnapshot {
    pub schema: String,
    pub memory_id: String,
    pub workspace_id: Option<String>,
    pub captured_at: Option<String>,
    pub redaction_status: MemoryDriftSnapshotRedactionStatus,
    pub source_window_bytes: usize,
    pub anchors: Vec<MemoryDriftAnchor>,
    pub degraded: Vec<MemoryDriftDegradation>,
}

impl MemoryDriftSnapshot {
    #[must_use]
    pub fn new(
        memory_id: &str,
        workspace_id: Option<&str>,
        captured_at: Option<&str>,
        source_window_bytes: usize,
        anchors: Vec<MemoryDriftAnchor>,
    ) -> Self {
        let mut snapshot = Self {
            schema: MEMORY_DRIFT_SNAPSHOT_SCHEMA_V1.to_owned(),
            memory_id: memory_id.to_owned(),
            workspace_id: normalized_non_empty(workspace_id),
            captured_at: normalized_non_empty(captured_at),
            redaction_status: MemoryDriftSnapshotRedactionStatus::RedactionSafe,
            source_window_bytes,
            anchors,
            degraded: Vec::new(),
        };
        snapshot.sort_anchors();
        snapshot
    }

    #[must_use]
    pub fn with_degraded(mut self, degraded: Vec<MemoryDriftDegradation>) -> Self {
        self.degraded = degraded;
        self
    }

    #[must_use]
    pub fn volatile_scrubbed(&self) -> Self {
        let mut scrubbed = self.clone();
        scrubbed.captured_at = None;
        for anchor in &mut scrubbed.anchors {
            anchor.freshness.observed_at = None;
            anchor.freshness.source_modified_at = None;
            anchor.metadata_hash = memory_drift_metadata_hash(
                anchor.kind,
                &anchor.label,
                anchor.status,
                &anchor.source_window,
                &anchor.freshness,
                &anchor.metadata,
            );
        }
        scrubbed
    }

    pub fn stable_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    fn sort_anchors(&mut self) {
        self.anchors.sort_by_key(MemoryDriftAnchor::sort_key);
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryDriftStatus {
    Current,
    Changed,
    MissingSource,
    StaleAnchor,
    Unverifiable,
    Suppressed,
}

impl MemoryDriftStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Changed => "changed",
            Self::MissingSource => "missing_source",
            Self::StaleAnchor => "stale_anchor",
            Self::Unverifiable => "unverifiable",
            Self::Suppressed => "suppressed",
        }
    }

    pub const fn severity_rank(self) -> u8 {
        match self {
            Self::Suppressed | Self::Current => 0,
            Self::StaleAnchor => 1,
            Self::Unverifiable => 2,
            Self::Changed => 3,
            Self::MissingSource => 4,
        }
    }

    #[must_use]
    pub const fn report_severity(self) -> &'static str {
        match self {
            Self::Current | Self::Suppressed => "info",
            Self::StaleAnchor => "low",
            Self::Unverifiable => "medium",
            Self::Changed => "medium",
            Self::MissingSource => "high",
        }
    }

    #[must_use]
    pub const fn default_reason(self) -> &'static str {
        match self {
            Self::Current => "source_evidence_current",
            Self::Changed => "source_evidence_changed",
            Self::MissingSource => "source_missing",
            Self::StaleAnchor => "anchor_stale",
            Self::Unverifiable => "source_unverifiable",
            Self::Suppressed => "suppressed_by_policy",
        }
    }

    #[must_use]
    pub const fn degraded_code(self) -> Option<&'static str> {
        match self {
            Self::Current | Self::Suppressed => None,
            Self::Changed => Some("memory_drift_source_changed"),
            Self::StaleAnchor => Some("memory_drift_source_changed"),
            Self::MissingSource => Some("memory_drift_source_missing"),
            Self::Unverifiable => Some("memory_drift_source_unverifiable"),
        }
    }

    const fn base_score_micros(self) -> u64 {
        match self {
            Self::Suppressed | Self::Current => 0,
            Self::StaleAnchor => 250_000,
            Self::Unverifiable => 350_000,
            Self::Changed => 550_000,
            Self::MissingSource => 700_000,
        }
    }
}

#[must_use]
pub const fn memory_drift_freshness_label(status: MemoryDriftStatus) -> &'static str {
    match status {
        MemoryDriftStatus::Current => "fresh",
        MemoryDriftStatus::Changed | MemoryDriftStatus::StaleAnchor => "drifted",
        MemoryDriftStatus::MissingSource => "missing",
        MemoryDriftStatus::Unverifiable => "unknown",
        MemoryDriftStatus::Suppressed => "suppressed",
    }
}

/// Map a drift observation to the freshness state an anchored memory should
/// hold once that drift is applied.
///
/// Conservatism rule (ADR 0056, part B): only a resolved symbol's content
/// change (`Changed`), exact disappearance (`MissingSource`), or already-stale
/// anchor (`StaleAnchor`) becomes `Stale`. An `Unverifiable` result — including
/// refactor ambiguity such as a rename/move that `src/core/symbol_graph.rs`
/// could not resolve exactly — is only `Suspect` (advisory), never silently
/// `Stale`. `Current` and `Suppressed` keep the anchor `Current`.
#[must_use]
pub const fn freshness_state_for_drift(status: MemoryDriftStatus) -> MemoryAnchorFreshnessState {
    match status {
        MemoryDriftStatus::Current | MemoryDriftStatus::Suppressed => {
            MemoryAnchorFreshnessState::Current
        }
        MemoryDriftStatus::Unverifiable => MemoryAnchorFreshnessState::Suspect,
        MemoryDriftStatus::Changed
        | MemoryDriftStatus::MissingSource
        | MemoryDriftStatus::StaleAnchor => MemoryAnchorFreshnessState::Stale,
    }
}

/// Build the audited `memory.freshness_transition` row for an anchor whose
/// bounded drift check produced `status`.
///
/// Returns `None` when the resulting freshness state equals `previous_state`
/// (no transition to record). The drift `status` itself is produced upstream by
/// the symbol-graph-backed resolution (`src/core/symbol_graph.rs`); this bridges
/// that resolution to the durable, redaction-safe audit model. `file_line`
/// carries the live symbol location when it resolved, and stays `None` under
/// ambiguity.
#[must_use]
pub fn freshness_transition_for_drift(
    anchor: &StoredMemoryAnchor,
    status: MemoryDriftStatus,
    previous_state: MemoryAnchorFreshnessState,
    file_line: Option<String>,
    detected_at: impl Into<String>,
) -> Option<MemoryAnchorFreshnessTransition> {
    let new_state = freshness_state_for_drift(status);
    if new_state == previous_state {
        return None;
    }
    Some(MemoryAnchorFreshnessTransition {
        memory_id: anchor.memory_id.clone(),
        anchor_kind: anchor.anchor_kind,
        anchor_value_hash: anchor.anchor_value_hash.clone(),
        previous_state,
        new_state,
        drift_code: status.degraded_code().map(str::to_owned),
        file_line,
        reason: status.default_reason().to_owned(),
        automatic: true,
        detected_at: detected_at.into(),
    })
}

/// One explicit, resumable maintenance page. The page counts examined memory
/// rows; source bytes are read only for paths changed since their own capture.
pub(crate) struct FreshnessSweepOptions<'a> {
    pub workspace_path: &'a Path,
    pub database_path: &'a Path,
    pub after_memory: Option<&'a str>,
    pub limit: usize,
    pub apply: bool,
    pub actor: Option<&'a str>,
}

fn freshness_sweep_db_error(message: &str) -> DbError {
    DbError::MalformedRow {
        operation: crate::db::DbOperation::Query,
        message: message.to_owned(),
    }
}

fn freshness_sweep_storage(_: DbError) -> DomainError {
    DomainError::Storage {
        message: "Code freshness maintenance could not complete; no freshness transitions were committed."
            .to_owned(),
        repair: Some("Run ee doctor --json, then retry the same freshness_sweep page.".to_owned()),
    }
}

/// Return `None` on cooperative cancellation. Every transition and its audit
/// commit together, so cancellation never publishes a partial page.
pub(crate) fn sweep_memory_freshness(
    options: &FreshnessSweepOptions<'_>,
    should_stop: impl Fn() -> bool,
) -> Result<Option<serde_json::Value>, DomainError> {
    if options.limit == 0
        || options.limit > 10_000
        || options
            .after_memory
            .is_some_and(|id| id.parse::<crate::models::MemoryId>().is_err())
    {
        return Err(DomainError::Usage {
            message: "Freshness maintenance requires --item-limit between 1 and 10000 and a complete --after-memory ID."
                .to_owned(),
            repair: Some("Use nextAfter from the preceding freshness_sweep result.".to_owned()),
        });
    }
    if should_stop() {
        return Ok(None);
    }
    super::ensure_addressed_database_exists(options.database_path)?;
    let reader = DbConnection::open_file_read_only(options.database_path)
        .map_err(freshness_sweep_storage)?;
    let workspace = super::workspace::addressed_workspace_row(
        &reader,
        options.workspace_path,
        options.database_path,
    )?
    .ok_or_else(|| DomainError::Usage {
        message: "Freshness maintenance requires the workspace registered in the addressed store."
            .to_owned(),
        repair: Some(
            "Run `ee init --workspace <path>` or pass an initialized store to `ee job run freshness_sweep --workspace <path> --database <path> --json`."
                .to_owned(),
        ),
    })?
    .id;
    let required_schema = if options.apply {
        crate::db::V136_REVALIDATE_CANDIDATE_TYPE.version()
    } else {
        123
    };
    if reader
        .schema_version()
        .map_err(freshness_sweep_storage)?
        .unwrap_or(0)
        < required_schema
    {
        return Err(DomainError::MigrationRequired {
            message: "Freshness maintenance requires the current memory lifecycle schema."
                .to_owned(),
            repair: Some("ee migrate run --workspace .".to_owned()),
        });
    }
    let git = GitDriftProbe::for_maintenance(options.workspace_path);
    let head = git.current_commit().ok_or_else(|| DomainError::Usage {
        message: "Freshness maintenance requires a Git workspace with a readable HEAD.".to_owned(),
        repair: Some("Select the repository containing the anchored source files.".to_owned()),
    })?;
    let db = if options.apply {
        reader.close().map_err(freshness_sweep_storage)?;
        DbConnection::open_file(options.database_path).map_err(freshness_sweep_storage)?
    } else {
        reader
    };
    let cancelled = Cell::new(false);
    let checkpoint = || -> Result<(), DbError> {
        if should_stop() {
            cancelled.set(true);
            return Err(freshness_sweep_db_error(
                "Freshness sweep cancelled before commit.",
            ));
        }
        Ok(())
    };
    let run = || -> Result<serde_json::Value, DbError> {
        checkpoint()?;
        let current_workspace = super::workspace::addressed_workspace_row(
            &db,
            options.workspace_path,
            options.database_path,
        )
        .map_err(|_| freshness_sweep_db_error("Workspace binding is unavailable."))?;
        if current_workspace.as_ref().map(|row| row.id.as_str()) != Some(workspace.as_str()) {
            return Err(freshness_sweep_db_error(
                "Workspace binding changed during freshness maintenance.",
            ));
        }
        let mut ids =
            db.memory_freshness_page(&workspace, options.after_memory, options.limit + 1)?;
        let more = ids.len() > options.limit;
        ids.truncate(options.limit);
        let next_after = if more { ids.last().cloned() } else { None };
        let detected_at = Utc::now().to_rfc3339();
        let mut checked = 0_usize;
        let mut skipped = Vec::new();
        let mut transitions = Vec::new();
        let mut queued_index_jobs = 0_usize;
        let mut planned_revalidate_candidates = 0_usize;
        let mut revalidate_candidate_ids = Vec::new();
        for id in &ids {
            checkpoint()?;
            let memory = db
                .get_memory(id)?
                .ok_or_else(|| freshness_sweep_db_error("Freshness candidate disappeared."))?;
            if memory.workspace_id != workspace || !super::anchors::eligible(&db, &memory)? {
                skipped.push(serde_json::json!({"memoryId": id, "reason": "source_not_eligible"}));
                continue;
            }
            let anchors = db.list_memory_anchors(id)?;
            if anchors.len() > FRESHNESS_SWEEP_MAX_ANCHORS_PER_MEMORY {
                skipped
                    .push(serde_json::json!({"memoryId": id, "reason": "anchor_limit_exceeded"}));
                continue;
            }
            let sources = db.list_memory_code_anchor_sources(id)?;
            let locators = normalized_code_anchor_values(&memory, &sources);
            let bindings = bound_anchor_provenance(&memory, &sources);
            let mut memory_changed = false;
            let mut memory_transitions = Vec::new();
            for anchor in anchors
                .iter()
                .filter(|anchor| anchor.anchor_kind == MemoryAnchorKind::Path)
            {
                checkpoint()?;
                // A binding can be attached long after its memory was created.
                // Only that anchor's own capture may authorize a durable stale
                // transition; the memory's older Git URI is not its baseline.
                let captured_commit = anchor_capture_commit(anchor, &bindings, None);
                let locator = locators.get(&(anchor.anchor_kind, anchor.anchor_value_hash.clone()));
                let observed = match locator {
                    None => observed_path_anchor_status(
                        MemoryDriftStatus::Unverifiable,
                        "code_anchor_locator_unavailable",
                    ),
                    Some(path) => match git
                        .path_change_since(captured_commit.as_deref().unwrap_or(&head), path)
                    {
                        GitPathChange::Unchanged
                            if captured_commit.as_deref().is_some_and(|commit| {
                                git.git_output(&["cat-file", "-t", &format!("{commit}:./{path}")])
                                    .is_some_and(|kind| kind.trim() == "blob")
                            }) =>
                        {
                            continue;
                        }
                        GitPathChange::Unchanged => observed_path_anchor_status(
                            MemoryDriftStatus::Unverifiable,
                            "code_anchor_capture_unavailable",
                        ),
                        GitPathChange::Moved => observed_path_anchor_status(
                            MemoryDriftStatus::Unverifiable,
                            "code_anchor_move_unresolved",
                        ),
                        GitPathChange::Unverifiable => observed_path_anchor_status(
                            MemoryDriftStatus::Unverifiable,
                            "code_anchor_diff_unavailable",
                        ),
                        GitPathChange::Removed if git.has_untracked_paths() != Some(false) => {
                            // Git cannot identify an unstaged move into an untracked file.
                            observed_path_anchor_status(
                                MemoryDriftStatus::Unverifiable,
                                "code_anchor_move_or_delete_unresolved",
                            )
                        }
                        GitPathChange::Modified | GitPathChange::Removed => {
                            if captured_commit.is_none() {
                                observed_path_anchor_status(
                                    MemoryDriftStatus::Unverifiable,
                                    "code_anchor_capture_unavailable",
                                )
                            } else {
                                observe_path_anchor_freshness_with_limit(
                                    &git,
                                    path,
                                    Some(&anchor.updated_at),
                                    captured_commit.as_deref(),
                                    Some(FRESHNESS_SWEEP_MAX_SOURCE_BYTES),
                                )
                            }
                        }
                    },
                };
                checked += 1;
                if observed.freshness_state.rank() <= anchor.freshness_state.rank() {
                    continue;
                }
                let Some(mut transition) = freshness_transition_for_drift(
                    anchor,
                    observed.status,
                    anchor.freshness_state,
                    None,
                    &detected_at,
                ) else {
                    continue;
                };
                transition.reason = observed.reason.to_owned();
                let audit_id = if options.apply {
                    checkpoint()?;
                    if !db.degrade_memory_anchor_freshness(
                        &workspace,
                        anchor,
                        transition.new_state,
                    )? {
                        return Err(freshness_sweep_db_error(
                            "Freshness authority changed during maintenance.",
                        ));
                    }
                    memory_changed = true;
                    Some(db.insert_memory_freshness_transition_audit(
                        &workspace,
                        options.actor,
                        &transition,
                    )?)
                } else {
                    None
                };
                let details: serde_json::Value =
                    serde_json::from_str(&transition.audit_details_json()).map_err(|_| {
                        freshness_sweep_db_error("Freshness transition could not be encoded.")
                    })?;
                memory_transitions.push((transition.new_state, transition.reason.clone()));
                transitions.push(serde_json::json!({"transition": details, "auditId": audit_id}));
            }
            if !memory_transitions.is_empty() {
                let has_active_revalidate = db
                    .list_curation_candidates(
                        &workspace,
                        Some(crate::curate::CandidateType::Revalidate.as_str()),
                        None,
                        Some(id),
                    )?
                    .into_iter()
                    .any(|candidate| matches!(candidate.status.as_str(), "pending" | "approved"));
                if !has_active_revalidate {
                    planned_revalidate_candidates += 1;
                    if memory_changed {
                        checkpoint()?;
                        let worst_state = memory_transitions
                            .iter()
                            .map(|(state, _)| *state)
                            .max_by_key(|state| state.rank())
                            .unwrap_or(MemoryAnchorFreshnessState::Suspect);
                        let unique_reasons: BTreeSet<&str> = memory_transitions
                            .iter()
                            .map(|(_, reason)| reason.as_str())
                            .collect();
                        let reasons_summary = unique_reasons
                            .iter()
                            .copied()
                            .collect::<Vec<_>>()
                            .join(", ");
                        let head_prefix = &head[..head.len().min(12)];
                        let candidate_id = format!(
                            "curate_{}",
                            crate::models::CandidateId::from_uuid(uuid::Uuid::now_v7())
                                .to_string()
                                .trim_start_matches("cand_")
                        );
                        let confidence = if worst_state == MemoryAnchorFreshnessState::Stale {
                            0.85_f32
                        } else {
                            0.65_f32
                        };
                        let reason = format!(
                            "Code anchor freshness degraded to {} ({}) across {} anchor(s); revalidation review queued.",
                            worst_state.as_str(),
                            reasons_summary,
                            memory_transitions.len(),
                        );
                        db.insert_curation_candidate(
                            &candidate_id,
                            &crate::db::CreateCurationCandidateInput {
                                workspace_id: workspace.clone(),
                                candidate_type: crate::curate::CandidateType::Revalidate
                                    .as_str()
                                    .to_owned(),
                                target_memory_id: Some(id.clone()),
                                proposed_content: None,
                                proposed_confidence: None,
                                proposed_trust_class: None,
                                source_type: crate::curate::CandidateSource::RuleEngine
                                    .as_str()
                                    .to_owned(),
                                source_id: Some(format!("freshness_sweep:{head_prefix}")),
                                reason,
                                confidence,
                                status: Some("pending".to_owned()),
                                created_at: Some(detected_at.clone()),
                                ttl_expires_at: None,
                                derivation_source_refs_json: None,
                                derivation_metadata_json: None,
                            },
                        )?;
                        let audit_id = crate::db::generate_audit_id();
                        let audit_details = serde_json::json!({
                            "schema": "ee.audit.freshness_revalidate_candidate_create.v1",
                            "candidateId": candidate_id,
                            "candidateType": crate::curate::CandidateType::Revalidate.as_str(),
                            "targetMemoryId": id,
                            "transitionCount": memory_transitions.len(),
                            "worstFreshnessState": worst_state.as_str(),
                            "reasons": unique_reasons.into_iter().collect::<Vec<_>>(),
                            "headCommitPrefix": head_prefix,
                        })
                        .to_string();
                        db.insert_audit(
                            &audit_id,
                            &crate::db::CreateAuditInput {
                                workspace_id: Some(workspace.clone()),
                                actor: options
                                    .actor
                                    .map(str::to_owned)
                                    .or_else(|| Some("ee-steward".to_owned())),
                                action: crate::db::audit_actions::CURATION_CANDIDATE_CREATE
                                    .to_owned(),
                                target_type: Some("curation_candidate".to_owned()),
                                target_id: Some(candidate_id.clone()),
                                details: Some(audit_details),
                            },
                        )?;
                        revalidate_candidate_ids.push(candidate_id);
                    }
                }
            }
            if memory_changed {
                checkpoint()?;
                let identity = crate::models::MemoryId::now().to_string();
                let job_id = format!("sidx_{}", identity.trim_start_matches("mem_"));
                db.insert_search_index_job(
                    &job_id,
                    &crate::db::CreateSearchIndexJobInput {
                        workspace_id: workspace.clone(),
                        job_type: crate::db::SearchIndexJobType::SingleDocument,
                        document_source: Some("memory".to_owned()),
                        document_id: Some(id.clone()),
                        documents_total: 1,
                    },
                )?;
                queued_index_jobs += 1;
            }
        }
        checkpoint()?;
        if GitDriftProbe::for_maintenance(options.workspace_path)
            .current_commit()
            .as_deref()
            != Some(head.as_str())
        {
            return Err(freshness_sweep_db_error(
                "Git HEAD changed during freshness maintenance; retry the page.",
            ));
        }
        checkpoint()?;
        Ok(serde_json::json!({
            "schema": MEMORY_FRESHNESS_SWEEP_SCHEMA_V1,
            "status": if options.apply { "applied" } else { "previewed" },
            "dryRun": !options.apply,
            "boundedToGitChanged": true,
            "scannedMemoryCount": ids.len(),
            "checkedAnchorCount": checked,
            "transitionCount": transitions.len(),
            "appliedTransitionCount": if options.apply { transitions.len() } else { 0 },
            "queuedIndexJobCount": queued_index_jobs,
            "plannedRevalidateCandidateCount": planned_revalidate_candidates,
            "proposedRevalidateCandidateCount": revalidate_candidate_ids.len(),
            "revalidateCandidateIds": revalidate_candidate_ids,
            "durableMutation": options.apply && !transitions.is_empty(),
            "nextAfter": next_after,
            "complete": !more && skipped.is_empty(),
            "skippedMemories": skipped,
            "transitions": transitions,
        }))
    };
    let result = if options.apply {
        db.with_transaction(run)
    } else {
        let snapshot = super::search::RevisionReadSnapshot::begin_or_borrow(&db)
            .map_err(freshness_sweep_storage)?;
        let result = run();
        if result.is_ok() {
            snapshot.finish().map_err(freshness_sweep_storage)?;
        }
        result
    };
    if cancelled.get() {
        Ok(None)
    } else {
        result.map(Some).map_err(freshness_sweep_storage)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftMemoryFactors {
    pub memory_id: String,
    pub importance: f64,
    pub trust_class: String,
    pub trust_score: f64,
    pub recent_pack_inclusions: u32,
    pub downstream_graph_refs: u32,
    pub days_since_validation: u32,
    pub suppressed: bool,
}

impl Default for MemoryDriftMemoryFactors {
    fn default() -> Self {
        Self {
            memory_id: String::new(),
            importance: 0.0,
            trust_class: "agent_assertion".to_owned(),
            trust_score: 0.0,
            recent_pack_inclusions: 0,
            downstream_graph_refs: 0,
            days_since_validation: 0,
            suppressed: false,
        }
    }
}

impl MemoryDriftMemoryFactors {
    #[must_use]
    pub fn new(memory_id: &str) -> Self {
        Self {
            memory_id: memory_id.to_owned(),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftAnchorComparison {
    pub anchor_label: String,
    pub anchor_kind: MemoryDriftAnchorKind,
    pub drift_status: MemoryDriftStatus,
    pub previous_content_hash: Option<String>,
    pub current_content_hash: Option<String>,
    pub previous_metadata_hash: String,
    pub current_metadata_hash: Option<String>,
    pub reason_codes: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftQueueItem {
    pub memory_id: String,
    pub drift_status: MemoryDriftStatus,
    pub priority_score: f64,
    pub priority_score_micros: u64,
    pub affected_anchor_count: usize,
    pub total_anchor_count: usize,
    pub change_magnitude: f64,
    pub factors: MemoryDriftMemoryFactors,
    pub reason_codes: Vec<String>,
    pub comparisons: Vec<MemoryDriftAnchorComparison>,
}

impl MemoryDriftQueueItem {
    fn sort_key(&self) -> (std::cmp::Reverse<u64>, String) {
        (
            std::cmp::Reverse(self.priority_score_micros),
            self.memory_id.clone(),
        )
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftQueue {
    pub schema: String,
    pub generated_at: Option<String>,
    pub queue_truncated: bool,
    pub items: Vec<MemoryDriftQueueItem>,
    pub degraded: Vec<MemoryDriftDegradation>,
}

impl MemoryDriftQueue {
    #[must_use]
    pub fn new(
        generated_at: Option<&str>,
        mut items: Vec<MemoryDriftQueueItem>,
        limit: Option<usize>,
    ) -> Self {
        items.sort_by_key(MemoryDriftQueueItem::sort_key);
        let queue_truncated = limit.is_some_and(|limit| items.len() > limit);
        if let Some(limit) = limit {
            items.truncate(limit);
        }
        Self {
            schema: MEMORY_DRIFT_QUEUE_SCHEMA_V1.to_owned(),
            generated_at: normalized_non_empty(generated_at),
            queue_truncated,
            items,
            degraded: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_degraded(mut self, degraded: Vec<MemoryDriftDegradation>) -> Self {
        self.degraded = degraded;
        self
    }

    #[must_use]
    pub fn volatile_scrubbed(&self) -> Self {
        let mut scrubbed = self.clone();
        scrubbed.generated_at = None;
        scrubbed
    }

    pub fn stable_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryDriftReportMode {
    AllMemories,
    OneMemory,
    RecentPackItems,
}

impl MemoryDriftReportMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AllMemories => "all_memories",
            Self::OneMemory => "one_memory",
            Self::RecentPackItems => "recent_pack_items",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftCodeAnchor {
    pub anchor_kind: String,
    pub anchor_value_hash: String,
    pub redacted_anchor_value: String,
    pub captured_span_hash: String,
    pub freshness_state: String,
    pub freshness: String,
    pub generation: i64,
    pub stale_anchor: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftSelectionHint {
    pub memory_id: String,
    pub drift_status: MemoryDriftStatus,
    pub freshness: String,
    pub top_reason: String,
    pub evidence_count: u32,
    pub revalidation_command: String,
    pub degraded_code: Option<String>,
    pub severity: String,
    pub stale_anchor: bool,
    pub captured_at_commit: Option<String>,
    pub current_commit: Option<String>,
    pub commit_distance: Option<u32>,
    pub changed_regions: Vec<String>,
    pub anchors: Vec<MemoryDriftCodeAnchor>,
}

impl MemoryDriftSelectionHint {
    #[must_use]
    pub fn new(
        memory_id: &str,
        drift_status: MemoryDriftStatus,
        top_reason: &str,
        evidence_count: u32,
    ) -> Self {
        let memory_id = normalized_non_empty(Some(memory_id)).unwrap_or_else(|| "unknown".into());
        Self {
            revalidation_command: format!("ee memory drift {memory_id} --json"),
            memory_id,
            drift_status,
            freshness: memory_drift_freshness_label(drift_status).to_owned(),
            top_reason: normalized_non_empty(Some(top_reason))
                .unwrap_or_else(|| drift_status.default_reason().to_owned()),
            evidence_count,
            degraded_code: drift_status.degraded_code().map(str::to_owned),
            severity: drift_status.report_severity().to_owned(),
            stale_anchor: drift_status == MemoryDriftStatus::StaleAnchor,
            captured_at_commit: None,
            current_commit: None,
            commit_distance: None,
            changed_regions: Vec::new(),
            anchors: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_code_anchor_context(
        mut self,
        anchors: Vec<MemoryDriftCodeAnchor>,
        captured_at_commit: Option<String>,
        current_commit: Option<String>,
        commit_distance: Option<u32>,
        changed_regions: Vec<String>,
        stale_anchor: bool,
    ) -> Self {
        self.evidence_count = self
            .evidence_count
            .saturating_add(u32::try_from(anchors.len()).unwrap_or(u32::MAX));
        self.stale_anchor = self.stale_anchor || stale_anchor;
        if self.stale_anchor && self.drift_status == MemoryDriftStatus::Current {
            self.drift_status = MemoryDriftStatus::StaleAnchor;
            self.freshness = memory_drift_freshness_label(self.drift_status).to_owned();
            self.top_reason = "code_anchor_stale".to_owned();
            self.degraded_code = self.drift_status.degraded_code().map(str::to_owned);
            self.severity = self.drift_status.report_severity().to_owned();
        }
        if self.stale_anchor && self.degraded_code.is_none() {
            self.degraded_code = MemoryDriftStatus::StaleAnchor
                .degraded_code()
                .map(str::to_owned);
        }
        self.captured_at_commit = captured_at_commit;
        self.current_commit = current_commit;
        self.commit_distance = commit_distance;
        self.changed_regions = changed_regions;
        self.anchors = anchors;
        self
    }

    #[must_use]
    pub fn compact_json(&self) -> serde_json::Value {
        serde_json::json!({
            "driftStatus": self.drift_status.as_str(),
            "freshness": &self.freshness,
            "topReason": &self.top_reason,
            "evidenceCount": self.evidence_count,
            "revalidationCommand": &self.revalidation_command,
            "staleAnchor": self.stale_anchor,
        })
    }

    fn sort_key(&self) -> (std::cmp::Reverse<u8>, std::cmp::Reverse<u8>, String) {
        (
            std::cmp::Reverse(u8::from(
                self.degraded_code.as_deref() == Some("memory_drift_source_unverifiable"),
            )),
            std::cmp::Reverse(self.drift_status.severity_rank()),
            self.memory_id.clone(),
        )
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftRecoveryAction {
    pub priority: u8,
    pub kind: String,
    pub command: Option<String>,
    pub description: String,
}

impl MemoryDriftRecoveryAction {
    #[must_use]
    pub fn new(priority: u8, kind: &str, command: Option<String>, description: &str) -> Self {
        Self {
            priority,
            kind: kind.to_owned(),
            command,
            description: description.to_owned(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftReportSummary {
    pub total_memories: u32,
    pub current: u32,
    pub changed: u32,
    pub missing_source: u32,
    pub stale_anchor: u32,
    pub unverifiable: u32,
    pub suppressed: u32,
}

impl MemoryDriftReportSummary {
    #[must_use]
    pub fn from_items(items: &[MemoryDriftSelectionHint]) -> Self {
        let mut summary = Self {
            total_memories: u32::try_from(items.len()).unwrap_or(u32::MAX),
            ..Self::default()
        };
        for item in items {
            match item.drift_status {
                MemoryDriftStatus::Current => summary.current += 1,
                MemoryDriftStatus::Changed => summary.changed += 1,
                MemoryDriftStatus::MissingSource => summary.missing_source += 1,
                MemoryDriftStatus::StaleAnchor => summary.stale_anchor += 1,
                MemoryDriftStatus::Unverifiable => summary.unverifiable += 1,
                MemoryDriftStatus::Suppressed => summary.suppressed += 1,
            }
        }
        summary
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemoryDriftReport {
    pub schema: String,
    pub mode: MemoryDriftReportMode,
    pub generated_at: Option<String>,
    pub summary: MemoryDriftReportSummary,
    pub items: Vec<MemoryDriftSelectionHint>,
    pub recovery_actions: Vec<MemoryDriftRecoveryAction>,
    pub degraded: Vec<MemoryDriftDegradation>,
}

impl MemoryDriftReport {
    #[must_use]
    pub fn new(
        mode: MemoryDriftReportMode,
        generated_at: Option<&str>,
        mut items: Vec<MemoryDriftSelectionHint>,
    ) -> Self {
        items.sort_by_key(MemoryDriftSelectionHint::sort_key);
        let summary = MemoryDriftReportSummary::from_items(&items);
        let recovery_actions = memory_drift_recovery_actions(mode, &items);
        Self {
            schema: MEMORY_DRIFT_REPORT_SCHEMA_V1.to_owned(),
            mode,
            generated_at: normalized_non_empty(generated_at),
            summary,
            items,
            recovery_actions,
            degraded: Vec::new(),
        }
    }

    #[must_use]
    pub fn with_degraded(mut self, degraded: Vec<MemoryDriftDegradation>) -> Self {
        self.degraded = degraded;
        self
    }

    #[must_use]
    pub fn volatile_scrubbed(&self) -> Self {
        let mut scrubbed = self.clone();
        scrubbed.generated_at = None;
        scrubbed
    }

    pub fn stable_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

fn memory_drift_recovery_actions(
    mode: MemoryDriftReportMode,
    items: &[MemoryDriftSelectionHint],
) -> Vec<MemoryDriftRecoveryAction> {
    let superseded_pack_selection = items
        .iter()
        .any(|item| item.top_reason == "pack_item_superseded_since_selection");
    let pack_integrity_failure = items.iter().any(|item| {
        item.top_reason.starts_with("pack_item_")
            && item.top_reason != "pack_item_superseded_since_selection"
    });
    let report_command = if pack_integrity_failure {
        "ee doctor --json".to_owned()
    } else if superseded_pack_selection {
        "ee pack \"<TASK>\" --workspace . --json".to_owned()
    } else {
        match mode {
            MemoryDriftReportMode::AllMemories => {
                "ee memory drift --mode all-memories --json".to_owned()
            }
            MemoryDriftReportMode::RecentPackItems => {
                "ee memory drift --mode recent-pack-items --json".to_owned()
            }
            MemoryDriftReportMode::OneMemory => items
                .first()
                .map(|item| format!("ee memory drift {} --json", item.memory_id))
                .unwrap_or_else(|| "ee memory drift <MEMORY_ID> --json".to_owned()),
        }
    };

    let rerun_description = if pack_integrity_failure {
        "Inspect pack-record, revision-lineage, and database integrity before retrying; rerunning drift alone cannot repair malformed or incomplete authority evidence."
    } else if superseded_pack_selection {
        "Run a fresh pack for the same task so persisted evidence selects the unique live revision, then rerun the read-only drift report; rerunning drift alone cannot rewrite an old pack selection."
    } else {
        "Rerun the read-only drift report before reusing affected memories."
    };
    let revise_command = superseded_pack_selection.then(|| {
        "ee memory revise <CURRENT_MEMORY_ID> --provenance-uri <URI> --reason correction --json"
            .to_owned()
    });
    let revise_description = if superseded_pack_selection {
        "If the live revision itself has stale source evidence, revise that current ID immutably first; after the revision succeeds, run a fresh pack so the new live ID replaces historical pack evidence."
    } else {
        "Revise or re-remember affected memories after updating their source evidence."
    };

    vec![
        MemoryDriftRecoveryAction::new(
            1,
            "rerun_source_validation",
            Some(report_command),
            rerun_description,
        ),
        MemoryDriftRecoveryAction::new(2, "revise_memory", revise_command, revise_description),
        MemoryDriftRecoveryAction::new(
            3,
            "mark_source_unavailable",
            None,
            "Record source-unavailable status only through a later explicit audited mutation flow.",
        ),
        MemoryDriftRecoveryAction::new(
            4,
            "ignore_with_audit",
            None,
            "Ignore a drift warning only with a later audited decision; this report is read-only.",
        ),
    ]
}

#[must_use]
pub fn memory_drift_support_summary_from_report(report: &MemoryDriftReport) -> serde_json::Value {
    let top_affected = report
        .items
        .iter()
        .filter(|item| item.drift_status != MemoryDriftStatus::Current)
        .take(MAX_MEMORY_DRIFT_SUPPORT_SUMMARY_ITEMS)
        .map(memory_drift_support_summary_item)
        .collect::<Vec<_>>();
    let degraded_codes = memory_drift_support_degraded_codes(report);
    let status = if !degraded_codes.is_empty() {
        "degraded"
    } else if top_affected.is_empty() {
        "empty_queue"
    } else {
        "available"
    };

    serde_json::json!({
        "schema": MEMORY_DRIFT_SUPPORT_SUMMARY_SCHEMA_V1,
        "sourceSchema": MEMORY_DRIFT_REPORT_SCHEMA_V1,
        "source": "memory_drift_recent_pack_items_report",
        "status": status,
        "redactionStatus": "ids_status_counts_only_no_raw_snippets_no_command_bodies",
        "reportMode": report.mode.as_str(),
        "counts": {
            "totalMemories": report.summary.total_memories,
            "current": report.summary.current,
            "changed": report.summary.changed,
            "missingSource": report.summary.missing_source,
            "staleAnchor": report.summary.stale_anchor,
            "unverifiable": report.summary.unverifiable,
            "suppressed": report.summary.suppressed,
            "affected": report.summary.changed
                .saturating_add(report.summary.missing_source)
                .saturating_add(report.summary.stale_anchor)
                .saturating_add(report.summary.unverifiable),
            "topAffectedCount": top_affected.len(),
        },
        "driftStatusCounts": memory_drift_support_status_counts(&report.items),
        "sourceKindCounts": memory_drift_support_source_kind_counts(&report.items),
        "degradedCodes": degraded_codes,
        "topAffected": top_affected,
        "limits": {
            "maxTopAffected": MAX_MEMORY_DRIFT_SUPPORT_SUMMARY_ITEMS,
        },
        "provenance": {
            "sideEffectFree": true,
            "rawSnippetsIncluded": false,
            "rawCommandBodiesIncluded": false,
            "fullListingsIncluded": false,
            "revalidationCommandIncluded": false,
        },
    })
}

#[must_use]
pub fn memory_drift_support_summary_unavailable(
    status: &str,
    degraded_code: &str,
    message: &str,
) -> serde_json::Value {
    let severity = if degraded_code == MEMORY_DRIFT_LOCK_CONTENTION_CODE
        || degraded_code == MEMORY_DRIFT_REPORT_UNAVAILABLE_CODE
    {
        "warning"
    } else {
        "medium"
    };
    let mut summary = serde_json::json!({
        "schema": MEMORY_DRIFT_SUPPORT_SUMMARY_SCHEMA_V1,
        "sourceSchema": MEMORY_DRIFT_REPORT_SCHEMA_V1,
        "source": "memory_drift_recent_pack_items_report",
        "status": memory_drift_support_label(status),
        "redactionStatus": "ids_status_counts_only_no_raw_snippets_no_command_bodies",
        "counts": {
            "totalMemories": 0,
            "current": 0,
            "changed": 0,
            "missingSource": 0,
            "staleAnchor": 0,
            "unverifiable": 0,
            "suppressed": 0,
            "affected": 0,
            "topAffectedCount": 0,
        },
        "driftStatusCounts": serde_json::json!({}),
        "sourceKindCounts": serde_json::json!({}),
        "degradedCodes": [memory_drift_support_label(degraded_code)],
        "topAffected": [],
        "degraded": [{
            "code": memory_drift_support_label(degraded_code),
            "severity": severity,
            "message": memory_drift_support_message(message),
        }],
        "evidenceInspection": memory_drift_support_unavailable_evidence_inspection(degraded_code),
        "limits": {
            "maxTopAffected": MAX_MEMORY_DRIFT_SUPPORT_SUMMARY_ITEMS,
        },
        "provenance": {
            "sideEffectFree": true,
            "rawSnippetsIncluded": false,
            "rawCommandBodiesIncluded": false,
            "fullListingsIncluded": false,
            "revalidationCommandIncluded": false,
        },
    });
    if degraded_code == MEMORY_DRIFT_REPORT_UNAVAILABLE_CODE
        || degraded_code == MEMORY_DRIFT_LOCK_CONTENTION_CODE
    {
        summary["degraded"][0]["repair"] = serde_json::json!("ee doctor --json");
    }
    summary
}

fn memory_drift_support_unavailable_evidence_inspection(degraded_code: &str) -> serde_json::Value {
    if degraded_code == MEMORY_DRIFT_LOCK_CONTENTION_CODE {
        return serde_json::json!({
            "status": "not_inspected",
            "memoryEvidenceInspected": false,
            "sourceFreshness": "not_inspected",
            "degradationClass": "database_read_snapshot_contention",
            "lockAcquisitionClass": MEMORY_DRIFT_READ_ONLY_COLLECTOR_LOCK_CLASS,
            "supportBundleMeaning": "collector_blocked_before_evidence",
            "advisoryOnly": true,
            "mutatesState": false,
            "recoverySuggestions": [
                "retry_read_only_drift_report",
                "inspect_database_health_read_only",
                "use_source_authority_snapshot",
                "continue_plan_space",
            ],
        });
    }

    if degraded_code == MEMORY_DRIFT_REPORT_UNAVAILABLE_CODE {
        return serde_json::json!({
            "status": "not_inspected",
            "memoryEvidenceInspected": false,
            "sourceFreshness": "not_inspected",
            "degradationClass": "memory_drift_report_unavailable",
            "supportBundleMeaning": "collector_failed_before_evidence",
            "advisoryOnly": true,
            "mutatesState": false,
            "recoverySuggestions": [
                "retry_read_only_drift_report",
                "inspect_database_health_read_only",
                "continue_plan_space",
            ],
        });
    }

    serde_json::json!({
        "status": "unknown",
        "memoryEvidenceInspected": null,
        "sourceFreshness": "unknown",
        "degradationClass": "report_unavailable",
        "advisoryOnly": true,
        "mutatesState": false,
        "recoverySuggestions": [
            "rerun_read_only_drift_report",
            "inspect_doctor",
        ],
    })
}

#[derive(Clone, Debug)]
pub struct MemoryDriftReportOptions<'a> {
    pub database_path: &'a Path,
    pub workspace_path: &'a Path,
    pub mode: MemoryDriftReportMode,
    pub memory_id: Option<&'a str>,
    pub limit: u32,
    pub include_tombstoned: bool,
    /// Injected collector clock for deterministic horizon checks. Public CLI
    /// callers leave this unset and use one captured `Utc::now()` value.
    pub as_of: Option<DateTime<Utc>>,
}

/// Current swarm memory-drift collector strategy after bd-3sh42 landed a
/// genuinely read-only fsqlite/sqlmodel open path. Workspace write-owner
/// flocks no longer block collection; the database read snapshot supplies
/// cross-query consistency without joining the write-owner gate.
pub const MEMORY_DRIFT_READ_ONLY_COLLECTOR_STRATEGY_NAME: &str = "true_read_only_snapshot";
pub const MEMORY_DRIFT_READ_ONLY_COLLECTOR_LOCK_CLASS: &str = "database_read_snapshot";
pub const MEMORY_DRIFT_TRUE_READ_ONLY_DATABASE_OPEN_BEAD: &str = "bd-3sh42";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryDriftReadOnlyCollectorStrategy {
    pub name: &'static str,
    pub lock_acquisition_class: &'static str,
    pub true_read_only_database_open_available: bool,
    pub memory_evidence_inspected_on_lock_contention: bool,
    pub unblocks_true_read_only_bead: &'static str,
}

#[must_use]
pub const fn memory_drift_read_only_collector_strategy() -> MemoryDriftReadOnlyCollectorStrategy {
    MemoryDriftReadOnlyCollectorStrategy {
        name: MEMORY_DRIFT_READ_ONLY_COLLECTOR_STRATEGY_NAME,
        lock_acquisition_class: MEMORY_DRIFT_READ_ONLY_COLLECTOR_LOCK_CLASS,
        true_read_only_database_open_available: true,
        memory_evidence_inspected_on_lock_contention: false,
        unblocks_true_read_only_bead: MEMORY_DRIFT_TRUE_READ_ONLY_DATABASE_OPEN_BEAD,
    }
}

pub fn build_memory_drift_report(
    options: &MemoryDriftReportOptions<'_>,
) -> Result<MemoryDriftReport, DomainError> {
    let connection = open_memory_drift_database(options.database_path)?;
    build_memory_drift_report_with_connection(&connection, options)
}

/// Degraded code for a non-contention memory-drift collection failure before
/// any evidence was inspected. Missing/unsafe database paths and generic
/// read-only report failures use this code; structurally inspected evidence
/// that cannot be verified uses `memory_drift_source_unverifiable` instead.
pub const MEMORY_DRIFT_REPORT_UNAVAILABLE_CODE: &str = "memory_drift_report_unavailable";

/// bd-1xpq9: degraded code for memory-drift COLLECTION being blocked by
/// database open or read-snapshot contention. Distinct from both
/// `memory_drift_report_unavailable` (non-contention failure before inspection)
/// and `memory_drift_source_unverifiable` (inspected evidence that could not be
/// verified).
pub const MEMORY_DRIFT_LOCK_CONTENTION_CODE: &str = "memory_drift_lock_contention";

/// Detail schema for lock-contention emissions (bd-1xpq9).
pub const MEMORY_DRIFT_LOCK_CONTENTION_SCHEMA: &str = "ee.memory_drift.lock_contention.v1";

/// True when a memory-drift collection error is database open or read-snapshot
/// contention. The genuinely read-only collector does not acquire the
/// workspace write-owner flock, so write-lock acquisition errors deliberately
/// do not match this classifier.
#[must_use]
pub fn memory_drift_error_is_lock_contention(error: &DomainError) -> bool {
    memory_drift_error_text_is_lock_contention(&error.message())
}

fn memory_drift_error_text_is_lock_contention(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("database is busy")
        || text.contains("database is locked")
        || text.contains("database table is locked")
        || text.contains("snapshot conflict")
        || text.contains("database read-snapshot contention")
        || text.contains("database read snapshot contention")
}

/// Redaction-safe structured details for a lock-contention emission:
/// names the collector surface and lock class, and states explicitly
/// that NO memory evidence was inspected — so consumers can never
/// confuse this with stale provenance. No lock-holder internals, no
/// host-private absolute paths.
#[must_use]
pub fn memory_drift_lock_contention_details(collector_surface: &str) -> serde_json::Value {
    serde_json::json!({
        "schema": MEMORY_DRIFT_LOCK_CONTENTION_SCHEMA,
        "collectorSurface": collector_surface,
        "lockAcquisitionClass": MEMORY_DRIFT_READ_ONLY_COLLECTOR_LOCK_CLASS,
        "sourceFreshness": "not_inspected",
        "memoryEvidenceInspected": false,
    })
}

/// Canonical agent-facing message for the lock-contention code.
#[must_use]
pub fn memory_drift_lock_contention_message(collector_surface: &str) -> String {
    format!(
        "Memory drift collection on {collector_surface} was blocked by database read-snapshot \
         contention before any evidence inspection; memory evidence was NOT inspected and this \
         does not indicate stale provenance."
    )
}

/// Canonical non-mutating repair guidance for the lock-contention code.
pub const MEMORY_DRIFT_LOCK_CONTENTION_REPAIR: &str = "Retry the read-only drift report; if contention persists, inspect database health with `ee doctor --json`.";

pub fn build_memory_drift_report_read_only(
    options: &MemoryDriftReportOptions<'_>,
) -> Result<MemoryDriftReport, DomainError> {
    let connection = open_memory_drift_database_for_read_only_report(options.database_path)?;
    build_memory_drift_report_with_connection(&connection, options)
}

fn open_memory_drift_database_for_read_only_report(
    database_path: &Path,
) -> Result<DbConnection, DomainError> {
    let strategy = memory_drift_read_only_collector_strategy();
    debug_assert_eq!(
        strategy.name,
        MEMORY_DRIFT_READ_ONLY_COLLECTOR_STRATEGY_NAME
    );
    DbConnection::open_file_read_only(database_path).map_err(memory_drift_read_only_open_error)
}

fn memory_drift_read_only_open_error(error: DbError) -> DomainError {
    let error_text = error.to_string();
    if memory_drift_error_text_is_lock_contention(&error_text) {
        return DomainError::Storage {
            message: format!(
                "Memory drift read-only collector strategy `{}` was blocked by database \
                 read-snapshot contention before any evidence inspection.",
                MEMORY_DRIFT_READ_ONLY_COLLECTOR_STRATEGY_NAME
            ),
            repair: Some(MEMORY_DRIFT_LOCK_CONTENTION_REPAIR.to_owned()),
        };
    }

    DomainError::Storage {
        message: format!("Failed to open database read-only for memory drift report: {error_text}"),
        repair: Some("ee doctor --json".to_owned()),
    }
}

fn build_memory_drift_report_with_connection(
    connection: &DbConnection,
    options: &MemoryDriftReportOptions<'_>,
) -> Result<MemoryDriftReport, DomainError> {
    connection
        .begin_read_snapshot()
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to begin memory drift read snapshot: {error}"),
            repair: Some("ee doctor --json".to_owned()),
        })?;
    let result = build_memory_drift_report_in_snapshot(connection, options);
    match result {
        Ok(report) => {
            if let Err(commit_error) = connection.commit_read_snapshot() {
                let rollback_detail = connection
                    .rollback_read_snapshot()
                    .err()
                    .map(|error| format!("; rollback error: {error}"))
                    .unwrap_or_default();
                return Err(DomainError::Storage {
                    message: format!(
                        "Failed to commit memory drift read snapshot: {commit_error}{rollback_detail}"
                    ),
                    repair: Some("ee doctor --json".to_owned()),
                });
            }
            Ok(report)
        }
        Err(error) => {
            if let Err(rollback_error) = connection.rollback_read_snapshot() {
                return Err(DomainError::Storage {
                    message: format!(
                        "Memory drift collection failed and its read snapshot could not be rolled back: {}; rollback error: {rollback_error}",
                        error.message()
                    ),
                    repair: Some("ee doctor --json".to_owned()),
                });
            }
            Err(error)
        }
    }
}

fn build_memory_drift_report_in_snapshot(
    connection: &DbConnection,
    options: &MemoryDriftReportOptions<'_>,
) -> Result<MemoryDriftReport, DomainError> {
    let workspace_path = options
        .workspace_path
        .canonicalize()
        .unwrap_or_else(|_| options.workspace_path.to_path_buf());
    // GH#23: prefer the DB's own path-keyed workspace row (user-global store
    // support), falling back to the canonical-path hash.
    let workspace_id = super::workspace::bound_workspace_id_or_hash(
        connection,
        &super::workspace::stable_workspace_id(&workspace_path),
        &[options.workspace_path, workspace_path.as_path()],
    )?;
    let limit = options.limit.max(1);

    let (items, generated_at) = match options.mode {
        MemoryDriftReportMode::AllMemories => (
            memory_drift_report_all_memories(
                connection,
                &workspace_path,
                &workspace_id,
                limit,
                options.include_tombstoned,
            )?,
            None,
        ),
        MemoryDriftReportMode::OneMemory => {
            let memory_id = options.memory_id.ok_or_else(|| DomainError::Usage {
                message: "memory drift --mode one requires MEMORY_ID".to_owned(),
                repair: Some("ee memory drift --help".to_owned()),
            })?;
            (
                vec![memory_drift_report_one_memory(
                    connection,
                    &workspace_path,
                    &workspace_id,
                    memory_id,
                    options.include_tombstoned,
                )?],
                None,
            )
        }
        MemoryDriftReportMode::RecentPackItems => memory_drift_report_recent_pack_items(
            connection,
            &workspace_path,
            &workspace_id,
            limit,
            options.as_of,
        )?,
    };

    Ok(MemoryDriftReport::new(
        options.mode,
        generated_at.as_deref(),
        items,
    ))
}

fn open_memory_drift_database(database_path: &Path) -> Result<DbConnection, DomainError> {
    let connection =
        DbConnection::open_file(database_path).map_err(|error| DomainError::Storage {
            message: format!("Failed to open database: {error}"),
            repair: Some("ee init --workspace .".to_owned()),
        })?;
    connection.migrate().map_err(|error| DomainError::Storage {
        message: format!("Failed to migrate database: {error}"),
        repair: Some("ee migrate run --workspace .".to_owned()),
    })?;
    Ok(connection)
}

fn memory_drift_report_all_memories(
    connection: &DbConnection,
    workspace_path: &Path,
    workspace_id: &str,
    limit: u32,
    include_tombstoned: bool,
) -> Result<Vec<MemoryDriftSelectionHint>, DomainError> {
    let memories = connection
        .memory_drift_report_sources(workspace_id, None, include_tombstoned, limit)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list memories for drift report: {error}"),
            repair: Some("ee doctor --json".to_owned()),
        })?;
    let ids: Vec<_> = memories.iter().map(|memory| memory.id.as_str()).collect();
    let mut anchors =
        connection
            .list_memory_anchors_batch(&ids)
            .map_err(|_| DomainError::Storage {
                message: "Could not read the canonical anchors for the drift report.".to_owned(),
                repair: Some("ee doctor --json".to_owned()),
            })?;
    let mut sources = connection
        .list_memory_code_anchor_sources_batch(&ids)
        .map_err(|_| DomainError::Storage {
            message: "Could not read the bound paths for the drift report.".to_owned(),
            repair: Some("ee doctor --json".to_owned()),
        })?;
    let git = GitDriftProbe::new(workspace_path);
    Ok(memories
        .iter()
        .map(|memory| {
            memory_drift_report_hint_from_memory_and_anchors(
                &git,
                memory,
                anchors.remove(&memory.id).unwrap_or_default(),
                &sources.remove(&memory.id).unwrap_or_default(),
            )
        })
        .collect())
}

fn memory_drift_report_one_memory(
    connection: &DbConnection,
    workspace_path: &Path,
    workspace_id: &str,
    memory_id: &str,
    include_tombstoned: bool,
) -> Result<MemoryDriftSelectionHint, DomainError> {
    let memory = connection
        .memory_drift_report_sources(workspace_id, Some(memory_id), true, 1)
        .map_err(|_| DomainError::Storage {
            message: "Failed to query memory for drift report.".to_owned(),
            repair: Some("ee doctor --json".to_owned()),
        })?
        .pop()
        .ok_or_else(|| DomainError::NotFound {
            resource: "memory".to_owned(),
            id: memory_id.to_owned(),
            repair: Some("ee memory list --json".to_owned()),
        })?;
    if memory.tombstoned_at.is_some() && !include_tombstoned {
        return Err(DomainError::NotFound {
            resource: "memory".to_owned(),
            id: memory_id.to_owned(),
            repair: Some("rerun with --include-tombstoned or list active memories".to_owned()),
        });
    }
    memory_drift_report_hint_from_memory(connection, &GitDriftProbe::new(workspace_path), &memory)
}

fn memory_drift_report_recent_pack_items(
    connection: &DbConnection,
    workspace_path: &Path,
    workspace_id: &str,
    limit: u32,
    requested_as_of: Option<DateTime<Utc>>,
) -> Result<(Vec<MemoryDriftSelectionHint>, Option<String>), DomainError> {
    memory_drift_report_recent_pack_items_with_scan_cap(
        connection,
        workspace_path,
        workspace_id,
        limit,
        requested_as_of,
        RECENT_PACK_MEMORY_DRIFT_SCAN_CAP,
    )
}

fn memory_drift_report_recent_pack_items_with_scan_cap(
    connection: &DbConnection,
    workspace_path: &Path,
    workspace_id: &str,
    limit: u32,
    requested_as_of: Option<DateTime<Utc>>,
    scan_cap: u32,
) -> Result<(Vec<MemoryDriftSelectionHint>, Option<String>), DomainError> {
    let git = GitDriftProbe::new(workspace_path);
    let scan_cap = scan_cap.max(1);
    let scan_limit = scan_cap.saturating_add(1);
    let mut pack_record_ids = connection
        .list_pack_record_ids_for_memory_drift(workspace_id, scan_limit)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list recent pack identities for drift report: {error}"),
            repair: Some("ee doctor --json".to_owned()),
        })?;

    // The first SELECT above binds the deferred read transaction. Capture the
    // decision clock only after that bind so a concurrent pack cannot appear
    // in this snapshot with a timestamp later than a pre-query wall clock.
    let as_of = requested_as_of.unwrap_or_else(Utc::now);
    let horizon_start = as_of
        .checked_sub_signed(ChronoDuration::days(RECENT_PACK_MEMORY_DRIFT_HORIZON_DAYS))
        .ok_or_else(|| DomainError::Usage {
            message: "Memory drift decision clock cannot represent the seven-day horizon"
                .to_owned(),
            repair: Some(
                "Use an RFC 3339 --as-of value within Chrono's supported range.".to_owned(),
            ),
        })?;
    let records_truncated = pack_record_ids.len() > scan_cap as usize;
    let mut scan_truncated = records_truncated;
    pack_record_ids.truncate(scan_cap as usize);
    let mut findings_by_chain = BTreeMap::<String, MemoryDriftSelectionHint>::new();
    let mut selections_by_chain = BTreeMap::<String, Vec<RecentPackRevisionSelection>>::new();
    let mut admitted_items = Vec::<RecentPackLedgerSelection>::new();
    let mut scanned_units = 0_u32;

    for (selection_order, record_id) in pack_record_ids {
        if scanned_units >= scan_cap {
            scan_truncated = true;
            break;
        }
        let record = connection
            .get_pack_record_for_memory_drift(&record_id)
            .map_err(|error| DomainError::Storage {
                message: format!(
                    "Failed to load recent pack record {} for drift report: {error}",
                    crate::models::public_pack_id(&record_id)
                ),
                repair: Some("ee doctor --json".to_owned()),
            })?;
        let Some(record) = record else {
            findings_by_chain.insert(
                format!("pack:{record_id}"),
                recent_pack_integrity_finding(&record_id, "pack_record_missing", 1),
            );
            scanned_units = scanned_units.saturating_add(1);
            continue;
        };
        if record.workspace_id != workspace_id {
            findings_by_chain.insert(
                format!("pack:{record_id}"),
                recent_pack_integrity_finding(
                    &record_id,
                    "pack_record_workspace_mismatch",
                    record.item_count.max(1),
                ),
            );
            scanned_units = scanned_units.saturating_add(1);
            continue;
        }
        let validated = match validated_recent_pack_record(&record) {
            Ok(validated) => validated,
            Err((reason, finding_id)) => {
                let finding_id = finding_id.as_deref().unwrap_or(&record.id);
                findings_by_chain
                    .entry(format!("pack:{}", record.id))
                    .or_insert_with(|| {
                        recent_pack_integrity_finding(finding_id, reason, record.item_count.max(1))
                    });
                scanned_units = scanned_units.saturating_add(1);
                continue;
            }
        };
        let pack_units = u32::try_from(validated.memory_ids.len())
            .unwrap_or(u32::MAX)
            .max(1);
        let remaining = scan_cap.saturating_sub(scanned_units);
        let admitted_count = pack_units.min(remaining);
        scanned_units = scanned_units.saturating_add(admitted_count);
        let pack_overflowed = pack_units > remaining;
        if pack_overflowed {
            scan_truncated = true;
        }

        let finding_id = validated
            .memory_ids
            .first()
            .map(String::as_str)
            .unwrap_or(record.id.as_str());
        if validated.selected_at > as_of {
            findings_by_chain
                .entry(format!("pack:{}", record.id))
                .or_insert_with(|| {
                    recent_pack_integrity_finding(
                        finding_id,
                        "pack_item_selected_at_future",
                        pack_units,
                    )
                });
            continue;
        }

        // The boundary is intentionally inclusive: exactly seven days old is
        // still recent enough to affect a claim. Only strictly older rows are
        // historical diagnostics rather than claim authority.
        if validated.selected_at < horizon_start {
            continue;
        }

        admitted_items.extend(
            validated
                .memory_ids
                .into_iter()
                .take(admitted_count as usize)
                .map(|memory_id| RecentPackLedgerSelection {
                    selection_order,
                    selected_at: validated.selected_at,
                    memory_id,
                }),
        );
        if pack_overflowed {
            break;
        }
    }

    if scan_truncated {
        findings_by_chain.insert(
            "scan:truncated".to_owned(),
            recent_pack_integrity_finding(
                "recent-pack-authority-scan",
                "pack_item_authority_scan_truncated",
                scan_cap,
            ),
        );
    }

    for admitted in admitted_items {
        let memory_id = admitted.memory_id;
        let selected_memory =
            connection
                .get_memory(&memory_id)
                .map_err(|error| DomainError::Storage {
                    message: format!(
                        "Failed to query selected pack memory {} for drift report: {error}",
                        memory_id
                    ),
                    repair: Some("ee doctor --json".to_owned()),
                })?;
        let Some(selected_memory) = selected_memory else {
            findings_by_chain
                .entry(format!("missing:{memory_id}"))
                .or_insert_with(|| {
                    recent_pack_integrity_finding(&memory_id, "pack_item_memory_row_missing", 1)
                });
            continue;
        };
        if selected_memory.workspace_id != workspace_id {
            findings_by_chain
                .entry(format!("workspace_mismatch:{memory_id}"))
                .or_insert_with(|| {
                    recent_pack_integrity_finding(
                        &memory_id,
                        "pack_item_memory_workspace_mismatch",
                        1,
                    )
                });
            continue;
        }

        let logical_id = connection
            .get_memory_logical_id(&memory_id)
            .map_err(|error| DomainError::Storage {
                message: format!(
                    "Failed to query revision lineage for selected pack memory {}: {error}",
                    memory_id
                ),
                repair: Some("ee doctor --json".to_owned()),
            })?
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let Some(logical_id) = logical_id else {
            findings_by_chain
                .entry(format!("lineage_missing:{memory_id}"))
                .or_insert_with(|| {
                    recent_pack_integrity_finding(
                        &memory_id,
                        "pack_item_revision_lineage_missing",
                        1,
                    )
                });
            continue;
        };

        let live_revisions = connection
            .list_live_memory_revisions_for_logical_id(workspace_id, &logical_id)
            .map_err(|error| DomainError::Storage {
                message: format!(
                    "Failed to resolve live revision for selected pack memory {}: {error}",
                    memory_id
                ),
                repair: Some("ee doctor --json".to_owned()),
            })?;
        let [live_memory] = live_revisions.as_slice() else {
            let reason = if live_revisions.is_empty() {
                "pack_item_live_revision_missing"
            } else {
                "pack_item_live_revision_ambiguous"
            };
            findings_by_chain.entry(logical_id).or_insert_with(|| {
                recent_pack_integrity_finding(
                    &memory_id,
                    reason,
                    u32::try_from(live_revisions.len()).unwrap_or(u32::MAX),
                )
            });
            continue;
        };

        selections_by_chain
            .entry(logical_id.clone())
            .or_default()
            .push(RecentPackRevisionSelection {
                selected_memory_id: memory_id,
                selected_at: admitted.selected_at,
                selection_order: admitted.selection_order,
                live_memory: live_memory.clone(),
            });
    }

    for (logical_id, selections) in selections_by_chain {
        if findings_by_chain.contains_key(&logical_id) {
            continue;
        }
        let Some(latest_selection) = selections
            .iter()
            .map(|selection| (selection.selected_at, selection.selection_order))
            .max()
        else {
            continue;
        };
        let latest_selected_ids = selections
            .iter()
            .filter(|selection| {
                (selection.selected_at, selection.selection_order) == latest_selection
            })
            .map(|selection| selection.selected_memory_id.clone())
            .collect::<BTreeSet<_>>();
        let live_ids = selections
            .iter()
            .map(|selection| selection.live_memory.id.clone())
            .collect::<BTreeSet<_>>();

        if live_ids.len() != 1 || latest_selected_ids.len() != 1 {
            let memory_id = latest_selected_ids
                .iter()
                .next()
                .or_else(|| live_ids.iter().next())
                .cloned()
                .unwrap_or_else(|| logical_id.clone());
            findings_by_chain.insert(
                logical_id,
                recent_pack_integrity_finding(
                    &memory_id,
                    "pack_item_revision_selection_ambiguous",
                    u32::try_from(latest_selected_ids.len()).unwrap_or(u32::MAX),
                ),
            );
            continue;
        }

        let Some(live_memory) = selections.first().map(|selection| &selection.live_memory) else {
            continue;
        };
        let Some(latest_selected_id) = latest_selected_ids.iter().next() else {
            continue;
        };
        if latest_selected_id != &live_memory.id {
            findings_by_chain.insert(
                logical_id,
                MemoryDriftSelectionHint::new(
                    latest_selected_id,
                    MemoryDriftStatus::Unverifiable,
                    "pack_item_superseded_since_selection",
                    1,
                ),
            );
            continue;
        }

        findings_by_chain.insert(
            logical_id,
            memory_drift_report_hint_from_memory(connection, &git, live_memory)?,
        );
    }

    let mut hints = findings_by_chain.into_values().collect::<Vec<_>>();
    hints.sort_by_key(MemoryDriftSelectionHint::sort_key);
    hints.truncate(limit as usize);
    Ok((hints, Some(as_of.to_rfc3339())))
}

#[derive(Clone, Debug)]
struct RecentPackRevisionSelection {
    selected_memory_id: String,
    selected_at: DateTime<Utc>,
    selection_order: i64,
    live_memory: StoredMemory,
}

#[derive(Clone, Debug)]
struct RecentPackLedgerSelection {
    selection_order: i64,
    selected_at: DateTime<Utc>,
    memory_id: String,
}

#[derive(Clone, Debug)]
struct ValidatedRecentPackRecord {
    selected_at: DateTime<Utc>,
    memory_ids: Vec<String>,
}

fn validated_recent_pack_record(
    record: &StoredPackRecord,
) -> Result<ValidatedRecentPackRecord, (&'static str, Option<String>)> {
    let parsed = parse_stored_pack_ledger(record);
    let reason = match parsed.status {
        PackLedgerStatus::Available => None,
        PackLedgerStatus::Missing => Some("pack_item_ledger_missing"),
        PackLedgerStatus::Malformed => Some("pack_item_ledger_malformed"),
        PackLedgerStatus::HashMismatch
            if recent_pack_record_binding_mismatches(&parsed).as_slice() == ["createdAt"] =>
        {
            Some("pack_item_ledger_timestamp_mismatch")
        }
        PackLedgerStatus::HashMismatch => Some("pack_item_ledger_hash_mismatch"),
    };
    if let Some(reason) = reason {
        return Err((reason, None));
    }
    let ledger = parsed
        .available_ledger()
        .ok_or(("pack_item_ledger_missing", None))?;
    if ledger.get("packId").and_then(serde_json::Value::as_str) != Some(record.id.as_str())
        || ledger
            .get("workspaceId")
            .and_then(serde_json::Value::as_str)
            != Some(record.workspace_id.as_str())
    {
        return Err(("pack_item_ledger_identity_mismatch", None));
    }
    if ledger.get("packHash").and_then(serde_json::Value::as_str) != Some(record.pack_hash.as_str())
    {
        return Err(("pack_item_ledger_record_mismatch", None));
    }
    let selected_items = ledger
        .get("selectedItems")
        .and_then(serde_json::Value::as_array)
        .ok_or(("pack_item_ledger_selected_items_missing", None))?;
    let finding_id = selected_items
        .first()
        .and_then(|item| item.get("memoryId"))
        .and_then(serde_json::Value::as_str)
        .filter(|memory_id| !memory_id.trim().is_empty())
        .map(str::to_owned);
    let ledger_created_at = ledger
        .get("createdAt")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| ("pack_item_ledger_timestamp_missing", finding_id.clone()))?;
    if ledger_created_at != record.created_at {
        return Err(("pack_item_ledger_timestamp_mismatch", finding_id.clone()));
    }
    let selected_at = parse_recent_pack_selection_time(ledger_created_at)
        .map_err(|()| ("pack_item_selected_at_malformed", finding_id.clone()))?;
    let omitted_items = ledger
        .get("omittedItems")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| ("pack_item_ledger_omitted_items_missing", finding_id.clone()))?;
    let candidate_counts = ledger
        .get("candidateCounts")
        .and_then(serde_json::Value::as_object)
        .ok_or_else(|| {
            (
                "pack_item_ledger_candidate_counts_missing",
                finding_id.clone(),
            )
        })?;
    if selected_items.len() != record.item_count as usize
        || omitted_items.len() != record.omitted_count as usize
        || candidate_counts
            .get("selected")
            .and_then(serde_json::Value::as_u64)
            != Some(u64::from(record.item_count))
        || candidate_counts
            .get("omitted")
            .and_then(serde_json::Value::as_u64)
            != Some(u64::from(record.omitted_count))
        || candidate_counts
            .get("candidatePool")
            .and_then(serde_json::Value::as_u64)
            != Some(u64::from(record.item_count) + u64::from(record.omitted_count))
    {
        return Err(("pack_item_ledger_count_mismatch", finding_id.clone()));
    }

    let memory_ids = ranked_memory_ids(selected_items, &finding_id)?;

    Ok(ValidatedRecentPackRecord {
        selected_at,
        memory_ids,
    })
}

fn ranked_memory_ids(
    selected_items: &[serde_json::Value],
    finding_id: &Option<String>,
) -> Result<Vec<String>, (&'static str, Option<String>)> {
    let mut ranked_memories = Vec::with_capacity(selected_items.len());
    let mut ranks = BTreeSet::new();
    let mut identities = BTreeSet::new();

    for item in selected_items {
        let identity = crate::core::pack_selection_identity::classify(item).map_err(|_| {
            (
                "pack_item_ledger_selected_item_malformed",
                finding_id.clone(),
            )
        })?;
        let rank = item
            .get("rank")
            .and_then(serde_json::Value::as_u64)
            .and_then(|rank| u32::try_from(rank).ok())
            .ok_or_else(|| {
                (
                    "pack_item_ledger_selected_item_malformed",
                    finding_id.clone(),
                )
            })?;
        if !ranks.insert(rank) {
            return Err((
                "pack_item_ledger_selected_item_ambiguous",
                finding_id.clone(),
            ));
        }

        let identity_key = match identity {
            crate::core::pack_selection_identity::PackSelectionIdentity::Memory(memory_id) => {
                ranked_memories.push((rank, memory_id.to_owned()));
                format!("memory:{memory_id}")
            }
            crate::core::pack_selection_identity::PackSelectionIdentity::Native {
                kind,
                entity_id,
            } => format!("{kind}:{entity_id}"),
        };
        if !identities.insert(identity_key) {
            return Err((
                "pack_item_ledger_selected_item_ambiguous",
                finding_id.clone(),
            ));
        }
    }

    ranked_memories.sort();
    Ok(ranked_memories
        .into_iter()
        .map(|(_, memory_id)| memory_id)
        .collect())
}

fn recent_pack_record_binding_mismatches(parsed: &ParsedPackLedger) -> Vec<&str> {
    parsed
        .degraded
        .iter()
        .filter_map(|entry| entry.pointer("/details/recordBindingMismatches"))
        .filter_map(serde_json::Value::as_array)
        .flatten()
        .filter_map(serde_json::Value::as_str)
        .collect()
}

fn recent_pack_integrity_finding(
    memory_id: &str,
    reason: &str,
    evidence_count: u32,
) -> MemoryDriftSelectionHint {
    let public_memory_id = crate::models::public_memory_id(memory_id);
    let mut finding = MemoryDriftSelectionHint::new(
        &public_memory_id,
        MemoryDriftStatus::Unverifiable,
        reason,
        evidence_count,
    );
    finding.revalidation_command = "ee doctor --json".to_owned();
    finding
}

fn parse_recent_pack_selection_time(raw: &str) -> Result<DateTime<Utc>, ()> {
    if raw.is_empty() || raw != raw.trim() {
        return Err(());
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .map_err(|_| ())
}

/// Drift hint for one memory selected into a pack.
///
/// Pass one [`GitDriftProbe`] for every item of the same pack so git facts are
/// resolved once per pack rather than once per item (GH #49).
pub fn memory_drift_selection_hint_for_memory(
    connection: &DbConnection,
    git: &GitDriftProbe,
    memory: &StoredMemory,
) -> Result<Option<MemoryDriftSelectionHint>, DomainError> {
    let hint = memory_drift_report_hint_from_memory(connection, git, memory)?;
    Ok(selected_memory_drift_hint(memory, hint))
}

/// Evaluate selected memory drift from anchors and durable locators read in
/// the same source snapshot. Unavailable bindings must not become an empty
/// successful read: they may be the only locator for an explicitly attached
/// anchor whose path is absent from the immutable memory body.
pub(crate) fn memory_drift_selection_hint_for_memory_with_anchors(
    git: &GitDriftProbe,
    memory: &StoredMemory,
    anchors: Vec<StoredMemoryAnchor>,
    code_sources: &[ExtractedAnchorSurface],
) -> Option<MemoryDriftSelectionHint> {
    let hint = memory_drift_report_hint_from_memory_and_anchors(git, memory, anchors, code_sources);
    selected_memory_drift_hint(memory, hint)
}

fn selected_memory_drift_hint(
    memory: &StoredMemory,
    hint: MemoryDriftSelectionHint,
) -> Option<MemoryDriftSelectionHint> {
    let provenance_selection = matches!(
        memory.provenance_verification_status.trim(),
        "mismatch" | "missing" | "skipped"
    );
    let anchor_selection = hint.stale_anchor
        || hint
            .anchors
            .iter()
            .any(|anchor| anchor.freshness_state != "current");
    if provenance_selection || anchor_selection {
        Some(hint)
    } else {
        None
    }
}

pub(crate) fn memory_drift_report_hint_from_memory(
    connection: &DbConnection,
    git: &GitDriftProbe,
    memory: &StoredMemory,
) -> Result<MemoryDriftSelectionHint, DomainError> {
    let snapshot =
        super::search::RevisionReadSnapshot::begin_or_borrow(connection).map_err(|_| {
            DomainError::Storage {
                message: "Failed to pin code-anchor inputs for memory drift report.".to_owned(),
                repair: Some("ee doctor --json".to_owned()),
            }
        })?;
    let hint = memory_drift_report_hint_from_memory_in_snapshot(connection, git, memory)?;
    snapshot.finish().map_err(|_| DomainError::Storage {
        message: "Failed to release memory drift source snapshot.".to_owned(),
        repair: Some("ee doctor --json".to_owned()),
    })?;
    Ok(hint)
}

pub(super) fn memory_drift_report_hint_from_memory_in_snapshot(
    connection: &DbConnection,
    git: &GitDriftProbe,
    memory: &StoredMemory,
) -> Result<MemoryDriftSelectionHint, DomainError> {
    let anchors = connection
        .list_memory_anchors(&memory.id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list memory anchors for drift report: {error}"),
            repair: Some("ee doctor --json".to_owned()),
        })?;
    let code_sources = connection
        .list_memory_code_anchor_sources(&memory.id)
        .map_err(|_| DomainError::Storage {
            message: "Failed to read code-anchor locators for memory drift report.".to_owned(),
            repair: Some("ee doctor --json".to_owned()),
        })?;
    if !anchors.is_empty() || !code_sources.is_empty() {
        let root = git.workspace_path();
        let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        let workspace_id = super::workspace::bound_workspace_id_or_hash(
            connection,
            &super::workspace::stable_workspace_id(&canonical_root),
            &[root, canonical_root.as_path()],
        )?;
        if memory.workspace_id != workspace_id {
            // A shared store may contain another repository's identical
            // relative locator. That path must never be checked in this root.
            return Ok(MemoryDriftSelectionHint::new(
                &memory.id,
                MemoryDriftStatus::Unverifiable,
                "code_anchor_workspace_mismatch",
                0,
            )
            .with_code_anchor_context(
                memory_drift_code_anchors(&anchors, MemoryDriftStatus::Unverifiable),
                captured_commit_for_memory(
                    memory,
                    &anchors,
                    &bound_anchor_provenance(memory, &code_sources),
                ),
                None,
                None,
                Vec::new(),
                true,
            ));
        }
    }
    Ok(memory_drift_report_hint_from_memory_and_anchors(
        git,
        memory,
        anchors,
        &code_sources,
    ))
}

fn memory_drift_report_hint_from_memory_and_anchors(
    git: &GitDriftProbe,
    memory: &StoredMemory,
    anchors: Vec<StoredMemoryAnchor>,
    code_sources: &[ExtractedAnchorSurface],
) -> MemoryDriftSelectionHint {
    let bindings = bound_anchor_provenance(memory, code_sources);
    let captured_commit = captured_commit_for_memory(memory, &anchors, &bindings);
    let live_resolution =
        resolve_live_code_anchor_freshness(git, memory, anchors, code_sources, &bindings);
    let anchors = live_resolution.anchors;
    let mut hint = memory_drift_report_hint_from_provenance_status(
        &memory.id,
        &memory.provenance_verification_status,
        memory.provenance_chain_hash.as_deref(),
    );
    let anchor_status = live_resolution
        .status
        .or_else(|| memory_drift_status_from_stored_anchors(&anchors));
    let routine_unverified_is_advisory =
        hint.top_reason == "provenance_not_yet_verified" && hint.degraded_code.is_none();
    if let Some((status, reason)) = anchor_status
        && (status.severity_rank() > hint.drift_status.severity_rank()
            || routine_unverified_is_advisory)
    {
        hint = MemoryDriftSelectionHint::new(&memory.id, status, reason, 0);
    }
    let stale_anchor = anchor_status.is_some()
        || (!anchors.is_empty()
            && matches!(
                hint.drift_status,
                MemoryDriftStatus::Changed
                    | MemoryDriftStatus::MissingSource
                    | MemoryDriftStatus::StaleAnchor
            ));
    let current_commit = if anchors.is_empty() && captured_commit.is_none() {
        None
    } else {
        git.current_commit()
    };
    let commit_distance = captured_commit
        .as_deref()
        .zip(current_commit.as_deref())
        .and_then(|(captured, current)| git.commit_distance(captured, current));
    // The memory's overall verdict can come from provenance or another file.
    // Attribute changed regions only to anchors with their own finding.
    let code_anchors = memory_drift_code_anchors(&anchors, MemoryDriftStatus::Current);
    let mut changed_regions = code_anchors
        .iter()
        .filter(|anchor| anchor.stale_anchor)
        .map(|anchor| anchor.redacted_anchor_value.clone())
        .collect::<Vec<_>>();
    changed_regions.sort();
    changed_regions.dedup();

    hint.with_code_anchor_context(
        code_anchors,
        captured_commit,
        current_commit,
        commit_distance,
        changed_regions,
        stale_anchor,
    )
}

struct LiveCodeAnchorResolution {
    anchors: Vec<StoredMemoryAnchor>,
    status: Option<(MemoryDriftStatus, &'static str)>,
}

fn resolve_live_code_anchor_freshness(
    git: &GitDriftProbe,
    memory: &StoredMemory,
    mut anchors: Vec<StoredMemoryAnchor>,
    code_sources: &[ExtractedAnchorSurface],
    bindings: &BoundAnchorProvenance<'_>,
) -> LiveCodeAnchorResolution {
    let normalized_values = normalized_code_anchor_values(memory, code_sources);
    let memory_commit = memory_provenance_commit(memory);
    // Durable bindings outlive the rebuildable anchor projection. A missing
    // canonical row cannot prove freshness or provide capture clocks; report
    // the gap rather than dropping the binding or fabricating Current state.
    let missing_anchor_state = {
        let canonical_keys = anchors
            .iter()
            .map(|anchor| (anchor.anchor_kind, anchor.anchor_value_hash.as_str()))
            .collect::<BTreeSet<_>>();
        bindings.keys().any(|key| !canonical_keys.contains(key))
    };
    let mut status = missing_anchor_state.then_some((
        MemoryDriftStatus::Unverifiable,
        "code_anchor_state_unavailable",
    ));

    for anchor in &mut anchors {
        if anchor.anchor_kind != MemoryAnchorKind::Path {
            continue;
        }
        let observed =
            match normalized_values.get(&(anchor.anchor_kind, anchor.anchor_value_hash.clone())) {
                Some(normalized_path) => {
                    let commit = anchor_capture_commit(anchor, bindings, memory_commit.as_deref());
                    observe_path_anchor_freshness(git, normalized_path, anchor, commit.as_deref())
                }
                // A canonical state alone cannot locate the file. This also
                // covers legacy redacted anchors and lost durable bindings.
                None => observed_path_anchor_status(
                    MemoryDriftStatus::Unverifiable,
                    "code_anchor_locator_unavailable",
                ),
            };
        // Checking bytes is not an explicit revalidation decision. Preserve
        // canonical suspect/stale authority even when the live file matches.
        if observed.freshness_state.rank() > anchor.freshness_state.rank() {
            anchor.freshness_state = observed.freshness_state;
        }
        if observed.status != MemoryDriftStatus::Current {
            status = max_memory_drift_status(status, Some((observed.status, observed.reason)));
        }
    }

    LiveCodeAnchorResolution { anchors, status }
}

fn normalized_code_anchor_values(
    memory: &StoredMemory,
    code_sources: &[ExtractedAnchorSurface],
) -> BTreeMap<(MemoryAnchorKind, String), String> {
    let mut values = extract_memory_anchor_surfaces(
        &memory.id,
        &memory.content,
        MemoryAnchorSource::Remember,
        memory.provenance_uri.as_deref(),
    )
    .into_iter()
    .map(|surface| {
        (
            (
                surface.anchor.anchor_kind,
                surface.anchor.anchor_value_hash.clone(),
            ),
            surface.normalized_value,
        )
    })
    .collect::<BTreeMap<_, _>>();
    // A durable explicit/backfilled locator does not have to occur in the
    // memory body. Keep the canonical anchor's state and capture provenance;
    // the source binding supplies only the missing, hash-bound locator.
    for source in code_sources {
        if code_anchor_source_belongs_to_memory(source, memory) {
            values.insert(
                (
                    source.anchor.anchor_kind,
                    source.anchor.anchor_value_hash.clone(),
                ),
                source.normalized_value.clone(),
            );
        }
    }
    values
}

fn code_anchor_source_belongs_to_memory(
    source: &ExtractedAnchorSurface,
    memory: &StoredMemory,
) -> bool {
    source.anchor.memory_id == memory.id
        && matches!(
            source.anchor.anchor_kind,
            MemoryAnchorKind::Path | MemoryAnchorKind::Symbol
        )
        && crate::models::memory_anchor_value_hash(
            source.anchor.anchor_kind,
            &source.normalized_value,
        ) == source.anchor.anchor_value_hash
}

struct ObservedPathAnchorFreshness {
    status: MemoryDriftStatus,
    reason: &'static str,
    freshness_state: MemoryAnchorFreshnessState,
}

fn observe_path_anchor_freshness(
    git: &GitDriftProbe,
    normalized_path: &str,
    anchor: &StoredMemoryAnchor,
    captured_commit: Option<&str>,
) -> ObservedPathAnchorFreshness {
    observe_path_anchor_freshness_with_limit(
        git,
        normalized_path,
        Some(&anchor.updated_at),
        captured_commit,
        None,
    )
}

/// Establish an anchor-local Git baseline only when the committed bytes match
/// the explicit capture. Failed or over-budget observations leave provenance
/// untouched; they cannot grant authority to later freshness maintenance.
pub(crate) fn capture_verified_path_anchor_provenance(
    workspace_path: &Path,
    surfaces: &mut [ExtractedAnchorSurface],
) {
    let _ = verified_path_captures(workspace_path, surfaces);
}

/// The committed blobs are immutable. Keep their hashes so a writer can
/// check the worktree again without rereading every object from Git.
pub(crate) struct VerifiedPathCaptures {
    head: String,
    hashes: BTreeMap<String, String>,
}

impl VerifiedPathCaptures {
    pub(crate) fn covers(&self, commit: &str, paths: &[ExtractedAnchorSurface]) -> bool {
        self.head == commit
            && !paths.is_empty()
            && paths.iter().all(|path| {
                path.anchor.anchor_kind == MemoryAnchorKind::Path
                    && self.hashes.contains_key(&path.normalized_value)
            })
    }

    pub(crate) fn still_current(&self, root: &Path) -> bool {
        let paths_match = self.hashes.iter().all(|(path, hash)| {
            let source = root.join(path);
            crate::models::memory_anchor::normalize_code_anchor_value(
                MemoryAnchorKind::Path,
                path,
                Some(root),
            )
            .as_deref()
                == Some(path.as_str())
                && fs::symlink_metadata(&source)
                    .is_ok_and(|m| m.is_file() && m.len() <= FRESHNESS_SWEEP_MAX_SOURCE_BYTES)
                && fs::File::open(&source)
                    .ok()
                    .and_then(|file| {
                        source_content_hash(file.take(FRESHNESS_SWEEP_MAX_SOURCE_BYTES + 1))
                    })
                    .as_ref()
                    == Some(hash)
        });
        paths_match
            && capture_head(&GitDriftProbe::for_maintenance(root)).as_deref()
                == Some(self.head.as_str())
    }
}

fn capture_head(probe: &GitDriftProbe) -> Option<String> {
    let output = probe.git_output(&["rev-parse", "--verify", "HEAD"])?;
    let id = output.trim_end();
    (id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit())).then(|| id.to_owned())
}

pub(crate) fn verified_path_captures(
    workspace_path: &Path,
    surfaces: &mut [ExtractedAnchorSurface],
) -> Option<VerifiedPathCaptures> {
    if surfaces.len() > FRESHNESS_SWEEP_MAX_ANCHORS_PER_MEMORY
        || !surfaces.iter().any(|surface| {
            surface.anchor.anchor_kind == MemoryAnchorKind::Path
                && surface.anchor.source == MemoryAnchorSource::Explicit
        })
    {
        return None;
    }
    let git = GitDriftProbe::for_maintenance(workspace_path);
    // A capture must bind the full object name. Do not truncate an unsupported
    // repository hash format into a plausible SHA-1 prefix.
    let head = capture_head(&git)?;
    let verified = surfaces
        .iter()
        .enumerate()
        .filter_map(|(index, surface)| {
            if surface.anchor.anchor_kind != MemoryAnchorKind::Path
                || surface.anchor.source != MemoryAnchorSource::Explicit
            {
                return None;
            }
            let path = surface.normalized_value.as_str();
            // A symlink's Git blob contains its target name, not the bytes an
            // operator reviewed. Require a regular file in both projections.
            if !fs::symlink_metadata(workspace_path.join(path)).is_ok_and(|m| m.is_file()) {
                return None;
            }
            let entry =
                git.git_output_bytes(&["--literal-pathspecs", "ls-tree", "-z", &head, "--", path])?;
            if !(entry.starts_with(b"100644 blob ") || entry.starts_with(b"100755 blob "))
                || entry.iter().filter(|&&b| b == 0).count() != 1
            {
                return None;
            }
            let observed = observe_path_anchor_freshness_with_limit(
                &git,
                &surface.normalized_value,
                None,
                Some(&head),
                Some(FRESHNESS_SWEEP_MAX_SOURCE_BYTES),
            );
            (observed.status == MemoryDriftStatus::Current).then_some(index)
        })
        .collect::<Vec<_>>();
    // Read HEAD again after the files. A branch change invalidates the batch.
    if capture_head(&GitDriftProbe::for_maintenance(workspace_path)).as_deref()
        != Some(head.as_str())
    {
        return None;
    }
    let mut hashes = BTreeMap::new();
    for index in verified {
        let surface = &mut surfaces[index];
        let hash = git.captured_blob_hash(&head, &surface.normalized_value)?;
        surface.anchor.provenance = format!("git-sha://{head}");
        hashes.insert(surface.normalized_value.clone(), hash);
    }
    Some(VerifiedPathCaptures { head, hashes })
}

fn observe_path_anchor_freshness_with_limit(
    git: &GitDriftProbe,
    normalized_path: &str,
    anchor_updated_at: Option<&str>,
    captured_commit: Option<&str>,
    max_bytes: Option<u64>,
) -> ObservedPathAnchorFreshness {
    let relative_path = Path::new(normalized_path);
    if !is_safe_workspace_relative_path(relative_path)
        || crate::models::memory_anchor::normalize_code_anchor_value(
            MemoryAnchorKind::Path,
            normalized_path,
            Some(git.workspace_path()),
        )
        .as_deref()
            != Some(normalized_path)
    {
        return observed_path_anchor_status(
            MemoryDriftStatus::Unverifiable,
            "code_anchor_path_unverifiable",
        );
    }

    let source_path = git.workspace_path().join(relative_path);
    let metadata = match fs::metadata(&source_path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => {
            return observed_path_anchor_status(
                MemoryDriftStatus::Unverifiable,
                "code_anchor_not_file",
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            if let Some(commit) = captured_commit {
                let change = git.path_change_since(commit, normalized_path);
                if change == GitPathChange::Moved
                    || (change == GitPathChange::Removed
                        && git.has_untracked_paths() != Some(false))
                {
                    return observed_path_anchor_status(
                        MemoryDriftStatus::Unverifiable,
                        "code_anchor_move_unresolved",
                    );
                }
            }
            return observed_path_anchor_status(
                MemoryDriftStatus::MissingSource,
                "code_anchor_file_missing",
            );
        }
        Err(_) => {
            return observed_path_anchor_status(
                MemoryDriftStatus::Unverifiable,
                "code_anchor_file_unreadable",
            );
        }
    };

    if max_bytes.is_some_and(|limit| metadata.len() > limit) {
        return observed_path_anchor_status(
            MemoryDriftStatus::Unverifiable,
            "code_anchor_source_too_large",
        );
    }
    let Ok(file) = fs::File::open(&source_path) else {
        return observed_path_anchor_status(
            MemoryDriftStatus::Unverifiable,
            "code_anchor_file_unreadable",
        );
    };

    if let Some(commit) = captured_commit {
        if let Some(limit) = max_bytes {
            let size = git
                .git_output(&["cat-file", "-s", &format!("{commit}:./{normalized_path}")])
                .and_then(|value| value.trim().parse::<u64>().ok());
            if size.is_none_or(|size| size > limit) {
                return observed_path_anchor_status(
                    MemoryDriftStatus::Unverifiable,
                    "code_anchor_capture_unavailable",
                );
            }
        }
        if let Some(captured_hash) = git.captured_blob_hash(commit, normalized_path) {
            let current_hash = if let Some(limit) = max_bytes {
                let mut bytes = Vec::new();
                match file.take(limit.saturating_add(1)).read_to_end(&mut bytes) {
                    Ok(_) if bytes.len() as u64 <= limit => Some(memory_drift_content_hash(&bytes)),
                    Ok(_) => {
                        return observed_path_anchor_status(
                            MemoryDriftStatus::Unverifiable,
                            "code_anchor_source_too_large",
                        );
                    }
                    Err(_) => None,
                }
            } else {
                source_content_hash(file)
            };
            let Some(current_hash) = current_hash else {
                return observed_path_anchor_status(
                    MemoryDriftStatus::Unverifiable,
                    "code_anchor_file_unreadable",
                );
            };
            if captured_hash != current_hash {
                return observed_path_anchor_status(
                    MemoryDriftStatus::Changed,
                    "code_anchor_hash_changed",
                );
            }
            return observed_path_anchor_status(
                MemoryDriftStatus::Current,
                "code_anchor_hash_current",
            );
        }
        return observed_path_anchor_status(
            MemoryDriftStatus::Unverifiable,
            "code_anchor_capture_unavailable",
        );
    }

    // The timestamp-only check requires a readable file, but has no captured
    // source bytes to compare. Do not hash the file merely to inspect its mtime.
    let source_modified_at = metadata.modified().ok().map(DateTime::<Utc>::from);
    let anchor_updated_at = anchor_updated_at
        .and_then(|timestamp| DateTime::parse_from_rfc3339(timestamp).ok())
        .map(|timestamp| timestamp.with_timezone(&Utc));
    if let (Some(source_modified_at), Some(anchor_updated_at)) =
        (source_modified_at, anchor_updated_at)
        && source_modified_at > anchor_updated_at
    {
        return observed_path_anchor_status(
            MemoryDriftStatus::Unverifiable,
            "code_anchor_mtime_newer_than_anchor",
        );
    }

    observed_path_anchor_status(MemoryDriftStatus::Current, "code_anchor_mtime_current")
}

fn observed_path_anchor_status(
    status: MemoryDriftStatus,
    reason: &'static str,
) -> ObservedPathAnchorFreshness {
    ObservedPathAnchorFreshness {
        status,
        reason,
        freshness_state: freshness_state_for_drift(status),
    }
}

fn max_memory_drift_status(
    left: Option<(MemoryDriftStatus, &'static str)>,
    right: Option<(MemoryDriftStatus, &'static str)>,
) -> Option<(MemoryDriftStatus, &'static str)> {
    match (left, right) {
        (None, None) => None,
        (Some(status), None) | (None, Some(status)) => Some(status),
        (Some(left), Some(right)) => {
            if right.0.severity_rank() > left.0.severity_rank() {
                Some(right)
            } else {
                Some(left)
            }
        }
    }
}

fn is_safe_workspace_relative_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir))
}

fn memory_drift_status_from_stored_anchors(
    anchors: &[StoredMemoryAnchor],
) -> Option<(MemoryDriftStatus, &'static str)> {
    if anchors
        .iter()
        .any(|anchor| anchor.freshness_state == MemoryAnchorFreshnessState::Stale)
    {
        return Some((MemoryDriftStatus::StaleAnchor, "code_anchor_stale"));
    }
    if anchors
        .iter()
        .any(|anchor| anchor.freshness_state == MemoryAnchorFreshnessState::Suspect)
    {
        return Some((MemoryDriftStatus::Unverifiable, "code_anchor_suspect"));
    }
    None
}

fn memory_drift_code_anchors(
    anchors: &[StoredMemoryAnchor],
    drift_status: MemoryDriftStatus,
) -> Vec<MemoryDriftCodeAnchor> {
    let mut output = anchors
        .iter()
        .map(|anchor| {
            let freshness = memory_drift_anchor_freshness_label(anchor, drift_status);
            let stale_anchor = matches!(
                anchor.freshness_state,
                MemoryAnchorFreshnessState::Stale | MemoryAnchorFreshnessState::Suspect
            ) || matches!(
                drift_status,
                MemoryDriftStatus::Changed
                    | MemoryDriftStatus::MissingSource
                    | MemoryDriftStatus::StaleAnchor
            );
            MemoryDriftCodeAnchor {
                anchor_kind: anchor.anchor_kind.as_str().to_owned(),
                anchor_value_hash: anchor.anchor_value_hash.clone(),
                redacted_anchor_value: anchor.redacted_anchor_value.clone(),
                captured_span_hash: anchor.captured_span_hash.clone(),
                freshness_state: anchor.freshness_state.as_str().to_owned(),
                freshness: freshness.to_owned(),
                generation: anchor.generation,
                stale_anchor,
            }
        })
        .collect::<Vec<_>>();
    output.sort_by(|left, right| {
        left.anchor_kind
            .cmp(&right.anchor_kind)
            .then_with(|| left.anchor_value_hash.cmp(&right.anchor_value_hash))
    });
    output
}

fn memory_drift_anchor_freshness_label(
    anchor: &StoredMemoryAnchor,
    drift_status: MemoryDriftStatus,
) -> &'static str {
    match anchor.freshness_state {
        MemoryAnchorFreshnessState::Stale => "drifted",
        MemoryAnchorFreshnessState::Suspect => "unknown",
        MemoryAnchorFreshnessState::Current => memory_drift_freshness_label(drift_status),
    }
}

type BoundAnchorProvenance<'a> = BTreeMap<(MemoryAnchorKind, &'a str), &'a str>;

fn bound_anchor_provenance<'a>(
    memory: &StoredMemory,
    sources: &'a [ExtractedAnchorSurface],
) -> BoundAnchorProvenance<'a> {
    sources
        .iter()
        .filter(|surface| code_anchor_source_belongs_to_memory(surface, memory))
        .map(|surface| {
            let anchor = &surface.anchor;
            (
                (anchor.anchor_kind, anchor.anchor_value_hash.as_str()),
                anchor.provenance.as_str(),
            )
        })
        .collect()
}

fn anchor_capture_commit(
    anchor: &StoredMemoryAnchor,
    bindings: &BoundAnchorProvenance<'_>,
    memory_commit: Option<&str>,
) -> Option<String> {
    // Bindings can be attached after the memory was created. Their original
    // provenance survives rebuilds of the canonical freshness row.
    let key = (anchor.anchor_kind, anchor.anchor_value_hash.as_str());
    match bindings.get(&key) {
        Some(provenance) => first_hex_commit(provenance),
        None => first_hex_commit(&anchor.provenance).or_else(|| memory_commit.map(str::to_owned)),
    }
}

fn memory_provenance_commit(memory: &StoredMemory) -> Option<String> {
    memory
        .provenance_uri
        .as_deref()
        .and_then(first_hex_commit)
        .or_else(|| first_hex_commit(&memory.content))
}

fn captured_commit_for_memory(
    memory: &StoredMemory,
    anchors: &[StoredMemoryAnchor],
    bindings: &BoundAnchorProvenance<'_>,
) -> Option<String> {
    memory_provenance_commit(memory).or_else(|| {
        // The public report has a single capture field. An anchor-derived
        // summary is meaningful only if every anchor attests the same commit.
        let mut commits = anchors
            .iter()
            .map(|anchor| anchor_capture_commit(anchor, bindings, None));
        let first = commits.next()??;
        commits
            .all(|commit| commit.as_ref() == Some(&first))
            .then_some(first)
    })
}

/// Per-evaluation memo of the git facts that drift checks read (GH #49).
///
/// Drift evaluation used to spawn `git rev-parse --verify HEAD`,
/// `git rev-list --count`, and `git show` once per memory or anchor, so a pack
/// selecting N items ran N identical HEAD lookups against an unchanged
/// repository, and `ee memory drift` over the whole store ran one per memory.
///
/// One probe is scoped to one evaluation (a pack assembly or a drift report):
/// HEAD is resolved at most once, so every item in that evaluation is judged
/// against the same commit even if HEAD moves mid-run; commit distances and
/// captured-blob content hashes are memoized by their exact inputs. Failures
/// are memoized as well, so a workspace that is not a git checkout costs one
/// failed spawn per distinct question instead of one per item.
///
/// The probe is deliberately not shared across evaluations: a later pack must
/// observe a new HEAD and rewritten history.
#[derive(Debug)]
pub struct GitDriftProbe {
    workspace_path: PathBuf,
    bounded_commands: bool,
    head: OnceCell<Option<String>>,
    commit_distances: RefCell<BTreeMap<(String, String), Option<u32>>>,
    captured_blob_hashes: RefCell<BTreeMap<(String, String), Option<String>>>,
    changed_paths: RefCell<BTreeMap<String, Option<BTreeMap<String, GitPathChange>>>>,
    untracked_paths: OnceCell<Option<bool>>,
    git_invocations: Cell<u32>,
}

impl GitDriftProbe {
    #[must_use]
    pub fn new(workspace_path: &Path) -> Self {
        Self {
            workspace_path: workspace_path.to_path_buf(),
            bounded_commands: false,
            head: OnceCell::new(),
            commit_distances: RefCell::new(BTreeMap::new()),
            captured_blob_hashes: RefCell::new(BTreeMap::new()),
            changed_paths: RefCell::new(BTreeMap::new()),
            untracked_paths: OnceCell::new(),
            git_invocations: Cell::new(0),
        }
    }

    fn for_maintenance(workspace_path: &Path) -> Self {
        let mut probe = Self::new(workspace_path);
        probe.bounded_commands = true;
        probe
    }

    #[must_use]
    pub fn workspace_path(&self) -> &Path {
        &self.workspace_path
    }

    /// Number of `git` processes this probe has launched.
    #[must_use]
    pub fn git_invocations(&self) -> u32 {
        self.git_invocations.get()
    }

    fn current_commit(&self) -> Option<String> {
        self.head
            .get_or_init(|| {
                self.git_output(&["rev-parse", "--verify", "HEAD"])
                    .and_then(|output| first_hex_commit(&output))
            })
            .clone()
    }

    fn path_change_since(&self, captured: &str, path: &str) -> GitPathChange {
        if !is_hex_commit(captured) {
            return GitPathChange::Unverifiable;
        }
        if !self.changed_paths.borrow().contains_key(captured) {
            // A maintenance page may contain many capture revisions. Keep
            // only one bounded diff map rather than retaining a corpus of them.
            if self.bounded_commands {
                self.changed_paths.borrow_mut().clear();
            }
            let changes = self
                .git_output_bytes(&[
                    "diff",
                    "--relative",
                    "--name-status",
                    "-z",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--find-renames",
                    captured,
                    "--",
                ])
                .and_then(|bytes| parse_git_path_changes(&bytes));
            self.changed_paths
                .borrow_mut()
                .insert(captured.to_owned(), changes);
        }
        self.changed_paths
            .borrow()
            .get(captured)
            .and_then(Option::as_ref)
            .map_or(GitPathChange::Unverifiable, |changes| {
                changes
                    .get(path)
                    .copied()
                    .unwrap_or(GitPathChange::Unchanged)
            })
    }

    fn has_untracked_paths(&self) -> Option<bool> {
        *self.untracked_paths.get_or_init(|| {
            self.git_output_bytes(&["ls-files", "--others", "--exclude-standard", "-z"])
                .map(|bytes| !bytes.is_empty())
        })
    }

    fn commit_distance(&self, captured: &str, current: &str) -> Option<u32> {
        if captured == current {
            return Some(0);
        }
        if !is_hex_commit(captured) || !is_hex_commit(current) {
            return None;
        }
        let key = (captured.to_owned(), current.to_owned());
        if let Some(cached) = self.commit_distances.borrow().get(&key) {
            return *cached;
        }
        let distance = self
            .git_output(&["rev-list", "--count", &format!("{captured}..{current}")])
            .and_then(|output| output.trim().parse::<u32>().ok());
        self.commit_distances.borrow_mut().insert(key, distance);
        distance
    }

    /// Content hash of `normalized_path` as committed at `commit`, or `None`
    /// when the inputs are unsafe or git cannot produce the blob.
    fn captured_blob_hash(&self, commit: &str, normalized_path: &str) -> Option<String> {
        if !is_hex_commit(commit) || !is_safe_workspace_relative_path(Path::new(normalized_path)) {
            return None;
        }
        let key = (commit.to_owned(), normalized_path.to_owned());
        if let Some(cached) = self.captured_blob_hashes.borrow().get(&key) {
            return cached.clone();
        }
        let object = format!("{commit}:./{normalized_path}");
        let hash = if self.bounded_commands {
            self.git_output_bytes(&["cat-file", "blob", &object])
                .map(|bytes| memory_drift_content_hash(&bytes))
        } else {
            self.git_invocations
                .set(self.git_invocations.get().saturating_add(1));
            (|| {
                let mut child = Command::new("git")
                    .arg("-C")
                    .arg(&self.workspace_path)
                    .args(["cat-file", "blob", &object])
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok()?;
                // Drain the pipe before waiting, close it and reap the child even
                // on a failed read. Only a successful Git result is evidence.
                let hash = child.stdout.take().and_then(source_content_hash);
                child.wait().ok()?.success().then_some(hash).flatten()
            })()
        };
        self.captured_blob_hashes
            .borrow_mut()
            .insert(key, hash.clone());
        hash
    }

    fn git_output(&self, args: &[&str]) -> Option<String> {
        String::from_utf8(self.git_output_bytes(args)?).ok()
    }

    fn git_output_bytes(&self, args: &[&str]) -> Option<Vec<u8>> {
        self.git_invocations
            .set(self.git_invocations.get().saturating_add(1));
        if self.bounded_commands {
            maintenance_git::output(&self.workspace_path, args)
        } else {
            git_output_bytes(&self.workspace_path, args)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum GitPathChange {
    Unchanged,
    Modified,
    Removed,
    Moved,
    Unverifiable,
}

fn parse_git_path_changes(bytes: &[u8]) -> Option<BTreeMap<String, GitPathChange>> {
    let mut changes = BTreeMap::new();
    if bytes.is_empty() {
        return Some(changes);
    }
    if bytes.last() != Some(&0) {
        return None;
    }
    let mut fields = bytes[..bytes.len() - 1].split(|byte| *byte == 0);
    while let Some(status) = fields.next() {
        let path = String::from_utf8(fields.next()?.to_vec()).ok()?;
        if path.is_empty() {
            return None;
        }
        let change = match status.first().copied()? {
            b'R' | b'C' => {
                let destination = String::from_utf8(fields.next()?.to_vec()).ok()?;
                if destination.is_empty() {
                    return None;
                }
                changes.insert(destination, GitPathChange::Moved);
                GitPathChange::Moved
            }
            b'D' => GitPathChange::Removed,
            b'M' | b'A' | b'T' => GitPathChange::Modified,
            b'U' => GitPathChange::Unverifiable,
            _ => return None,
        };
        changes.insert(path, change);
    }
    Some(changes)
}

#[cfg(test)]
fn git_output(workspace_path: &Path, args: &[&str]) -> Option<String> {
    String::from_utf8(git_output_bytes(workspace_path, args)?).ok()
}

fn git_output_bytes(workspace_path: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(workspace_path)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(output.stdout)
}

fn source_content_hash(mut source: impl std::io::Read) -> Option<String> {
    let mut hasher = blake3::Hasher::new();
    std::io::copy(&mut source, &mut hasher).ok()?;
    Some(format!("blake3:{}", hasher.finalize().to_hex()))
}

fn first_hex_commit(input: &str) -> Option<String> {
    let mut current = String::new();
    for ch in input.chars() {
        if ch.is_ascii_hexdigit() {
            current.push(ch.to_ascii_lowercase());
            if current.len() == 40 {
                return Some(current);
            }
        } else if let Some(commit) = finish_hex_commit(&current) {
            return Some(commit);
        } else {
            current.clear();
        }
    }
    finish_hex_commit(&current)
}

fn finish_hex_commit(candidate: &str) -> Option<String> {
    if is_hex_commit(candidate) {
        Some(candidate.to_owned())
    } else {
        None
    }
}

fn is_hex_commit(candidate: &str) -> bool {
    (7..=40).contains(&candidate.len()) && candidate.chars().all(|ch| ch.is_ascii_hexdigit())
}

fn memory_drift_support_summary_item(item: &MemoryDriftSelectionHint) -> serde_json::Value {
    serde_json::json!({
        "memoryId": memory_drift_support_label(&item.memory_id),
        "driftStatus": item.drift_status.as_str(),
        "severity": memory_drift_support_label(&item.severity),
        "topReason": memory_drift_support_label(&item.top_reason),
        "sourceKind": memory_drift_support_source_kind(item),
        "evidenceCount": item.evidence_count,
        "degradedCode": item.degraded_code.as_deref().map(memory_drift_support_label),
    })
}

fn memory_drift_support_status_counts(
    items: &[MemoryDriftSelectionHint],
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for item in items {
        *counts
            .entry(item.drift_status.as_str().to_owned())
            .or_default() += 1;
    }
    counts
}

fn memory_drift_support_source_kind_counts(
    items: &[MemoryDriftSelectionHint],
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for item in items {
        *counts
            .entry(memory_drift_support_source_kind(item).to_owned())
            .or_default() += 1;
    }
    counts
}

fn memory_drift_support_source_kind(item: &MemoryDriftSelectionHint) -> &'static str {
    let reason = item.top_reason.as_str();
    if reason.starts_with("provenance_chain_") || reason.starts_with("provenance_") {
        "provenance_chain"
    } else if reason.starts_with("code_anchor_") || item.stale_anchor {
        "code_anchor"
    } else if reason.starts_with("pack_item_") {
        "pack_record"
    } else if reason.contains("schema") {
        "schema"
    } else {
        "memory_record"
    }
}

fn memory_drift_support_degraded_codes(report: &MemoryDriftReport) -> Vec<String> {
    let mut codes = report
        .degraded
        .iter()
        .map(|degradation| memory_drift_support_label(&degradation.code))
        .chain(
            report
                .items
                .iter()
                .filter_map(|item| item.degraded_code.as_deref())
                .map(memory_drift_support_label),
        )
        .collect::<Vec<_>>();
    codes.sort();
    codes.dedup();
    codes
}

fn memory_drift_support_label(value: &str) -> String {
    let mut output: String = value
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, ':' | '_' | '-' | '.' | '/') {
                ch
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    if output.is_empty() {
        output.push_str("unknown");
    }
    output
}

fn memory_drift_support_message(value: &str) -> String {
    if value.contains('/') || value.contains('\\') || value.contains('$') || value.contains('`') {
        return "Memory drift summary is unavailable; see degraded code for recovery.".to_owned();
    }
    let mut output = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_graphic() || ch == ' ' {
                ch
            } else {
                ' '
            }
        })
        .collect::<String>();
    output.truncate(180);
    if output.trim().is_empty() {
        "Memory drift summary is unavailable.".to_owned()
    } else {
        output
    }
}

#[must_use]
pub fn memory_drift_report_hint_from_provenance_status(
    memory_id: &str,
    provenance_verification_status: &str,
    provenance_chain_hash: Option<&str>,
) -> MemoryDriftSelectionHint {
    let (status, reason) = match provenance_verification_status.trim() {
        "verified" => (MemoryDriftStatus::Current, "provenance_chain_verified"),
        "mismatch" => (MemoryDriftStatus::Changed, "provenance_chain_mismatch"),
        "missing" => (MemoryDriftStatus::MissingSource, "provenance_chain_missing"),
        "skipped" => (
            MemoryDriftStatus::Unverifiable,
            "provenance_verification_skipped",
        ),
        "unverified" | "" => (
            MemoryDriftStatus::Unverifiable,
            "provenance_not_yet_verified",
        ),
        _ => (
            MemoryDriftStatus::Unverifiable,
            "provenance_verification_status_unknown",
        ),
    };
    let evidence_count = u32::from(
        provenance_chain_hash
            .map(str::trim)
            .is_some_and(|hash| !hash.is_empty()),
    );
    let mut hint = MemoryDriftSelectionHint::new(memory_id, status, reason, evidence_count);
    // `unverified` is the normal initial state for every freshly remembered or
    // revised memory. Keep it visible in drift reports, but do not conflate it
    // with structural pack/lineage corruption that must block claim authority.
    if matches!(provenance_verification_status.trim(), "unverified" | "") {
        hint.degraded_code = None;
    }
    hint
}

#[must_use]
pub fn memory_drift_selection_hint_from_provenance_status(
    memory_id: &str,
    provenance_verification_status: &str,
    provenance_chain_hash: Option<&str>,
) -> Option<MemoryDriftSelectionHint> {
    match provenance_verification_status.trim() {
        "mismatch" | "missing" | "skipped" => {
            Some(memory_drift_report_hint_from_provenance_status(
                memory_id,
                provenance_verification_status,
                provenance_chain_hash,
            ))
        }
        _ => None,
    }
}

#[must_use]
pub fn score_memory_drift(
    previous: &MemoryDriftSnapshot,
    current: &MemoryDriftSnapshot,
    mut factors: MemoryDriftMemoryFactors,
) -> MemoryDriftQueueItem {
    let memory_id = normalized_non_empty(Some(factors.memory_id.as_str()))
        .unwrap_or_else(|| previous.memory_id.clone());
    factors.memory_id.clone_from(&memory_id);
    if factors.suppressed {
        return MemoryDriftQueueItem {
            memory_id,
            drift_status: MemoryDriftStatus::Suppressed,
            priority_score: 0.0,
            priority_score_micros: 0,
            affected_anchor_count: 0,
            total_anchor_count: previous.anchors.len(),
            change_magnitude: 0.0,
            factors,
            reason_codes: vec!["suppressed_by_policy".to_owned()],
            comparisons: Vec::new(),
        };
    }

    let mut current_by_key = BTreeMap::<String, &MemoryDriftAnchor>::new();
    for anchor in &current.anchors {
        current_by_key.insert(anchor.identity_key(), anchor);
    }

    let mut comparisons = Vec::new();
    let mut aggregate_status = if previous.anchors.is_empty() {
        MemoryDriftStatus::Unverifiable
    } else {
        MemoryDriftStatus::Current
    };

    for previous_anchor in &previous.anchors {
        let comparison = compare_memory_drift_anchor(previous_anchor, &current_by_key);
        if comparison.drift_status.severity_rank() > aggregate_status.severity_rank() {
            aggregate_status = comparison.drift_status;
        }
        comparisons.push(comparison);
    }
    comparisons.sort_by(|left, right| {
        left.anchor_kind
            .cmp(&right.anchor_kind)
            .then_with(|| left.anchor_label.cmp(&right.anchor_label))
    });

    let affected_anchor_count = comparisons
        .iter()
        .filter(|comparison| comparison.drift_status != MemoryDriftStatus::Current)
        .count();
    let total_anchor_count = previous.anchors.len();
    let change_magnitude = if total_anchor_count == 0 {
        1.0
    } else {
        affected_anchor_count as f64 / total_anchor_count as f64
    };
    let mut reason_codes = comparisons
        .iter()
        .flat_map(|comparison| comparison.reason_codes.iter().cloned())
        .collect::<Vec<_>>();
    if comparisons.is_empty() {
        reason_codes.push("no_previous_evidence".to_owned());
    }
    reason_codes.sort();
    reason_codes.dedup();

    let priority_score_micros = drift_priority_score_micros(
        aggregate_status,
        affected_anchor_count,
        total_anchor_count,
        &factors,
    );
    MemoryDriftQueueItem {
        memory_id,
        drift_status: aggregate_status,
        priority_score: priority_score_micros as f64 / 1_000_000.0,
        priority_score_micros,
        affected_anchor_count,
        total_anchor_count,
        change_magnitude,
        factors,
        reason_codes,
        comparisons,
    }
}

#[must_use]
pub fn memory_drift_content_hash(bytes: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(bytes).to_hex())
}

#[must_use]
pub fn memory_drift_path_hash(path: &Path) -> String {
    memory_drift_content_hash(normalized_path_string(path).as_bytes())
}

#[must_use]
pub fn redacted_path_label(path: &Path) -> String {
    let path_hash = blake3_prefix(normalized_path_string(path).as_bytes(), 16);
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.trim().is_empty())
        .unwrap_or("path");
    let file_name = if contains_sensitive_label(file_name) {
        "redacted".to_owned()
    } else {
        sanitized_label_segment(file_name)
    };
    format!("path:{file_name}:{path_hash}")
}

#[must_use]
pub fn hash_bounded_source_window(
    bytes: &[u8],
    max_window_bytes: usize,
) -> MemoryDriftWindowDigest {
    let end_byte = bytes.len().min(max_window_bytes);
    let window = &bytes[..end_byte];
    MemoryDriftWindowDigest {
        content_hash: memory_drift_content_hash(window),
        source_window: MemoryDriftSourceWindow::new(0, end_byte, bytes.len()),
    }
}

#[must_use]
pub fn classify_source_bytes(bytes: &[u8], max_window_bytes: usize) -> MemoryDriftAnchorStatus {
    if bytes.contains(&0) {
        MemoryDriftAnchorStatus::BinarySource
    } else if bytes.len() > max_window_bytes {
        MemoryDriftAnchorStatus::TooLarge
    } else {
        MemoryDriftAnchorStatus::Captured
    }
}

fn compare_memory_drift_anchor(
    previous: &MemoryDriftAnchor,
    current_by_key: &BTreeMap<String, &MemoryDriftAnchor>,
) -> MemoryDriftAnchorComparison {
    let current = current_by_key.get(&previous.identity_key()).copied();
    let (drift_status, current_content_hash, current_metadata_hash, mut reason_codes) =
        match current {
            None => (
                MemoryDriftStatus::StaleAnchor,
                None,
                None,
                vec!["anchor_not_in_current_snapshot".to_owned()],
            ),
            Some(current_anchor) => {
                let current_content_hash = current_anchor.content_hash.clone();
                let current_metadata_hash = Some(current_anchor.metadata_hash.clone());
                let (status, reason) = match current_anchor.status {
                    MemoryDriftAnchorStatus::MissingSource => {
                        (MemoryDriftStatus::MissingSource, "source_missing")
                    }
                    MemoryDriftAnchorStatus::Unavailable => {
                        (MemoryDriftStatus::Unverifiable, "source_unavailable")
                    }
                    MemoryDriftAnchorStatus::BinarySource => {
                        (MemoryDriftStatus::Unverifiable, "binary_source")
                    }
                    MemoryDriftAnchorStatus::Redacted => {
                        (MemoryDriftStatus::Unverifiable, "source_redacted")
                    }
                    MemoryDriftAnchorStatus::TooLarge => {
                        if previous.content_hash.as_deref()
                            != current_anchor.content_hash.as_deref()
                        {
                            (MemoryDriftStatus::Changed, "bounded_hash_changed")
                        } else if previous.metadata_hash.as_str()
                            != current_anchor.metadata_hash.as_str()
                        {
                            (MemoryDriftStatus::StaleAnchor, "metadata_changed")
                        } else {
                            (MemoryDriftStatus::Current, "anchor_current")
                        }
                    }
                    MemoryDriftAnchorStatus::Captured => {
                        if previous.content_hash.is_none() || current_anchor.content_hash.is_none()
                        {
                            (MemoryDriftStatus::Unverifiable, "content_hash_unavailable")
                        } else if previous.content_hash.as_deref()
                            != current_anchor.content_hash.as_deref()
                        {
                            (MemoryDriftStatus::Changed, "content_hash_changed")
                        } else if previous.metadata_hash.as_str()
                            != current_anchor.metadata_hash.as_str()
                        {
                            (MemoryDriftStatus::StaleAnchor, "metadata_changed")
                        } else {
                            (MemoryDriftStatus::Current, "anchor_current")
                        }
                    }
                };
                (
                    status,
                    current_content_hash,
                    current_metadata_hash,
                    vec![reason.to_owned()],
                )
            }
        };
    if drift_status != MemoryDriftStatus::Current {
        reason_codes.push(format!("kind:{}", previous.kind.as_str()));
    }
    reason_codes.sort();
    reason_codes.dedup();

    MemoryDriftAnchorComparison {
        anchor_label: previous.label.clone(),
        anchor_kind: previous.kind,
        drift_status,
        previous_content_hash: previous.content_hash.clone(),
        current_content_hash,
        previous_metadata_hash: previous.metadata_hash.clone(),
        current_metadata_hash,
        reason_codes,
    }
}

fn drift_priority_score_micros(
    drift_status: MemoryDriftStatus,
    affected_anchor_count: usize,
    total_anchor_count: usize,
    factors: &MemoryDriftMemoryFactors,
) -> u64 {
    let mut score = drift_status.base_score_micros();
    let magnitude_micros = if total_anchor_count == 0 {
        150_000
    } else {
        ((affected_anchor_count as u64).saturating_mul(150_000) / total_anchor_count as u64)
            .min(150_000)
    };
    score = score.saturating_add(magnitude_micros);
    score = score
        .saturating_add(unit_score_micros(factors.importance).saturating_mul(100_000) / 1_000_000);
    let trust_micros =
        unit_score_micros(factors.trust_score).max(trust_class_micros(&factors.trust_class));
    score = score.saturating_add(trust_micros.saturating_mul(70_000) / 1_000_000);
    score = score.saturating_add(u64::from(factors.recent_pack_inclusions.min(5)) * 20_000);
    score = score.saturating_add(u64::from(factors.downstream_graph_refs.min(20)) * 5_000);
    score = score.saturating_add(u64::from(factors.days_since_validation.min(365)) * 80_000 / 365);
    score.min(1_000_000)
}

fn unit_score_micros(value: f64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        0
    } else if value >= 1.0 {
        1_000_000
    } else {
        (value * 1_000_000.0).round() as u64
    }
}

fn trust_class_micros(trust_class: &str) -> u64 {
    match trust_class.trim() {
        "human_explicit" => 850_000,
        "peer_human_attested" => 750_000,
        "agent_validated" => 650_000,
        "agent_assertion" => 500_000,
        "cass_evidence" => 450_000,
        "legacy_import" => 300_000,
        _ => 250_000,
    }
}

fn memory_drift_metadata_hash(
    kind: MemoryDriftAnchorKind,
    label: &str,
    status: MemoryDriftAnchorStatus,
    source_window: &Option<MemoryDriftSourceWindow>,
    freshness: &MemoryDriftFreshness,
    metadata: &BTreeMap<String, String>,
) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct MetadataHashInput<'a> {
        kind: MemoryDriftAnchorKind,
        label: &'a str,
        status: MemoryDriftAnchorStatus,
        source_window: &'a Option<MemoryDriftSourceWindow>,
        freshness: &'a MemoryDriftFreshness,
        metadata: &'a BTreeMap<String, String>,
    }

    let input = MetadataHashInput {
        kind,
        label,
        status,
        source_window,
        freshness,
        metadata,
    };
    let bytes = serde_json::to_vec(&input).unwrap_or_else(|_| label.as_bytes().to_vec());
    memory_drift_content_hash(&bytes)
}

fn redacted_anchor_label(kind: MemoryDriftAnchorKind, value: &str) -> String {
    match kind {
        MemoryDriftAnchorKind::FilePath => redacted_path_label(Path::new(value)),
        MemoryDriftAnchorKind::CommandHash => {
            format!("command:{}", blake3_prefix(value.as_bytes(), 16))
        }
        MemoryDriftAnchorKind::LineSpanHash => {
            format!("line_span:{}", blake3_prefix(value.as_bytes(), 16))
        }
        MemoryDriftAnchorKind::SessionFragmentHash => {
            format!("session_fragment:{}", blake3_prefix(value.as_bytes(), 16))
        }
        MemoryDriftAnchorKind::SchemaId
        | MemoryDriftAnchorKind::BeadId
        | MemoryDriftAnchorKind::CommitHash
        | MemoryDriftAnchorKind::Symbol => sanitized_label_segment(value),
    }
}

fn select_line_span(source: &str, start_line: usize, end_line: usize) -> String {
    let normalized_start = start_line.max(1);
    let normalized_end = end_line.max(normalized_start);
    source
        .lines()
        .enumerate()
        .filter_map(|(index, line)| {
            let line_number = index + 1;
            if (normalized_start..=normalized_end).contains(&line_number) {
                Some(line)
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalized_non_empty(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn normalized_path_string(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn sanitized_label_segment(value: &str) -> String {
    let mut output: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    if output.is_empty() {
        output.push_str("unknown");
    }
    output
}

fn contains_sensitive_label(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    [
        "password",
        "secret",
        "api_key",
        "apikey",
        "token",
        "credential",
        "private_key",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

fn blake3_prefix(bytes: &[u8], chars: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = blake3::hash(bytes);
    let mut output = String::with_capacity(chars);
    for byte in digest.as_bytes() {
        if output.len() >= chars {
            break;
        }
        output.push(HEX[(byte >> 4) as usize] as char);
        if output.len() >= chars {
            break;
        }
        output.push(HEX[(byte & 0x0F) as usize] as char);
    }
    output
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;
    use crate::db::{
        CreateMemoryInput, CreatePackItemInput, CreatePackRecordInput, CreateWorkspaceInput,
    };

    #[test]
    fn peer_human_attested_drift_weight_matches_initial_confidence_order() {
        assert_eq!(trust_class_micros("peer_human_attested"), 750_000);
        assert!(trust_class_micros("human_explicit") > trust_class_micros("peer_human_attested"));
        assert!(trust_class_micros("peer_human_attested") > trust_class_micros("agent_validated"));
    }

    fn sample_snapshot(anchors: Vec<MemoryDriftAnchor>) -> MemoryDriftSnapshot {
        MemoryDriftSnapshot::new(
            "mem_123",
            Some("workspace_abc"),
            Some("2026-05-19T10:00:00Z"),
            16,
            anchors,
        )
    }

    fn recent_pack_test_connection(
        workspace_path: &Path,
    ) -> Result<(DbConnection, String), String> {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let workspace_id = stable_workspace_id(workspace_path);
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("recent pack drift test".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        Ok((connection, workspace_id))
    }

    fn recent_pack_test_memory_input(workspace_id: &str, content: &str) -> CreateMemoryInput {
        CreateMemoryInput {
            workspace_id: workspace_id.to_owned(),
            level: "procedural".to_owned(),
            kind: "rule".to_owned(),
            content: content.to_owned(),
            workflow_id: None,
            confidence: 0.9,
            utility: 0.8,
            importance: 0.7,
            provenance_uri: None,
            trust_class: "agent_assertion".to_owned(),
            trust_subclass: None,
            tags: Vec::new(),
            valid_from: None,
            valid_to: None,
        }
    }

    fn insert_recent_pack_test_memory(
        connection: &DbConnection,
        workspace_id: &str,
        memory_id: &str,
        verified: bool,
    ) -> Result<(), String> {
        connection
            .insert_memory(
                memory_id,
                &recent_pack_test_memory_input(workspace_id, "Bounded recent-pack drift rule."),
            )
            .map_err(|error| error.to_string())?;
        if verified {
            connection
                .execute_raw(&format!(
                    "UPDATE memories SET provenance_verification_status = 'verified', provenance_chain_hash = 'blake3:verified' WHERE id = '{memory_id}'"
                ))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn insert_recent_pack_test_record(
        connection: &DbConnection,
        workspace_id: &str,
        pack_seed: &str,
        memory_id: &str,
        selected_at: &str,
    ) -> Result<(), String> {
        let pack_seed_hash = blake3::hash(pack_seed.as_bytes()).to_hex().to_string();
        let pack_id = format!("pack_{}", &pack_seed_hash[..26]);
        let persisted_at = if DateTime::parse_from_rfc3339(selected_at).is_ok() {
            selected_at
        } else {
            "2030-01-07T00:00:00Z"
        };
        connection
            .insert_pack_record_at(
                &pack_id,
                &CreatePackRecordInput {
                    task_paths: Vec::new(),
                    workspace_id: workspace_id.to_owned(),
                    query: "recent pack drift test".to_owned(),
                    profile: "balanced".to_owned(),
                    max_tokens: 512,
                    used_tokens: 32,
                    item_count: 1,
                    omitted_count: 0,
                    pack_hash: format!("blake3:{pack_seed_hash}"),
                    degraded_json: None,
                    created_by: Some("memory-drift-test".to_owned()),
                },
                &[CreatePackItemInput {
                    pack_id: pack_id.clone(),
                    memory_id: memory_id.to_owned(),
                    rank: 1,
                    section: "procedural_rules".to_owned(),
                    estimated_tokens: 32,
                    relevance: 0.8,
                    utility: 0.7,
                    combined_score: None,
                    attempt_family_multiplicity: None,
                    why: "test selection".to_owned(),
                    diversity_key: None,
                    provenance_json: "{}".to_owned(),
                    trust_class: "agent_assertion".to_owned(),
                    trust_subclass: None,
                }],
                &[],
                persisted_at,
            )
            .map_err(|error| error.to_string())?;
        if persisted_at != selected_at {
            connection
                .execute_raw(&format!(
                    "UPDATE pack_records SET created_at = '{selected_at}' WHERE id = '{pack_id}'"
                ))
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn recent_pack_test_report(
        connection: &DbConnection,
        workspace_path: &Path,
        workspace_id: &str,
        as_of: &str,
    ) -> Result<Vec<MemoryDriftSelectionHint>, String> {
        let as_of = DateTime::parse_from_rfc3339(as_of)
            .map_err(|error| error.to_string())?
            .with_timezone(&Utc);
        memory_drift_report_recent_pack_items(
            connection,
            workspace_path,
            workspace_id,
            50,
            Some(as_of),
        )
        .map(|(items, _)| items)
        .map_err(|error| error.to_string())
    }

    #[test]
    fn recent_pack_horizon_includes_exact_boundary_and_excludes_strictly_older_rows()
    -> Result<(), String> {
        let workspace_path = Path::new("/tmp/ee-memory-drift-horizon");
        let (connection, workspace_id) = recent_pack_test_connection(workspace_path)?;
        let boundary_id = crate::testing::mem("driftboundary");
        let older_id = crate::testing::mem("driftolder");
        insert_recent_pack_test_memory(&connection, &workspace_id, &boundary_id, false)?;
        insert_recent_pack_test_memory(&connection, &workspace_id, &older_id, false)?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_boundary",
            &boundary_id,
            "2030-01-01T00:00:00Z",
        )?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_older",
            &older_id,
            "2029-12-31T23:59:59Z",
        )?;

        let report = recent_pack_test_report(
            &connection,
            workspace_path,
            &workspace_id,
            "2030-01-08T00:00:00Z",
        )?;
        assert_eq!(report.len(), 1);
        assert_eq!(report[0].memory_id, boundary_id);
        assert_eq!(report[0].drift_status, MemoryDriftStatus::Unverifiable);
        assert!(report.iter().all(|item| item.memory_id != older_id));
        Ok(())
    }

    #[test]
    fn recent_pack_old_only_affected_selection_yields_empty_claim_window() -> Result<(), String> {
        let workspace_path = Path::new("/tmp/ee-memory-drift-old-only");
        let (connection, workspace_id) = recent_pack_test_connection(workspace_path)?;
        let old_id = crate::testing::mem("driftoldonly");
        insert_recent_pack_test_memory(&connection, &workspace_id, &old_id, false)?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_old_only",
            &old_id,
            "2029-12-31T23:59:59Z",
        )?;

        let report = recent_pack_test_report(
            &connection,
            workspace_path,
            &workspace_id,
            "2030-01-08T00:00:00Z",
        )?;
        assert!(
            report.is_empty(),
            "strictly pre-horizon drift must not retain claim authority: {report:?}"
        );
        Ok(())
    }

    #[test]
    fn recent_pack_dangling_memory_row_fails_closed_as_unverifiable() -> Result<(), String> {
        let workspace_path = Path::new("/tmp/ee-memory-drift-dangling-pack-item");
        let (connection, workspace_id) = recent_pack_test_connection(workspace_path)?;
        let memory_id = crate::testing::mem("driftdanglingselection");
        let pack_seed = "pack_drift_dangling_selection";
        let pack_seed_hash = blake3::hash(pack_seed.as_bytes()).to_hex().to_string();
        let pack_id = format!("pack_{}", &pack_seed_hash[..26]);
        insert_recent_pack_test_memory(&connection, &workspace_id, &memory_id, true)?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            pack_seed,
            &memory_id,
            "2030-01-07T00:00:00Z",
        )?;

        // A normal delete cascades to pack_items. Disable FK enforcement only
        // long enough to simulate an imported/corrupt database whose persisted
        // pack selection points at a memory row that cannot be resolved.
        connection
            .execute_raw("PRAGMA foreign_keys = OFF")
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw(&format!("DELETE FROM memories WHERE id = '{memory_id}'"))
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw("PRAGMA foreign_keys = ON")
            .map_err(|error| error.to_string())?;

        let persisted_items = connection
            .list_pack_items_for_memory_drift(&workspace_id, 50)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            persisted_items.len(),
            1,
            "dangling selection fixture must persist"
        );

        // The integrity-bound ledger, not the denormalized pack_items table,
        // is the authoritative selection source. Simulate a normal cascade or
        // partial import that removes the projection row while retaining the
        // pack record and prove the missing memory still cannot false-clear.
        connection
            .execute_raw(&format!(
                "DELETE FROM pack_items WHERE pack_id = '{pack_id}'"
            ))
            .map_err(|error| error.to_string())?;
        let projected_items = connection
            .list_pack_items_for_memory_drift(&workspace_id, 50)
            .map_err(|error| error.to_string())?;
        assert!(
            projected_items.is_empty(),
            "test must remove the denormalized pack-item projection"
        );

        let report = recent_pack_test_report(
            &connection,
            workspace_path,
            &workspace_id,
            "2030-01-08T00:00:00Z",
        )?;
        assert_eq!(report.len(), 1);
        assert_eq!(
            report[0].memory_id,
            crate::models::public_memory_id(&memory_id)
        );
        assert_eq!(report[0].top_reason, "pack_item_memory_row_missing");
        assert_eq!(report[0].drift_status, MemoryDriftStatus::Unverifiable);
        assert_eq!(
            report[0].degraded_code.as_deref(),
            Some("memory_drift_source_unverifiable")
        );
        Ok(())
    }

    #[test]
    fn recent_pack_malformed_and_future_timestamps_fail_closed() -> Result<(), String> {
        let workspace_path = Path::new("/tmp/ee-memory-drift-timestamps");
        let (connection, workspace_id) = recent_pack_test_connection(workspace_path)?;
        let malformed_id = crate::testing::mem("driftmalformed");
        let future_id = crate::testing::mem("driftfuture");
        insert_recent_pack_test_memory(&connection, &workspace_id, &malformed_id, true)?;
        insert_recent_pack_test_memory(&connection, &workspace_id, &future_id, true)?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_malformed",
            &malformed_id,
            "not-a-timestamp",
        )?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_future",
            &future_id,
            "2030-01-08T00:00:01Z",
        )?;

        let report = recent_pack_test_report(
            &connection,
            workspace_path,
            &workspace_id,
            "2030-01-08T00:00:00Z",
        )?;
        let reasons = report
            .iter()
            .map(|item| item.top_reason.as_str())
            .collect::<BTreeSet<_>>();
        assert!(reasons.contains("pack_item_ledger_timestamp_mismatch"));
        assert!(reasons.contains("pack_item_selected_at_future"));
        assert!(report.iter().all(|item| {
            item.drift_status == MemoryDriftStatus::Unverifiable
                && item.degraded_code.as_deref() == Some("memory_drift_source_unverifiable")
        }));
        Ok(())
    }

    #[test]
    fn recent_pack_insertion_admission_cannot_hide_low_sorting_malformed_timestamp()
    -> Result<(), String> {
        let workspace_path = Path::new("/tmp/ee-memory-drift-malformed-admission");
        let (connection, workspace_id) = recent_pack_test_connection(workspace_path)?;
        for index in 0..50 {
            let memory_id = crate::testing::mem(&format!("driftvalid{index:02}"));
            let pack_id = format!("pack_drift_valid_{index:02}");
            insert_recent_pack_test_memory(&connection, &workspace_id, &memory_id, true)?;
            insert_recent_pack_test_record(
                &connection,
                &workspace_id,
                &pack_id,
                &memory_id,
                "2030-01-07T00:00:00Z",
            )?;
        }
        let malformed_id = crate::testing::mem("driftlowsortmalformed");
        let malformed_pack_seed = "pack_drift_low_sort_malformed";
        let malformed_pack_seed_hash = blake3::hash(malformed_pack_seed.as_bytes())
            .to_hex()
            .to_string();
        let malformed_pack_id = format!("pack_{}", &malformed_pack_seed_hash[..26]);
        insert_recent_pack_test_memory(&connection, &workspace_id, &malformed_id, true)?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            malformed_pack_seed,
            &malformed_id,
            "!",
        )?;

        let report = recent_pack_test_report(
            &connection,
            workspace_path,
            &workspace_id,
            "2030-01-08T00:00:00Z",
        )?;
        let malformed = report
            .iter()
            .find(|item| item.top_reason == "pack_item_ledger_timestamp_mismatch")
            .ok_or_else(|| {
                "newest inserted malformed timestamp was hidden by bounded admission".to_owned()
            })?;
        assert_eq!(
            malformed.memory_id,
            crate::models::public_memory_id(&malformed_pack_id),
            "a record-binding failure must identify the trusted pack record, not untrusted ledger content"
        );
        assert_eq!(malformed.top_reason, "pack_item_ledger_timestamp_mismatch");
        assert_eq!(
            malformed.degraded_code.as_deref(),
            Some("memory_drift_source_unverifiable")
        );
        Ok(())
    }

    #[test]
    fn recent_pack_output_limit_does_not_hide_later_ranked_drift() -> Result<(), String> {
        let workspace_path = Path::new("/tmp/ee-memory-drift-pack-output-limit");
        let (connection, workspace_id) = recent_pack_test_connection(workspace_path)?;
        let pack_id = "pack_01j00000000000000000000000";
        let mut items = Vec::new();
        let mut drifted_id = String::new();
        for rank in 1..=17_u32 {
            let memory_id = crate::testing::mem(&format!("driftpackrank{rank:02}"));
            insert_recent_pack_test_memory(&connection, &workspace_id, &memory_id, true)?;
            if rank == 17 {
                connection
                    .execute_raw(&format!(
                        "UPDATE memories SET provenance_verification_status = 'mismatch' WHERE id = '{memory_id}'"
                    ))
                    .map_err(|error| error.to_string())?;
                drifted_id = memory_id.clone();
            }
            items.push(CreatePackItemInput {
                pack_id: pack_id.to_owned(),
                memory_id,
                rank,
                section: "procedural_rules".to_owned(),
                estimated_tokens: 16,
                relevance: 0.8,
                utility: 0.7,
                combined_score: None,
                attempt_family_multiplicity: None,
                why: "output limit regression".to_owned(),
                diversity_key: None,
                provenance_json: "{}".to_owned(),
                trust_class: "agent_assertion".to_owned(),
                trust_subclass: None,
            });
        }
        connection
            .insert_pack_record_at(
                pack_id,
                &CreatePackRecordInput {
                    task_paths: Vec::new(),
                    workspace_id: workspace_id.clone(),
                    query: "output limit regression".to_owned(),
                    profile: "balanced".to_owned(),
                    max_tokens: 1024,
                    used_tokens: 272,
                    item_count: 17,
                    omitted_count: 0,
                    pack_hash: format!(
                        "blake3:{}",
                        blake3::hash(b"output-limit-regression").to_hex()
                    ),
                    degraded_json: None,
                    created_by: Some("memory-drift-test".to_owned()),
                },
                &items,
                &[],
                "2030-01-07T00:00:00Z",
            )
            .map_err(|error| error.to_string())?;

        let (report, generated_at) = memory_drift_report_recent_pack_items(
            &connection,
            workspace_path,
            &workspace_id,
            16,
            Some(
                DateTime::parse_from_rfc3339("2030-01-08T00:00:00Z")
                    .map_err(|error| error.to_string())?
                    .with_timezone(&Utc),
            ),
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(generated_at.as_deref(), Some("2030-01-08T00:00:00+00:00"));
        assert!(report.iter().any(|item| {
            item.memory_id == drifted_id
                && item.degraded_code.as_deref() == Some("memory_drift_source_changed")
        }));

        let (truncated, _) = memory_drift_report_recent_pack_items_with_scan_cap(
            &connection,
            workspace_path,
            &workspace_id,
            16,
            Some(
                DateTime::parse_from_rfc3339("2030-01-08T00:00:00Z")
                    .map_err(|error| error.to_string())?
                    .with_timezone(&Utc),
            ),
            16,
        )
        .map_err(|error| error.to_string())?;
        assert!(truncated.iter().any(|item| {
            item.top_reason == "pack_item_authority_scan_truncated"
                && item.degraded_code.as_deref() == Some("memory_drift_source_unverifiable")
        }));
        Ok(())
    }

    #[test]
    fn recent_pack_minimum_clock_returns_error_instead_of_panicking() -> Result<(), String> {
        let workspace_path = Path::new("/tmp/ee-memory-drift-minimum-clock");
        let (connection, workspace_id) = recent_pack_test_connection(workspace_path)?;
        let error = memory_drift_report_recent_pack_items(
            &connection,
            workspace_path,
            &workspace_id,
            16,
            Some(DateTime::<Utc>::MIN_UTC),
        )
        .expect_err("minimum clock cannot represent the seven-day horizon");
        assert!(error.message().contains("seven-day horizon"));
        Ok(())
    }

    #[test]
    fn recent_pack_newest_revision_selection_controls_chain_authority() -> Result<(), String> {
        let workspace_path = Path::new("/tmp/ee-memory-drift-revisions");
        let (connection, workspace_id) = recent_pack_test_connection(workspace_path)?;

        let blocked_old = crate::testing::mem("driftblockedold");
        let blocked_live = crate::testing::mem("driftblockedlive");
        insert_recent_pack_test_memory(&connection, &workspace_id, &blocked_old, true)?;
        connection
            .mark_memory_superseded(&blocked_old, "2030-01-07T00:00:00Z")
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory_revision(
                &blocked_live,
                &blocked_old,
                &recent_pack_test_memory_input(&workspace_id, "Current blocked-chain revision."),
            )
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw(&format!(
                "UPDATE memories SET provenance_verification_status = 'verified', provenance_chain_hash = 'blake3:verified' WHERE id = '{blocked_live}'"
            ))
            .map_err(|error| error.to_string())?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_blocked_old",
            &blocked_old,
            "2030-01-07T12:00:00Z",
        )?;

        let cleared_old = crate::testing::mem("driftclearedold");
        let cleared_live = crate::testing::mem("driftclearedlive");
        insert_recent_pack_test_memory(&connection, &workspace_id, &cleared_old, true)?;
        connection
            .mark_memory_superseded(&cleared_old, "2030-01-06T00:00:00Z")
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory_revision(
                &cleared_live,
                &cleared_old,
                &recent_pack_test_memory_input(&workspace_id, "Current cleared-chain revision."),
            )
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw(&format!(
                "UPDATE memories SET provenance_verification_status = 'verified', provenance_chain_hash = 'blake3:verified' WHERE id = '{cleared_live}'"
            ))
            .map_err(|error| error.to_string())?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_cleared_old",
            &cleared_old,
            "2030-01-06T12:00:00Z",
        )?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_cleared_live",
            &cleared_live,
            "2030-01-07T12:00:01Z",
        )?;

        let report = recent_pack_test_report(
            &connection,
            workspace_path,
            &workspace_id,
            "2030-01-08T00:00:00Z",
        )?;
        let blocked = report
            .iter()
            .find(|item| item.memory_id == blocked_old)
            .ok_or_else(|| "superseded newest selection must remain in report".to_owned())?;
        assert_eq!(blocked.top_reason, "pack_item_superseded_since_selection");
        assert_eq!(blocked.drift_status, MemoryDriftStatus::Unverifiable);
        assert!(report.iter().any(|item| {
            item.memory_id == cleared_live && item.drift_status == MemoryDriftStatus::Current
        }));
        assert!(report.iter().all(|item| item.memory_id != cleared_old));

        let recovery = MemoryDriftReport::new(MemoryDriftReportMode::RecentPackItems, None, report)
            .recovery_actions;
        assert!(recovery.iter().any(|action| {
            action.kind == "rerun_source_validation"
                && action.command.as_deref() == Some("ee pack \"<TASK>\" --workspace . --json")
                && action
                    .description
                    .contains("cannot rewrite an old pack selection")
        }));
        assert!(recovery.iter().any(|action| {
            action.kind == "revise_memory"
                && action.command.as_deref()
                    == Some("ee memory revise <CURRENT_MEMORY_ID> --provenance-uri <URI> --reason correction --json")
                && action.description.contains("run a fresh pack")
        }));
        Ok(())
    }

    #[test]
    fn recent_pack_requires_exactly_one_live_revision_head() -> Result<(), String> {
        let workspace_path = Path::new("/tmp/ee-memory-drift-live-heads");
        let (connection, workspace_id) = recent_pack_test_connection(workspace_path)?;

        let missing_head = crate::testing::mem("driftmissinghead");
        insert_recent_pack_test_memory(&connection, &workspace_id, &missing_head, true)?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_missing_head",
            &missing_head,
            "2030-01-07T00:00:00Z",
        )?;
        connection
            .mark_memory_superseded(&missing_head, "2030-01-07T00:00:01Z")
            .map_err(|error| error.to_string())?;

        let ambiguous_first = crate::testing::mem("driftambiguousfirst");
        let ambiguous_second = crate::testing::mem("driftambiguousecond");
        insert_recent_pack_test_memory(&connection, &workspace_id, &ambiguous_first, true)?;
        connection
            .insert_memory_revision(
                &ambiguous_second,
                &ambiguous_first,
                &recent_pack_test_memory_input(&workspace_id, "Second live head."),
            )
            .map_err(|error| error.to_string())?;
        insert_recent_pack_test_record(
            &connection,
            &workspace_id,
            "pack_drift_ambiguous_head",
            &ambiguous_first,
            "2030-01-07T00:00:02Z",
        )?;

        let report = recent_pack_test_report(
            &connection,
            workspace_path,
            &workspace_id,
            "2030-01-08T00:00:00Z",
        )?;
        let reasons = report
            .iter()
            .map(|item| item.top_reason.as_str())
            .collect::<BTreeSet<_>>();
        assert!(reasons.contains("pack_item_live_revision_missing"));
        assert!(reasons.contains("pack_item_live_revision_ambiguous"));

        assert!(
            connection
                .list_live_memory_revisions_for_logical_id(&workspace_id, &missing_head)
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        assert_eq!(
            connection
                .list_live_memory_revisions_for_logical_id(&workspace_id, &ambiguous_first)
                .map_err(|error| error.to_string())?
                .len(),
            2
        );
        assert!(
            connection
                .list_live_memory_revisions_for_logical_id("wsp_other", &ambiguous_first)
                .map_err(|error| error.to_string())?
                .is_empty()
        );

        let tombstoned = crate::testing::mem("drifttombstonedhead");
        insert_recent_pack_test_memory(&connection, &workspace_id, &tombstoned, true)?;
        assert!(
            connection
                .tombstone_memory(&tombstoned)
                .map_err(|error| error.to_string())?
        );
        assert!(
            connection
                .list_live_memory_revisions_for_logical_id(&workspace_id, &tombstoned)
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn stable_hashing_is_deterministic() {
        let left = memory_drift_content_hash(b"same source window");
        let right = memory_drift_content_hash(b"same source window");
        assert_eq!(left, right);
        assert!(left.starts_with("blake3:"));
    }

    #[test]
    fn path_redaction_removes_parent_directories() {
        let label = redacted_path_label(Path::new(
            "/Users/jemanuel/projects/eidetic_engine_cli/src/core/memory_drift.rs",
        ));
        assert!(label.starts_with("path:memory_drift.rs:"));
        assert!(!label.contains("/Users"));
        assert!(!label.contains("projects/eidetic_engine_cli"));
    }

    #[test]
    fn anchors_redact_sensitive_paths_and_command_text() {
        let path_anchor = MemoryDriftAnchor::source_bytes(
            Path::new("/Users/example/project/private/api_key_secret.rs"),
            b"token = \"do-not-render\"\n",
            64,
            None,
            None,
        );
        let path_json = serde_json::to_string(&path_anchor).expect("path anchor serializes");
        assert!(path_anchor.label.starts_with("path:redacted:"));
        assert!(!path_json.contains("/Users/example"));
        assert!(!path_json.contains("api_key_secret.rs"));
        assert!(!path_json.contains("do-not-render"));

        let command_anchor = MemoryDriftAnchor::identifier(
            MemoryDriftAnchorKind::CommandHash,
            "cargo test --lib memory_drift -- password=secret",
            Some("2026-05-19T10:00:01Z"),
        );
        let command_json =
            serde_json::to_string(&command_anchor).expect("command anchor serializes");
        assert!(command_anchor.label.starts_with("command:"));
        assert!(!command_json.contains("cargo test"));
        assert!(!command_json.contains("password=secret"));
    }

    #[test]
    fn source_windows_are_bounded_for_large_files() {
        let bytes = b"abcdefghijklmnopqrstuvwxyz";
        let anchor = MemoryDriftAnchor::source_bytes(
            Path::new("/Users/example/project/src/lib.rs"),
            bytes,
            8,
            None,
            None,
        );
        assert_eq!(anchor.status, MemoryDriftAnchorStatus::TooLarge);
        assert_eq!(
            anchor.source_window,
            Some(MemoryDriftSourceWindow {
                start_byte: 0,
                end_byte: 8,
                byte_len: 26,
                truncated: true,
            })
        );
        assert_eq!(
            anchor.content_hash,
            Some(memory_drift_content_hash(b"abcdefgh"))
        );
    }

    #[test]
    fn binary_sources_are_classified_without_raw_content() {
        let anchor = MemoryDriftAnchor::source_bytes(
            Path::new("/Users/example/project/blob.bin"),
            b"abc\0def",
            32,
            None,
            None,
        );
        assert_eq!(anchor.status, MemoryDriftAnchorStatus::BinarySource);
        assert_eq!(
            anchor.freshness.unavailable_reason,
            Some("binary_source".to_owned())
        );
    }

    #[test]
    fn missing_sources_record_unavailable_reason() {
        let anchor = MemoryDriftAnchor::missing_file(
            Path::new("/Users/example/project/missing.rs"),
            "not_found",
            None,
        );
        assert_eq!(anchor.status, MemoryDriftAnchorStatus::MissingSource);
        assert_eq!(
            anchor.freshness.unavailable_reason,
            Some("not_found".to_owned())
        );
        assert!(anchor.content_hash.is_none());
    }

    #[test]
    fn reordered_evidence_serializes_identically_after_volatile_scrub() {
        let file_anchor = MemoryDriftAnchor::source_bytes(
            Path::new("/Users/example/project/src/lib.rs"),
            b"pub fn alpha() {}\n",
            64,
            Some("2026-05-19T10:00:00Z"),
            Some("2026-05-19T09:00:00Z"),
        );
        let command_anchor = MemoryDriftAnchor::identifier(
            MemoryDriftAnchorKind::CommandHash,
            "cargo test --lib memory_drift -- --nocapture",
            Some("2026-05-19T10:00:01Z"),
        );

        let left = sample_snapshot(vec![file_anchor.clone(), command_anchor.clone()])
            .volatile_scrubbed()
            .stable_json()
            .expect("snapshot serializes");
        let right = sample_snapshot(vec![command_anchor, file_anchor])
            .volatile_scrubbed()
            .stable_json()
            .expect("snapshot serializes");
        assert_eq!(left, right);
    }

    #[test]
    fn line_span_hash_uses_selected_lines_only() {
        let source = "one\ntwo\nthree\nfour\n";
        let anchor = MemoryDriftAnchor::line_span(
            Path::new("/Users/example/project/src/lib.rs"),
            source,
            2,
            3,
            64,
            None,
        );
        assert_eq!(anchor.kind, MemoryDriftAnchorKind::LineSpanHash);
        assert_eq!(
            anchor.content_hash,
            Some(memory_drift_content_hash(b"two\nthree"))
        );
        assert_eq!(
            anchor.metadata.get("lineStart").map(String::as_str),
            Some("2")
        );
        assert_eq!(
            anchor.metadata.get("lineEnd").map(String::as_str),
            Some("3")
        );
    }

    #[test]
    fn changed_snapshot_scores_above_current_snapshot() {
        let previous = sample_snapshot(vec![MemoryDriftAnchor::source_bytes(
            Path::new("/Users/example/project/src/lib.rs"),
            b"pub fn alpha() {}\n",
            64,
            None,
            None,
        )]);
        let current = sample_snapshot(vec![MemoryDriftAnchor::source_bytes(
            Path::new("/Users/example/project/src/lib.rs"),
            b"pub fn beta() {}\n",
            64,
            None,
            None,
        )]);
        let unchanged = score_memory_drift(
            &previous,
            &previous,
            MemoryDriftMemoryFactors {
                memory_id: "mem_unchanged".to_owned(),
                importance: 0.5,
                trust_score: 0.5,
                ..MemoryDriftMemoryFactors::default()
            },
        );
        let changed = score_memory_drift(
            &previous,
            &current,
            MemoryDriftMemoryFactors {
                memory_id: "mem_changed".to_owned(),
                importance: 0.5,
                trust_score: 0.5,
                ..MemoryDriftMemoryFactors::default()
            },
        );
        assert_eq!(changed.drift_status, MemoryDriftStatus::Changed);
        assert!(changed.priority_score_micros > unchanged.priority_score_micros);
        assert!(
            changed
                .reason_codes
                .contains(&"content_hash_changed".to_owned())
        );
    }

    #[test]
    fn missing_source_and_unverifiable_evidence_are_classified() {
        let previous_anchor = MemoryDriftAnchor::source_bytes(
            Path::new("/Users/example/project/src/lib.rs"),
            b"pub fn alpha() {}\n",
            64,
            None,
            None,
        );
        let previous = sample_snapshot(vec![previous_anchor.clone()]);
        let missing = sample_snapshot(vec![MemoryDriftAnchor::missing_file(
            Path::new("/Users/example/project/src/lib.rs"),
            "not_found",
            None,
        )]);
        let redacted = sample_snapshot(vec![MemoryDriftAnchor::new(
            MemoryDriftAnchorKind::FilePath,
            &previous_anchor.label,
            MemoryDriftAnchorStatus::Redacted,
            None,
            None,
            MemoryDriftFreshness::unavailable(None, "redacted"),
            BTreeMap::new(),
        )]);

        let missing_item = score_memory_drift(
            &previous,
            &missing,
            MemoryDriftMemoryFactors::new("mem_missing"),
        );
        let redacted_item = score_memory_drift(
            &previous,
            &redacted,
            MemoryDriftMemoryFactors::new("mem_redacted"),
        );

        assert_eq!(missing_item.drift_status, MemoryDriftStatus::MissingSource);
        assert_eq!(redacted_item.drift_status, MemoryDriftStatus::Unverifiable);
        assert!(
            missing_item
                .reason_codes
                .contains(&"source_missing".to_owned())
        );
    }

    #[test]
    fn no_previous_evidence_is_unverifiable() {
        let empty = sample_snapshot(Vec::new());
        let item = score_memory_drift(
            &empty,
            &empty,
            MemoryDriftMemoryFactors::new("mem_no_evidence"),
        );
        assert_eq!(item.drift_status, MemoryDriftStatus::Unverifiable);
        assert!(
            item.reason_codes
                .contains(&"no_previous_evidence".to_owned())
        );
        assert_eq!(item.change_magnitude, 1.0);
    }

    #[test]
    fn suppressed_memory_overrides_changed_evidence() {
        let previous = sample_snapshot(vec![MemoryDriftAnchor::identifier(
            MemoryDriftAnchorKind::SchemaId,
            "ee.memory_drift.snapshot.v1",
            None,
        )]);
        let current = sample_snapshot(vec![MemoryDriftAnchor::identifier(
            MemoryDriftAnchorKind::SchemaId,
            "ee.memory_drift.queue.v1",
            None,
        )]);
        let item = score_memory_drift(
            &previous,
            &current,
            MemoryDriftMemoryFactors {
                memory_id: "mem_suppressed".to_owned(),
                suppressed: true,
                importance: 1.0,
                trust_class: "human_explicit".to_owned(),
                trust_score: 1.0,
                recent_pack_inclusions: 5,
                downstream_graph_refs: 20,
                days_since_validation: 365,
            },
        );
        assert_eq!(item.drift_status, MemoryDriftStatus::Suppressed);
        assert_eq!(item.priority_score_micros, 0);
        assert!(item.comparisons.is_empty());
    }

    #[test]
    fn symbol_moved_becomes_stale_anchor() {
        let previous = sample_snapshot(vec![MemoryDriftAnchor::identifier(
            MemoryDriftAnchorKind::Symbol,
            "old_module::Widget::render",
            None,
        )]);
        let current = sample_snapshot(vec![MemoryDriftAnchor::identifier(
            MemoryDriftAnchorKind::Symbol,
            "new_module::Widget::render",
            None,
        )]);
        let item = score_memory_drift(
            &previous,
            &current,
            MemoryDriftMemoryFactors::new("mem_symbol"),
        );

        assert_eq!(item.drift_status, MemoryDriftStatus::StaleAnchor);
        assert!(
            item.reason_codes
                .contains(&"anchor_not_in_current_snapshot".to_owned())
        );
        assert!(item.reason_codes.contains(&"kind:symbol".to_owned()));
    }

    #[test]
    fn more_affected_anchors_do_not_lower_score() {
        let anchor_a = MemoryDriftAnchor::source_bytes(
            Path::new("/Users/example/project/src/a.rs"),
            b"pub fn a() {}\n",
            64,
            None,
            None,
        );
        let anchor_b = MemoryDriftAnchor::source_bytes(
            Path::new("/Users/example/project/src/b.rs"),
            b"pub fn b() {}\n",
            64,
            None,
            None,
        );
        let previous = sample_snapshot(vec![anchor_a.clone(), anchor_b.clone()]);
        let one_changed = sample_snapshot(vec![
            MemoryDriftAnchor::source_bytes(
                Path::new("/Users/example/project/src/a.rs"),
                b"pub fn changed_a() {}\n",
                64,
                None,
                None,
            ),
            anchor_b.clone(),
        ]);
        let two_changed = sample_snapshot(vec![
            MemoryDriftAnchor::source_bytes(
                Path::new("/Users/example/project/src/a.rs"),
                b"pub fn changed_a() {}\n",
                64,
                None,
                None,
            ),
            MemoryDriftAnchor::source_bytes(
                Path::new("/Users/example/project/src/b.rs"),
                b"pub fn changed_b() {}\n",
                64,
                None,
                None,
            ),
        ]);

        let one = score_memory_drift(
            &previous,
            &one_changed,
            MemoryDriftMemoryFactors::new("mem_one"),
        );
        let two = score_memory_drift(
            &previous,
            &two_changed,
            MemoryDriftMemoryFactors::new("mem_two"),
        );

        assert_eq!(one.affected_anchor_count, 1);
        assert_eq!(two.affected_anchor_count, 2);
        assert!(two.priority_score_micros >= one.priority_score_micros);
    }

    #[test]
    fn queue_order_is_stable_by_score_then_memory_id() {
        let previous = sample_snapshot(vec![MemoryDriftAnchor::identifier(
            MemoryDriftAnchorKind::BeadId,
            "bd-1z1fd.1",
            None,
        )]);
        let current = sample_snapshot(vec![MemoryDriftAnchor::identifier(
            MemoryDriftAnchorKind::BeadId,
            "bd-1z1fd.2",
            None,
        )]);
        let beta = score_memory_drift(
            &previous,
            &current,
            MemoryDriftMemoryFactors::new("mem_beta"),
        );
        let alpha = score_memory_drift(
            &previous,
            &current,
            MemoryDriftMemoryFactors::new("mem_alpha"),
        );
        let queue =
            MemoryDriftQueue::new(Some("2026-05-19T11:00:00Z"), vec![beta, alpha], Some(10))
                .volatile_scrubbed();
        let ids = queue
            .items
            .iter()
            .map(|item| item.memory_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["mem_alpha", "mem_beta"]);
        assert_eq!(
            queue.stable_json().expect("queue serializes"),
            MemoryDriftQueue::new(None, queue.items.clone(), Some(10))
                .stable_json()
                .expect("queue serializes")
        );
    }

    #[test]
    fn golden_fixture_deserializes() {
        let fixture =
            include_str!("../../tests/fixtures/golden/memory_drift_snapshot_v1.json.golden");
        let snapshot: MemoryDriftSnapshot =
            serde_json::from_str(fixture).expect("golden fixture remains valid JSON");
        assert_eq!(snapshot.schema, MEMORY_DRIFT_SNAPSHOT_SCHEMA_V1);
        assert_eq!(snapshot.anchors.len(), 4);
        assert!(snapshot.anchors.iter().any(|anchor| {
            anchor.kind == MemoryDriftAnchorKind::CommandHash
                && !anchor.label.contains("cargo test")
        }));
    }

    #[test]
    fn queue_golden_fixture_deserializes() {
        let fixture = include_str!("../../tests/fixtures/golden/memory_drift_queue_v1.json.golden");
        let queue: MemoryDriftQueue =
            serde_json::from_str(fixture).expect("queue golden fixture remains valid JSON");
        assert_eq!(queue.schema, MEMORY_DRIFT_QUEUE_SCHEMA_V1);
        assert_eq!(queue.items.len(), 2);
        assert_eq!(queue.items[0].memory_id, "mem_changed");
    }

    #[test]
    fn provenance_status_maps_to_report_and_selection_hints() {
        let changed = memory_drift_report_hint_from_provenance_status(
            "mem_changed",
            "mismatch",
            Some("blake3:changed"),
        );
        assert_eq!(changed.drift_status, MemoryDriftStatus::Changed);
        assert_eq!(changed.top_reason, "provenance_chain_mismatch");
        assert_eq!(changed.evidence_count, 1);
        assert_eq!(
            changed.degraded_code.as_deref(),
            Some("memory_drift_source_changed")
        );
        assert_eq!(changed.severity, "medium");
        assert_eq!(
            changed.compact_json(),
            serde_json::json!({
                "driftStatus": "changed",
                "freshness": "drifted",
                "topReason": "provenance_chain_mismatch",
                "evidenceCount": 1,
                "revalidationCommand": "ee memory drift mem_changed --json",
                "staleAnchor": false,
            })
        );

        let missing =
            memory_drift_selection_hint_from_provenance_status("mem_missing", "missing", None)
                .expect("missing provenance status should be surfaced as a selection hint");
        assert_eq!(missing.drift_status, MemoryDriftStatus::MissingSource);
        assert_eq!(missing.evidence_count, 0);
        assert_eq!(
            missing.degraded_code.as_deref(),
            Some("memory_drift_source_missing")
        );

        assert!(
            memory_drift_selection_hint_from_provenance_status(
                "mem_current",
                "verified",
                Some("blake3:current"),
            )
            .is_none(),
            "verified memories should not add per-selection degraded hints"
        );
    }

    #[test]
    fn code_anchor_report_rechecks_live_file_hash_even_when_stored_anchor_is_current()
    -> Result<(), String> {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let repo = tempdir.path();
        std::fs::create_dir_all(repo.join("src")).map_err(|error| error.to_string())?;
        run_memory_drift_git(repo, &["init", "-q", "-b", "main"])?;
        run_memory_drift_git(repo, &["config", "user.email", "ee-test@example.test"])?;
        run_memory_drift_git(repo, &["config", "user.name", "ee test"])?;
        std::fs::write(repo.join("src/lib.rs"), "pub fn trust_probe() {}\n")
            .map_err(|error| error.to_string())?;
        run_memory_drift_git(repo, &["add", "src/lib.rs"])?;
        run_memory_drift_git(
            repo,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "baseline",
            ],
        )?;
        let captured = git_output(repo, &["rev-parse", "--verify", "HEAD"])
            .and_then(|output| first_hex_commit(&output))
            .ok_or_else(|| "captured commit should be available".to_owned())?;
        std::fs::write(repo.join("src/lib.rs"), "pub fn trust_probe_changed() {}\n")
            .map_err(|error| error.to_string())?;
        run_memory_drift_git(repo, &["add", "src/lib.rs"])?;
        run_memory_drift_git(
            repo,
            &["-c", "commit.gpgsign=false", "commit", "-q", "-m", "change"],
        )?;
        let current = git_output(repo, &["rev-parse", "--verify", "HEAD"])
            .and_then(|output| first_hex_commit(&output))
            .ok_or_else(|| "current commit should be available".to_owned())?;
        assert_ne!(captured, current);

        let anchor_hash = crate::models::memory_anchor_value_hash(
            crate::models::MemoryAnchorKind::Path,
            "src/lib.rs",
        );
        let anchor = StoredMemoryAnchor {
            memory_id: "mem_anchor".to_owned(),
            anchor_kind: crate::models::MemoryAnchorKind::Path,
            anchor_value_hash: anchor_hash.clone(),
            redacted_anchor_value: "path:lib.rs:abcdef12".to_owned(),
            confidence: 1.0,
            source: crate::models::MemoryAnchorSource::Explicit,
            provenance: format!("git-sha://{captured}"),
            captured_span_hash: anchor_hash,
            freshness_state: MemoryAnchorFreshnessState::Current,
            generation: 7,
            created_at: "2026-06-18T00:00:00Z".to_owned(),
            updated_at: "2026-06-18T00:00:00Z".to_owned(),
        };
        let memory = StoredMemory {
            id: "mem_anchor".to_owned(),
            workspace_id: "wsp_anchor".to_owned(),
            level: "episodic".to_owned(),
            kind: "fact".to_owned(),
            content: format!("Memory captured at commit {captured} for ee-anchor:path:src/lib.rs."),
            workflow_id: None,
            confidence: 0.8,
            utility: 0.5,
            importance: 0.5,
            provenance_uri: Some(format!("git-sha://{captured}")),
            trust_class: "agent_assertion".to_owned(),
            trust_subclass: None,
            provenance_chain_hash: Some("blake3:verified".to_owned()),
            provenance_chain_hash_version: "v1".to_owned(),
            provenance_verification_status: "verified".to_owned(),
            provenance_verified_at: None,
            provenance_verification_note: None,
            created_at: "2026-06-18T00:00:00Z".to_owned(),
            updated_at: "2026-06-18T00:00:00Z".to_owned(),
            tombstoned_at: None,
            valid_from: None,
            valid_to: None,
        };

        let hint = memory_drift_report_hint_from_memory_and_anchors(
            &GitDriftProbe::new(repo),
            &memory,
            vec![anchor],
            &[],
        );
        assert_eq!(hint.drift_status, MemoryDriftStatus::Changed);
        assert_eq!(hint.top_reason, "code_anchor_hash_changed");
        assert_eq!(hint.freshness, "drifted");
        assert!(hint.stale_anchor);
        assert_eq!(hint.captured_at_commit.as_deref(), Some(captured.as_str()));
        assert_eq!(hint.current_commit.as_deref(), Some(current.as_str()));
        assert_eq!(hint.commit_distance, Some(1));
        assert_eq!(hint.changed_regions, vec!["path:lib.rs:abcdef12"]);
        assert_eq!(hint.anchors.len(), 1);
        assert_eq!(hint.anchors[0].freshness_state, "stale");
        assert_eq!(hint.anchors[0].freshness, "drifted");
        assert!(hint.anchors[0].stale_anchor);
        assert_eq!(
            hint.compact_json()
                .pointer("/staleAnchor")
                .and_then(serde_json::Value::as_bool),
            Some(true)
        );
        Ok(())
    }

    #[test]
    fn code_anchor_report_outranks_routine_unverified_provenance() -> Result<(), String> {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = tempdir.path();
        std::fs::create_dir_all(workspace.join("src")).map_err(|error| error.to_string())?;
        std::fs::write(workspace.join("src/lib.rs"), "pub fn trust_probe() {}\n")
            .map_err(|error| error.to_string())?;

        let anchor_hash = crate::models::memory_anchor_value_hash(
            crate::models::MemoryAnchorKind::Path,
            "src/lib.rs",
        );
        let anchor = StoredMemoryAnchor {
            memory_id: "mem_anchor".to_owned(),
            anchor_kind: crate::models::MemoryAnchorKind::Path,
            anchor_value_hash: anchor_hash.clone(),
            redacted_anchor_value: "path:lib.rs:abcdef12".to_owned(),
            confidence: 1.0,
            source: crate::models::MemoryAnchorSource::Explicit,
            provenance: "memory.content".to_owned(),
            captured_span_hash: anchor_hash,
            freshness_state: MemoryAnchorFreshnessState::Current,
            generation: 7,
            created_at: "1970-01-01T00:00:00Z".to_owned(),
            updated_at: "1970-01-01T00:00:00Z".to_owned(),
        };
        let memory = StoredMemory {
            id: "mem_anchor".to_owned(),
            workspace_id: "wsp_anchor".to_owned(),
            level: "episodic".to_owned(),
            kind: "fact".to_owned(),
            content: "Memory with ee-anchor:path:src/lib.rs but no git baseline.".to_owned(),
            workflow_id: None,
            confidence: 0.8,
            utility: 0.5,
            importance: 0.5,
            provenance_uri: None,
            trust_class: "agent_assertion".to_owned(),
            trust_subclass: None,
            provenance_chain_hash: None,
            provenance_chain_hash_version: "v1".to_owned(),
            provenance_verification_status: "unverified".to_owned(),
            provenance_verified_at: None,
            provenance_verification_note: None,
            created_at: "1970-01-01T00:00:00Z".to_owned(),
            updated_at: "1970-01-01T00:00:00Z".to_owned(),
            tombstoned_at: None,
            valid_from: None,
            valid_to: None,
        };

        let hint = memory_drift_report_hint_from_memory_and_anchors(
            &GitDriftProbe::new(workspace),
            &memory,
            vec![anchor],
            &[],
        );
        assert_eq!(hint.drift_status, MemoryDriftStatus::Unverifiable);
        assert_eq!(hint.top_reason, "code_anchor_mtime_newer_than_anchor");
        assert_eq!(hint.freshness, "unknown");
        assert_eq!(
            hint.degraded_code.as_deref(),
            Some("memory_drift_source_unverifiable")
        );
        assert!(hint.stale_anchor);
        assert_eq!(hint.anchors.len(), 1);
        assert_eq!(hint.anchors[0].freshness_state, "suspect");
        assert_eq!(hint.anchors[0].freshness, "unknown");
        assert!(hint.anchors[0].stale_anchor);
        Ok(())
    }

    fn persist_drift_path_binding(
        connection: &DbConnection,
        workspace_id: &str,
        workspace_path: &Path,
        memory_id: &str,
        path: &str,
        captured_commit: Option<&str>,
    ) -> Result<StoredMemory, String> {
        let memory_id = crate::testing::parseable_mem(memory_id);
        let mut input = recent_pack_test_memory_input(
            workspace_id,
            "Durable guidance whose body contains no code locator.",
        );
        input.provenance_uri = captured_commit.map(|commit| format!("git-sha://{commit}"));
        connection
            .insert_memory(&memory_id, &input)
            .map_err(|error| error.to_string())?;
        connection.execute_raw(&format!(
            "UPDATE memories SET provenance_verification_status = 'verified' WHERE id = '{memory_id}'"
        )).map_err(|error| error.to_string())?;
        let mut binding = crate::models::CreateMemoryAnchorInput::from_code_surface(
            &memory_id,
            MemoryAnchorKind::Path,
            path,
            workspace_path,
            "memory.anchors",
        )
        .ok_or("valid explicit drift binding")?;
        if let Some(commit) = captured_commit {
            binding.anchor.provenance = format!("git-sha://{commit}");
        }
        connection
            .with_transaction(|| {
                connection.attach_memory_code_anchor_sources(workspace_id, &memory_id, &[binding])
            })
            .map_err(|error| error.to_string())?;
        connection
            .get_memory(&memory_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "bound drift memory missing".to_owned())
    }

    struct FreshnessSweepFixture {
        _temp: tempfile::TempDir,
        root: PathBuf,
        database: PathBuf,
        workspace: String,
        captured: String,
    }

    impl FreshnessSweepFixture {
        fn new() -> Result<Self, String> {
            let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
            let root = temp.path().join("repository");
            fs::create_dir_all(root.join("src")).map_err(|error| error.to_string())?;
            for (path, content) in [
                ("src/a.rs", "pub fn original() {}\n"),
                ("src/b.rs", "pub fn second() {}\n"),
                ("src/c.rs", "pub fn third() {}\n"),
            ] {
                fs::write(root.join(path), content).map_err(|error| error.to_string())?;
            }
            run_memory_drift_git(&root, &["init", "-q", "-b", "main"])?;
            run_memory_drift_git(&root, &["config", "user.email", "ee-test@example.test"])?;
            run_memory_drift_git(&root, &["config", "user.name", "ee test"])?;
            run_memory_drift_git(&root, &["add", "src"])?;
            run_memory_drift_git(
                &root,
                &[
                    "-c",
                    "commit.gpgsign=false",
                    "commit",
                    "-q",
                    "-m",
                    "baseline",
                ],
            )?;
            let captured = GitDriftProbe::new(&root)
                .current_commit()
                .ok_or("missing HEAD")?;
            let database = temp.path().join("store.db");
            let db = DbConnection::open_file(&database).map_err(|error| error.to_string())?;
            db.migrate().map_err(|error| error.to_string())?;
            let workspace = stable_workspace_id(&root);
            db.insert_workspace(
                &workspace,
                &CreateWorkspaceInput {
                    path: root.display().to_string(),
                    name: Some("freshness sweep test".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
            db.close().map_err(|error| error.to_string())?;
            Ok(Self {
                _temp: temp,
                root,
                database,
                workspace,
                captured,
            })
        }

        fn options(&self, apply: bool, limit: usize) -> FreshnessSweepOptions<'_> {
            FreshnessSweepOptions {
                workspace_path: &self.root,
                database_path: &self.database,
                after_memory: None,
                limit,
                apply,
                actor: Some("freshness-test"),
            }
        }

        fn bind(&self, seed: &str, path: &str) -> Result<StoredMemory, String> {
            let db = DbConnection::open_file(&self.database).map_err(|error| error.to_string())?;
            let memory = persist_drift_path_binding(
                &db,
                &self.workspace,
                &self.root,
                seed,
                path,
                Some(&self.captured),
            )?;
            db.close().map_err(|error| error.to_string())?;
            Ok(memory)
        }

        fn report(&self, apply: bool, limit: usize) -> Result<serde_json::Value, String> {
            sweep_memory_freshness(&self.options(apply, limit), || false)
                .map_err(|error| error.to_string())?
                .ok_or_else(|| "unexpected cancellation".to_owned())
        }

        fn attach_explicit(&self, seed: &str, paths: &[&str]) -> Result<String, String> {
            let memory_id = crate::testing::parseable_mem(seed);
            let db = DbConnection::open_file(&self.database).map_err(|error| error.to_string())?;
            db.insert_memory(
                &memory_id,
                &recent_pack_test_memory_input(&self.workspace, "Explicit source observation."),
            )
            .map_err(|error| error.to_string())?;
            db.close().map_err(|error| error.to_string())?;
            let paths = paths
                .iter()
                .map(|path| (*path).to_owned())
                .collect::<Vec<_>>();
            let report =
                crate::core::anchors::attach_anchors(&crate::core::anchors::AttachAnchorsOptions {
                    workspace_path: &self.root,
                    database_path: &self.database,
                    memory_id: &memory_id,
                    paths: &paths,
                    symbols: &[],
                    dry_run: false,
                    actor: Some("capture-test"),
                })
                .map_err(|error| error.to_string())?;
            assert!(report.persisted);
            Ok(memory_id)
        }
    }

    #[test]
    fn live_drift_uses_each_attachment_capture_and_identifies_only_affected_files()
    -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        let memory = fixture.bind("mixed_capture_drift", "src/a.rs")?;
        let path = fixture.root.join("src/b.rs");
        let old_bytes = fs::read(&path).map_err(|error| error.to_string())?;
        fs::write(&path, "pub fn at_attachment() {}\n").map_err(|error| error.to_string())?;
        run_memory_drift_git(&fixture.root, &["add", "src/b.rs"])?;
        run_memory_drift_git(
            &fixture.root,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "later capture",
            ],
        )?;
        crate::core::anchors::attach_anchors(&crate::core::anchors::AttachAnchorsOptions {
            workspace_path: &fixture.root,
            database_path: &fixture.database,
            memory_id: &memory.id,
            paths: &["src/b.rs".to_owned()],
            symbols: &[],
            dry_run: false,
            actor: Some("capture-test"),
        })
        .map_err(|error| error.to_string())?;
        let hash = crate::models::memory_anchor_value_hash(MemoryAnchorKind::Path, "src/b.rs");
        let writer =
            DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        writer.execute(
            "UPDATE memory_anchors SET provenance = 'index_rebuild' WHERE memory_id = ?1 AND anchor_value_hash = ?2",
            &[
                sqlmodel_core::Value::Text(memory.id.clone()),
                sqlmodel_core::Value::Text(hash.clone()),
            ],
        ).map_err(|error| error.to_string())?;
        writer.close().map_err(|error| error.to_string())?;
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let inspect = || {
            memory_drift_report_hint_from_memory(&db, &GitDriftProbe::new(&fixture.root), &memory)
                .map_err(|error| error.to_string())
        };
        let clean = inspect()?;
        assert_eq!(fixture.report(false, 10)?["transitionCount"], 0);
        assert_eq!(clean.drift_status, MemoryDriftStatus::Current);
        assert_eq!(clean.anchors.len(), 2);
        assert!(clean.changed_regions.is_empty());
        let mut without_memory_commit = memory.clone();
        without_memory_commit.provenance_uri = None;
        let mixed = memory_drift_report_hint_from_memory(
            &db,
            &GitDriftProbe::new(&fixture.root),
            &without_memory_commit,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(mixed.captured_at_commit, None);
        assert_eq!(mixed.commit_distance, None);

        // Reverting the second file to the memory's older commit is a real
        // change relative to its attachment. The first file is still current.
        fs::write(&path, old_bytes).map_err(|error| error.to_string())?;
        let changed = inspect()?;
        let preview = fixture.report(false, 10)?;
        assert_eq!(preview["transitionCount"], 1);
        assert_eq!(preview["transitions"][0]["transition"]["newState"], "stale");
        assert_eq!(changed.drift_status, MemoryDriftStatus::Changed);
        let affected = changed
            .anchors
            .iter()
            .find(|anchor| anchor.anchor_value_hash == hash)
            .ok_or("missing second anchor")?;
        assert_eq!(
            changed.changed_regions,
            vec![affected.redacted_anchor_value.clone()]
        );
        assert!(affected.stale_anchor);
        assert!(changed.anchors.iter().any(|anchor| {
            anchor.anchor_value_hash != hash && anchor.freshness == "fresh" && !anchor.stale_anchor
        }));
        Ok(())
    }

    #[test]
    fn path_review_proof_rechecks_all_bytes_and_the_commit() -> Result<(), String> {
        let f = FreshnessSweepFixture::new()?;
        let memory = crate::testing::mem("review-proof");
        let mut paths = ["src/a.rs", "src/b.rs"]
            .into_iter()
            .map(|path| {
                crate::models::CreateMemoryAnchorInput::from_code_surface(
                    &memory,
                    MemoryAnchorKind::Path,
                    path,
                    &f.root,
                    "memory.anchors",
                )
                .ok_or("invalid test path")
            })
            .collect::<Result<Vec<_>, _>>()?;
        let proof = verified_path_captures(&f.root, &mut paths).ok_or("missing path proof")?;
        assert!(proof.covers(&f.captured, &paths) && proof.still_current(&f.root));
        fs::write(f.root.join("src/b.rs"), "changed after observation")
            .map_err(|e| e.to_string())?;
        assert!(!proof.still_current(&f.root));
        run_memory_drift_git(&f.root, &["restore", "--worktree", "--", "src/b.rs"])?;
        assert!(proof.still_current(&f.root));
        run_memory_drift_git(
            &f.root,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--allow-empty",
                "-qm",
                "advance HEAD",
            ],
        )?;
        assert!(!proof.still_current(&f.root));
        Ok(())
    }

    #[test]
    fn explicit_review_rebinds_only_selected_committed_paths() -> Result<(), String> {
        use crate::core::anchors::{AttachAnchorsOptions, revalidate_anchor_paths};

        let f = FreshnessSweepFixture::new()?;
        let memory = f.attach_explicit("review-current-path", &["src/a.rs", "src/b.rs"])?;
        let a = String::from("src/a.rs");
        let b = String::from("src/b.rs");
        fs::write(f.root.join(&a), "changed A\n").map_err(|e| e.to_string())?;
        fs::write(f.root.join(&b), "changed B\n").map_err(|e| e.to_string())?;
        run_memory_drift_git(&f.root, &["add", "src"])?;
        run_memory_drift_git(
            &f.root,
            &["-c", "commit.gpgsign=false", "commit", "-qm", "review"],
        )?;
        let head = GitDriftProbe::new(&f.root)
            .current_commit()
            .ok_or("missing reviewed HEAD")?;
        assert_eq!(f.report(true, 10)?["appliedTransitionCount"], 2);
        let review = |commit: &str, paths: &[String], dry_run| {
            revalidate_anchor_paths(
                &AttachAnchorsOptions {
                    workspace_path: &f.root,
                    database_path: &f.database,
                    memory_id: &memory,
                    paths,
                    symbols: &[],
                    dry_run,
                    actor: Some("reviewer"),
                },
                commit,
            )
        };
        let snapshot = || {
            DbConnection::open_file_read_only(&f.database)
                .and_then(|db| db.logical_table_digests())
                .map_err(|e| e.to_string())
        };
        let before = snapshot()?;
        let one = std::slice::from_ref(&a);
        assert!(review(&f.captured, one, false).is_err());
        assert!(review(&head[..7], one, false).is_err());
        assert!(review(&head, &[a.clone(), "src/c.rs".to_owned()], false).is_err());
        fs::write(f.root.join(&b), "unstaged B\n").map_err(|e| e.to_string())?;
        assert!(review(&head, &[a.clone(), b.clone()], false).is_err());
        assert_eq!(
            review(&head, one, true).map_err(|e| e.to_string())?.status,
            "would_revalidate"
        );
        assert_eq!(snapshot()?, before);

        // A late write from an audit trigger cannot publish a success receipt
        // for a baseline that no longer matches the reviewed files.
        let writer = DbConnection::open_file(&f.database).map_err(|e| e.to_string())?;
        crate::core::search::simulate_ddl(
            &writer,
            "CREATE TRIGGER fixture_change_review AFTER INSERT ON audit_log WHEN NEW.action = 'memory.anchors.revalidate' BEGIN UPDATE memory_code_anchor_sources SET provenance = 'memory.anchors' WHERE memory_id = NEW.target_id; END",
            "memory-drift-create-change-review-trigger",
        )?;
        writer.close().map_err(|e| e.to_string())?;
        let before_failed_review = snapshot()?;
        assert!(review(&head, one, false).is_err());
        assert_eq!(snapshot()?, before_failed_review);
        let writer = DbConnection::open_file(&f.database).map_err(|e| e.to_string())?;
        crate::core::search::simulate_ddl(
            &writer,
            "DROP TRIGGER fixture_change_review",
            "memory-drift-drop-change-review-trigger",
        )?;
        writer.close().map_err(|e| e.to_string())?;

        let applied = review(&head, one, false).map_err(|e| e.to_string())?;
        assert_eq!(applied.status, "revalidated");
        assert_eq!(applied.added_anchor_count, 0);
        assert!(applied.persisted && applied.audit_id.is_some() && applied.index_job_id.is_some());
        let after = snapshot()?;
        assert_eq!(
            review(&head, one, false).map_err(|e| e.to_string())?.status,
            "unchanged"
        );
        assert_eq!(snapshot()?, after);
        let db = DbConnection::open_file_read_only(&f.database).map_err(|e| e.to_string())?;
        let sources = db
            .list_memory_code_anchor_sources(&memory)
            .map_err(|e| e.to_string())?;
        let reviewed = sources
            .iter()
            .find(|s| s.normalized_value == a)
            .ok_or("reviewed path")?;
        let untouched = sources
            .iter()
            .find(|s| s.normalized_value == b)
            .ok_or("sibling path")?;
        assert_eq!(reviewed.anchor.provenance, format!("git-sha://{head}"));
        assert_eq!(
            reviewed.anchor.freshness_state,
            MemoryAnchorFreshnessState::Current
        );
        assert_eq!(
            untouched.anchor.provenance,
            format!("git-sha://{}", f.captured)
        );
        assert_eq!(
            untouched.anchor.freshness_state,
            MemoryAnchorFreshnessState::Stale
        );
        let a_hash = reviewed.anchor.anchor_value_hash.clone();
        let b_hash = untouched.anchor.anchor_value_hash.clone();
        db.close().map_err(|e| e.to_string())?;

        // Only B needs a new baseline. The two-path preview and applied
        // receipt must describe the same change, in either selector order.
        run_memory_drift_git(&f.root, &["restore", "--worktree", "--", "src/b.rs"])?;
        let both = [b.clone(), a.clone()];
        let preview = review(&head, &both, true).map_err(|e| e.to_string())?;
        let projected = serde_json::to_value(&preview).map_err(|e| e.to_string())?;
        let evidence = &projected["revalidation"];
        assert_eq!(evidence["reviewedCommit"].as_str(), Some(head.as_str()));
        let rows = evidence["paths"].as_array().ok_or("missing review paths")?;
        assert_eq!(rows.len(), 2);
        for (hash, state, previous, changed) in [
            (&a_hash, "current", head.as_str(), false),
            (&b_hash, "stale", f.captured.as_str(), true),
        ] {
            let row = rows
                .iter()
                .find(|r| r["anchorValueHash"].as_str() == Some(hash.as_str()))
                .ok_or("missing reviewed path")?;
            assert_eq!(row["previousState"].as_str(), Some(state));
            assert_eq!(row["previousCommit"].as_str(), Some(previous));
            assert_eq!(row["changed"].as_bool(), Some(changed));
        }
        let applied = review(&head, &[a, b], false).map_err(|e| e.to_string())?;
        let receipt = serde_json::to_value(applied).map_err(|e| e.to_string())?;
        assert_eq!(&receipt["revalidation"], evidence);
        Ok(())
    }

    #[test]
    fn explicit_path_capture_enables_safe_freshness_maintenance() -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        let id = fixture.attach_explicit("capture_clean", &["src/a.rs"])?;
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let sources = db
            .list_memory_code_anchor_sources(&id)
            .map_err(|error| error.to_string())?;
        let anchors = db
            .list_memory_anchors(&id)
            .map_err(|error| error.to_string())?;
        let provenance = format!("git-sha://{}", fixture.captured);
        assert_eq!(sources[0].anchor.provenance, provenance);
        assert_eq!(anchors[0].provenance, provenance);
        db.close().map_err(|error| error.to_string())?;
        assert_eq!(fixture.report(true, 10)?["appliedTransitionCount"], 0);
        fs::write(
            fixture.root.join("src/a.rs"),
            "pub fn changed_after_capture() {}\n",
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(fixture.report(true, 10)?["appliedTransitionCount"], 1);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let anchors = db
            .list_memory_anchors(&id)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            anchors[0].freshness_state,
            MemoryAnchorFreshnessState::Stale
        );
        assert_eq!(anchors[0].provenance, provenance);
        Ok(())
    }

    #[test]
    fn explicit_path_capture_does_not_invent_baselines_for_uncommitted_or_unreadable_sources()
    -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        fs::write(fixture.root.join("src/b.rs"), "pub fn dirty_capture() {}\n")
            .map_err(|error| error.to_string())?;
        fs::write(
            fixture.root.join("src/untracked.rs"),
            "pub fn new_capture() {}\n",
        )
        .map_err(|error| error.to_string())?;
        fs::File::options()
            .write(true)
            .open(fixture.root.join("src/c.rs"))
            .and_then(|file| file.set_len(FRESHNESS_SWEEP_MAX_SOURCE_BYTES + 1))
            .map_err(|error| error.to_string())?;
        let id = fixture.attach_explicit(
            "capture_unverified",
            &["src/b.rs", "src/c.rs", "src/untracked.rs", "src/missing.rs"],
        )?;
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let sources = db
            .list_memory_code_anchor_sources(&id)
            .map_err(|error| error.to_string())?;
        assert_eq!(sources.len(), 4);
        assert!(
            sources
                .iter()
                .all(|source| source.anchor.provenance == "memory.anchors")
        );
        assert!(
            db.list_memory_anchors(&id)
                .map_err(|error| error.to_string())?
                .iter()
                .all(|anchor| anchor.provenance == "memory.anchors")
        );
        Ok(())
    }

    #[test]
    fn freshness_sweep_rejects_a_commit_without_the_untracked_anchor_blob() -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        fs::write(
            fixture.root.join("src/untracked.rs"),
            "pub fn not_committed() {}\n",
        )
        .map_err(|error| error.to_string())?;
        let memory = fixture.bind("sweep_uncaptured_blob", "src/untracked.rs")?;
        let report = fixture.report(true, 10)?;
        assert_eq!(report["appliedTransitionCount"], 1);
        assert_eq!(
            report["transitions"][0]["transition"]["reason"],
            "code_anchor_capture_unavailable"
        );
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let anchors = db
            .list_memory_anchors(&memory.id)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            anchors[0].freshness_state,
            MemoryAnchorFreshnessState::Suspect
        );
        Ok(())
    }

    #[test]
    fn freshness_sweep_previews_and_audits_only_the_changed_anchor_without_promoting_on_revert()
    -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        let memory = fixture.bind("sweep_multiple_anchors", "src/a.rs")?;
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        let mut second = crate::models::CreateMemoryAnchorInput::from_code_surface(
            &memory.id,
            MemoryAnchorKind::Path,
            "src/b.rs",
            &fixture.root,
            "memory.anchors",
        )
        .ok_or("second binding")?;
        second.anchor.provenance = format!("git-sha://{}", fixture.captured);
        db.with_transaction(|| {
            db.attach_memory_code_anchor_sources(&fixture.workspace, &memory.id, &[second])
        })
        .map_err(|error| error.to_string())?;
        let before = db
            .list_memory_anchors(&memory.id)
            .map_err(|error| error.to_string())?;
        let digests = db
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;
        fs::write(fixture.root.join("src/a.rs"), "pub fn changed() {}\n")
            .map_err(|error| error.to_string())?;

        let preview = fixture.report(false, 10)?;
        assert_eq!(preview["transitionCount"], 1);
        assert_eq!(preview["durableMutation"], false);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            digests,
            db.logical_table_digests()
                .map_err(|error| error.to_string())?
        );
        db.close().map_err(|error| error.to_string())?;

        let applied = fixture.report(true, 10)?;
        assert_eq!(applied["appliedTransitionCount"], 1);
        assert!(applied["transitions"][0]["auditId"].is_string());
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let after = db
            .list_memory_anchors(&memory.id)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            after
                .iter()
                .filter(|anchor| anchor.freshness_state == MemoryAnchorFreshnessState::Stale)
                .count(),
            1
        );
        assert_eq!(
            after
                .iter()
                .filter(|anchor| anchor.freshness_state == MemoryAnchorFreshnessState::Current)
                .count(),
            1
        );
        for (old, new) in before.iter().zip(&after) {
            assert_eq!(
                old.updated_at, new.updated_at,
                "maintenance must preserve capture clocks"
            );
            assert_eq!(old.generation, new.generation);
            assert_eq!(old.captured_span_hash, new.captured_span_hash);
        }
        let after_digests = db
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;
        assert_eq!(fixture.report(true, 10)?["transitionCount"], 0);
        fs::write(fixture.root.join("src/a.rs"), "pub fn original() {}\n")
            .map_err(|error| error.to_string())?;
        assert_eq!(fixture.report(true, 10)?["transitionCount"], 0);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            after_digests,
            db.logical_table_digests()
                .map_err(|error| error.to_string())?
        );
        assert_eq!(
            db.list_audit_by_action(crate::db::audit_actions::MEMORY_FRESHNESS_TRANSITION, None)
                .map_err(|error| error.to_string())?
                .len(),
            1
        );
        Ok(())
    }

    #[test]
    fn freshness_sweep_advances_only_its_workspace_generation_for_real_transitions()
    -> Result<(), String> {
        fn generations(
            fixture: &FreshnessSweepFixture,
            other_workspace: &str,
        ) -> Result<(u64, u64, u64), String> {
            let db = DbConnection::open_file_read_only(&fixture.database)
                .map_err(|error| error.to_string())?;
            let own = db
                .get_workspace_generation(&fixture.workspace)
                .map_err(|error| error.to_string())?
                .ok_or("own workspace generation missing")?;
            let other = db
                .get_workspace_generation(other_workspace)
                .map_err(|error| error.to_string())?
                .ok_or("other workspace generation missing")?;
            let total = db
                .total_workspace_generation()
                .map_err(|error| error.to_string())?;
            db.close().map_err(|error| error.to_string())?;
            Ok((own, other, total))
        }

        let fixture = FreshnessSweepFixture::new()?;
        let memory = fixture.bind("sweep_generation", "src/a.rs")?;
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        let other_path = fixture.root.join("other-workspace");
        let other_workspace = stable_workspace_id(&other_path);
        db.insert_workspace(
            &other_workspace,
            &CreateWorkspaceInput {
                path: other_path.display().to_string(),
                name: Some("unaffected shared-store workspace".to_owned()),
            },
        )
        .map_err(|error| error.to_string())?;
        let observed = db
            .list_memory_anchors(&memory.id)
            .map_err(|error| error.to_string())?
            .into_iter()
            .next()
            .ok_or("freshness anchor missing")?;
        db.close().map_err(|error| error.to_string())?;
        let before = generations(&fixture, &other_workspace)?;
        fs::write(
            fixture.root.join("src/a.rs"),
            "pub fn generation_changed() {}\n",
        )
        .map_err(|error| error.to_string())?;

        assert_eq!(fixture.report(false, 10)?["transitionCount"], 1);
        assert_eq!(generations(&fixture, &other_workspace)?, before);
        assert_eq!(fixture.report(true, 10)?["appliedTransitionCount"], 1);
        // +1 from degrade_memory_anchor_freshness and +1 from the V136
        // curation_candidates insert trigger emitting the revalidate candidate.
        let after = (before.0 + 2, before.1, before.2 + 2);
        assert_eq!(
            generations(&fixture, &other_workspace)?,
            after,
            "a committed downgrade changes the scoped and daemon store witnesses only"
        );
        assert_eq!(fixture.report(true, 10)?["transitionCount"], 0);
        assert_eq!(generations(&fixture, &other_workspace)?, after);

        // A stale observation cannot issue a second generation bump after
        // another sweep has already committed this exact transition.
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        let changed = db
            .with_transaction(|| {
                db.degrade_memory_anchor_freshness(
                    &fixture.workspace,
                    &observed,
                    MemoryAnchorFreshnessState::Stale,
                )
            })
            .map_err(|error| error.to_string())?;
        assert!(!changed);
        db.close().map_err(|error| error.to_string())?;
        assert_eq!(generations(&fixture, &other_workspace)?, after);
        Ok(())
    }

    #[test]
    fn freshness_sweep_rolls_back_when_workspace_generation_is_missing() -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        let memory = fixture.bind("sweep_missing_generation", "src/a.rs")?;
        fs::write(
            fixture.root.join("src/a.rs"),
            "pub fn changed_without_fence() {}\n",
        )
        .map_err(|error| error.to_string())?;
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        db.execute(
            "DELETE FROM workspace_generations WHERE workspace_id = ?1",
            &[sqlmodel_core::Value::Text(fixture.workspace.clone())],
        )
        .map_err(|error| error.to_string())?;
        let before = db
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;

        assert_eq!(fixture.report(false, 10)?["transitionCount"], 1);
        assert!(fixture.report(true, 10).is_err());
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            before,
            db.logical_table_digests()
                .map_err(|error| error.to_string())?,
            "missing invalidation authority rolls back the anchor and audit together"
        );
        assert!(
            db.get_workspace_generation(&fixture.workspace)
                .map_err(|error| error.to_string())?
                .is_none()
        );
        assert_eq!(
            db.list_memory_anchors(&memory.id)
                .map_err(|error| error.to_string())?[0]
                .freshness_state,
            MemoryAnchorFreshnessState::Current
        );
        db.close().map_err(|error| error.to_string())?;
        Ok(())
    }

    #[test]
    fn freshness_sweep_queues_one_index_job_per_changed_memory() -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        let memory = fixture.bind("sweep_publication", "src/a.rs")?;
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        let mut second = crate::models::CreateMemoryAnchorInput::from_code_surface(
            &memory.id,
            MemoryAnchorKind::Path,
            "src/b.rs",
            &fixture.root,
            "memory.anchors",
        )
        .ok_or("second binding")?;
        second.anchor.provenance = format!("git-sha://{}", fixture.captured);
        db.with_transaction(|| {
            db.attach_memory_code_anchor_sources(&fixture.workspace, &memory.id, &[second])
        })
        .map_err(|error| error.to_string())?;
        assert!(
            db.list_pending_search_index_jobs(&fixture.workspace, None)
                .map_err(|error| error.to_string())?
                .is_empty()
        );
        let before = db
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;
        for path in ["src/a.rs", "src/b.rs"] {
            fs::write(
                fixture.root.join(path),
                "pub fn awaiting_publication() {}\n",
            )
            .map_err(|error| error.to_string())?;
        }

        let preview = fixture.report(false, 10)?;
        assert_eq!(preview["transitionCount"], 2);
        assert_eq!(preview["queuedIndexJobCount"], 0);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            before,
            db.logical_table_digests()
                .map_err(|error| error.to_string())?,
            "preview must not enqueue publication or alter source state"
        );
        db.close().map_err(|error| error.to_string())?;

        let report = fixture.report(true, 10)?;
        assert_eq!(report["appliedTransitionCount"], 2);
        assert_eq!(report["queuedIndexJobCount"], 1);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let jobs = db
            .list_pending_search_index_jobs(&fixture.workspace, None)
            .map_err(|error| error.to_string())?;
        assert_eq!(jobs.len(), 1);
        assert_eq!(
            jobs[0].job_type,
            crate::db::SearchIndexJobType::SingleDocument.as_str()
        );
        assert_eq!(jobs[0].document_source.as_deref(), Some("memory"));
        assert_eq!(jobs[0].document_id.as_deref(), Some(memory.id.as_str()));
        let applied = db
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;
        let repeated = fixture.report(true, 10)?;
        assert_eq!(repeated["transitionCount"], 0);
        assert_eq!(repeated["queuedIndexJobCount"], 0);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            applied,
            db.logical_table_digests()
                .map_err(|error| error.to_string())?,
            "a repeated sweep neither requeues the memory nor changes its generation"
        );
        db.close().map_err(|error| error.to_string())?;
        Ok(())
    }

    #[test]
    fn freshness_sweep_rolls_back_source_generation_and_audit_when_index_queue_fails()
    -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        fixture.bind("sweep_failed_publication", "src/a.rs")?;
        fs::write(fixture.root.join("src/a.rs"), "pub fn queue_failure() {}\n")
            .map_err(|error| error.to_string())?;
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        crate::core::search::simulate_ddl(
            &db,
            "CREATE TRIGGER reject_freshness_reindex BEFORE INSERT ON search_index_jobs
             BEGIN SELECT RAISE(ABORT, 'freshness reindex failure fixture'); END;",
            "memory-drift-create-reject-freshness-reindex-trigger",
        )?;
        let before = db
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;

        assert!(fixture.report(true, 10).is_err());
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            before,
            db.logical_table_digests()
                .map_err(|error| error.to_string())?,
            "unqueueable publication cannot leave an invalidated but unrepairable source"
        );
        db.close().map_err(|error| error.to_string())?;
        Ok(())
    }

    #[test]
    fn freshness_sweep_cursor_advances_past_unchanged_memories_without_the_reverse_index()
    -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        let mut memories = [
            (fixture.bind("sweep_cursor_one", "src/a.rs")?, "src/a.rs"),
            (fixture.bind("sweep_cursor_two", "src/b.rs")?, "src/b.rs"),
        ];
        memories.sort_by(|left, right| left.0.id.cmp(&right.0.id));
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        db.execute_raw("DELETE FROM memory_anchor_index")
            .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;
        fs::write(fixture.root.join(memories[1].1), "pub fn changed() {}\n")
            .map_err(|error| error.to_string())?;
        let first = fixture.report(false, 1)?;
        assert_eq!(first["scannedMemoryCount"], 1);
        assert_eq!(first["transitionCount"], 0);
        assert_eq!(first["complete"], false);
        assert_eq!(first["nextAfter"].as_str(), Some(memories[0].0.id.as_str()));
        let mut options = fixture.options(true, 1);
        options.after_memory = first["nextAfter"].as_str();
        let second = sweep_memory_freshness(&options, || false)
            .map_err(|error| error.to_string())?
            .ok_or("second page cancelled")?;
        assert_eq!(second["scannedMemoryCount"], 1);
        assert_eq!(second["transitionCount"], 1);
        assert_eq!(second["complete"], true);
        assert!(second["nextAfter"].is_null());
        Ok(())
    }

    #[test]
    fn freshness_sweep_keeps_renames_unknown_and_distinguishes_confirmed_deletions()
    -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        let moved = fixture.bind("sweep_moved", "src/a.rs")?;
        let removed = fixture.bind("sweep_removed", "src/b.rs")?;
        run_memory_drift_git(&fixture.root, &["mv", "src/a.rs", "src/moved.rs"])?;
        run_memory_drift_git(&fixture.root, &["rm", "-q", "src/b.rs"])?;
        assert_eq!(fixture.report(true, 10)?["transitionCount"], 2);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            db.list_memory_anchors(&moved.id)
                .map_err(|error| error.to_string())?[0]
                .freshness_state,
            MemoryAnchorFreshnessState::Suspect
        );
        assert_eq!(
            db.list_memory_anchors(&removed.id)
                .map_err(|error| error.to_string())?[0]
                .freshness_state,
            MemoryAnchorFreshnessState::Stale
        );
        db.close().map_err(|error| error.to_string())?;

        let unstaged = fixture.bind("sweep_unstaged_move", "src/c.rs")?;
        fs::rename(
            fixture.root.join("src/c.rs"),
            fixture.root.join("src/untracked.rs"),
        )
        .map_err(|error| error.to_string())?;
        fixture.report(true, 10)?;
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            db.list_memory_anchors(&unstaged.id)
                .map_err(|error| error.to_string())?[0]
                .freshness_state,
            MemoryAnchorFreshnessState::Suspect
        );
        Ok(())
    }

    #[test]
    fn freshness_sweep_rolls_back_a_written_transition_when_cancelled() -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        fixture.bind("sweep_cancelled", "src/a.rs")?;
        fs::write(fixture.root.join("src/a.rs"), "pub fn changed() {}\n")
            .map_err(|error| error.to_string())?;
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let before = db
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;
        let checks = Cell::new(0);
        let report = sweep_memory_freshness(&fixture.options(true, 10), || {
            checks.set(checks.get() + 1);
            // Entry, transaction, memory, anchor, pre-write and pre-queue
            // checkpoints pass; cancellation rolls back the anchor, generation,
            // audit and queued publication together.
            checks.get() >= 7
        })
        .map_err(|error| error.to_string())?;
        assert!(report.is_none());
        assert_eq!(checks.get(), 7);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            before,
            db.logical_table_digests()
                .map_err(|error| error.to_string())?
        );
        db.close().map_err(|error| error.to_string())?;
        assert_eq!(fixture.report(true, 10)?["appliedTransitionCount"], 1);
        Ok(())
    }

    #[test]
    fn git_change_parser_handles_nul_delimited_paths_and_rejects_incomplete_results() {
        let parsed = parse_git_path_changes(
            b"M\0src/a b.rs\0R100\0src/old\nname.rs\0src/new.rs\0D\0src/gone.rs\0",
        )
        .expect("valid Git name-status output");
        assert_eq!(parsed["src/a b.rs"], GitPathChange::Modified);
        assert_eq!(parsed["src/old\nname.rs"], GitPathChange::Moved);
        assert_eq!(parsed["src/new.rs"], GitPathChange::Moved);
        assert_eq!(parsed["src/gone.rs"], GitPathChange::Removed);
        for incomplete in [
            b"R100\0old\0".as_slice(),
            b"M\0path".as_slice(),
            b"M\0\0".as_slice(),
            b"Q\0path\0".as_slice(),
        ] {
            assert!(parse_git_path_changes(incomplete).is_none());
        }
    }

    #[test]
    fn persisted_path_bindings_recheck_current_changed_and_missing_sources_without_body_locators()
    -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).map_err(|error| error.to_string())?;
        for path in ["src/current.rs", "src/changed.rs"] {
            std::fs::write(root.join(path), "pub fn original() {}\n")
                .map_err(|error| error.to_string())?;
        }
        run_memory_drift_git(root, &["init", "-q", "-b", "main"])?;
        run_memory_drift_git(root, &["config", "user.email", "ee-test@example.test"])?;
        run_memory_drift_git(root, &["config", "user.name", "ee test"])?;
        run_memory_drift_git(root, &["add", "src/current.rs", "src/changed.rs"])?;
        run_memory_drift_git(
            root,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "baseline",
            ],
        )?;
        let captured = git_output(root, &["rev-parse", "--verify", "HEAD"])
            .and_then(|output| first_hex_commit(&output))
            .ok_or("captured commit")?;
        let (connection, workspace_id) = recent_pack_test_connection(root)?;
        let mut fixtures = Vec::new();
        for (id, path, status) in [
            (
                "mem_explicit_current",
                "src/current.rs",
                MemoryDriftStatus::Current,
            ),
            (
                "mem_explicit_changed",
                "src/changed.rs",
                MemoryDriftStatus::Changed,
            ),
            (
                "mem_explicit_missing",
                "src/missing.rs",
                MemoryDriftStatus::MissingSource,
            ),
        ] {
            let memory = persist_drift_path_binding(
                &connection,
                &workspace_id,
                root,
                id,
                path,
                Some(&captured),
            )?;
            assert!(!memory.content.contains(path));
            fixtures.push((memory, path, status));
        }
        std::fs::write(root.join("src/changed.rs"), "pub fn changed() {}\n")
            .map_err(|error| error.to_string())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        connection
            .begin_read_snapshot()
            .map_err(|error| error.to_string())?;
        let ids = fixtures
            .iter()
            .map(|(memory, _, _)| memory.id.as_str())
            .collect::<Vec<_>>();
        let mut anchors = connection
            .list_memory_anchors_batch(&ids)
            .map_err(|error| error.to_string())?;
        let mut bindings = connection
            .list_memory_code_anchor_sources_batch(&ids)
            .map_err(|error| error.to_string())?;
        let probe = GitDriftProbe::new(root);
        for (memory, path, status) in &fixtures {
            let hint = memory_drift_report_hint_from_memory(&connection, &probe, memory)
                .map_err(|error| error.to_string())?;
            let batched = memory_drift_report_hint_from_memory_and_anchors(
                &probe,
                memory,
                anchors
                    .remove(&memory.id)
                    .ok_or("batched canonical anchor")?,
                &bindings
                    .remove(&memory.id)
                    .ok_or("batched durable locator")?,
            );
            assert_eq!(&hint.drift_status, status, "{path}");
            assert_eq!(hint, batched, "scalar/batch parity for {path}");
            assert_eq!(hint.anchors.len(), 1);
            assert_eq!(
                selected_memory_drift_hint(memory, hint.clone()).is_some(),
                *status != MemoryDriftStatus::Current
            );
            assert!(
                !serde_json::to_string(&hint)
                    .map_err(|error| error.to_string())?
                    .contains(path)
            );
        }
        assert!(
            connection.begin_read_snapshot().is_err(),
            "borrowed snapshot retained"
        );
        connection
            .rollback_read_snapshot()
            .map_err(|error| error.to_string())?;
        assert_eq!(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?,
            before
        );
        for (memory, _, _) in &fixtures {
            assert_eq!(
                connection
                    .list_memory_anchors(&memory.id)
                    .map_err(|error| error.to_string())?[0]
                    .freshness_state,
                MemoryAnchorFreshnessState::Current,
                "read must not persist its observation"
            );
        }
        Ok(())
    }

    #[test]
    fn persisted_binding_preserves_canonical_staleness_and_reports_lost_or_corrupt_authority()
    -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).map_err(|error| error.to_string())?;
        std::fs::write(root.join("src/kept.rs"), "pub fn kept() {}\n")
            .map_err(|error| error.to_string())?;
        let (connection, workspace_id) = recent_pack_test_connection(root)?;
        let memory = persist_drift_path_binding(
            &connection,
            &workspace_id,
            root,
            "mem_explicit_authority",
            "src/kept.rs",
            None,
        )?;
        connection.execute_raw(&format!(
            "UPDATE memory_anchors SET freshness_state = 'stale', updated_at = '9999-01-01T00:00:00Z' WHERE memory_id = '{}'", memory.id
        )).map_err(|error| error.to_string())?;
        let hint =
            memory_drift_report_hint_from_memory(&connection, &GitDriftProbe::new(root), &memory)
                .map_err(|error| error.to_string())?;
        assert_eq!(hint.drift_status, MemoryDriftStatus::StaleAnchor);
        assert_eq!(hint.anchors[0].freshness_state, "stale");
        connection
            .execute_raw(&format!(
                "DELETE FROM memory_anchors WHERE memory_id = '{}'",
                memory.id
            ))
            .map_err(|error| error.to_string())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        let hint =
            memory_drift_selection_hint_for_memory(&connection, &GitDriftProbe::new(root), &memory)
                .map_err(|error| error.to_string())?
                .ok_or("orphan locator must remain visible")?;
        assert_eq!(hint.drift_status, MemoryDriftStatus::Unverifiable);
        assert_eq!(hint.top_reason, "code_anchor_state_unavailable");
        assert!(
            hint.anchors.is_empty(),
            "do not invent canonical capture metadata"
        );
        assert_eq!(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?,
            before
        );
        connection.execute_raw(&format!(
            "UPDATE memory_code_anchor_sources SET normalized_value = 'src/different.rs' WHERE memory_id = '{}'", memory.id
        )).map_err(|error| error.to_string())?;
        let error =
            memory_drift_report_hint_from_memory(&connection, &GitDriftProbe::new(root), &memory)
                .expect_err("mismatched source hash cannot become an empty locator map");
        assert!(!error.to_string().contains("src/different.rs"));
        assert!(
            connection
                .list_memory_code_anchor_sources_batch(&[&memory.id])
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn canonical_path_without_a_locator_remains_explicitly_unverifiable() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = temp.path();
        let (connection, workspace_id) = recent_pack_test_connection(root)?;
        let memory = persist_drift_path_binding(
            &connection,
            &workspace_id,
            root,
            "missing_durable_locator",
            "src/absent.rs",
            None,
        )?;
        connection
            .execute_raw(&format!(
                "DELETE FROM memory_code_anchor_sources WHERE memory_id = '{}'",
                memory.id
            ))
            .map_err(|error| error.to_string())?;
        let before = connection
            .logical_table_digests()
            .map_err(|error| error.to_string())?;
        let hint =
            memory_drift_selection_hint_for_memory(&connection, &GitDriftProbe::new(root), &memory)
                .map_err(|error| error.to_string())?
                .ok_or("a surviving anchor must not silently claim freshness without a locator")?;
        assert_eq!(hint.drift_status, MemoryDriftStatus::Unverifiable);
        assert_eq!(hint.top_reason, "code_anchor_locator_unavailable");
        assert_eq!(hint.anchors.len(), 1);
        assert_eq!(hint.anchors[0].freshness_state, "suspect");
        assert_eq!(
            connection
                .logical_table_digests()
                .map_err(|error| error.to_string())?,
            before
        );
        assert_eq!(
            connection
                .list_memory_anchors(&memory.id)
                .map_err(|error| error.to_string())?[0]
                .freshness_state,
            MemoryAnchorFreshnessState::Current,
            "read must not rewrite the last stored freshness decision"
        );
        Ok(())
    }

    #[test]
    fn persisted_binding_never_resolves_a_foreign_workspaces_relative_path() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = temp.path().join("owner");
        let other_root = temp.path().join("other");
        std::fs::create_dir_all(root.join("src")).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(&other_root).map_err(|error| error.to_string())?;
        let (connection, workspace_id) = recent_pack_test_connection(&root)?;
        let memory = persist_drift_path_binding(
            &connection,
            &workspace_id,
            &root,
            "mem_foreign_locator",
            "src/absent.rs",
            None,
        )?;
        let probe = GitDriftProbe::new(&other_root);
        let hint = memory_drift_report_hint_from_memory(&connection, &probe, &memory)
            .map_err(|error| error.to_string())?;
        assert_eq!(hint.drift_status, MemoryDriftStatus::Unverifiable);
        assert_eq!(hint.top_reason, "code_anchor_workspace_mismatch");
        assert_eq!(probe.git_invocations(), 0);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn persisted_path_binding_rejects_a_symlink_escape_after_attachment() -> Result<(), String> {
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let outside = tempfile::tempdir().map_err(|error| error.to_string())?;
        let root = temp.path();
        std::fs::create_dir_all(root.join("src")).map_err(|error| error.to_string())?;
        std::fs::write(root.join("src/lib.rs"), "pub fn local() {}\n")
            .map_err(|error| error.to_string())?;
        std::fs::write(outside.path().join("lib.rs"), "pub fn outside() {}\n")
            .map_err(|error| error.to_string())?;
        let (connection, workspace_id) = recent_pack_test_connection(root)?;
        let memory = persist_drift_path_binding(
            &connection,
            &workspace_id,
            root,
            "mem_escaped_locator",
            "src/lib.rs",
            None,
        )?;
        std::fs::rename(root.join("src"), root.join("original-src"))
            .map_err(|error| error.to_string())?;
        std::os::unix::fs::symlink(outside.path(), root.join("src"))
            .map_err(|error| error.to_string())?;
        let hint =
            memory_drift_report_hint_from_memory(&connection, &GitDriftProbe::new(root), &memory)
                .map_err(|error| error.to_string())?;
        assert_eq!(hint.drift_status, MemoryDriftStatus::Unverifiable);
        assert_eq!(hint.top_reason, "code_anchor_path_unverifiable");
        assert_eq!(hint.anchors[0].freshness_state, "suspect");
        Ok(())
    }

    fn git_probe_test_memory(
        id: &str,
        captured: &str,
        path: &str,
    ) -> (StoredMemory, StoredMemoryAnchor) {
        let anchor_hash =
            crate::models::memory_anchor_value_hash(crate::models::MemoryAnchorKind::Path, path);
        let anchor = StoredMemoryAnchor {
            memory_id: id.to_owned(),
            anchor_kind: crate::models::MemoryAnchorKind::Path,
            anchor_value_hash: anchor_hash.clone(),
            redacted_anchor_value: format!("path:{path}"),
            confidence: 1.0,
            source: crate::models::MemoryAnchorSource::Explicit,
            provenance: format!("git-sha://{captured}"),
            captured_span_hash: anchor_hash,
            freshness_state: MemoryAnchorFreshnessState::Current,
            generation: 1,
            created_at: "2026-06-18T00:00:00Z".to_owned(),
            updated_at: "2026-06-18T00:00:00Z".to_owned(),
        };
        let memory = StoredMemory {
            id: id.to_owned(),
            workspace_id: "wsp_probe".to_owned(),
            level: "episodic".to_owned(),
            kind: "fact".to_owned(),
            content: format!("Captured at commit {captured} for ee-anchor:path:{path}."),
            workflow_id: None,
            confidence: 0.8,
            utility: 0.5,
            importance: 0.5,
            provenance_uri: Some(format!("git-sha://{captured}")),
            trust_class: "agent_assertion".to_owned(),
            trust_subclass: None,
            provenance_chain_hash: Some("blake3:verified".to_owned()),
            provenance_chain_hash_version: "v1".to_owned(),
            provenance_verification_status: "verified".to_owned(),
            provenance_verified_at: None,
            provenance_verification_note: None,
            created_at: "2026-06-18T00:00:00Z".to_owned(),
            updated_at: "2026-06-18T00:00:00Z".to_owned(),
            tombstoned_at: None,
            valid_from: None,
            valid_to: None,
        };
        (memory, anchor)
    }

    fn commit_all(repo: &Path, message: &str) -> Result<String, String> {
        run_memory_drift_git(repo, &["add", "-A"])?;
        run_memory_drift_git(
            repo,
            &["-c", "commit.gpgsign=false", "commit", "-q", "-m", message],
        )?;
        git_output(repo, &["rev-parse", "--verify", "HEAD"])
            .and_then(|output| first_hex_commit(&output))
            .ok_or_else(|| "commit should resolve".to_owned())
    }

    /// GH #49: one probe shared across a pack's selected items resolves HEAD,
    /// each commit distance, and each captured blob once, and produces exactly
    /// the hints that independent per-item evaluation produces.
    #[test]
    fn shared_git_probe_resolves_repeated_git_facts_once_with_identical_hints() -> Result<(), String>
    {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let repo = tempdir.path();
        std::fs::create_dir_all(repo.join("src")).map_err(|error| error.to_string())?;
        run_memory_drift_git(repo, &["init", "-q", "-b", "main"])?;
        run_memory_drift_git(repo, &["config", "user.email", "ee-test@example.test"])?;
        run_memory_drift_git(repo, &["config", "user.name", "ee test"])?;
        std::fs::write(repo.join("src/a.rs"), "pub fn a() {}\n")
            .map_err(|error| error.to_string())?;
        std::fs::write(repo.join("src/b.rs"), "pub fn b() {}\n")
            .map_err(|error| error.to_string())?;
        let captured = commit_all(repo, "baseline")?;
        std::fs::write(repo.join("src/a.rs"), "pub fn a_changed() {}\n")
            .map_err(|error| error.to_string())?;
        let current = commit_all(repo, "change a")?;

        // Four selected items: three anchor src/a.rs, one anchors src/b.rs,
        // all captured at the same commit.
        let items = vec![
            git_probe_test_memory("mem_a1", &captured, "src/a.rs"),
            git_probe_test_memory("mem_a2", &captured, "src/a.rs"),
            git_probe_test_memory("mem_a3", &captured, "src/a.rs"),
            git_probe_test_memory("mem_b1", &captured, "src/b.rs"),
        ];

        let mut independent = Vec::new();
        let mut independent_invocations = 0;
        for (memory, anchor) in &items {
            let probe = GitDriftProbe::new(repo);
            independent.push(memory_drift_report_hint_from_memory_and_anchors(
                &probe,
                memory,
                vec![anchor.clone()],
                &[],
            ));
            independent_invocations += probe.git_invocations();
        }

        let shared_probe = GitDriftProbe::new(repo);
        let shared = items
            .iter()
            .map(|(memory, anchor)| {
                memory_drift_report_hint_from_memory_and_anchors(
                    &shared_probe,
                    memory,
                    vec![anchor.clone()],
                    &[],
                )
            })
            .collect::<Vec<_>>();

        assert_eq!(shared, independent);
        assert_eq!(shared[0].drift_status, MemoryDriftStatus::Changed);
        assert_eq!(shared[3].drift_status, MemoryDriftStatus::Current);
        for hint in &shared {
            assert_eq!(hint.current_commit.as_deref(), Some(current.as_str()));
            assert_eq!(hint.commit_distance, Some(1));
        }
        // Per item: HEAD + rev-list + one blob = 3 spawns, 12 in total.
        assert_eq!(independent_invocations, 12);
        // Shared: HEAD once, one distance, one blob per distinct path.
        assert_eq!(shared_probe.git_invocations(), 4);
        Ok(())
    }

    /// GH #49: when git cannot answer (here: a checkout with no commits, so
    /// HEAD is unresolvable and the captured commit is absent), each failed
    /// git question is paid once per evaluation, not once per selected item.
    #[test]
    fn shared_git_probe_memoizes_unresolvable_git_facts() -> Result<(), String> {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let workspace = tempdir.path();
        std::fs::create_dir_all(workspace.join("src")).map_err(|error| error.to_string())?;
        // An empty repository pins the failure mode even when the temp
        // directory happens to sit inside another checkout.
        run_memory_drift_git(workspace, &["init", "-q", "-b", "main"])?;
        std::fs::write(workspace.join("src/a.rs"), "pub fn a() {}\n")
            .map_err(|error| error.to_string())?;
        let captured = "0123456789abcdef0123456789abcdef01234567";
        let probe = GitDriftProbe::new(workspace);
        for id in ["mem_1", "mem_2", "mem_3"] {
            let (memory, anchor) = git_probe_test_memory(id, captured, "src/a.rs");
            let hint = memory_drift_report_hint_from_memory_and_anchors(
                &probe,
                &memory,
                vec![anchor],
                &[],
            );
            assert_eq!(hint.drift_status, MemoryDriftStatus::Unverifiable);
            assert_eq!(hint.top_reason, "code_anchor_capture_unavailable");
            assert_eq!(hint.current_commit, None);
            assert_eq!(hint.commit_distance, None);
        }
        // One failed HEAD lookup and one failed blob lookup, not three each.
        assert_eq!(probe.git_invocations(), 2);
        Ok(())
    }

    fn run_memory_drift_git(repo: &Path, args: &[&str]) -> Result<(), String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .map_err(|error| error.to_string())?;
        if output.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).to_string())
        }
    }

    #[test]
    fn selection_hint_compact_json_is_field_bounded() {
        let changed = memory_drift_report_hint_from_provenance_status(
            "mem_changed",
            "mismatch",
            Some("blake3:changed"),
        );
        let compact = changed.compact_json();
        let compact_object = compact.as_object().expect("compact hint is an object");
        assert_eq!(compact_object.len(), 6);
        assert!(compact_object.contains_key("driftStatus"));
        assert!(compact_object.contains_key("freshness"));
        assert!(compact_object.contains_key("topReason"));
        assert!(compact_object.contains_key("evidenceCount"));
        assert!(compact_object.contains_key("revalidationCommand"));
        assert!(compact_object.contains_key("staleAnchor"));
        assert!(!compact_object.contains_key("memoryId"));
        assert!(!compact_object.contains_key("degradedCode"));
        assert!(!compact_object.contains_key("severity"));

        let rendered = serde_json::to_string(&compact).expect("compact hint serializes");
        assert!(
            rendered.len() <= 210,
            "compact drift hint exceeded budget: {rendered}"
        );
        assert!(!rendered.contains("blake3:changed"));
        assert!(!rendered.contains("memory_drift_source_changed"));
        assert!(!rendered.contains("medium"));
    }

    #[test]
    fn report_golden_fixture_matches_stable_order_and_summary() {
        let report = MemoryDriftReport::new(
            MemoryDriftReportMode::RecentPackItems,
            Some("2026-05-19T11:00:00Z"),
            vec![
                memory_drift_report_hint_from_provenance_status(
                    "mem_current",
                    "verified",
                    Some("blake3:current"),
                ),
                memory_drift_report_hint_from_provenance_status("mem_missing", "missing", None),
                memory_drift_report_hint_from_provenance_status(
                    "mem_changed",
                    "mismatch",
                    Some("blake3:changed"),
                ),
            ],
        )
        .with_degraded(vec![MemoryDriftDegradation::new(
            "memory_drift_report_partial",
            "low",
            "Fixture report omits unavailable source bodies.",
        )])
        .volatile_scrubbed();

        let fixture =
            include_str!("../../tests/fixtures/golden/memory_drift_report_v1.json.golden");
        let expected: MemoryDriftReport =
            serde_json::from_str(fixture).expect("report golden fixture remains valid JSON");
        assert_eq!(report, expected);
        assert_eq!(report.summary.total_memories, 3);
        assert_eq!(
            report
                .items
                .iter()
                .map(|item| item.memory_id.as_str())
                .collect::<Vec<_>>(),
            vec!["mem_missing", "mem_changed", "mem_current"]
        );
    }

    #[test]
    fn support_summary_counts_status_source_and_degraded_without_raw_payloads() {
        let report = MemoryDriftReport::new(
            MemoryDriftReportMode::RecentPackItems,
            Some("2026-05-19T11:30:00Z"),
            vec![
                memory_drift_report_hint_from_provenance_status(
                    "mem_changed`unsafe`",
                    "mismatch",
                    Some("blake3:changed"),
                ),
                memory_drift_report_hint_from_provenance_status(
                    "mem_missing$(unsafe)",
                    "missing",
                    None,
                ),
                memory_drift_report_hint_from_provenance_status(
                    "mem_current",
                    "verified",
                    Some("blake3:current"),
                ),
            ],
        )
        .with_degraded(vec![MemoryDriftDegradation::new(
            "memory_drift_report_partial",
            "low",
            "Fixture report omits unavailable source bodies.",
        )]);

        let summary = memory_drift_support_summary_from_report(&report);
        let encoded = serde_json::to_string(&summary).expect("support summary serializes");

        assert_eq!(
            summary.get("schema").and_then(serde_json::Value::as_str),
            Some(MEMORY_DRIFT_SUPPORT_SUMMARY_SCHEMA_V1)
        );
        assert_eq!(
            summary
                .pointer("/counts/affected")
                .and_then(serde_json::Value::as_u64),
            Some(2)
        );
        assert_eq!(
            summary
                .pointer("/sourceKindCounts/provenance_chain")
                .and_then(serde_json::Value::as_u64),
            Some(3)
        );
        assert!(encoded.contains("memory_drift_source_changed"));
        assert!(encoded.contains("memory_drift_source_missing"));
        assert!(encoded.contains("memory_drift_report_partial"));
        assert!(encoded.contains("mem_changed_unsafe_"));
        assert!(encoded.contains("mem_missing__unsafe_"));
        assert!(!encoded.contains("blake3:changed"));
        assert!(!encoded.contains("ee memory drift"));
        assert!(!encoded.contains('$'));
        assert!(!encoded.contains('`'));
    }

    #[test]
    fn support_summary_report_unavailable_is_explicit_and_redaction_safe() {
        let summary = memory_drift_support_summary_unavailable(
            "database_unavailable",
            MEMORY_DRIFT_REPORT_UNAVAILABLE_CODE,
            "Database was unavailable at /Users/example/private/path",
        );
        let encoded = serde_json::to_string(&summary).expect("support summary serializes");

        assert_eq!(
            summary.get("status").and_then(serde_json::Value::as_str),
            Some("database_unavailable")
        );
        assert!(encoded.contains(MEMORY_DRIFT_REPORT_UNAVAILABLE_CODE));
        assert_eq!(
            summary
                .pointer("/evidenceInspection/memoryEvidenceInspected")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            summary
                .pointer("/evidenceInspection/sourceFreshness")
                .and_then(serde_json::Value::as_str),
            Some("not_inspected")
        );
        assert_eq!(
            summary
                .pointer("/degraded/0/severity")
                .and_then(serde_json::Value::as_str),
            Some("warning")
        );
        assert_eq!(
            summary
                .pointer("/degraded/0/repair")
                .and_then(serde_json::Value::as_str),
            Some("ee doctor --json")
        );
        assert!(encoded.contains("\"rawSnippetsIncluded\":false"));
        assert!(!encoded.contains("/Users"));
        assert!(!encoded.contains('$'));
        assert!(!encoded.contains('`'));
    }

    #[test]
    fn support_summary_lock_contention_projects_not_inspected_recovery() {
        let summary = memory_drift_support_summary_unavailable(
            "lock_contention",
            MEMORY_DRIFT_LOCK_CONTENTION_CODE,
            &memory_drift_lock_contention_message("support_bundle"),
        );
        let encoded = serde_json::to_string(&summary).expect("support summary serializes");

        assert_eq!(
            summary.get("status").and_then(serde_json::Value::as_str),
            Some("lock_contention")
        );
        assert_eq!(
            summary
                .pointer("/evidenceInspection/memoryEvidenceInspected")
                .and_then(serde_json::Value::as_bool),
            Some(false)
        );
        assert_eq!(
            summary
                .pointer("/evidenceInspection/sourceFreshness")
                .and_then(serde_json::Value::as_str),
            Some("not_inspected")
        );
        assert_eq!(
            summary
                .pointer("/evidenceInspection/lockAcquisitionClass")
                .and_then(serde_json::Value::as_str),
            Some(MEMORY_DRIFT_READ_ONLY_COLLECTOR_LOCK_CLASS)
        );
        assert_eq!(
            summary
                .pointer("/degraded/0/repair")
                .and_then(serde_json::Value::as_str),
            Some("ee doctor --json")
        );
        assert_eq!(
            summary
                .pointer("/evidenceInspection/supportBundleMeaning")
                .and_then(serde_json::Value::as_str),
            Some("collector_blocked_before_evidence")
        );
        assert_eq!(
            summary
                .pointer("/degraded/0/severity")
                .and_then(serde_json::Value::as_str),
            Some("warning")
        );
        assert!(
            summary
                .pointer("/evidenceInspection/recoverySuggestions")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|actions| {
                    actions
                        .iter()
                        .any(|action| action.as_str() == Some("retry_read_only_drift_report"))
                        && actions
                            .iter()
                            .any(|action| action.as_str() == Some("use_source_authority_snapshot"))
                })
        );
        assert!(encoded.contains(MEMORY_DRIFT_LOCK_CONTENTION_CODE));
        assert!(!encoded.contains("/Users"));
        assert!(!encoded.contains("stdout"));
        assert!(!encoded.contains("stderr"));
    }

    #[test]
    fn read_only_collector_strategy_uses_true_read_only_open() {
        let strategy = memory_drift_read_only_collector_strategy();

        assert_eq!(
            strategy.name,
            MEMORY_DRIFT_READ_ONLY_COLLECTOR_STRATEGY_NAME
        );
        assert_eq!(
            strategy.lock_acquisition_class,
            MEMORY_DRIFT_READ_ONLY_COLLECTOR_LOCK_CLASS
        );
        assert!(strategy.true_read_only_database_open_available);
        assert!(
            !strategy.memory_evidence_inspected_on_lock_contention,
            "lock contention must mean the collector never inspected memory evidence"
        );
        assert_eq!(
            strategy.unblocks_true_read_only_bead,
            MEMORY_DRIFT_TRUE_READ_ONLY_DATABASE_OPEN_BEAD
        );
    }

    #[test]
    fn read_only_collector_lock_contention_error_is_bounded_and_redaction_safe() {
        let db_error = DbError::InvalidPath {
            operation: crate::db::DbOperation::BeginTransaction,
            path: std::path::PathBuf::from("/Users/example/private/ee.sqlite3"),
            message: "database is busy (snapshot conflict)".to_owned(),
        };

        let error = memory_drift_read_only_open_error(db_error);
        let message = error.message();

        assert!(memory_drift_error_is_lock_contention(&error));
        assert!(message.contains(MEMORY_DRIFT_READ_ONLY_COLLECTOR_STRATEGY_NAME));
        assert!(message.contains("before any evidence inspection"));
        assert!(!message.contains("/Users"));
        assert!(!message.contains("private"));
        match &error {
            DomainError::Storage { repair, .. } => {
                assert_eq!(repair.as_deref(), Some(MEMORY_DRIFT_LOCK_CONTENTION_REPAIR))
            }
            other => panic!("expected storage error, got {other:?}"),
        }
    }

    #[test]
    fn all_and_one_report_golden_fixtures_match() {
        let all_report = MemoryDriftReport::new(
            MemoryDriftReportMode::AllMemories,
            Some("2026-05-19T11:05:00Z"),
            vec![
                memory_drift_report_hint_from_provenance_status(
                    "mem_current",
                    "verified",
                    Some("blake3:current"),
                ),
                memory_drift_report_hint_from_provenance_status(
                    "mem_unverified",
                    "unverified",
                    None,
                ),
                memory_drift_report_hint_from_provenance_status("mem_missing", "missing", None),
                memory_drift_report_hint_from_provenance_status(
                    "mem_changed",
                    "mismatch",
                    Some("blake3:changed"),
                ),
            ],
        )
        .volatile_scrubbed();
        let all_fixture =
            include_str!("../../tests/fixtures/golden/memory_drift_report_all_v1.json.golden");
        let all_expected: MemoryDriftReport =
            serde_json::from_str(all_fixture).expect("all-memory report golden remains valid JSON");
        assert_eq!(all_report, all_expected);

        let one_report = MemoryDriftReport::new(
            MemoryDriftReportMode::OneMemory,
            Some("2026-05-19T11:10:00Z"),
            vec![memory_drift_report_hint_from_provenance_status(
                "mem_changed",
                "mismatch",
                Some("blake3:changed"),
            )],
        )
        .volatile_scrubbed();
        let one_fixture =
            include_str!("../../tests/fixtures/golden/memory_drift_report_one_v1.json.golden");
        let one_expected: MemoryDriftReport =
            serde_json::from_str(one_fixture).expect("one-memory report golden remains valid JSON");
        assert_eq!(one_report, one_expected);
    }

    #[test]
    fn shared_store_drift_filters_owner_before_hydration_and_bounds_all_sources()
    -> Result<(), String> {
        let root = Path::new("/drift-shared-a");
        let (db, workspace) = recent_pack_test_connection(root)?;
        let other = stable_workspace_id(Path::new("/drift-shared-b"));
        db.insert_workspace(
            &other,
            &CreateWorkspaceInput {
                path: "/drift-shared-b".to_owned(),
                name: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let local_a = format!("mem_{:026}", 2);
        let local_b = format!("mem_{:026}", 3);
        let foreign = format!("mem_{:026}", 1);
        for (owner, id) in [
            (&workspace, &local_b),
            (&other, &foreign),
            (&workspace, &local_a),
        ] {
            insert_recent_pack_test_memory(&db, owner, id, false)?;
        }
        let options = MemoryDriftReportOptions {
            database_path: Path::new(":memory:"),
            workspace_path: root,
            mode: MemoryDriftReportMode::AllMemories,
            memory_id: None,
            limit: 1,
            include_tombstoned: false,
            as_of: None,
        };
        let (result, queries) = crate::db::capture_query_sql_for_test(|| {
            build_memory_drift_report_with_connection(&db, &options)
        });
        let page = result.map_err(|error| error.to_string())?;
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].memory_id, local_a);
        assert!(
            queries
                .iter()
                .any(|sql| sql.contains("FROM memories WHERE workspace_id = ?1")
                    && sql.contains("ORDER BY id ASC LIMIT"))
        );
        let mut one = MemoryDriftReportOptions {
            mode: MemoryDriftReportMode::OneMemory,
            memory_id: Some(&foreign),
            ..options
        };
        for historical in [false, true] {
            one.include_tombstoned = historical;
            assert!(matches!(
                build_memory_drift_report_with_connection(&db, &one),
                Err(DomainError::NotFound { .. })
            ));
        }
        one.memory_id = Some(&local_a);
        let local = build_memory_drift_report_with_connection(&db, &one)
            .map_err(|error| error.to_string())?;
        assert_eq!(local.items, page.items);
        db.tombstone_memory(&local_a)
            .map_err(|error| error.to_string())?;
        one.include_tombstoned = false;
        assert!(matches!(
            build_memory_drift_report_with_connection(&db, &one),
            Err(DomainError::NotFound { .. })
        ));
        one.include_tombstoned = true;
        assert!(build_memory_drift_report_with_connection(&db, &one).is_ok());
        Ok(())
    }

    #[test]
    fn report_builder_is_read_only_over_existing_database() -> Result<(), String> {
        let connection = DbConnection::open_memory().map_err(|error| error.to_string())?;
        connection.migrate().map_err(|error| error.to_string())?;
        let workspace_path = Path::new("/tmp/ee-memory-drift-read-only");
        let workspace_id = stable_workspace_id(workspace_path);
        connection
            .insert_workspace(
                &workspace_id,
                &CreateWorkspaceInput {
                    path: workspace_path.display().to_string(),
                    name: Some("memory drift read only".to_owned()),
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .insert_memory(
                "mem_driftreadonly0000000000001",
                &CreateMemoryInput {
                    workspace_id: workspace_id.clone(),
                    level: "procedural".to_owned(),
                    kind: "rule".to_owned(),
                    content: "Check memory drift before reusing stale source-grounded memories."
                        .to_owned(),
                    workflow_id: None,
                    confidence: 0.9,
                    utility: 0.7,
                    importance: 0.8,
                    provenance_uri: Some("file://AGENTS.md#L1".to_owned()),
                    trust_class: "agent_assertion".to_owned(),
                    trust_subclass: None,
                    tags: Vec::new(),
                    valid_from: None,
                    valid_to: None,
                },
            )
            .map_err(|error| error.to_string())?;
        connection
            .execute_raw(
                "UPDATE memories SET provenance_verification_status = 'mismatch', provenance_chain_hash = 'blake3:changed' WHERE id = 'mem_driftreadonly0000000000001'",
            )
            .map_err(|error| error.to_string())?;

        let audit_before = connection
            .list_audit_entries(Some(&workspace_id), None)
            .map_err(|error| error.to_string())?
            .len();
        let options = MemoryDriftReportOptions {
            database_path: Path::new(":memory:"),
            workspace_path,
            mode: MemoryDriftReportMode::AllMemories,
            memory_id: None,
            limit: 10,
            include_tombstoned: false,
            as_of: None,
        };
        let report = build_memory_drift_report_with_connection(&connection, &options)
            .map_err(|error| error.to_string())?;
        let audit_after = connection
            .list_audit_entries(Some(&workspace_id), None)
            .map_err(|error| error.to_string())?
            .len();

        assert_eq!(report.summary.changed, 1);
        assert_eq!(
            audit_after, audit_before,
            "memory drift report must not emit audit rows"
        );
        connection.close().map_err(|error| error.to_string())?;
        Ok(())
    }

    #[test]
    fn read_only_report_builder_preserves_audit_rows_on_file_database() -> Result<(), String> {
        let tempdir = tempfile::tempdir().map_err(|error| error.to_string())?;
        let db_path = tempdir.path().join("ee.db");
        let workspace_path = tempdir.path().join("workspace");
        std::fs::create_dir_all(&workspace_path).map_err(|error| error.to_string())?;
        let canonical_workspace = workspace_path
            .canonicalize()
            .map_err(|error| error.to_string())?;
        let workspace_id = stable_workspace_id(&canonical_workspace);

        {
            let connection =
                DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
            connection.migrate().map_err(|error| error.to_string())?;
            connection
                .insert_workspace(
                    &workspace_id,
                    &CreateWorkspaceInput {
                        path: canonical_workspace.display().to_string(),
                        name: Some("memory drift read only file".to_owned()),
                    },
                )
                .map_err(|error| error.to_string())?;
            let memory_id = crate::testing::mem("driftreadonlyfile");
            connection
                .insert_memory(
                    &memory_id,
                    &CreateMemoryInput {
                        workspace_id: workspace_id.clone(),
                        level: "procedural".to_owned(),
                        kind: "rule".to_owned(),
                        content: "Read-only swarm collectors must not append audit rows."
                            .to_owned(),
                        workflow_id: None,
                        confidence: 0.9,
                        utility: 0.7,
                        importance: 0.8,
                        provenance_uri: Some("file://AGENTS.md#L1".to_owned()),
                        trust_class: "agent_assertion".to_owned(),
                        trust_subclass: None,
                        tags: Vec::new(),
                        valid_from: None,
                        valid_to: None,
                    },
                )
                .map_err(|error| error.to_string())?;
            connection
                .execute_raw(&format!(
                    "UPDATE memories SET provenance_verification_status = 'mismatch', \
                     provenance_chain_hash = 'blake3:changed' \
                     WHERE id = '{memory_id}'"
                ))
                .map_err(|error| error.to_string())?;
            connection.close().map_err(|error| error.to_string())?;
        }

        let audit_before = {
            let connection =
                DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
            let count = connection
                .list_audit_entries(Some(&workspace_id), None)
                .map_err(|error| error.to_string())?
                .len();
            connection.close().map_err(|error| error.to_string())?;
            count
        };
        let options = MemoryDriftReportOptions {
            database_path: &db_path,
            workspace_path: &canonical_workspace,
            mode: MemoryDriftReportMode::AllMemories,
            memory_id: None,
            limit: 10,
            include_tombstoned: false,
            as_of: None,
        };

        let report =
            build_memory_drift_report_read_only(&options).map_err(|error| error.to_string())?;

        let audit_after = {
            let connection =
                DbConnection::open_file(&db_path).map_err(|error| error.to_string())?;
            let count = connection
                .list_audit_entries(Some(&workspace_id), None)
                .map_err(|error| error.to_string())?
                .len();
            connection.close().map_err(|error| error.to_string())?;
            count
        };

        assert_eq!(report.summary.changed, 1);
        assert_eq!(
            audit_after, audit_before,
            "memory drift read-only collector must not emit audit rows"
        );
        Ok(())
    }

    fn sample_stored_anchor() -> StoredMemoryAnchor {
        StoredMemoryAnchor {
            memory_id: "mem_01234567890123456789012345".to_owned(),
            anchor_kind: crate::models::MemoryAnchorKind::Symbol,
            anchor_value_hash:
                "blake3:0000000000000000000000000000000000000000000000000000000000000000".to_owned(),
            redacted_anchor_value: "symbol:blake3:000000000000".to_owned(),
            confidence: 0.9,
            source: crate::models::MemoryAnchorSource::Remember,
            provenance: "test".to_owned(),
            captured_span_hash:
                "blake3:1111111111111111111111111111111111111111111111111111111111111111".to_owned(),
            freshness_state: MemoryAnchorFreshnessState::Current,
            generation: 0,
            created_at: "2026-06-07T00:00:00Z".to_owned(),
            updated_at: "2026-06-07T00:00:00Z".to_owned(),
        }
    }

    #[test]
    fn freshness_state_for_drift_is_conservative() {
        assert_eq!(
            freshness_state_for_drift(MemoryDriftStatus::Current),
            MemoryAnchorFreshnessState::Current
        );
        assert_eq!(
            freshness_state_for_drift(MemoryDriftStatus::Suppressed),
            MemoryAnchorFreshnessState::Current
        );
        // Ambiguity (incl. unresolved rename/move) -> advisory Suspect, never Stale.
        assert_eq!(
            freshness_state_for_drift(MemoryDriftStatus::Unverifiable),
            MemoryAnchorFreshnessState::Suspect
        );
        // Resolved content change / disappearance -> Stale.
        assert_eq!(
            freshness_state_for_drift(MemoryDriftStatus::Changed),
            MemoryAnchorFreshnessState::Stale
        );
        assert_eq!(
            freshness_state_for_drift(MemoryDriftStatus::MissingSource),
            MemoryAnchorFreshnessState::Stale
        );
        assert_eq!(
            freshness_state_for_drift(MemoryDriftStatus::StaleAnchor),
            MemoryAnchorFreshnessState::Stale
        );
    }

    #[test]
    fn freshness_transition_for_drift_records_only_real_changes() {
        let anchor = sample_stored_anchor();
        // No state change -> no audit row.
        assert!(
            freshness_transition_for_drift(
                &anchor,
                MemoryDriftStatus::Current,
                MemoryAnchorFreshnessState::Current,
                None,
                "2026-06-07T00:00:00Z",
            )
            .is_none()
        );
        // Resolved content change -> Current -> Stale, carrying drift code + file:line.
        let transition = freshness_transition_for_drift(
            &anchor,
            MemoryDriftStatus::Changed,
            MemoryAnchorFreshnessState::Current,
            Some("src/db/mod.rs:42".to_owned()),
            "2026-06-07T00:00:00Z",
        )
        .expect("content change must record a transition");
        assert_eq!(
            transition.previous_state,
            MemoryAnchorFreshnessState::Current
        );
        assert_eq!(transition.new_state, MemoryAnchorFreshnessState::Stale);
        assert_eq!(
            transition.drift_code.as_deref(),
            Some("memory_drift_source_changed")
        );
        assert_eq!(transition.file_line.as_deref(), Some("src/db/mod.rs:42"));
        assert!(transition.is_degradation());
        assert_eq!(transition.anchor_value_hash, anchor.anchor_value_hash);
    }
    /// bd-1xpq9: lock-contention classification matches database
    /// read-snapshot errors, but never the workspace write-owner flock.
    #[test]
    fn lock_contention_classification_matches_stable_lock_errors() {
        let contended = DomainError::Storage {
            message: "Failed to begin memory drift read snapshot: database is busy \
                      (snapshot conflict on pages: 4)"
                .to_owned(),
            repair: None,
        };
        assert!(memory_drift_error_is_lock_contention(&contended));
        let workspace_write_lock = DomainError::Storage {
            message: "could not acquire database write lock: contention timeout".to_owned(),
            repair: None,
        };
        assert!(!memory_drift_error_is_lock_contention(
            &workspace_write_lock
        ));
        let open_failed = DomainError::Storage {
            message: "Failed to open database read-only for memory drift report: permission denied"
                .to_owned(),
            repair: None,
        };
        assert!(!memory_drift_error_is_lock_contention(&open_failed));
        let unrelated = DomainError::Storage {
            message: "Failed to open database read-only for memory drift report: disk I/O error"
                .to_owned(),
            repair: None,
        };
        assert!(!memory_drift_error_is_lock_contention(&unrelated));
    }

    /// bd-1xpq9: the structured details state explicitly that no memory
    /// evidence was inspected, with redaction-safe fields only.
    #[test]
    fn lock_contention_details_are_explicit_and_redaction_safe() {
        let details = memory_drift_lock_contention_details("swarm_brief");
        assert_eq!(
            details["schema"],
            serde_json::json!(MEMORY_DRIFT_LOCK_CONTENTION_SCHEMA)
        );
        assert_eq!(
            details["collectorSurface"],
            serde_json::json!("swarm_brief")
        );
        assert_eq!(
            details["lockAcquisitionClass"],
            serde_json::json!(MEMORY_DRIFT_READ_ONLY_COLLECTOR_LOCK_CLASS)
        );
        assert!(details.get("lockPath").is_none());
        assert_eq!(details["memoryEvidenceInspected"], serde_json::json!(false));
        assert_eq!(
            details["sourceFreshness"],
            serde_json::json!("not_inspected")
        );
        let rendered = details.to_string();
        assert!(
            !rendered.contains("/Users") && !rendered.contains("/private"),
            "details must not leak host-private absolute paths"
        );
        let message = memory_drift_lock_contention_message("swarm_brief");
        assert!(
            message.contains("database read-snapshot contention")
                && message.contains("NOT inspected"),
            "the message must identify database snapshot contention and state evidence was not inspected"
        );
        assert!(!message.contains("workspace write-lock"));
        assert!(MEMORY_DRIFT_LOCK_CONTENTION_REPAIR.contains("ee doctor --json"));
        assert!(!MEMORY_DRIFT_LOCK_CONTENTION_REPAIR.contains("advisory-lock"));
    }

    #[test]
    fn mixed_native_pack_items_validate_without_becoming_memory_drift_targets() {
        let selected = vec![
            serde_json::json!({
                "entityKind": "evidence_span",
                "entityId": "ev_native",
                "evidenceSpanId": "ev_native",
                "rank": 1
            }),
            serde_json::json!({
                "memoryId": "mem_target",
                "rank": 2
            }),
            serde_json::json!({
                "entityKind": "rule",
                "entityId": "rul_native",
                "rank": 3
            }),
        ];
        assert_eq!(
            ranked_memory_ids(&selected, &None).expect("mixed typed selection"),
            vec!["mem_target".to_owned()]
        );

        let mut duplicate_rank = selected.clone();
        duplicate_rank[2]["rank"] = serde_json::json!(2);
        assert!(matches!(
            ranked_memory_ids(&duplicate_rank, &None),
            Err(("pack_item_ledger_selected_item_ambiguous", _))
        ));

        let mut fabricated_alias = selected;
        fabricated_alias[0]["memoryId"] = serde_json::json!("mem_fake");
        assert!(matches!(
            ranked_memory_ids(&fabricated_alias, &None),
            Err(("pack_item_ledger_selected_item_malformed", _))
        ));
    }

    #[test]
    fn recent_pack_integrity_finding_projects_secret_shaped_memory_id() {
        const SECRET: &str = "AKIAIOSFODNN7EXAMPLE";
        let hostile_id = format!("mem_{SECRET}000000");
        let finding = recent_pack_integrity_finding(&hostile_id, "pack_item_memory_row_missing", 1);

        assert_eq!(
            finding.memory_id,
            crate::models::public_memory_id(&hostile_id)
        );
        let rendered = serde_json::to_string(&finding).expect("serialize public drift finding");
        assert!(!rendered.contains(SECRET));
        assert!(!rendered.contains(&hostile_id));
    }

    #[test]
    fn freshness_sweep_resolves_subproject_paths_against_their_own_root() -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        let project = fixture.root.join("nested-project");
        fs::create_dir_all(project.join("src")).map_err(|error| error.to_string())?;
        let original = "pub fn nested_original() {}\n";
        fs::write(project.join("src/a.rs"), original).map_err(|error| error.to_string())?;
        run_memory_drift_git(&fixture.root, &["add", "nested-project"])?;
        run_memory_drift_git(
            &fixture.root,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "subproject baseline",
            ],
        )?;
        let captured = GitDriftProbe::new(&project)
            .current_commit()
            .ok_or("subproject HEAD")?;
        let workspace = stable_workspace_id(&project);
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        db.insert_workspace(
            &workspace,
            &CreateWorkspaceInput {
                path: project.display().to_string(),
                name: None,
            },
        )
        .map_err(|error| error.to_string())?;
        let memory = persist_drift_path_binding(
            &db,
            &workspace,
            &project,
            "sweep_subproject",
            "src/a.rs",
            Some(&captured),
        )?;
        db.close().map_err(|error| error.to_string())?;
        fs::write(project.join("src/a.rs"), "pub fn nested_changed() {}\n")
            .map_err(|error| error.to_string())?;
        let probe = GitDriftProbe::for_maintenance(&project);
        assert_eq!(
            probe.captured_blob_hash(&captured, "src/a.rs"),
            Some(memory_drift_content_hash(original.as_bytes())),
            "the repository-root decoy must not supply a subproject's baseline"
        );
        assert_eq!(
            probe.path_change_since(&captured, "src/a.rs"),
            GitPathChange::Modified
        );
        let mut options = fixture.options(true, 10);
        options.workspace_path = &project;
        let report = sweep_memory_freshness(&options, || false)
            .map_err(|error| error.to_string())?
            .ok_or("unexpected cancellation")?;
        assert_eq!(report["appliedTransitionCount"], 1);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let anchors = db
            .list_memory_anchors(&memory.id)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            anchors[0].freshness_state,
            MemoryAnchorFreshnessState::Stale
        );
        Ok(())
    }

    #[test]
    fn freshness_sweep_does_not_borrow_an_older_memory_commit_for_a_later_binding()
    -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        fs::write(
            fixture.root.join("src/a.rs"),
            "pub fn committed_before_attachment() {}\n",
        )
        .map_err(|error| error.to_string())?;
        run_memory_drift_git(&fixture.root, &["add", "src/a.rs"])?;
        run_memory_drift_git(
            &fixture.root,
            &[
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-q",
                "-m",
                "changed before attachment",
            ],
        )?;
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        let memory = persist_drift_path_binding(
            &db,
            &fixture.workspace,
            &fixture.root,
            "sweep_no_anchor_baseline",
            "src/a.rs",
            None,
        )?;
        db.execute(
            "UPDATE memories SET provenance_uri = ?1 WHERE id = ?2",
            &[
                sqlmodel_core::Value::Text(format!("git-sha://{}", fixture.captured)),
                sqlmodel_core::Value::Text(memory.id.clone()),
            ],
        )
        .map_err(|error| error.to_string())?;
        let before = db
            .list_memory_anchors(&memory.id)
            .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;
        let preview = fixture.report(false, 10)?;
        assert_eq!(
            preview["transitionCount"], 1,
            "an unchanged HEAD diff cannot establish an unknown capture"
        );
        assert_eq!(
            preview["transitions"][0]["transition"]["newState"],
            "suspect"
        );
        assert_eq!(
            preview["transitions"][0]["transition"]["reason"],
            "code_anchor_capture_unavailable"
        );
        assert_eq!(preview["durableMutation"], false);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            db.list_memory_anchors(&memory.id)
                .map_err(|error| error.to_string())?,
            before
        );
        db.close().map_err(|error| error.to_string())?;
        assert_eq!(fixture.report(true, 10)?["appliedTransitionCount"], 1);
        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let after = db
            .list_memory_anchors(&memory.id)
            .map_err(|error| error.to_string())?;
        assert_eq!(
            after[0].freshness_state,
            MemoryAnchorFreshnessState::Suspect,
            "old memory provenance must never fabricate a stale anchor"
        );
        assert_eq!(after[0].updated_at, before[0].updated_at);
        db.close().map_err(|error| error.to_string())?;
        assert_eq!(fixture.report(true, 10)?["transitionCount"], 0);
        Ok(())
    }

    #[test]
    fn freshness_sweep_emits_deduplicated_revalidate_candidate_and_supports_curate_lifecycle()
    -> Result<(), String> {
        let fixture = FreshnessSweepFixture::new()?;
        let memory = fixture.bind("sweep_revalidate_lifecycle", "src/a.rs")?;
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        let mut second = crate::models::CreateMemoryAnchorInput::from_code_surface(
            &memory.id,
            MemoryAnchorKind::Path,
            "src/b.rs",
            &fixture.root,
            "memory.anchors",
        )
        .ok_or("second path binding")?;
        second.anchor.provenance = format!("git-sha://{}", fixture.captured);
        db.with_transaction(|| {
            db.attach_memory_code_anchor_sources(&fixture.workspace, &memory.id, &[second])
        })
        .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;

        fs::write(
            fixture.root.join("src/a.rs"),
            "pub fn drifted_for_revalidate() {}\n",
        )
        .map_err(|error| error.to_string())?;

        let preview = fixture.report(false, 10)?;
        assert_eq!(preview["transitionCount"], 1);
        assert_eq!(preview["plannedRevalidateCandidateCount"], 1);
        assert_eq!(preview["proposedRevalidateCandidateCount"], 0);
        assert_eq!(
            preview["revalidateCandidateIds"]
                .as_array()
                .map_or(usize::MAX, Vec::len),
            0
        );

        let applied = fixture.report(true, 10)?;
        assert_eq!(applied["appliedTransitionCount"], 1);
        assert_eq!(applied["plannedRevalidateCandidateCount"], 1);
        assert_eq!(applied["proposedRevalidateCandidateCount"], 1);
        let candidate_id = applied["revalidateCandidateIds"][0]
            .as_str()
            .ok_or("missing revalidate candidate id")?
            .to_owned();
        assert!(candidate_id.starts_with("curate_"));

        let listed = crate::core::curate::list_curation_candidates(
            &crate::core::curate::CurateCandidatesOptions {
                workspace_path: &fixture.root,
                database_path: Some(&fixture.database),
                candidate_type: Some("revalidate"),
                status: Some("pending"),
                target_memory_id: Some(&memory.id),
                limit: 20,
                offset: 0,
                sort: "review_state",
                group_duplicates: false,
                propose: false,
            },
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(listed.candidates.len(), 1);
        assert_eq!(listed.candidates[0].candidate_id, candidate_id);
        assert_eq!(listed.candidates[0].candidate_type, "revalidate");
        assert_eq!(listed.candidates[0].proposal_source, "freshness_sweep");
        assert_eq!(
            listed.candidates[0].target_memory_id.as_deref(),
            Some(memory.id.as_str())
        );

        // Drifting a second anchor on the same memory while the first
        // revalidate candidate is still pending must not duplicate candidates.
        fs::write(
            fixture.root.join("src/b.rs"),
            "pub fn second_anchor_drifted() {}\n",
        )
        .map_err(|error| error.to_string())?;
        let second_sweep = fixture.report(true, 10)?;
        assert_eq!(second_sweep["appliedTransitionCount"], 1);
        assert_eq!(second_sweep["plannedRevalidateCandidateCount"], 0);
        assert_eq!(second_sweep["proposedRevalidateCandidateCount"], 0);

        let validated = crate::core::curate::validate_curation_candidate(
            &crate::core::curate::CurateValidateOptions {
                workspace_path: &fixture.root,
                database_path: Some(&fixture.database),
                candidate_id: &candidate_id,
                actor: Some("freshness-reviewer"),
                dry_run: false,
            },
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(validated.validation.status, "passed");
        assert_eq!(validated.validation.decision, "approved");
        assert_eq!(validated.candidate.status, "approved");

        let apply_report = crate::core::curate::apply_curation_candidate(
            &crate::core::curate::CurateApplyOptions {
                workspace_path: &fixture.root,
                database_path: Some(&fixture.database),
                candidate_id: &candidate_id,
                actor: Some("freshness-reviewer"),
                dry_run: false,
                allow_tombstone_load_bearing: false,
            },
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(apply_report.application.status, "applied");
        assert_eq!(apply_report.application.decision, "revalidate_memory");
        assert_eq!(apply_report.candidate.status, "applied");
        assert!(apply_report.durable_mutation);

        let replay = crate::core::curate::apply_curation_candidate(
            &crate::core::curate::CurateApplyOptions {
                workspace_path: &fixture.root,
                database_path: Some(&fixture.database),
                candidate_id: &candidate_id,
                actor: Some("freshness-reviewer"),
                dry_run: false,
                allow_tombstone_load_bearing: false,
            },
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(replay.application.status, "already_applied");
        assert!(!replay.durable_mutation);

        let db = DbConnection::open_file_read_only(&fixture.database)
            .map_err(|error| error.to_string())?;
        let stored_memory = db
            .get_memory(&memory.id)
            .map_err(|error| error.to_string())?
            .ok_or("target memory missing after revalidate apply")?;
        assert_eq!(
            stored_memory.content, memory.content,
            "applying a revalidate candidate must preserve memory content"
        );
        assert!(stored_memory.tombstoned_at.is_none());
        let create_audits = db
            .list_audit_by_action(crate::db::audit_actions::CURATION_CANDIDATE_CREATE, None)
            .map_err(|error| error.to_string())?;
        assert!(
            create_audits
                .iter()
                .any(|entry| entry.target_id.as_deref() == Some(candidate_id.as_str())),
            "revalidate candidate creation must write a curation_candidate.create audit entry"
        );
        db.close().map_err(|error| error.to_string())?;

        // Once the first revalidate candidate is applied, a subsequent anchor
        // drift on the same memory emits a fresh revalidate candidate.
        let db = DbConnection::open_file(&fixture.database).map_err(|error| error.to_string())?;
        let mut third = crate::models::CreateMemoryAnchorInput::from_code_surface(
            &memory.id,
            MemoryAnchorKind::Path,
            "src/c.rs",
            &fixture.root,
            "memory.anchors",
        )
        .ok_or("third path binding")?;
        third.anchor.provenance = format!("git-sha://{}", fixture.captured);
        db.with_transaction(|| {
            db.attach_memory_code_anchor_sources(&fixture.workspace, &memory.id, &[third])
        })
        .map_err(|error| error.to_string())?;
        db.close().map_err(|error| error.to_string())?;
        fs::write(
            fixture.root.join("src/c.rs"),
            "pub fn third_anchor_drifted() {}\n",
        )
        .map_err(|error| error.to_string())?;
        let third_sweep = fixture.report(true, 10)?;
        assert_eq!(third_sweep["appliedTransitionCount"], 1);
        assert_eq!(third_sweep["proposedRevalidateCandidateCount"], 1);
        let second_candidate_id = third_sweep["revalidateCandidateIds"][0]
            .as_str()
            .ok_or("missing follow-up revalidate candidate id")?;
        assert_ne!(second_candidate_id, candidate_id);
        Ok(())
    }
}
