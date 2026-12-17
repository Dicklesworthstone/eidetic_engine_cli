#![forbid(unsafe_code)]

//! Immutable generation-pinned workspace snapshots, derived-asset compatibility
//! checks, bounded reconstruction, compaction, and present-authorization overlay
//! for `ReadFence::Snapshot(n)` reads.
//!
//! Design invariants:
//! - Captured historical record cuts live under `<store_dir>/snapshots/gen-<N:020>/`
//!   with an immutable SQLite copy at `records/ee.db` pinned by BLAKE3 digest in
//!   `manifest.json` (`ee.workspace_snapshot.v1`). `records/ee.db` is NEVER
//!   modified after capture.
//! - Selecting `Snapshot(N)` verifies `manifest.status == "available"`, exact
//!   `generation == N`, workspace identity, and `records/ee.db` BLAKE3 digest.
//!   Current live records are NEVER substituted for a missing, compacted, or
//!   corrupted generation `N`.
//! - Derived assets (search index, graph snapshot, pack cache) are accepted ONLY
//!   when their recorded generation equals `N` and their digest matches both the
//!   immutable cut and the present authorization posture. Mixing an older index
//!   or newer graph/cache with cut `N` forces either bounded reconstruction from
//!   eligible generation-`N` source records (when permitted and affordable) or
//!   explicit `snapshot_unavailable` refusal before any output or stream frame.
//! - Present authorization and withdrawals from the LIVE store (durable CASS
//!   session exclusions, denied evidence spans, pending/rejected quarantines,
//!   workspace source-access withdrawals, and caller `EvidenceScope`) ALWAYS
//!   remain in force over historical cuts via an immutable-cut-preserving
//!   derived view keyed by `(records_digest, authorization_digest)`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};

use crate::core::context::{
    ContextPackError, ContextPackOptions, ContextPagination, run_context_pack,
};
use crate::core::evidence_scope::{AuthorizedSourceKind, EvidenceScope};
use crate::core::index::{IndexRebuildOptions, rebuild_index};
use crate::core::read_fence::{
    ConsistencyBlock, READ_FENCE_SNAPSHOT_UNAVAILABLE_REPAIR, ReadFence, SnapshotCutSelection,
    SnapshotRefusalReason, evaluate_snapshot_consistency,
};
use crate::core::search::{SearchError, SearchOptions, SearchReport, run_search_unaudited};
use crate::core::store_integrity::{GenerationSource, StoreIntegrityReadFenceReport};
use crate::core::why::{WhyOptions, WhyReport, explain_memory_for_workspace_with_connection};
use crate::core::workspace::stable_workspace_id;
use crate::db::{
    DbConnection, GraphSnapshotType, StoredMemory, WalCheckpointMode,
    cass_session_source_identity_hash, stored_session_source_identity_hash,
};
use crate::graph::{CentralityRefreshOptions, refresh_graph_snapshot};
use crate::models::{
    DomainError, EvidenceCoverageState, MemoryScope, OutcomeRunIdentity, PaginationCursor,
    PaginationCursorError, ProvenanceUri, SourceValidityState, TypedEvidenceOutcome,
    TypedOutcomeStatus,
};
use crate::pack::ContextResponse;
use sqlmodel_core::Value as DbValue;

/// Manifest schema for an immutable generation-pinned workspace snapshot.
pub const WORKSPACE_SNAPSHOT_MANIFEST_SCHEMA_V1: &str = "ee.workspace_snapshot.v1";

/// Schema for a derived snapshot graph view manifest.
pub const SNAPSHOT_GRAPH_VIEW_SCHEMA_V1: &str = "ee.snapshot_graph_view.v1";

/// Schema for a derived snapshot pack-cache compatibility marker.
pub const SNAPSHOT_PACK_CACHE_META_SCHEMA_V1: &str = "ee.snapshot_pack_cache.v1";

/// Schema for a materialized authorized view over an immutable cut.
pub const SNAPSHOT_VIEW_MANIFEST_SCHEMA_V1: &str = "ee.snapshot_view_manifest.v1";

/// Schema for durable workspace source-access withdrawal entries.
pub const SOURCE_ACCESS_WITHDRAWALS_SCHEMA_V1: &str = "ee.source_access_withdrawals.v1";

/// Default maximum eligible source records permitted for on-demand snapshot
/// derived-asset reconstruction.
pub const DEFAULT_SNAPSHOT_REBUILD_MAX_RECORDS: usize = 50_000;

/// Default maximum immutable database size (bytes) permitted for on-demand
/// snapshot derived-asset reconstruction (256 MiB).
pub const DEFAULT_SNAPSHOT_REBUILD_MAX_BYTES: u64 = 256 * 1024 * 1024;

/// Lifecycle state of a captured workspace generation cut.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotRecordStatus {
    Available,
    Compacted,
}

/// On-disk manifest (`manifest.json`) for one generation cut `gen-<N>`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceSnapshotManifest {
    pub schema: String,
    pub workspace_id: String,
    pub generation: u64,
    pub status: SnapshotRecordStatus,
    pub captured_at: String,
    pub records_file: String,
    pub records_digest: String,
    pub records_bytes: u64,
    pub source_record_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graph_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_cache_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacted_reason: Option<String>,
}

/// Persisted metadata proving a snapshot graph view belongs to exact
/// `(workspace_id, generation, records_digest, authorization_digest)`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotGraphViewMeta {
    pub schema: String,
    pub workspace_id: String,
    pub generation: u64,
    pub records_digest: String,
    pub authorization_digest: String,
    pub node_count: usize,
    pub edge_count: usize,
    pub content_hash: String,
}

/// Persisted metadata pinning a snapshot-isolated pack cache directory to exact
/// `(workspace_id, generation, records_digest, authorization_digest)`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotPackCacheMeta {
    pub schema: String,
    pub workspace_id: String,
    pub generation: u64,
    pub records_digest: String,
    pub authorization_digest: String,
}

/// Persisted manifest for a derived authorized view `views/<auth_prefix>/`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotViewManifest {
    pub schema: String,
    pub status: SnapshotRecordStatus,
    pub workspace_id: String,
    pub generation: u64,
    pub records_digest: String,
    pub authorization_digest: String,
    pub view_db_digest: String,
    pub index_generation: u64,
    pub graph_generation: u64,
    pub pack_cache_generation: u64,
}

/// One durable workspace source-access withdrawal entry.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceAccessWithdrawalEntry {
    pub kind: String,
    pub target: String,
    pub reason: String,
    pub actor: String,
    pub withdrawn_at: String,
}

/// Durable file storing explicit source-access withdrawals beside `ee.db`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceAccessWithdrawalLedger {
    pub schema: String,
    pub workspace_id: String,
    pub entries: Vec<SourceAccessWithdrawalEntry>,
}

/// Request to withdraw access to a source URI, session ID, or memory ID in the
/// present workspace authority state.
#[derive(Clone, Debug)]
pub struct SourceAccessWithdrawalOptions {
    pub workspace_path: PathBuf,
    pub database_path: Option<PathBuf>,
    /// One of `"source_uri"`, `"session_id"`, or `"memory_id"`.
    pub kind: String,
    pub target: String,
    pub reason: String,
    pub actor: String,
}

/// Policy controlling whether missing or mismatched derived views (index,
/// graph, pack cache) may be reconstructed from eligible generation-`N` source
/// records on demand.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapshotRebuildPolicy {
    pub allow_rebuild: bool,
    pub max_source_records: usize,
    pub max_rebuild_bytes: u64,
}

impl Default for SnapshotRebuildPolicy {
    fn default() -> Self {
        Self {
            allow_rebuild: true,
            max_source_records: DEFAULT_SNAPSHOT_REBUILD_MAX_RECORDS,
            max_rebuild_bytes: DEFAULT_SNAPSHOT_REBUILD_MAX_BYTES,
        }
    }
}

impl SnapshotRebuildPolicy {
    /// Forbid all derived-view reconstruction (fail closed unless exact
    /// prebuilt generation-`N` assets are already available).
    #[must_use]
    pub const fn disallow() -> Self {
        Self {
            allow_rebuild: false,
            max_source_records: 0,
            max_rebuild_bytes: 0,
        }
    }
}

/// Options for capturing an immutable snapshot of the current workspace generation.
#[derive(Clone, Debug)]
pub struct SnapshotCaptureOptions {
    pub workspace_path: PathBuf,
    pub database_path: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
}

/// Result of capturing an immutable generation cut.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedWorkspaceSnapshot {
    pub manifest: WorkspaceSnapshotManifest,
    pub snapshot_dir: PathBuf,
}

/// Options for compacting a historical generation cut so it is no longer replayable.
#[derive(Clone, Debug)]
pub struct SnapshotCompactOptions {
    pub workspace_path: PathBuf,
    pub database_path: Option<PathBuf>,
    pub generation: u64,
    pub reason: String,
}

/// Result of compacting a historical generation cut.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactedWorkspaceSnapshot {
    pub manifest: WorkspaceSnapshotManifest,
    pub snapshot_dir: PathBuf,
}

/// Present live authorization and withdrawal state overlaid onto any historical cut.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PresentAuthorizationOverlay {
    pub workspace_id: String,
    pub session_exclusions_state_hash: String,
    pub excluded_session_ids: BTreeSet<String>,
    pub excluded_source_hashes: BTreeSet<String>,
    pub withdrawn_evidence_ids: BTreeSet<String>,
    pub withdrawn_memory_ids: BTreeSet<String>,
    pub withdrawn_source_uris: BTreeSet<String>,
    pub evidence_scope_hash: Option<String>,
    pub evidence_scope: Option<EvidenceScope>,
    pub authorization_digest: String,
}

impl PresentAuthorizationOverlay {
    /// True when no present withdrawals, quarantines, exclusions, or narrow
    /// evidence-scope restrictions apply.
    #[must_use]
    pub fn has_restrictions(&self) -> bool {
        !self.excluded_session_ids.is_empty()
            || !self.excluded_source_hashes.is_empty()
            || !self.withdrawn_evidence_ids.is_empty()
            || !self.withdrawn_memory_ids.is_empty()
            || !self.withdrawn_source_uris.is_empty()
            || self.evidence_scope.is_some()
    }

    /// True if a stored memory is presently withdrawn, excluded, or outside
    /// the caller's authorized `EvidenceScope`.
    #[must_use]
    pub fn memory_is_denied(&self, memory: &StoredMemory) -> bool {
        if self.withdrawn_memory_ids.contains(&memory.id) {
            return true;
        }
        if let Some(uri) = memory.provenance_uri.as_deref() {
            if self.source_uri_is_denied(uri) {
                return true;
            }
        }
        if let Some(scope) = &self.evidence_scope {
            if !scope
                .authorized_sources
                .source_kinds
                .contains(&AuthorizedSourceKind::Memories)
            {
                return true;
            }
            if let Some(allowed_ids) = &scope.authorized_sources.memory_ids
                && !allowed_ids.contains(&memory.id)
            {
                return true;
            }
            if let Some(allowed_uris) = &scope.authorized_sources.source_uris {
                let uri_allowed = memory
                    .provenance_uri
                    .as_deref()
                    .is_some_and(|uri| allowed_uris.contains(uri));
                if !uri_allowed {
                    return true;
                }
            }
            if let Some(allowed_sessions) = &scope.authorized_sources.session_ids {
                if let Some(uri) = memory.provenance_uri.as_deref()
                    && let Some(sid) = extract_session_id_from_uri(uri)
                    && !allowed_sessions.contains(sid)
                {
                    return true;
                }
            }
        }
        false
    }

    /// True if a provenance URI references an excluded session or withdrawn source.
    #[must_use]
    pub fn source_uri_is_denied(&self, uri: &str) -> bool {
        let trimmed = uri.trim();
        if trimmed.is_empty() {
            return false;
        }
        let canonical = canonicalize_source_uri(trimmed);
        if self.withdrawn_source_uris.contains(trimmed)
            || self.withdrawn_source_uris.contains(&canonical)
        {
            return true;
        }
        let uri_hash = cass_session_source_identity_hash(trimmed);
        if self.excluded_source_hashes.contains(&uri_hash) {
            return true;
        }
        if let Some(sid) = extract_session_id_from_uri(trimmed)
            && self.excluded_session_ids.contains(sid)
        {
            return true;
        }
        for sid in &self.excluded_session_ids {
            if trimmed.contains(sid.as_str()) {
                return true;
            }
        }
        for withdrawn_uri in &self.withdrawn_source_uris {
            if trimmed == withdrawn_uri
                || canonical == *withdrawn_uri
                || trimmed
                    .strip_prefix(withdrawn_uri.as_str())
                    .is_some_and(|rest| rest.starts_with('#') || rest.starts_with('/'))
                || canonical
                    .strip_prefix(withdrawn_uri.as_str())
                    .is_some_and(|rest| rest.starts_with('#') || rest.starts_with('/'))
            {
                return true;
            }
        }
        false
    }
}

/// Options for resolving a historical `Snapshot(N)` cut.
#[derive(Clone, Debug)]
pub struct SnapshotResolveOptions {
    pub workspace_path: PathBuf,
    pub database_path: Option<PathBuf>,
    pub index_dir: Option<PathBuf>,
    pub requested_generation: u64,
    pub strict_read_fence: bool,
    pub rebuild_policy: SnapshotRebuildPolicy,
    pub evidence_scope: Option<EvidenceScope>,
}

/// Verified immutable snapshot cut ready to serve `search`, `pack`, or `why`.
#[derive(Clone, Debug)]
pub struct ResolvedWorkspaceSnapshot {
    pub workspace_id: String,
    pub requested_generation: u64,
    pub snapshot_dir: PathBuf,
    pub records_digest: String,
    pub effective_database_path: PathBuf,
    pub effective_index_dir: PathBuf,
    pub effective_pack_cache_dir: PathBuf,
    pub authorization_overlay: PresentAuthorizationOverlay,
    pub selection: SnapshotCutSelection,
    pub consistency: ConsistencyBlock,
    pub read_fence_report: StoreIntegrityReadFenceReport,
}

/// Structured refusal when a historical `Snapshot(N)` cannot be served.
#[derive(Clone, Debug)]
pub struct SnapshotUnavailableError {
    pub requested_generation: u64,
    pub reason: SnapshotRefusalReason,
    pub message: String,
    pub repair: String,
    pub consistency: ConsistencyBlock,
    pub read_fence_report: StoreIntegrityReadFenceReport,
}

impl std::fmt::Display for SnapshotUnavailableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SnapshotUnavailableError {}

/// Options for library-level historical `Snapshot(N)` search.
#[derive(Clone, Debug)]
pub struct SnapshotSearchOptions {
    pub resolve: SnapshotResolveOptions,
    pub search: SearchOptions,
}

/// Result of a verified historical `Snapshot(N)` search.
#[derive(Clone, Debug)]
pub struct SnapshotSearchResult {
    pub report: SearchReport,
    pub snapshot: ResolvedWorkspaceSnapshot,
    pub outcome: TypedEvidenceOutcome,
}

/// Options for library-level historical `Snapshot(N)` context pack assembly
/// with scope-bound and authorization-epoch-bound pagination cursor enforcement.
#[derive(Clone, Debug)]
pub struct SnapshotPackOptions {
    pub resolve: SnapshotResolveOptions,
    pub pack: ContextPackOptions,
    /// Optional opaque cursor token from a prior page. Validated against exact
    /// query shape, authorized scope, present authorization epoch, and pinned
    /// snapshot generation before serving.
    pub cursor_token: Option<String>,
    pub page_limit: Option<u32>,
}

/// Result of a verified historical `Snapshot(N)` context pack.
#[derive(Clone, Debug)]
pub struct SnapshotPackResult {
    pub response: ContextResponse,
    pub snapshot: ResolvedWorkspaceSnapshot,
    pub outcome: TypedEvidenceOutcome,
    /// Scope-bound and authorization-bound next cursor when `has_more` is true.
    pub bound_next_cursor: Option<String>,
}

/// Error returned by [`run_snapshot_pack`].
#[derive(Debug)]
pub enum SnapshotPackError {
    Unavailable(Box<SnapshotUnavailableError>),
    CursorInvalid(PaginationCursorError),
    Pack(ContextPackError),
    Domain(DomainError),
}

impl std::fmt::Display for SnapshotPackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(err) => write!(f, "{err}"),
            Self::CursorInvalid(err) => write!(f, "Invalid pagination cursor: {err}"),
            Self::Pack(err) => write!(f, "{err}"),
            Self::Domain(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for SnapshotPackError {}

/// Options for library-level historical `Snapshot(N)` `why` explanation.
#[derive(Clone, Debug)]
pub struct SnapshotWhyOptions {
    pub resolve: SnapshotResolveOptions,
    pub memory_id: String,
    pub confidence_threshold: f32,
}

/// Result of a verified historical `Snapshot(N)` `why` explanation.
#[derive(Clone, Debug)]
pub struct SnapshotWhyResult {
    pub report: WhyReport,
    pub snapshot: ResolvedWorkspaceSnapshot,
    pub outcome: TypedEvidenceOutcome,
}

/// Error returned by [`run_snapshot_search`] or [`run_snapshot_why`].
#[derive(Debug)]
pub enum SnapshotReadError {
    Unavailable(Box<SnapshotUnavailableError>),
    Search(SearchError),
    Domain(DomainError),
}

impl std::fmt::Display for SnapshotReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(err) => write!(f, "{err}"),
            Self::Search(err) => write!(f, "{err}"),
            Self::Domain(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for SnapshotReadError {}

/// Resolve the default store database path `<workspace>/.ee/ee.db`.
#[must_use]
pub fn resolve_snapshot_database_path(
    workspace_path: &Path,
    database_path: Option<&Path>,
) -> PathBuf {
    match database_path {
        Some(path) => path.to_path_buf(),
        None => workspace_path.join(".ee").join("ee.db"),
    }
}

/// Resolve the snapshot archive root `<store_dir>/snapshots`.
#[must_use]
pub fn snapshot_archive_root(database_path: &Path) -> PathBuf {
    match database_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("snapshots"),
        _ => PathBuf::from("snapshots"),
    }
}

/// Resolve the directory for generation `N`: `<store_dir>/snapshots/gen-<N:020>`.
#[must_use]
pub fn snapshot_generation_dir(database_path: &Path, generation: u64) -> PathBuf {
    snapshot_archive_root(database_path).join(format!("gen-{generation:020}"))
}

/// Resolve the durable workspace source-access withdrawal ledger path.
#[must_use]
pub fn source_access_withdrawals_path(database_path: &Path) -> PathBuf {
    match database_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            parent.join("source_access_withdrawals.json")
        }
        _ => PathBuf::from("source_access_withdrawals.json"),
    }
}

/// Compute a deterministic BLAKE3 scope hash binding workspace, memory scope,
/// strictness, global-lane policy, optional `EvidenceScope`, and read fence.
#[must_use]
pub fn compute_cursor_scope_hash(
    workspace_id: &str,
    memory_scope: MemoryScope,
    strict_scope: bool,
    no_global: bool,
    evidence_scope: Option<&EvidenceScope>,
    read_fence: ReadFence,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ee.cursor.scope.v1\0");
    hasher.update(workspace_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(memory_scope.as_str().as_bytes());
    hasher.update(b"\0");
    hasher.update(if strict_scope {
        b"strict=1\0"
    } else {
        b"strict=0\0"
    });
    hasher.update(if no_global {
        b"no_global=1\0"
    } else {
        b"no_global=0\0"
    });
    match evidence_scope {
        Some(scope) => {
            hasher.update(b"evidence_scope=");
            hasher.update(scope.scope_hash().as_bytes());
            hasher.update(b"\0");
        }
        None => {
            hasher.update(b"evidence_scope=none\0");
        }
    }
    match read_fence {
        ReadFence::Eventual => {
            hasher.update(b"fence=eventual\0");
        }
        ReadFence::Latest => {
            hasher.update(b"fence=latest\0");
        }
        ReadFence::Snapshot(generation) => {
            hasher.update(b"fence=snapshot:");
            hasher.update(generation.to_string().as_bytes());
            hasher.update(b"\0");
        }
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

/// Persist one durable workspace source-access withdrawal in the live store's
/// withdrawal ledger (`source_access_withdrawals.json`).
pub fn withdraw_source_access(
    options: &SourceAccessWithdrawalOptions,
) -> Result<SourceAccessWithdrawalLedger, DomainError> {
    let kind = options.kind.trim().to_ascii_lowercase();
    if !matches!(kind.as_str(), "source_uri" | "session_id" | "memory_id") {
        return Err(DomainError::Usage {
            message: format!(
                "Unsupported source-access withdrawal kind `{}` (expected source_uri, session_id, or memory_id).",
                options.kind
            ),
            repair: Some("Use kind source_uri, session_id, or memory_id.".to_owned()),
        });
    }
    let target = if kind == "source_uri" {
        canonicalize_source_uri(options.target.trim())
    } else {
        options.target.trim().to_owned()
    };
    if target.is_empty() {
        return Err(DomainError::Usage {
            message: "Source-access withdrawal target must not be empty.".to_owned(),
            repair: Some("Supply a non-empty source URI, session ID, or memory ID.".to_owned()),
        });
    }
    let live_db =
        resolve_snapshot_database_path(&options.workspace_path, options.database_path.as_deref());
    if !live_db.exists() {
        return Err(crate::core::storeless_workspace_error(&live_db));
    }
    let workspace_id = resolve_live_workspace_id(&live_db, &options.workspace_path)?;
    let ledger_path = source_access_withdrawals_path(&live_db);
    let mut ledger = load_source_access_withdrawals(&live_db, &workspace_id)?;
    let already_present = ledger
        .entries
        .iter()
        .any(|entry| entry.kind == kind && entry.target == target);
    if !already_present {
        ledger.entries.push(SourceAccessWithdrawalEntry {
            kind,
            target,
            reason: if options.reason.trim().is_empty() {
                "withdrawn".to_owned()
            } else {
                options.reason.trim().to_owned()
            },
            actor: if options.actor.trim().is_empty() {
                "operator".to_owned()
            } else {
                options.actor.trim().to_owned()
            },
            withdrawn_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        });
        ledger.entries.sort_by(|left, right| {
            left.kind
                .cmp(&right.kind)
                .then_with(|| left.target.cmp(&right.target))
        });
        write_json_atomic(&ledger_path, &ledger)?;
    }
    Ok(ledger)
}

/// Read the present live authorization and withdrawal posture for a workspace.
pub fn load_present_authorization_overlay(
    live_database_path: &Path,
    workspace_path: &Path,
    evidence_scope: Option<&EvidenceScope>,
) -> Result<PresentAuthorizationOverlay, DomainError> {
    if !live_database_path.exists() {
        return Err(crate::core::storeless_workspace_error(live_database_path));
    }
    let conn = DbConnection::open_file_read_only(live_database_path).map_err(|error| {
        DomainError::Storage {
            message: format!(
                "Failed to open live store {} for present authorization check: {error}",
                live_database_path.display()
            ),
            repair: Some("ee status --workspace . --json".to_owned()),
        }
    })?;
    let workspace_id = resolve_workspace_id_from_conn(&conn, workspace_path)?;
    if let Some(scope) = evidence_scope {
        scope.validate_strict()?;
        if scope.workspace_id != workspace_id {
            return Err(DomainError::Usage {
                message: format!(
                    "Evidence scope workspace `{}` does not match addressed workspace `{workspace_id}`.",
                    scope.workspace_id
                ),
                repair: Some("Supply an evidence scope matching the target workspace.".to_owned()),
            });
        }
    }

    let session_exclusions_state_hash = conn
        .active_session_exclusions_state_hash(&workspace_id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to hash active session exclusions: {error}"),
            repair: Some("ee doctor --workspace . --json".to_owned()),
        })?;
    let exclusions = conn
        .list_session_exclusions(&workspace_id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list active session exclusions: {error}"),
            repair: Some("ee doctor --workspace . --json".to_owned()),
        })?;

    let mut excluded_session_ids = BTreeSet::new();
    let mut excluded_source_hashes = BTreeSet::new();
    for row in exclusions {
        if row.is_excluded() {
            excluded_session_ids.insert(row.session_id);
            excluded_source_hashes.insert(row.source_identity_hash);
        }
    }

    let mut withdrawn_evidence_ids = BTreeSet::new();
    let mut withdrawn_memory_ids = BTreeSet::new();
    let spans = conn
        .list_evidence_spans_for_workspace(&workspace_id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to inspect live evidence spans for withdrawals: {error}"),
            repair: Some("ee doctor --workspace . --json".to_owned()),
        })?;
    for span in spans {
        if span.search_eligibility == "denied" || span.pack_eligibility == "denied" {
            withdrawn_evidence_ids.insert(span.id);
            if let Some(mem_id) = span.memory_id {
                withdrawn_memory_ids.insert(mem_id);
            }
        }
    }

    for hold_status in ["pending", "rejected"] {
        let holds = conn
            .list_feedback_quarantine(&workspace_id, Some(hold_status))
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to inspect live quarantine holds: {error}"),
                repair: Some("ee doctor --workspace . --json".to_owned()),
            })?;
        for hold in holds {
            if hold.target_type == "memory" {
                withdrawn_memory_ids.insert(hold.target_id);
            }
        }
    }

    let mut withdrawn_source_uris = BTreeSet::new();
    let ledger = load_source_access_withdrawals(live_database_path, &workspace_id)?;
    for entry in ledger.entries {
        match entry.kind.as_str() {
            "source_uri" => {
                let canonical = canonicalize_source_uri(&entry.target);
                withdrawn_source_uris.insert(canonical);
                withdrawn_source_uris.insert(entry.target);
            }
            "session_id" => {
                excluded_session_ids.insert(entry.target);
            }
            "memory_id" => {
                withdrawn_memory_ids.insert(entry.target);
            }
            _ => {}
        }
    }

    let evidence_scope_hash = evidence_scope.map(EvidenceScope::scope_hash);
    let authorization_digest = compute_authorization_digest(
        &workspace_id,
        &session_exclusions_state_hash,
        &excluded_session_ids,
        &excluded_source_hashes,
        &withdrawn_evidence_ids,
        &withdrawn_memory_ids,
        &withdrawn_source_uris,
        evidence_scope_hash.as_deref(),
    );

    Ok(PresentAuthorizationOverlay {
        workspace_id,
        session_exclusions_state_hash,
        excluded_session_ids,
        excluded_source_hashes,
        withdrawn_evidence_ids,
        withdrawn_memory_ids,
        withdrawn_source_uris,
        evidence_scope_hash,
        evidence_scope: evidence_scope.cloned(),
        authorization_digest,
    })
}

/// Capture an immutable generation-pinned snapshot of the addressed workspace
/// at its exact current `workspace_generations.generation`.
pub fn capture_workspace_snapshot(
    options: &SnapshotCaptureOptions,
) -> Result<CapturedWorkspaceSnapshot, DomainError> {
    let live_db =
        resolve_snapshot_database_path(&options.workspace_path, options.database_path.as_deref());
    if !live_db.exists() {
        return Err(crate::core::storeless_workspace_error(&live_db));
    }

    // Flush committed WAL frames into the live main DB file before copying so
    // the immutable snapshot cut is self-contained and exact.
    let live_rw = DbConnection::open_file(&live_db).map_err(|error| DomainError::Storage {
        message: format!(
            "Failed to open live database {} for snapshot checkpoint: {error}",
            live_db.display()
        ),
        repair: Some("ee doctor --workspace . --json".to_owned()),
    })?;
    live_rw
        .wal_checkpoint(WalCheckpointMode::Truncate)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to checkpoint live WAL before snapshot capture: {error}"),
            repair: Some("ee maintenance wal-checkpoint --workspace . --json".to_owned()),
        })?;

    let workspace_id = resolve_workspace_id_from_conn(&live_rw, &options.workspace_path)?;
    let generation = live_rw
        .get_workspace_generation(&workspace_id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to read workspace generation before capture: {error}"),
            repair: Some("ee status --workspace . --json".to_owned()),
        })?
        .ok_or_else(|| DomainError::Storage {
            message: format!(
                "Workspace `{workspace_id}` has no recorded generation in workspace_generations."
            ),
            repair: Some("ee init --workspace .".to_owned()),
        })?;

    let snapshot_dir = snapshot_generation_dir(&live_db, generation);
    let records_dir = snapshot_dir.join("records");
    let derived_dir = snapshot_dir.join("derived");
    fs::create_dir_all(&records_dir).map_err(|error| io_storage_error(&records_dir, &error))?;
    fs::create_dir_all(&derived_dir).map_err(|error| io_storage_error(&derived_dir, &error))?;

    let records_path = records_dir.join("ee.db");
    let records_tmp = records_dir.join(format!("ee.db.tmp.{}", std::process::id()));
    fs::copy(&live_db, &records_tmp).map_err(|error| io_storage_error(&records_tmp, &error))?;
    fs::rename(&records_tmp, &records_path)
        .map_err(|error| io_storage_error(&records_path, &error))?;

    // Release live write handle before inspecting the immutable cut.
    drop(live_rw);

    let (records_digest, records_bytes) = blake3_file(&records_path)?;
    let cut_ro =
        DbConnection::open_file_read_only(&records_path).map_err(|error| DomainError::Storage {
            message: format!(
                "Captured snapshot database {} could not be verified read-only: {error}",
                records_path.display()
            ),
            repair: Some("Retry snapshot capture when no writer holds an active lock.".to_owned()),
        })?;
    let cut_generation = cut_ro
        .get_workspace_generation(&workspace_id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to verify captured snapshot generation: {error}"),
            repair: Some("Retry snapshot capture.".to_owned()),
        })?;
    if cut_generation != Some(generation) {
        return Err(DomainError::Storage {
            message: format!(
                "Snapshot capture generation drift detected: expected {generation}, captured {cut_generation:?}."
            ),
            repair: Some("Retry snapshot capture after concurrent writes settle.".to_owned()),
        });
    }
    let source_record_count = count_source_records(&cut_ro, &workspace_id)?;

    // Capture the live search index ONLY if its meta.json proves exact
    // `sourceGeneration == generation`. Never copy a lagging or newer index.
    let live_index_dir = crate::config::workspace::resolve_store_index_dir(
        &options.workspace_path,
        Some(&live_db),
        options.index_dir.as_deref(),
    );
    let index_generation = if read_index_source_generation(&live_index_dir) == Some(generation) {
        let dest_index_dir = derived_dir.join("index");
        copy_dir_recursive(&live_index_dir, &dest_index_dir)?;
        Some(generation)
    } else {
        None
    };

    // Capture a graph view marker ONLY when a valid MemoryLinks graph snapshot
    // exists inside the captured cut and matches the cut's link topology.
    let base_auth = load_present_authorization_overlay(&live_db, &options.workspace_path, None)?;
    let graph_generation = if let Some(graph_snap) = cut_ro
        .get_latest_graph_snapshot(&workspace_id, GraphSnapshotType::MemoryLinks)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to inspect captured graph snapshot: {error}"),
            repair: Some("ee graph centrality-refresh --workspace .".to_owned()),
        })? {
        let graph_meta = SnapshotGraphViewMeta {
            schema: SNAPSHOT_GRAPH_VIEW_SCHEMA_V1.to_owned(),
            workspace_id: workspace_id.clone(),
            generation,
            records_digest: records_digest.clone(),
            authorization_digest: base_auth.authorization_digest.clone(),
            node_count: usize::try_from(graph_snap.node_count).unwrap_or(0),
            edge_count: usize::try_from(graph_snap.edge_count).unwrap_or(0),
            content_hash: graph_snap.content_hash,
        };
        write_json_atomic(&derived_dir.join("graph.json"), &graph_meta)?;
        Some(generation)
    } else {
        None
    };

    // Provision a read-serving copy alongside the strictly immutable archive cut
    // so `records/ee.db` is never handed directly to retrieval surfaces.
    let serve_db_path = derived_dir.join("serve.db");
    let serve_db_tmp = derived_dir.join(format!("serve.db.tmp.{}", std::process::id()));
    fs::copy(&records_path, &serve_db_tmp)
        .map_err(|error| io_storage_error(&serve_db_tmp, &error))?;
    fs::rename(&serve_db_tmp, &serve_db_path)
        .map_err(|error| io_storage_error(&serve_db_path, &error))?;

    // Provision a generation-pinned isolated pack cache directory marker.
    let pack_cache_dir = derived_dir.join("pack_cache");
    fs::create_dir_all(&pack_cache_dir)
        .map_err(|error| io_storage_error(&pack_cache_dir, &error))?;
    let pack_cache_meta = SnapshotPackCacheMeta {
        schema: SNAPSHOT_PACK_CACHE_META_SCHEMA_V1.to_owned(),
        workspace_id: workspace_id.clone(),
        generation,
        records_digest: records_digest.clone(),
        authorization_digest: base_auth.authorization_digest,
    };
    write_json_atomic(&pack_cache_dir.join("meta.json"), &pack_cache_meta)?;

    let manifest = WorkspaceSnapshotManifest {
        schema: WORKSPACE_SNAPSHOT_MANIFEST_SCHEMA_V1.to_owned(),
        workspace_id,
        generation,
        status: SnapshotRecordStatus::Available,
        captured_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
        records_file: "records/ee.db".to_owned(),
        records_digest,
        records_bytes,
        source_record_count,
        index_generation,
        graph_generation,
        pack_cache_generation: Some(generation),
        compacted_at: None,
        compacted_reason: None,
    };
    write_json_atomic(&snapshot_dir.join("manifest.json"), &manifest)?;

    Ok(CapturedWorkspaceSnapshot {
        manifest,
        snapshot_dir,
    })
}

/// Compact a captured generation `N` so its immutable cut and derived views are
/// permanently retired and future `Snapshot(N)` requests fail closed with
/// `snapshot_unavailable` (`compacted`).
pub fn compact_workspace_snapshot(
    options: &SnapshotCompactOptions,
) -> Result<CompactedWorkspaceSnapshot, DomainError> {
    let live_db =
        resolve_snapshot_database_path(&options.workspace_path, options.database_path.as_deref());
    let snapshot_dir = snapshot_generation_dir(&live_db, options.generation);
    let manifest_path = snapshot_dir.join("manifest.json");
    if !manifest_path.exists() {
        return Err(DomainError::NotFound {
            resource: "workspace_snapshot".to_owned(),
            id: format!("gen-{}", options.generation),
            repair: Some("Capture the snapshot before compacting it.".to_owned()),
        });
    }
    let mut manifest = read_json_file::<WorkspaceSnapshotManifest>(&manifest_path)?;
    manifest.status = SnapshotRecordStatus::Compacted;
    manifest.index_generation = None;
    manifest.graph_generation = None;
    manifest.pack_cache_generation = None;
    manifest.compacted_at = Some(Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true));
    manifest.compacted_reason = Some(if options.reason.trim().is_empty() {
        "compacted_by_retention_policy".to_owned()
    } else {
        options.reason.trim().to_owned()
    });

    // Clear the historical record cut bytes (zero-length compacted placeholder)
    // and mark any materialized derived views compacted so nothing can serve
    // retired generation-N bytes.
    let records_path = snapshot_dir.join(&manifest.records_file);
    if records_path.exists() {
        fs::write(&records_path, b"").map_err(|error| io_storage_error(&records_path, &error))?;
    }
    let serve_db_path = snapshot_dir.join("derived").join("serve.db");
    if serve_db_path.exists() {
        fs::write(&serve_db_path, b"").map_err(|error| io_storage_error(&serve_db_path, &error))?;
    }
    let views_dir = snapshot_dir.join("views");
    if views_dir.is_dir() {
        let entries =
            fs::read_dir(&views_dir).map_err(|error| io_storage_error(&views_dir, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_storage_error(&views_dir, &error))?;
            let view_manifest_path = entry.path().join("view_manifest.json");
            if view_manifest_path.exists() {
                let mut view_manifest =
                    read_json_file::<SnapshotViewManifest>(&view_manifest_path)?;
                view_manifest.status = SnapshotRecordStatus::Compacted;
                write_json_atomic(&view_manifest_path, &view_manifest)?;
            }
            let view_db_path = entry.path().join("view.db");
            if view_db_path.exists() {
                fs::write(&view_db_path, b"")
                    .map_err(|error| io_storage_error(&view_db_path, &error))?;
            }
        }
    }

    write_json_atomic(&manifest_path, &manifest)?;
    Ok(CompactedWorkspaceSnapshot {
        manifest,
        snapshot_dir,
    })
}

/// Resolve an immutable historical cut at `options.requested_generation`, verify
/// or reconstruct compatible generation-`N` derived assets (search index, graph
/// snapshot, pack cache) strictly from eligible generation-`N` source records
/// under the LIVE store's present authorization and withdrawal overlay.
///
/// Fails closed with [`SnapshotUnavailableError`] (`snapshot_unavailable`)
/// whenever the cut is absent, compacted, corrupted, mismatched, or requires
/// reconstruction that is disallowed or exceeds budget. NEVER substitutes
/// current live records for a requested historical generation.
pub fn resolve_workspace_snapshot(
    options: &SnapshotResolveOptions,
) -> Result<ResolvedWorkspaceSnapshot, Box<SnapshotUnavailableError>> {
    let requested = options.requested_generation;
    let live_db =
        resolve_snapshot_database_path(&options.workspace_path, options.database_path.as_deref());
    if !live_db.exists() {
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::MissingCut,
            format!(
                "Requested snapshot generation {requested} is unavailable because workspace store {} does not exist.",
                live_db.display()
            ),
            None,
            GenerationSource::Unavailable,
            options.strict_read_fence,
        )));
    }

    let overlay = match load_present_authorization_overlay(
        &live_db,
        &options.workspace_path,
        options.evidence_scope.as_ref(),
    ) {
        Ok(overlay) => overlay,
        Err(error) => {
            return Err(Box::new(unavailable_error(
                requested,
                SnapshotRefusalReason::AuthorizationRevoked,
                format!(
                    "Requested snapshot generation {requested} could not verify present authorization: {error}"
                ),
                None,
                GenerationSource::Unavailable,
                options.strict_read_fence,
            )));
        }
    };

    let snapshot_dir = snapshot_generation_dir(&live_db, requested);
    let manifest_path = snapshot_dir.join("manifest.json");
    if !manifest_path.exists() {
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::MissingCut,
            format!(
                "Historical workspace generation {requested} has no immutable snapshot cut in {}.",
                snapshot_archive_root(&live_db).display()
            ),
            Some(SnapshotCutSelection {
                requested_generation: requested,
                selected_generation: 0,
                snapshot_digest: String::new(),
                asset_generations: Vec::new(),
                reconstructed_assets: Vec::new(),
                authorization_digest: overlay.authorization_digest.clone(),
                refusal_reason: Some(SnapshotRefusalReason::MissingCut),
            }),
            GenerationSource::Observed,
            options.strict_read_fence,
        )));
    }

    let manifest = match read_json_file::<WorkspaceSnapshotManifest>(&manifest_path) {
        Ok(manifest) => manifest,
        Err(error) => {
            return Err(Box::new(unavailable_error(
                requested,
                SnapshotRefusalReason::Corrupted,
                format!("Snapshot manifest for generation {requested} is unreadable: {error}"),
                None,
                GenerationSource::Observed,
                options.strict_read_fence,
            )));
        }
    };

    if manifest.schema != WORKSPACE_SNAPSHOT_MANIFEST_SCHEMA_V1 {
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::Corrupted,
            format!(
                "Snapshot manifest for generation {requested} has unsupported schema `{}`.",
                manifest.schema
            ),
            None,
            GenerationSource::Observed,
            options.strict_read_fence,
        )));
    }

    if manifest.status == SnapshotRecordStatus::Compacted {
        let reason_detail = manifest.compacted_reason.as_deref().unwrap_or("compacted");
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::Compacted,
            format!(
                "Historical workspace generation {requested} was compacted ({reason_detail}) and cannot be replayed."
            ),
            Some(SnapshotCutSelection {
                requested_generation: requested,
                selected_generation: manifest.generation,
                snapshot_digest: manifest.records_digest.clone(),
                asset_generations: Vec::new(),
                reconstructed_assets: Vec::new(),
                authorization_digest: overlay.authorization_digest.clone(),
                refusal_reason: Some(SnapshotRefusalReason::Compacted),
            }),
            GenerationSource::Observed,
            options.strict_read_fence,
        )));
    }

    if manifest.generation != requested || manifest.workspace_id != overlay.workspace_id {
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::GenerationMismatch,
            format!(
                "Snapshot cut metadata mismatch for generation {requested}: manifest reports workspace `{}` generation {}.",
                manifest.workspace_id, manifest.generation
            ),
            Some(SnapshotCutSelection {
                requested_generation: requested,
                selected_generation: manifest.generation,
                snapshot_digest: manifest.records_digest.clone(),
                asset_generations: Vec::new(),
                reconstructed_assets: Vec::new(),
                authorization_digest: overlay.authorization_digest.clone(),
                refusal_reason: Some(SnapshotRefusalReason::GenerationMismatch),
            }),
            GenerationSource::Observed,
            options.strict_read_fence,
        )));
    }

    let records_path = snapshot_dir.join(&manifest.records_file);
    if !records_path.exists() {
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::Compacted,
            format!(
                "Immutable record cut {} for generation {requested} is missing.",
                records_path.display()
            ),
            None,
            GenerationSource::Observed,
            options.strict_read_fence,
        )));
    }

    let (actual_digest, actual_bytes) = match blake3_file(&records_path) {
        Ok(pair) => pair,
        Err(error) => {
            return Err(Box::new(unavailable_error(
                requested,
                SnapshotRefusalReason::Corrupted,
                format!("Failed to hash immutable record cut for generation {requested}: {error}"),
                None,
                GenerationSource::Observed,
                options.strict_read_fence,
            )));
        }
    };
    if actual_bytes == 0 || actual_digest != manifest.records_digest {
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::Corrupted,
            format!(
                "Immutable record cut digest mismatch for generation {requested}: expected {}, observed {actual_digest}.",
                manifest.records_digest
            ),
            Some(SnapshotCutSelection {
                requested_generation: requested,
                selected_generation: manifest.generation,
                snapshot_digest: actual_digest,
                asset_generations: Vec::new(),
                reconstructed_assets: Vec::new(),
                authorization_digest: overlay.authorization_digest.clone(),
                refusal_reason: Some(SnapshotRefusalReason::Corrupted),
            }),
            GenerationSource::Observed,
            options.strict_read_fence,
        )));
    }

    // Verify internal SQLite workspace_generations row inside the immutable cut.
    let cut_conn = match DbConnection::open_file_read_only(&records_path) {
        Ok(conn) => conn,
        Err(error) => {
            return Err(Box::new(unavailable_error(
                requested,
                SnapshotRefusalReason::Corrupted,
                format!(
                    "Immutable record cut {} could not be opened read-only: {error}",
                    records_path.display()
                ),
                None,
                GenerationSource::Observed,
                options.strict_read_fence,
            )));
        }
    };
    match cut_conn.get_workspace_generation(&overlay.workspace_id) {
        Ok(Some(gen_val)) if gen_val == requested => {}
        Ok(other) => {
            return Err(Box::new(unavailable_error(
                requested,
                SnapshotRefusalReason::GenerationMismatch,
                format!(
                    "Immutable record cut reports workspace generation {other:?}, expected {requested}."
                ),
                None,
                GenerationSource::Observed,
                options.strict_read_fence,
            )));
        }
        Err(error) => {
            return Err(Box::new(unavailable_error(
                requested,
                SnapshotRefusalReason::Corrupted,
                format!("Failed to verify workspace generation in immutable cut: {error}"),
                None,
                GenerationSource::Observed,
                options.strict_read_fence,
            )));
        }
    }
    drop(cut_conn);

    // Check whether existing prebuilt derived assets (under `derived/` for
    // unrestricted authority or `views/<auth_prefix>/` for restricted authority)
    // are completely compatible at exact generation `N` and `authorization_digest`.
    let auth_prefix = overlay
        .authorization_digest
        .strip_prefix("blake3:")
        .unwrap_or(&overlay.authorization_digest);
    let auth_tag = &auth_prefix[..auth_prefix.len().min(16)];
    let derived_dir = snapshot_dir.join("derived");

    let mut observed_assets: Vec<(String, u64)> = Vec::new();
    let mut needs_index_rebuild = false;
    let mut needs_graph_rebuild = false;
    let mut needs_cache_rebuild = false;

    if !overlay.has_restrictions() {
        let derived_index_dir = derived_dir.join("index");
        let idx_gen = read_index_source_generation(&derived_index_dir);
        if idx_gen == Some(requested) {
            observed_assets.push(("search".to_owned(), requested));
        } else {
            if let Some(mismatched) = idx_gen {
                observed_assets.push(("search".to_owned(), mismatched));
            }
            needs_index_rebuild = true;
        }

        let derived_graph_meta = derived_dir.join("graph.json");
        let graph_ok = read_json_file::<SnapshotGraphViewMeta>(&derived_graph_meta)
            .ok()
            .filter(|meta| {
                meta.schema == SNAPSHOT_GRAPH_VIEW_SCHEMA_V1
                    && meta.workspace_id == overlay.workspace_id
                    && meta.records_digest == manifest.records_digest
                    && meta.authorization_digest == overlay.authorization_digest
            });
        match graph_ok {
            Some(meta) if meta.generation == requested => {
                observed_assets.push(("graph".to_owned(), requested));
            }
            Some(meta) => {
                observed_assets.push(("graph".to_owned(), meta.generation));
                needs_graph_rebuild = true;
            }
            None => {
                if let Ok(stale_meta) = read_json_file::<SnapshotGraphViewMeta>(&derived_graph_meta)
                {
                    observed_assets.push(("graph".to_owned(), stale_meta.generation));
                }
                needs_graph_rebuild = true;
            }
        }

        let derived_cache_dir = derived_dir.join("pack_cache");
        let cache_ok =
            read_json_file::<SnapshotPackCacheMeta>(&derived_cache_dir.join("meta.json"))
                .ok()
                .filter(|meta| {
                    meta.schema == SNAPSHOT_PACK_CACHE_META_SCHEMA_V1
                        && meta.workspace_id == overlay.workspace_id
                        && meta.records_digest == manifest.records_digest
                        && meta.authorization_digest == overlay.authorization_digest
                });
        match cache_ok {
            Some(meta) if meta.generation == requested => {
                observed_assets.push(("pack_cache".to_owned(), requested));
            }
            Some(meta) => {
                observed_assets.push(("pack_cache".to_owned(), meta.generation));
                needs_cache_rebuild = true;
            }
            None => {
                if let Ok(stale_meta) =
                    read_json_file::<SnapshotPackCacheMeta>(&derived_cache_dir.join("meta.json"))
                {
                    observed_assets.push(("pack_cache".to_owned(), stale_meta.generation));
                }
                needs_cache_rebuild = true;
            }
        }

        if !needs_index_rebuild && !needs_graph_rebuild && !needs_cache_rebuild {
            let serve_db_path = derived_dir.join("serve.db");
            let serve_matches = serve_db_path.exists()
                && blake3_file(&serve_db_path)
                    .map(|(digest, _)| digest == manifest.records_digest)
                    .unwrap_or(false);
            if !serve_matches {
                let serve_tmp = derived_dir.join(format!("serve.db.tmp.{}", std::process::id()));
                if let Err(error) = fs::copy(&records_path, &serve_tmp)
                    .and_then(|_| fs::rename(&serve_tmp, &serve_db_path))
                {
                    return Err(Box::new(unavailable_error(
                        requested,
                        SnapshotRefusalReason::Corrupted,
                        format!(
                            "Failed to materialize read-serving copy of generation-{requested} cut: {error}"
                        ),
                        None,
                        GenerationSource::Observed,
                        options.strict_read_fence,
                    )));
                }
            }
            let selection = SnapshotCutSelection {
                requested_generation: requested,
                selected_generation: requested,
                snapshot_digest: manifest.records_digest.clone(),
                asset_generations: vec![
                    ("graph".to_owned(), requested),
                    ("pack_cache".to_owned(), requested),
                    ("search".to_owned(), requested),
                ],
                reconstructed_assets: Vec::new(),
                authorization_digest: overlay.authorization_digest.clone(),
                refusal_reason: None,
            };
            let consistency = evaluate_snapshot_consistency(
                requested,
                Some(&selection),
                options.strict_read_fence,
            );
            let read_fence_report = StoreIntegrityReadFenceReport::from_snapshot_selection(
                &consistency,
                Some(&selection),
                GenerationSource::Observed,
            );
            return Ok(ResolvedWorkspaceSnapshot {
                workspace_id: overlay.workspace_id.clone(),
                requested_generation: requested,
                snapshot_dir,
                records_digest: manifest.records_digest,
                effective_database_path: serve_db_path,
                effective_index_dir: derived_index_dir,
                effective_pack_cache_dir: derived_cache_dir,
                authorization_overlay: overlay,
                selection,
                consistency,
                read_fence_report,
            });
        }
    }

    // Check whether an already-materialized authorized view for
    // `(records_digest, authorization_digest)` exists and is exact at `N`.
    let view_dir = snapshot_dir.join("views").join(auth_tag);
    let view_manifest_path = view_dir.join("view_manifest.json");
    let view_db_path = view_dir.join("view.db");
    let view_index_dir = view_dir.join("index");
    let view_cache_dir = view_dir.join("pack_cache");

    if view_manifest_path.exists()
        && let Ok(view_manifest) = read_json_file::<SnapshotViewManifest>(&view_manifest_path)
        && view_manifest.schema == SNAPSHOT_VIEW_MANIFEST_SCHEMA_V1
        && view_manifest.status == SnapshotRecordStatus::Available
        && view_manifest.workspace_id == overlay.workspace_id
        && view_manifest.generation == requested
        && view_manifest.records_digest == manifest.records_digest
        && view_manifest.authorization_digest == overlay.authorization_digest
        && view_manifest.index_generation == requested
        && view_manifest.graph_generation == requested
        && view_manifest.pack_cache_generation == requested
        && view_db_path.exists()
        && blake3_file(&view_db_path)
            .map(|(digest, _)| digest == view_manifest.view_db_digest)
            .unwrap_or(false)
        && read_index_source_generation(&view_index_dir) == Some(requested)
    {
        let selection = SnapshotCutSelection {
            requested_generation: requested,
            selected_generation: requested,
            snapshot_digest: manifest.records_digest.clone(),
            asset_generations: vec![
                ("graph".to_owned(), requested),
                ("pack_cache".to_owned(), requested),
                ("search".to_owned(), requested),
            ],
            reconstructed_assets: Vec::new(),
            authorization_digest: overlay.authorization_digest.clone(),
            refusal_reason: None,
        };
        let consistency =
            evaluate_snapshot_consistency(requested, Some(&selection), options.strict_read_fence);
        let read_fence_report = StoreIntegrityReadFenceReport::from_snapshot_selection(
            &consistency,
            Some(&selection),
            GenerationSource::Observed,
        );
        return Ok(ResolvedWorkspaceSnapshot {
            workspace_id: overlay.workspace_id.clone(),
            requested_generation: requested,
            snapshot_dir,
            records_digest: manifest.records_digest,
            effective_database_path: view_db_path,
            effective_index_dir: view_index_dir,
            effective_pack_cache_dir: view_cache_dir,
            authorization_overlay: overlay,
            selection,
            consistency,
            read_fence_report,
        });
    }

    // Derived assets are missing, incompatible (mixed generations), or need a
    // freshly projected authorized view. Enforce rebuild permission & budget.
    if !options.rebuild_policy.allow_rebuild {
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::RebuildDisallowed,
            format!(
                "Historical generation {requested} requires derived-asset reconstruction, which is disabled by caller policy."
            ),
            Some(SnapshotCutSelection {
                requested_generation: requested,
                selected_generation: requested,
                snapshot_digest: manifest.records_digest,
                asset_generations: observed_assets,
                reconstructed_assets: Vec::new(),
                authorization_digest: overlay.authorization_digest,
                refusal_reason: Some(SnapshotRefusalReason::RebuildDisallowed),
            }),
            GenerationSource::Observed,
            options.strict_read_fence,
        )));
    }

    if manifest.source_record_count > options.rebuild_policy.max_source_records
        || manifest.records_bytes > options.rebuild_policy.max_rebuild_bytes
    {
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::RebuildOverBudget,
            format!(
                "Historical generation {requested} derived-asset reconstruction exceeds budget (records={} max={}, bytes={} max={}).",
                manifest.source_record_count,
                options.rebuild_policy.max_source_records,
                manifest.records_bytes,
                options.rebuild_policy.max_rebuild_bytes
            ),
            Some(SnapshotCutSelection {
                requested_generation: requested,
                selected_generation: requested,
                snapshot_digest: manifest.records_digest,
                asset_generations: observed_assets,
                reconstructed_assets: Vec::new(),
                authorization_digest: overlay.authorization_digest,
                refusal_reason: Some(SnapshotRefusalReason::RebuildOverBudget),
            }),
            GenerationSource::Observed,
            options.strict_read_fence,
        )));
    }

    // Reconstruct the exact generation-`N` derived view strictly from eligible
    // source records in `records/ee.db` + present authorization overlay.
    let reconstructed_assets = reconstruct_snapshot_view(
        &options.workspace_path,
        &records_path,
        &manifest,
        &overlay,
        &view_dir,
        needs_index_rebuild || overlay.has_restrictions(),
        needs_graph_rebuild || overlay.has_restrictions(),
        needs_cache_rebuild || overlay.has_restrictions(),
    )
    .map_err(|error| {
        Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::IncompatibleDerivedAssets,
            format!(
                "Failed to reconstruct generation-{requested} derived views from eligible source records: {error}"
            ),
            Some(SnapshotCutSelection {
                requested_generation: requested,
                selected_generation: requested,
                snapshot_digest: manifest.records_digest.clone(),
                asset_generations: observed_assets.clone(),
                reconstructed_assets: Vec::new(),
                authorization_digest: overlay.authorization_digest.clone(),
                refusal_reason: Some(SnapshotRefusalReason::IncompatibleDerivedAssets),
            }),
            GenerationSource::Observed,
            options.strict_read_fence,
        ))
    })?;

    // Verify immutable record cut was NOT touched by reconstruction!
    let (post_digest, _) = blake3_file(&records_path).map_err(|error| {
        Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::Corrupted,
            format!("Post-reconstruction verification of immutable cut failed: {error}"),
            None,
            GenerationSource::Observed,
            options.strict_read_fence,
        ))
    })?;
    if post_digest != manifest.records_digest {
        return Err(Box::new(unavailable_error(
            requested,
            SnapshotRefusalReason::Corrupted,
            "Immutable snapshot cut changed during derived-view reconstruction.".to_owned(),
            None,
            GenerationSource::Observed,
            options.strict_read_fence,
        )));
    }

    let selection = SnapshotCutSelection {
        requested_generation: requested,
        selected_generation: requested,
        snapshot_digest: manifest.records_digest.clone(),
        asset_generations: vec![
            ("graph".to_owned(), requested),
            ("pack_cache".to_owned(), requested),
            ("search".to_owned(), requested),
        ],
        reconstructed_assets,
        authorization_digest: overlay.authorization_digest.clone(),
        refusal_reason: None,
    };
    let consistency =
        evaluate_snapshot_consistency(requested, Some(&selection), options.strict_read_fence);
    let read_fence_report = StoreIntegrityReadFenceReport::from_snapshot_selection(
        &consistency,
        Some(&selection),
        GenerationSource::Observed,
    );

    Ok(ResolvedWorkspaceSnapshot {
        workspace_id: overlay.workspace_id.clone(),
        requested_generation: requested,
        snapshot_dir,
        records_digest: manifest.records_digest,
        effective_database_path: view_db_path,
        effective_index_dir: view_index_dir,
        effective_pack_cache_dir: view_cache_dir,
        authorization_overlay: overlay,
        selection,
        consistency,
        read_fence_report,
    })
}

/// Execute a verified historical `Snapshot(N)` search via the library API.
pub fn run_snapshot_search(
    options: &SnapshotSearchOptions,
) -> Result<SnapshotSearchResult, SnapshotReadError> {
    let resolved =
        resolve_workspace_snapshot(&options.resolve).map_err(SnapshotReadError::Unavailable)?;
    let mut search_opts = options.search.clone();
    search_opts.workspace_path = options.resolve.workspace_path.clone();
    search_opts.database_path = Some(resolved.effective_database_path.clone());
    search_opts.index_dir = Some(resolved.effective_index_dir.clone());
    let report = run_search_unaudited(&search_opts).map_err(SnapshotReadError::Search)?;

    let status = if report.results.is_empty() {
        TypedOutcomeStatus::Empty
    } else {
        TypedOutcomeStatus::Observed
    };
    let source_validity = if report.results.is_empty() {
        SourceValidityState::NotApplicable
    } else {
        SourceValidityState::Valid
    };
    let outcome = TypedEvidenceOutcome::new(
        "search",
        status,
        EvidenceCoverageState::Complete,
        source_validity,
        true,
    )
    .with_run_identity(OutcomeRunIdentity {
        workspace_id: Some(resolved.workspace_id.clone()),
        fingerprint_id: Some(resolved.records_digest.clone()),
        ..OutcomeRunIdentity::default()
    });

    Ok(SnapshotSearchResult {
        report,
        snapshot: resolved,
        outcome,
    })
}

/// Execute a verified historical `Snapshot(N)` context pack via the library API
/// with scope-bound and authorization-epoch-bound cursor validation.
pub fn run_snapshot_pack(
    options: &SnapshotPackOptions,
) -> Result<SnapshotPackResult, SnapshotPackError> {
    let resolved =
        resolve_workspace_snapshot(&options.resolve).map_err(SnapshotPackError::Unavailable)?;
    let scope_hash = compute_cursor_scope_hash(
        &resolved.workspace_id,
        options.pack.memory_scope,
        options.pack.strict_scope,
        options.pack.no_global,
        options.resolve.evidence_scope.as_ref(),
        ReadFence::Snapshot(resolved.requested_generation),
    );
    let auth_epoch_hash = resolved.authorization_overlay.authorization_digest.clone();
    let base_query_hash =
        crate::models::compute_query_shape_hash(&options.pack.query, &options.pack.filters);

    let pagination = if options.page_limit.is_some() || options.cursor_token.is_some() {
        let offset = match options.cursor_token.as_deref() {
            Some(token) => {
                let decoded =
                    PaginationCursor::decode(token).map_err(SnapshotPackError::CursorInvalid)?;
                decoded
                    .validate_against(
                        &base_query_hash,
                        Some(&scope_hash),
                        Some(&auth_epoch_hash),
                        Some(resolved.requested_generation),
                    )
                    .map_err(SnapshotPackError::CursorInvalid)?;
                decoded.offset
            }
            None => 0,
        };
        let limit = options.page_limit.filter(|v| *v > 0).unwrap_or(50).min(200);
        Some(ContextPagination {
            limit,
            offset,
            query_hash: base_query_hash.clone(),
        })
    } else {
        None
    };

    let mut pack_opts = options.pack.clone();
    pack_opts.workspace_path = options.resolve.workspace_path.clone();
    pack_opts.database_path = Some(resolved.effective_database_path.clone());
    pack_opts.index_dir = Some(resolved.effective_index_dir.clone());
    pack_opts.persist_pack = false;
    pack_opts.baseline_write = None;
    pack_opts.pagination = pagination;

    let mut response = run_context_pack(&pack_opts).map_err(SnapshotPackError::Pack)?;
    let bound_next_cursor = if let Some(page) = response.data.pagination.as_mut() {
        if page.has_more {
            let next_offset = page.offset.saturating_add(page.limit);
            let bound = PaginationCursor {
                offset: next_offset,
                query_hash: base_query_hash,
                scope_hash: Some(scope_hash),
                auth_epoch_hash: Some(auth_epoch_hash),
                snapshot_generation: Some(resolved.requested_generation),
            }
            .encode();
            page.next_cursor = Some(bound.clone());
            Some(bound)
        } else {
            None
        }
    } else {
        None
    };

    let outcome = response
        .typed_outcome(Some(&resolved.workspace_id))
        .with_run_identity(OutcomeRunIdentity {
            run_id: response
                .data
                .ledger_pack_id
                .clone()
                .or_else(|| response.data.pack.hash.clone()),
            workspace_id: Some(resolved.workspace_id.clone()),
            fingerprint_id: Some(resolved.records_digest.clone()),
            ..OutcomeRunIdentity::default()
        });

    Ok(SnapshotPackResult {
        response,
        snapshot: resolved,
        outcome,
        bound_next_cursor,
    })
}

/// Execute a verified historical `Snapshot(N)` `why` explanation via the library API.
pub fn run_snapshot_why(
    options: &SnapshotWhyOptions,
) -> Result<SnapshotWhyResult, SnapshotReadError> {
    let resolved =
        resolve_workspace_snapshot(&options.resolve).map_err(SnapshotReadError::Unavailable)?;
    let conn =
        DbConnection::open_file_read_only(&resolved.effective_database_path).map_err(|err| {
            SnapshotReadError::Domain(DomainError::Storage {
                message: format!("Failed to open snapshot view for why: {err}"),
                repair: Some("ee status --workspace . --json".to_owned()),
            })
        })?;
    let why_opts = WhyOptions {
        database_path: &resolved.effective_database_path,
        memory_id: &options.memory_id,
        confidence_threshold: options.confidence_threshold,
    };
    let report = explain_memory_for_workspace_with_connection(
        &why_opts,
        &conn,
        &options.resolve.workspace_path,
    );
    if !report.found || report.error.is_some() {
        let detail = report.error.as_deref().unwrap_or("not_found");
        return Err(SnapshotReadError::Domain(DomainError::NotFound {
            resource: "memory".to_owned(),
            id: options.memory_id.clone(),
            repair: Some(format!(
                "Memory `{}` is not available in snapshot generation {} under present authorization ({detail}).",
                options.memory_id, resolved.requested_generation
            )),
        }));
    }
    let outcome = report.typed_outcome(Some(&resolved.workspace_id));
    Ok(SnapshotWhyResult {
        report,
        snapshot: resolved,
        outcome,
    })
}

/// Attach a `readFence` object (`ee.store_integrity.read_fence.v1`) into an
/// existing `ee.response.v2` JSON envelope's `data` object.
pub fn attach_read_fence_to_envelope_json(
    rendered_json: &str,
    read_fence: &StoreIntegrityReadFenceReport,
) -> Result<String, DomainError> {
    let has_newline = rendered_json.ends_with('\n');
    let mut envelope: JsonValue =
        serde_json::from_str(rendered_json.trim()).map_err(|error| DomainError::Storage {
            message: format!("Failed to parse response JSON while attaching readFence: {error}"),
            repair: None,
        })?;
    let fence_value = serde_json::to_value(read_fence).map_err(|error| DomainError::Storage {
        message: format!("Failed to serialize readFence metadata: {error}"),
        repair: None,
    })?;
    if let Some(data) = envelope.get_mut("data").and_then(JsonValue::as_object_mut) {
        data.insert("readFence".to_owned(), fence_value);
    }
    let mut out = envelope.to_string();
    if has_newline {
        out.push('\n');
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn reconstruct_snapshot_view(
    workspace_path: &Path,
    immutable_records_path: &Path,
    manifest: &WorkspaceSnapshotManifest,
    overlay: &PresentAuthorizationOverlay,
    view_dir: &Path,
    rebuild_index_view: bool,
    rebuild_graph_view: bool,
    rebuild_pack_cache_view: bool,
) -> Result<Vec<String>, DomainError> {
    let requested = manifest.generation;
    let workspace_id = &overlay.workspace_id;
    fs::create_dir_all(view_dir).map_err(|error| io_storage_error(view_dir, &error))?;

    let view_db_path = view_dir.join("view.db");
    let view_db_tmp = view_dir.join(format!("view.db.tmp.{}", std::process::id()));
    fs::copy(immutable_records_path, &view_db_tmp)
        .map_err(|error| io_storage_error(&view_db_tmp, &error))?;
    fs::rename(&view_db_tmp, &view_db_path)
        .map_err(|error| io_storage_error(&view_db_path, &error))?;

    let view_conn =
        DbConnection::open_file(&view_db_path).map_err(|error| DomainError::Storage {
            message: format!(
                "Failed to open derived snapshot view {} for reconstruction: {error}",
                view_db_path.display()
            ),
            repair: None,
        })?;

    if overlay.has_restrictions() {
        apply_present_authorization_to_view_db(&view_conn, workspace_id, overlay)?;
    }

    let mut reconstructed = Vec::new();

    // Always ensure the derived view's graph snapshot matches generation N
    // over ONLY the eligible generation-N records.
    if rebuild_graph_view {
        let graph_report = refresh_graph_snapshot(
            &view_conn,
            workspace_id,
            &CentralityRefreshOptions::default(),
        )
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to reconstruct generation-{requested} graph view: {error}"),
            repair: None,
        })?;
        let (node_count, edge_count, content_hash) = match graph_report.snapshot {
            Some(snapshot) => {
                let stored = view_conn
                    .get_latest_graph_snapshot(workspace_id, GraphSnapshotType::MemoryLinks)
                    .map_err(|error| DomainError::Storage {
                        message: format!("Failed to read reconstructed graph snapshot: {error}"),
                        repair: None,
                    })?;
                let (nodes, edges) = stored
                    .map(|row| {
                        (
                            usize::try_from(row.node_count).unwrap_or(0),
                            usize::try_from(row.edge_count).unwrap_or(0),
                        )
                    })
                    .unwrap_or((0, 0));
                (nodes, edges, snapshot.content_hash)
            }
            None => (
                0,
                0,
                format!("blake3:{}", blake3::hash(b"empty-snapshot-graph").to_hex()),
            ),
        };
        let graph_meta = SnapshotGraphViewMeta {
            schema: SNAPSHOT_GRAPH_VIEW_SCHEMA_V1.to_owned(),
            workspace_id: workspace_id.clone(),
            generation: requested,
            records_digest: manifest.records_digest.clone(),
            authorization_digest: overlay.authorization_digest.clone(),
            node_count,
            edge_count,
            content_hash,
        };
        write_json_atomic(&view_dir.join("graph.json"), &graph_meta)?;
        reconstructed.push("graph".to_owned());
    }

    // Pin `workspace_generations.generation` back to EXACT `requested` before
    // rebuilding the search index so `meta.json` stamps `sourceGeneration == N`.
    pin_view_generation(&view_conn, workspace_id, requested)?;
    view_conn
        .wal_checkpoint(WalCheckpointMode::Truncate)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to checkpoint derived view WAL: {error}"),
            repair: None,
        })?;
    drop(view_conn);

    let view_index_dir = view_dir.join("index");
    let source_derived_index = immutable_records_path
        .parent()
        .and_then(Path::parent)
        .map(|snap| snap.join("derived").join("index"));
    let can_reuse_derived_index = !rebuild_index_view
        && !overlay.has_restrictions()
        && source_derived_index
            .as_deref()
            .is_some_and(|dir| read_index_source_generation(dir) == Some(requested));

    if can_reuse_derived_index && let Some(src_index) = source_derived_index {
        copy_dir_recursive(&src_index, &view_index_dir)?;
    } else {
        fs::create_dir_all(&view_index_dir)
            .map_err(|error| io_storage_error(&view_index_dir, &error))?;
        rebuild_index(&IndexRebuildOptions {
            workspace_path: workspace_path.to_path_buf(),
            database_path: Some(view_db_path.clone()),
            index_dir: Some(view_index_dir.clone()),
            dry_run: false,
        })
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to reconstruct generation-{requested} search index: {error}"),
            repair: None,
        })?;
        let built_gen = read_index_source_generation(&view_index_dir);
        if built_gen != Some(requested) {
            return Err(DomainError::Storage {
                message: format!(
                    "Reconstructed search index reported generation {built_gen:?}, expected {requested}."
                ),
                repair: None,
            });
        }
        reconstructed.push("search".to_owned());
    }

    let view_cache_dir = view_dir.join("pack_cache");
    fs::create_dir_all(&view_cache_dir)
        .map_err(|error| io_storage_error(&view_cache_dir, &error))?;
    let pack_cache_meta = SnapshotPackCacheMeta {
        schema: SNAPSHOT_PACK_CACHE_META_SCHEMA_V1.to_owned(),
        workspace_id: workspace_id.clone(),
        generation: requested,
        records_digest: manifest.records_digest.clone(),
        authorization_digest: overlay.authorization_digest.clone(),
    };
    write_json_atomic(&view_cache_dir.join("meta.json"), &pack_cache_meta)?;
    if rebuild_pack_cache_view {
        reconstructed.push("pack_cache".to_owned());
    }

    // Re-pin generation & checkpoint after rebuild_index (which may update
    // index-job rows in the derived view DB), then stamp view_manifest.json.
    let post_conn =
        DbConnection::open_file(&view_db_path).map_err(|error| DomainError::Storage {
            message: format!("Failed to reopen derived view DB for final pin: {error}"),
            repair: None,
        })?;
    pin_view_generation(&post_conn, workspace_id, requested)?;
    post_conn
        .wal_checkpoint(WalCheckpointMode::Truncate)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to finalize derived view WAL checkpoint: {error}"),
            repair: None,
        })?;
    drop(post_conn);

    let (view_db_digest, _) = blake3_file(&view_db_path)?;
    let view_manifest = SnapshotViewManifest {
        schema: SNAPSHOT_VIEW_MANIFEST_SCHEMA_V1.to_owned(),
        status: SnapshotRecordStatus::Available,
        workspace_id: workspace_id.clone(),
        generation: requested,
        records_digest: manifest.records_digest.clone(),
        authorization_digest: overlay.authorization_digest.clone(),
        view_db_digest,
        index_generation: requested,
        graph_generation: requested,
        pack_cache_generation: requested,
    };
    write_json_atomic(&view_dir.join("view_manifest.json"), &view_manifest)?;

    reconstructed.sort();
    reconstructed.dedup();
    Ok(reconstructed)
}

fn apply_present_authorization_to_view_db(
    conn: &DbConnection,
    workspace_id: &str,
    overlay: &PresentAuthorizationOverlay,
) -> Result<(), DomainError> {
    let sessions = conn
        .list_sessions(workspace_id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list sessions in derived snapshot view: {error}"),
            repair: None,
        })?;
    let mut denied_sessions = BTreeSet::new();
    for session in &sessions {
        let mut deny = overlay.excluded_session_ids.contains(&session.id)
            || overlay
                .excluded_source_hashes
                .contains(&stored_session_source_identity_hash(session));
        if !deny && let Some(scope) = &overlay.evidence_scope {
            if !scope
                .authorized_sources
                .source_kinds
                .contains(&AuthorizedSourceKind::Transcripts)
            {
                deny = true;
            } else if let Some(allowed) = &scope.authorized_sources.session_ids
                && !allowed.contains(&session.id)
            {
                deny = true;
            }
        }
        if deny {
            denied_sessions.insert(session.id.clone());
        }
    }

    let spans = conn
        .list_evidence_spans_for_workspace(workspace_id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list evidence spans in derived snapshot view: {error}"),
            repair: None,
        })?;
    let mut denied_spans = BTreeSet::new();
    let mut denied_memories = BTreeSet::new();
    for span in &spans {
        let mut deny = denied_sessions.contains(&span.session_id)
            || overlay.withdrawn_evidence_ids.contains(&span.id);
        if !deny && let Some(scope) = &overlay.evidence_scope {
            if !scope
                .authorized_sources
                .source_kinds
                .contains(&AuthorizedSourceKind::Transcripts)
            {
                deny = true;
            } else if let Some(allowed) = &scope.authorized_sources.evidence_ids
                && !allowed.contains(&span.id)
            {
                deny = true;
            }
        }
        if deny {
            denied_spans.insert(span.id.clone());
            if let Some(mem_id) = &span.memory_id {
                denied_memories.insert(mem_id.clone());
            }
        }
    }

    let memories = conn
        .list_memories(workspace_id, None, true)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list memories in derived snapshot view: {error}"),
            repair: None,
        })?;
    for memory in &memories {
        if overlay.memory_is_denied(memory) {
            denied_memories.insert(memory.id.clone());
        }
    }

    for span_id in &denied_spans {
        for sql in [
            "DELETE FROM pack_items WHERE evidence_span_id = ?1",
            "DELETE FROM pack_omissions WHERE evidence_span_id = ?1",
            "DELETE FROM pack_candidate_impressions WHERE evidence_span_id = ?1",
            "DELETE FROM pack_evidence_items WHERE evidence_id = ?1",
        ] {
            conn.execute(sql, &[DbValue::Text(span_id.clone())])
                .map_err(|error| DomainError::Storage {
                    message: format!(
                        "Failed to clear pack history references for denied span `{span_id}`: {error}"
                    ),
                    repair: None,
                })?;
        }
        conn.execute(
            "DELETE FROM evidence_spans WHERE workspace_id = ?1 AND id = ?2",
            &[
                DbValue::Text(workspace_id.to_owned()),
                DbValue::Text(span_id.clone()),
            ],
        )
        .map_err(|error| DomainError::Storage {
            message: format!(
                "Failed to exclude denied evidence span `{span_id}` from view: {error}"
            ),
            repair: None,
        })?;
    }

    for session_id in &denied_sessions {
        for sql in [
            "DELETE FROM pack_items WHERE evidence_span_id IN (SELECT id FROM evidence_spans WHERE workspace_id = ?1 AND session_id = ?2)",
            "DELETE FROM pack_omissions WHERE evidence_span_id IN (SELECT id FROM evidence_spans WHERE workspace_id = ?1 AND session_id = ?2)",
            "DELETE FROM pack_candidate_impressions WHERE evidence_span_id IN (SELECT id FROM evidence_spans WHERE workspace_id = ?1 AND session_id = ?2)",
            "DELETE FROM pack_evidence_items WHERE evidence_id IN (SELECT id FROM evidence_spans WHERE workspace_id = ?1 AND session_id = ?2)",
        ] {
            conn.execute(
                sql,
                &[
                    DbValue::Text(workspace_id.to_owned()),
                    DbValue::Text(session_id.clone()),
                ],
            )
            .map_err(|error| DomainError::Storage {
                message: format!(
                    "Failed to clear pack history references for excluded session `{session_id}`: {error}"
                ),
                repair: None,
            })?;
        }
        conn.execute(
            "DELETE FROM evidence_spans WHERE workspace_id = ?1 AND session_id = ?2",
            &[
                DbValue::Text(workspace_id.to_owned()),
                DbValue::Text(session_id.clone()),
            ],
        )
        .map_err(|error| DomainError::Storage {
            message: format!(
                "Failed to exclude session `{session_id}` evidence spans from view: {error}"
            ),
            repair: None,
        })?;
        conn.execute(
            "DELETE FROM sessions WHERE workspace_id = ?1 AND id = ?2",
            &[
                DbValue::Text(workspace_id.to_owned()),
                DbValue::Text(session_id.clone()),
            ],
        )
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to exclude session `{session_id}` from view: {error}"),
            repair: None,
        })?;
    }

    for memory_id in &denied_memories {
        for sql in [
            "DELETE FROM pack_items WHERE memory_id = ?1",
            "DELETE FROM pack_omissions WHERE memory_id = ?1",
            "DELETE FROM pack_candidate_impressions WHERE memory_id = ?1",
        ] {
            conn.execute(sql, &[DbValue::Text(memory_id.clone())])
                .map_err(|error| DomainError::Storage {
                    message: format!(
                        "Failed to clear pack history references for denied memory `{memory_id}`: {error}"
                    ),
                    repair: None,
                })?;
        }
        conn.execute(
            "DELETE FROM memory_links WHERE src_memory_id = ?1 OR dst_memory_id = ?1",
            &[DbValue::Text(memory_id.clone())],
        )
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to prune links for denied memory `{memory_id}`: {error}"),
            repair: None,
        })?;
        conn.execute(
            "DELETE FROM memory_tags WHERE memory_id = ?1",
            &[DbValue::Text(memory_id.clone())],
        )
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to prune tags for denied memory `{memory_id}`: {error}"),
            repair: None,
        })?;
        conn.execute(
            "DELETE FROM memories WHERE workspace_id = ?1 AND id = ?2",
            &[
                DbValue::Text(workspace_id.to_owned()),
                DbValue::Text(memory_id.clone()),
            ],
        )
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to exclude denied memory `{memory_id}` from view: {error}"),
            repair: None,
        })?;
    }

    Ok(())
}

fn pin_view_generation(
    conn: &DbConnection,
    workspace_id: &str,
    generation: u64,
) -> Result<(), DomainError> {
    let gen_i64 = i64::try_from(generation).map_err(|_| DomainError::Usage {
        message: format!("Snapshot generation {generation} exceeds SQLite integer range."),
        repair: None,
    })?;
    conn.execute(
        "UPDATE workspace_generations SET generation = ?1 WHERE workspace_id = ?2",
        &[
            DbValue::BigInt(gen_i64),
            DbValue::Text(workspace_id.to_owned()),
        ],
    )
    .map_err(|error| DomainError::Storage {
        message: format!("Failed to pin derived view generation to {generation}: {error}"),
        repair: None,
    })?;
    Ok(())
}

fn unavailable_error(
    requested_generation: u64,
    reason: SnapshotRefusalReason,
    message: String,
    selection: Option<SnapshotCutSelection>,
    generation_source: GenerationSource,
    strict_read_fence: bool,
) -> SnapshotUnavailableError {
    let selection = selection.unwrap_or(SnapshotCutSelection {
        requested_generation,
        selected_generation: 0,
        snapshot_digest: String::new(),
        asset_generations: Vec::new(),
        reconstructed_assets: Vec::new(),
        authorization_digest: String::new(),
        refusal_reason: Some(reason),
    });
    let consistency =
        evaluate_snapshot_consistency(requested_generation, Some(&selection), strict_read_fence);
    let read_fence_report = StoreIntegrityReadFenceReport::from_snapshot_selection(
        &consistency,
        Some(&selection),
        generation_source,
    );
    SnapshotUnavailableError {
        requested_generation,
        reason,
        message,
        repair: READ_FENCE_SNAPSHOT_UNAVAILABLE_REPAIR.to_owned(),
        consistency,
        read_fence_report,
    }
}

fn count_source_records(conn: &DbConnection, workspace_id: &str) -> Result<usize, DomainError> {
    let memories = conn
        .list_memories(workspace_id, None, true)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to count memories in snapshot cut: {error}"),
            repair: None,
        })?
        .len();
    let sessions = conn
        .list_sessions(workspace_id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to count sessions in snapshot cut: {error}"),
            repair: None,
        })?
        .len();
    let spans = conn
        .list_evidence_spans_for_workspace(workspace_id)
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to count evidence spans in snapshot cut: {error}"),
            repair: None,
        })?
        .len();
    Ok(memories.saturating_add(sessions).saturating_add(spans))
}

fn resolve_live_workspace_id(live_db: &Path, workspace_path: &Path) -> Result<String, DomainError> {
    let conn =
        DbConnection::open_file_read_only(live_db).map_err(|error| DomainError::Storage {
            message: format!(
                "Failed to open live database {} to resolve workspace identity: {error}",
                live_db.display()
            ),
            repair: Some("ee status --workspace . --json".to_owned()),
        })?;
    resolve_workspace_id_from_conn(&conn, workspace_path)
}

fn resolve_workspace_id_from_conn(
    conn: &DbConnection,
    workspace_path: &Path,
) -> Result<String, DomainError> {
    let canonical = crate::config::workspace::canonical_workspace_root_or_lexical(workspace_path);
    let canonical_str = canonical.to_string_lossy();
    if let Ok(Some(row)) = conn.get_workspace_by_path(&canonical_str) {
        return Ok(row.id);
    }
    let raw_str = workspace_path.to_string_lossy();
    if let Ok(Some(row)) = conn.get_workspace_by_path(&raw_str) {
        return Ok(row.id);
    }
    let all = conn
        .list_workspaces()
        .map_err(|error| DomainError::Storage {
            message: format!("Failed to list workspaces in store: {error}"),
            repair: Some("ee status --workspace . --json".to_owned()),
        })?;
    if all.len() == 1 {
        return Ok(all[0].id.clone());
    }
    Ok(stable_workspace_id(&canonical))
}

fn load_source_access_withdrawals(
    live_db: &Path,
    workspace_id: &str,
) -> Result<SourceAccessWithdrawalLedger, DomainError> {
    let path = source_access_withdrawals_path(live_db);
    if !path.exists() {
        return Ok(SourceAccessWithdrawalLedger {
            schema: SOURCE_ACCESS_WITHDRAWALS_SCHEMA_V1.to_owned(),
            workspace_id: workspace_id.to_owned(),
            entries: Vec::new(),
        });
    }
    let ledger = read_json_file::<SourceAccessWithdrawalLedger>(&path)?;
    if ledger.schema != SOURCE_ACCESS_WITHDRAWALS_SCHEMA_V1 {
        return Err(DomainError::Storage {
            message: format!(
                "Invalid source-access withdrawal ledger schema `{}` at {}.",
                ledger.schema,
                path.display()
            ),
            repair: Some("Repair or regenerate source_access_withdrawals.json.".to_owned()),
        });
    }
    Ok(ledger)
}

#[allow(clippy::too_many_arguments)]
fn compute_authorization_digest(
    workspace_id: &str,
    session_exclusions_state_hash: &str,
    excluded_session_ids: &BTreeSet<String>,
    excluded_source_hashes: &BTreeSet<String>,
    withdrawn_evidence_ids: &BTreeSet<String>,
    withdrawn_memory_ids: &BTreeSet<String>,
    withdrawn_source_uris: &BTreeSet<String>,
    evidence_scope_hash: Option<&str>,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"ee.present_authorization_overlay.v1\0");
    hasher.update(workspace_id.as_bytes());
    hasher.update(b"\0exclusions=");
    hasher.update(session_exclusions_state_hash.as_bytes());
    for id in excluded_session_ids {
        hasher.update(b"\0es=");
        hasher.update(id.as_bytes());
    }
    for h in excluded_source_hashes {
        hasher.update(b"\0eh=");
        hasher.update(h.as_bytes());
    }
    for id in withdrawn_evidence_ids {
        hasher.update(b"\0we=");
        hasher.update(id.as_bytes());
    }
    for id in withdrawn_memory_ids {
        hasher.update(b"\0wm=");
        hasher.update(id.as_bytes());
    }
    for uri in withdrawn_source_uris {
        hasher.update(b"\0wu=");
        hasher.update(uri.as_bytes());
    }
    hasher.update(b"\0scope=");
    if let Some(scope_hash) = evidence_scope_hash {
        hasher.update(scope_hash.as_bytes());
    } else {
        hasher.update(b"none");
    }
    format!("blake3:{}", hasher.finalize().to_hex())
}

fn canonicalize_source_uri(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .parse::<ProvenanceUri>()
        .map_or_else(|_| trimmed.to_owned(), |uri| uri.to_string())
}

fn extract_session_id_from_uri(uri: &str) -> Option<&str> {
    for prefix in [
        "cass-session://",
        "cass://session/",
        "ee://session/",
        "session://",
        "session:",
    ] {
        if let Some(rest) = uri.strip_prefix(prefix) {
            let sid = rest
                .split(['/', '#', '?', '&'])
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if sid.is_some() {
                return sid;
            }
        }
    }
    None
}

fn read_index_source_generation(index_dir: &Path) -> Option<u64> {
    let meta_path = index_dir.join("meta.json");
    let raw = fs::read_to_string(&meta_path).ok()?;
    let value: JsonValue = serde_json::from_str(&raw).ok()?;
    value
        .get("sourceGeneration")
        .or_else(|| value.get("generation"))
        .and_then(JsonValue::as_u64)
}

fn blake3_file(path: &Path) -> Result<(String, u64), DomainError> {
    let mut file = fs::File::open(path).map_err(|error| io_storage_error(path, &error))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let read = file
            .read(&mut buf)
            .map_err(|error| io_storage_error(path, &error))?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
        total = total.saturating_add(read as u64);
    }
    Ok((format!("blake3:{}", hasher.finalize().to_hex()), total))
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), DomainError> {
    fs::create_dir_all(dst).map_err(|error| io_storage_error(dst, &error))?;
    let mut entries: Vec<PathBuf> = fs::read_dir(src)
        .map_err(|error| io_storage_error(src, &error))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| io_storage_error(src, &error))?
        .into_iter()
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for src_path in entries {
        let Some(name) = src_path.file_name() else {
            continue;
        };
        let dst_path = dst.join(name);
        if src_path.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if src_path.is_file() {
            fs::copy(&src_path, &dst_path).map_err(|error| io_storage_error(&dst_path, &error))?;
        }
    }
    Ok(())
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<(), DomainError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| io_storage_error(parent, &error))?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(|error| DomainError::Storage {
        message: format!("Failed to serialize {}: {error}", path.display()),
        repair: None,
    })?;
    let tmp = path.with_extension(format!("json.tmp.{}", std::process::id()));
    fs::write(&tmp, bytes).map_err(|error| io_storage_error(&tmp, &error))?;
    fs::rename(&tmp, path).map_err(|error| io_storage_error(path, &error))?;
    Ok(())
}

fn read_json_file<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, DomainError> {
    let raw = fs::read_to_string(path).map_err(|error| io_storage_error(path, &error))?;
    serde_json::from_str(&raw).map_err(|error| DomainError::Storage {
        message: format!("Failed to parse {}: {error}", path.display()),
        repair: None,
    })
}

fn io_storage_error(path: &Path, error: &std::io::Error) -> DomainError {
    DomainError::Storage {
        message: format!("Snapshot storage I/O error at {}: {error}", path.display()),
        repair: Some("Check workspace snapshot directory permissions and disk space.".to_owned()),
    }
}

/// Helper for building a `snapshot_unavailable` `ee.response.v2` JSON refusal
/// payload shared across CLI retrieval surfaces.
#[must_use]
pub fn snapshot_unavailable_envelope_json(
    command: &str,
    error: &SnapshotUnavailableError,
) -> JsonValue {
    let degraded = json!([{
        "code": "snapshot_unavailable",
        "severity": "high",
        "message": error.message,
        "repair": error.repair,
    }]);
    json!({
        "schema": crate::models::RESPONSE_SCHEMA_V2,
        "success": false,
        "data": {
            "schema": crate::core::store_integrity::STORE_INTEGRITY_READ_FENCE_SCHEMA_V1,
            "command": command,
            "readFence": error.read_fence_report,
        },
        "degraded": degraded,
    })
}

/// Summarize captured snapshots under `<store_dir>/snapshots/` in deterministic
/// generation order (used by diagnostics and status).
pub fn list_workspace_snapshots(
    database_path: &Path,
) -> Result<BTreeMap<u64, WorkspaceSnapshotManifest>, DomainError> {
    let root = snapshot_archive_root(database_path);
    let mut out = BTreeMap::new();
    if !root.is_dir() {
        return Ok(out);
    }
    let entries = fs::read_dir(&root).map_err(|error| io_storage_error(&root, &error))?;
    for entry in entries {
        let entry = entry.map_err(|error| io_storage_error(&root, &error))?;
        let manifest_path = entry.path().join("manifest.json");
        if manifest_path.is_file()
            && let Ok(manifest) = read_json_file::<WorkspaceSnapshotManifest>(&manifest_path)
        {
            out.insert(manifest.generation, manifest);
        }
    }
    Ok(out)
}
