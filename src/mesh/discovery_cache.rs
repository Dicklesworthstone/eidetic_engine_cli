//! SRR6.46.13 discovery-cache decision model and workspace persistence helpers.
//!
//! `evaluate_discovery_cache` is pure policy logic for the Tailscale
//! autodiscovery cache (no SQLite, no network). Callers pass the current
//! workspace/tailnet identity, the loaded cache entry, and any explicit refresh
//! signal. File-backed helpers (`load_discovery_cache`, `save_discovery_cache`,
//! `inspect_workspace_discovery_cache`) provide bounded, symlink-safe `.ee/`
//! persistence for `ee mesh status`, `ee mesh sync --once`, and `ee doctor`.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::mesh::tailscale_autodiscovery::TailscaleAutodiscoveryReport;
use crate::models::DegradationSeverity;

pub const DISCOVERY_CACHE_SCHEMA_V1: &str = "ee.mesh.discovery_cache.v1";
pub const DISCOVERY_CACHE_FILENAME: &str = "mesh_discovery_cache.json";
pub const DISCOVERY_CACHE_MAX_BYTES: usize = 512 * 1024;
pub const DEFAULT_DISCOVERY_CACHE_TTL_SECONDS: u64 = 30;
pub const DISCOVERY_CACHE_WORKSPACE_MISMATCH_CODE: &str =
    "discovery_cache_stale_due_to_workspace_mismatch";
pub const DISCOVERY_CACHE_TAILNET_CHANGED_CODE: &str =
    "discovery_cache_invalidated_tailnet_changed";

static DISCOVERY_CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Effective discovery-cache TTL in seconds, honoring
/// `EE_MESH_DISCOVERY_CACHE_TTL_SECONDS` when set to a positive integer and
/// falling back to [`DEFAULT_DISCOVERY_CACHE_TTL_SECONDS`] (30s).
#[must_use]
pub fn configured_discovery_cache_ttl_seconds() -> u64 {
    crate::config::EnvVar::MeshDiscoveryCacheTtlSeconds
        .parse_into::<u64>()
        .filter(|ttl| *ttl > 0)
        .unwrap_or(DEFAULT_DISCOVERY_CACHE_TTL_SECONDS)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DiscoveryCacheRefreshReason {
    Missing,
    InvalidSchema,
    TtlExpired,
    WorkspaceMismatch,
    TailnetChanged,
    ExplicitRefresh,
    AutoEnrollCompleted,
}

impl DiscoveryCacheRefreshReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::InvalidSchema => "invalid_schema",
            Self::TtlExpired => "ttl_expired",
            Self::WorkspaceMismatch => "workspace_mismatch",
            Self::TailnetChanged => "tailnet_changed",
            Self::ExplicitRefresh => "explicit_refresh",
            Self::AutoEnrollCompleted => "auto_enroll_completed",
        }
    }

    #[must_use]
    pub const fn degraded_code(self) -> Option<&'static str> {
        match self {
            Self::WorkspaceMismatch => Some(DISCOVERY_CACHE_WORKSPACE_MISMATCH_CODE),
            Self::TailnetChanged => Some(DISCOVERY_CACHE_TAILNET_CHANGED_CODE),
            Self::Missing
            | Self::InvalidSchema
            | Self::TtlExpired
            | Self::ExplicitRefresh
            | Self::AutoEnrollCompleted => None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedDiscoveryPeer {
    pub peer_node_key: String,
    pub peer_group_id: String,
    pub magic_dns_name: Option<String>,
    pub endpoint: Option<String>,
    pub ee_protocol_version: Option<String>,
}

impl CachedDiscoveryPeer {
    #[must_use]
    pub fn new(peer_node_key: impl Into<String>, peer_group_id: impl Into<String>) -> Self {
        Self {
            peer_node_key: peer_node_key.into(),
            peer_group_id: peer_group_id.into(),
            magic_dns_name: None,
            endpoint: None,
            ee_protocol_version: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedDiscoverySkippedPeer {
    pub peer_node_key: String,
    pub reason: String,
}

impl CachedDiscoverySkippedPeer {
    #[must_use]
    pub fn new(peer_node_key: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            peer_node_key: peer_node_key.into(),
            reason: reason.into(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeshDiscoveryCacheEntry {
    pub schema: String,
    pub workspace_id: String,
    pub tailnet_id: String,
    pub cached_at_epoch_seconds: u64,
    pub valid_until_epoch_seconds: u64,
    pub peers: Vec<CachedDiscoveryPeer>,
    pub skipped_peers: Vec<CachedDiscoverySkippedPeer>,
}

impl MeshDiscoveryCacheEntry {
    #[must_use]
    pub fn fresh(
        workspace_id: impl Into<String>,
        tailnet_id: impl Into<String>,
        cached_at_epoch_seconds: u64,
        ttl_seconds: u64,
        peers: Vec<CachedDiscoveryPeer>,
        skipped_peers: Vec<CachedDiscoverySkippedPeer>,
    ) -> Self {
        Self {
            schema: DISCOVERY_CACHE_SCHEMA_V1.to_owned(),
            workspace_id: workspace_id.into(),
            tailnet_id: tailnet_id.into(),
            cached_at_epoch_seconds,
            valid_until_epoch_seconds: cached_at_epoch_seconds.saturating_add(ttl_seconds),
            peers,
            skipped_peers,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiscoveryCacheLookup<'a> {
    pub workspace_id: &'a str,
    pub tailnet_id: &'a str,
    pub now_epoch_seconds: u64,
    pub explicit_refresh: bool,
    pub auto_enroll_completed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiscoveryCacheDecision {
    Hit {
        entry: MeshDiscoveryCacheEntry,
    },
    Refresh {
        reason: DiscoveryCacheRefreshReason,
        stale_entry: Option<MeshDiscoveryCacheEntry>,
    },
}

impl DiscoveryCacheDecision {
    #[must_use]
    pub const fn hit(&self) -> bool {
        matches!(self, Self::Hit { .. })
    }

    #[must_use]
    pub const fn refreshed_reason(&self) -> Option<&'static str> {
        match self {
            Self::Hit { .. } => None,
            Self::Refresh { reason, .. } => Some(reason.as_str()),
        }
    }

    #[must_use]
    pub const fn degraded_code(&self) -> Option<&'static str> {
        match self {
            Self::Hit { .. } => None,
            Self::Refresh { reason, .. } => reason.degraded_code(),
        }
    }
}

#[must_use]
pub fn evaluate_discovery_cache(
    cached: Option<&MeshDiscoveryCacheEntry>,
    lookup: DiscoveryCacheLookup<'_>,
) -> DiscoveryCacheDecision {
    let Some(entry) = cached else {
        return DiscoveryCacheDecision::Refresh {
            reason: DiscoveryCacheRefreshReason::Missing,
            stale_entry: None,
        };
    };

    if entry.schema != DISCOVERY_CACHE_SCHEMA_V1 {
        return refresh_with(entry, DiscoveryCacheRefreshReason::InvalidSchema);
    }
    if lookup.auto_enroll_completed {
        return refresh_with(entry, DiscoveryCacheRefreshReason::AutoEnrollCompleted);
    }
    if lookup.explicit_refresh {
        return refresh_with(entry, DiscoveryCacheRefreshReason::ExplicitRefresh);
    }
    if entry.workspace_id != lookup.workspace_id {
        return refresh_with(entry, DiscoveryCacheRefreshReason::WorkspaceMismatch);
    }
    if entry.tailnet_id != lookup.tailnet_id {
        return refresh_with(entry, DiscoveryCacheRefreshReason::TailnetChanged);
    }
    if entry.valid_until_epoch_seconds <= lookup.now_epoch_seconds {
        return refresh_with(entry, DiscoveryCacheRefreshReason::TtlExpired);
    }

    DiscoveryCacheDecision::Hit {
        entry: entry.clone(),
    }
}

fn refresh_with(
    entry: &MeshDiscoveryCacheEntry,
    reason: DiscoveryCacheRefreshReason,
) -> DiscoveryCacheDecision {
    DiscoveryCacheDecision::Refresh {
        reason,
        stale_entry: Some(entry.clone()),
    }
}

/// Typed degradation produced when evaluating a persisted discovery cache entry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveryCacheDegradation {
    pub code: &'static str,
    pub severity: DegradationSeverity,
    pub message: String,
    pub repair: String,
}

/// Read-only inspection result for a workspace's `.ee/mesh_discovery_cache.json`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WorkspaceDiscoveryCacheInspection {
    pub status: &'static str,
    pub ttl_seconds: u64,
    pub hit: Option<bool>,
    pub refreshed_at: Option<String>,
    pub stale_beyond_workspace: Option<bool>,
    pub refresh_reason: Option<DiscoveryCacheRefreshReason>,
    pub degradation: Option<DiscoveryCacheDegradation>,
}

/// Canonical path to the workspace-scoped Tailscale autodiscovery cache file.
#[must_use]
pub fn discovery_cache_path(workspace_path: &Path) -> PathBuf {
    workspace_path.join(".ee").join(DISCOVERY_CACHE_FILENAME)
}

/// Format a Unix epoch timestamp as RFC 3339 UTC seconds for status reports.
#[must_use]
pub fn format_epoch_rfc3339(epoch_seconds: u64) -> Option<String> {
    let signed = i64::try_from(epoch_seconds).ok()?;
    DateTime::<Utc>::from_timestamp(signed, 0)
        .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
}

fn shell_quote_workspace(workspace_path: &str) -> String {
    if workspace_path.is_empty() {
        return ".".to_owned();
    }
    if workspace_path
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | ':'))
    {
        workspace_path.to_owned()
    } else {
        format!("'{}'", workspace_path.replace('\'', "'\\''"))
    }
}

/// Build the user-facing degradation record for a discovery-cache refresh reason
/// that signals workspace or tailnet identity invalidation.
#[must_use]
pub fn discovery_cache_degradation(
    reason: DiscoveryCacheRefreshReason,
    workspace_path: &str,
) -> Option<DiscoveryCacheDegradation> {
    let quoted_workspace = shell_quote_workspace(workspace_path);
    match reason {
        DiscoveryCacheRefreshReason::WorkspaceMismatch => Some(DiscoveryCacheDegradation {
            code: DISCOVERY_CACHE_WORKSPACE_MISMATCH_CODE,
            severity: DegradationSeverity::Info,
            message: "Tailscale discovery cache is stale due to a workspace mismatch and cannot be reused for this workspace.".to_owned(),
            repair: format!(
                "Run `ee mesh sync --once --workspace {quoted_workspace} --json` to refresh the discovery cache for this workspace."
            ),
        }),
        DiscoveryCacheRefreshReason::TailnetChanged => Some(DiscoveryCacheDegradation {
            code: DISCOVERY_CACHE_TAILNET_CHANGED_CODE,
            severity: DegradationSeverity::Info,
            message: "Tailscale discovery cache was invalidated because the active tailnet changed."
                .to_owned(),
            repair: format!(
                "Run `ee mesh sync --once --workspace {quoted_workspace} --json` to refresh the discovery cache for the active tailnet."
            ),
        }),
        DiscoveryCacheRefreshReason::Missing
        | DiscoveryCacheRefreshReason::InvalidSchema
        | DiscoveryCacheRefreshReason::TtlExpired
        | DiscoveryCacheRefreshReason::ExplicitRefresh
        | DiscoveryCacheRefreshReason::AutoEnrollCompleted => None,
    }
}

/// Load a persisted `.ee/mesh_discovery_cache.json` entry safely.
///
/// Refuses symlinks on either `.ee` or the cache file itself, bounds reads to
/// [`DISCOVERY_CACHE_MAX_BYTES`], and returns `None` if absent, unreadable, or
/// malformed.
#[must_use]
pub fn load_discovery_cache(workspace_path: &Path) -> Option<MeshDiscoveryCacheEntry> {
    let ee_dir = workspace_path.join(".ee");
    let ee_meta = fs::symlink_metadata(&ee_dir).ok()?;
    if ee_meta.file_type().is_symlink() || !ee_meta.is_dir() {
        return None;
    }

    let path = ee_dir.join(DISCOVERY_CACHE_FILENAME);
    let max_read = u64::try_from(DISCOVERY_CACHE_MAX_BYTES).unwrap_or(u64::MAX);
    let file_meta = fs::symlink_metadata(&path).ok()?;
    if file_meta.file_type().is_symlink() || !file_meta.is_file() || file_meta.len() > max_read {
        return None;
    }

    let file = fs::File::open(&path).ok()?;
    let mut bytes = Vec::new();
    file.take(max_read.saturating_add(1))
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > DISCOVERY_CACHE_MAX_BYTES {
        return None;
    }

    serde_json::from_slice::<MeshDiscoveryCacheEntry>(&bytes).ok()
}

/// Persist a fresh discovery-cache entry atomically under `.ee/mesh_discovery_cache.json`.
///
/// Refuses symlinks on `.ee` or the destination path, and requires `.ee` to
/// already exist as a real directory so uninitialized workspaces are not mutated.
pub fn save_discovery_cache(
    workspace_path: &Path,
    entry: &MeshDiscoveryCacheEntry,
) -> std::io::Result<()> {
    let ee_dir = workspace_path.join(".ee");
    let ee_meta = fs::symlink_metadata(&ee_dir)?;
    if ee_meta.file_type().is_symlink() || !ee_meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to write discovery cache into missing or symlinked .ee directory",
        ));
    }

    let target_path = ee_dir.join(DISCOVERY_CACHE_FILENAME);
    if let Ok(target_meta) = fs::symlink_metadata(&target_path)
        && target_meta.file_type().is_symlink()
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "refusing to overwrite symlinked mesh discovery cache file",
        ));
    }

    let payload = serde_json::to_vec_pretty(entry).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("serialize discovery cache entry: {error}"),
        )
    })?;
    // Account for the trailing newline written below so a saved cache can
    // never exceed `DISCOVERY_CACHE_MAX_BYTES` on reload.
    if payload.len().saturating_add(1) > DISCOVERY_CACHE_MAX_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "discovery cache entry exceeds maximum allowed size",
        ));
    }

    let seq = DISCOVERY_CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = ee_dir.join(format!(
        ".{DISCOVERY_CACHE_FILENAME}.tmp.{}.{}",
        std::process::id(),
        seq
    ));
    let mut open = OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let write_result = (|| -> std::io::Result<()> {
        let mut file = open.open(&tmp_path)?;
        file.write_all(&payload)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }

    if let Err(error) = fs::rename(&tmp_path, &target_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(error);
    }
    Ok(())
}

/// Convert a live Tailscale autodiscovery report into a persisted cache entry
/// when a concrete `tailnet_id` was observed and discovery was not refused.
#[must_use]
pub fn entry_from_autodiscovery(
    workspace_id: &str,
    autodiscovery: &TailscaleAutodiscoveryReport,
    now_epoch_seconds: u64,
    ttl_seconds: u64,
) -> Option<MeshDiscoveryCacheEntry> {
    if autodiscovery.degraded.iter().any(|item| {
        item.code == crate::mesh::tailscale_autodiscovery::DISCOVERY_LISTS_UNREADABLE_CODE
    }) {
        return None;
    }
    let tailnet_id = autodiscovery
        .tailnet_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let peers = autodiscovery
        .ee_capable_peers
        .iter()
        .map(|peer| CachedDiscoveryPeer {
            peer_node_key: peer.node_key.clone(),
            peer_group_id: tailnet_id.to_owned(),
            magic_dns_name: peer.magic_dns_name.clone(),
            endpoint: Some(peer.tailscale_ip.clone()),
            ee_protocol_version: Some(peer.ee_protocol_version.clone()),
        })
        .collect();
    let skipped_peers = autodiscovery
        .skipped_peers
        .iter()
        .map(|peer| CachedDiscoverySkippedPeer::new(peer.node_key.clone(), peer.reason.clone()))
        .collect();
    Some(MeshDiscoveryCacheEntry::fresh(
        workspace_id,
        tailnet_id,
        now_epoch_seconds,
        ttl_seconds,
        peers,
        skipped_peers,
    ))
}

/// Evaluate the workspace's persisted `.ee/mesh_discovery_cache.json` read-only.
///
/// When `observed_tailnet_id` is `None` (no live Tailscale tailnet identity was
/// probed), workspace mismatches and TTL expiry are still evaluated accurately
/// without falsely claiming `TailnetChanged`.
#[must_use]
pub fn inspect_workspace_discovery_cache(
    workspace_path: &Path,
    workspace_id: &str,
    observed_tailnet_id: Option<&str>,
    now_epoch_seconds: u64,
) -> WorkspaceDiscoveryCacheInspection {
    let ttl_seconds = configured_discovery_cache_ttl_seconds();
    let cached = load_discovery_cache(workspace_path);
    let Some(entry) = cached else {
        return WorkspaceDiscoveryCacheInspection {
            status: "not_loaded",
            ttl_seconds,
            hit: None,
            refreshed_at: None,
            stale_beyond_workspace: None,
            refresh_reason: Some(DiscoveryCacheRefreshReason::Missing),
            degradation: None,
        };
    };

    let lookup_tailnet = observed_tailnet_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(entry.tailnet_id.as_str());
    let decision = evaluate_discovery_cache(
        Some(&entry),
        DiscoveryCacheLookup {
            workspace_id,
            tailnet_id: lookup_tailnet,
            now_epoch_seconds,
            explicit_refresh: false,
            auto_enroll_completed: false,
        },
    );
    let workspace_display = workspace_path.display().to_string();
    match decision {
        DiscoveryCacheDecision::Hit { entry } => WorkspaceDiscoveryCacheInspection {
            status: "hit",
            ttl_seconds,
            hit: Some(true),
            refreshed_at: format_epoch_rfc3339(entry.cached_at_epoch_seconds),
            stale_beyond_workspace: Some(false),
            refresh_reason: None,
            degradation: None,
        },
        DiscoveryCacheDecision::Refresh {
            reason,
            stale_entry,
        } => {
            let stale_beyond_workspace = match reason {
                DiscoveryCacheRefreshReason::WorkspaceMismatch => Some(true),
                DiscoveryCacheRefreshReason::TailnetChanged
                | DiscoveryCacheRefreshReason::TtlExpired
                | DiscoveryCacheRefreshReason::InvalidSchema
                | DiscoveryCacheRefreshReason::ExplicitRefresh
                | DiscoveryCacheRefreshReason::AutoEnrollCompleted => Some(false),
                DiscoveryCacheRefreshReason::Missing => None,
            };
            let refreshed_at = stale_entry
                .as_ref()
                .and_then(|stale| format_epoch_rfc3339(stale.cached_at_epoch_seconds));
            WorkspaceDiscoveryCacheInspection {
                status: "refresh_required",
                ttl_seconds,
                hit: Some(false),
                refreshed_at,
                stale_beyond_workspace,
                refresh_reason: Some(reason),
                degradation: discovery_cache_degradation(reason, &workspace_display),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(ttl_seconds: u64) -> MeshDiscoveryCacheEntry {
        MeshDiscoveryCacheEntry::fresh(
            "wsp_alpha",
            "tailnet-alpha",
            100,
            ttl_seconds,
            vec![CachedDiscoveryPeer::new("nodekey:one", "pg_alpha")],
            vec![CachedDiscoverySkippedPeer::new(
                "nodekey:two",
                "missing_tag",
            )],
        )
    }

    fn lookup(now_epoch_seconds: u64) -> DiscoveryCacheLookup<'static> {
        DiscoveryCacheLookup {
            workspace_id: "wsp_alpha",
            tailnet_id: "tailnet-alpha",
            now_epoch_seconds,
            explicit_refresh: false,
            auto_enroll_completed: false,
        }
    }

    #[test]
    fn discovery_cache_returns_cached_result_on_back_to_back_status_within_ttl() {
        let entry = cache(DEFAULT_DISCOVERY_CACHE_TTL_SECONDS);
        let decision = evaluate_discovery_cache(Some(&entry), lookup(101));

        assert!(decision.hit());
        assert_eq!(decision.refreshed_reason(), None);
        match decision {
            DiscoveryCacheDecision::Hit { entry } => {
                assert_eq!(entry.peers.len(), 1);
                assert_eq!(entry.skipped_peers.len(), 1);
            }
            DiscoveryCacheDecision::Refresh { .. } => panic!("expected cache hit"),
        }
    }

    #[test]
    fn discovery_cache_refreshes_on_ttl_expiry() {
        let entry = cache(30);
        let decision = evaluate_discovery_cache(Some(&entry), lookup(130));

        assert!(!decision.hit());
        assert_eq!(decision.refreshed_reason(), Some("ttl_expired"));
        assert_eq!(decision.degraded_code(), None);
    }

    #[test]
    fn discovery_cache_refreshes_on_invalid_schema() {
        let mut entry = cache(30);
        entry.schema = "ee.mesh.discovery_cache.v0".to_owned();

        let decision = evaluate_discovery_cache(Some(&entry), lookup(101));

        assert!(!decision.hit());
        assert_eq!(decision.refreshed_reason(), Some("invalid_schema"));
        assert_eq!(decision.degraded_code(), None);
    }

    #[test]
    fn discovery_cache_invalidated_on_tailnet_id_change() {
        let entry = cache(30);
        let decision = evaluate_discovery_cache(
            Some(&entry),
            DiscoveryCacheLookup {
                tailnet_id: "tailnet-beta",
                ..lookup(101)
            },
        );

        assert_eq!(decision.refreshed_reason(), Some("tailnet_changed"));
        assert_eq!(
            decision.degraded_code(),
            Some("discovery_cache_invalidated_tailnet_changed")
        );
    }

    #[test]
    fn discovery_cache_invalidated_on_explicit_refresh_flag() {
        let entry = cache(30);
        let decision = evaluate_discovery_cache(
            Some(&entry),
            DiscoveryCacheLookup {
                explicit_refresh: true,
                ..lookup(101)
            },
        );

        assert_eq!(decision.refreshed_reason(), Some("explicit_refresh"));
    }

    #[test]
    fn discovery_cache_invalidated_after_auto_enroll_completes() {
        let entry = cache(30);
        let decision = evaluate_discovery_cache(
            Some(&entry),
            DiscoveryCacheLookup {
                auto_enroll_completed: true,
                ..lookup(101)
            },
        );

        assert_eq!(decision.refreshed_reason(), Some("auto_enroll_completed"));
    }

    #[test]
    fn discovery_cache_invalidated_on_workspace_id_change() {
        let entry = cache(30);
        let decision = evaluate_discovery_cache(
            Some(&entry),
            DiscoveryCacheLookup {
                workspace_id: "wsp_beta",
                ..lookup(101)
            },
        );

        assert_eq!(decision.refreshed_reason(), Some("workspace_mismatch"));
        assert_eq!(
            decision.degraded_code(),
            Some("discovery_cache_stale_due_to_workspace_mismatch")
        );
    }

    #[test]
    fn workspace_discovery_cache_round_trips_and_emits_mismatch_and_tailnet_degradations() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path();
        fs::create_dir_all(workspace.join(".ee")).expect("create .ee");

        let missing = inspect_workspace_discovery_cache(workspace, "wsp_alpha", None, 105);
        assert_eq!(missing.status, "not_loaded");
        assert_eq!(missing.hit, None);
        assert_eq!(missing.stale_beyond_workspace, None);
        assert_eq!(missing.degradation, None);

        let entry = cache(30);
        save_discovery_cache(workspace, &entry).expect("save cache");
        assert_eq!(load_discovery_cache(workspace), Some(entry));

        let hit =
            inspect_workspace_discovery_cache(workspace, "wsp_alpha", Some("tailnet-alpha"), 110);
        assert_eq!(hit.status, "hit");
        assert_eq!(hit.hit, Some(true));
        assert_eq!(hit.stale_beyond_workspace, Some(false));
        assert_eq!(hit.refreshed_at.as_deref(), Some("1970-01-01T00:01:40Z"));
        assert_eq!(hit.degradation, None);

        let expired =
            inspect_workspace_discovery_cache(workspace, "wsp_alpha", Some("tailnet-alpha"), 135);
        assert_eq!(expired.status, "refresh_required");
        assert_eq!(expired.hit, Some(false));
        assert_eq!(expired.stale_beyond_workspace, Some(false));
        assert_eq!(
            expired.refresh_reason,
            Some(DiscoveryCacheRefreshReason::TtlExpired)
        );
        assert_eq!(expired.degradation, None);

        // Workspace mismatch must emit even when no live Tailscale tailnet was probed.
        let mismatch = inspect_workspace_discovery_cache(workspace, "wsp_other", None, 110);
        assert_eq!(mismatch.status, "refresh_required");
        assert_eq!(mismatch.hit, Some(false));
        assert_eq!(mismatch.stale_beyond_workspace, Some(true));
        let mismatch_deg = mismatch
            .degradation
            .expect("workspace mismatch degradation");
        assert_eq!(
            mismatch_deg.code,
            "discovery_cache_stale_due_to_workspace_mismatch"
        );
        assert_eq!(mismatch_deg.severity, DegradationSeverity::Info);
        assert!(mismatch_deg.message.contains("workspace"));
        assert!(mismatch_deg.message.contains("mismatch"));
        assert!(mismatch_deg.message.contains("discovery cache"));
        assert!(mismatch_deg.repair.contains("ee mesh sync --once"));

        let tailnet =
            inspect_workspace_discovery_cache(workspace, "wsp_alpha", Some("tailnet-beta"), 110);
        assert_eq!(tailnet.status, "refresh_required");
        assert_eq!(tailnet.hit, Some(false));
        assert_eq!(tailnet.stale_beyond_workspace, Some(false));
        let tailnet_deg = tailnet.degradation.expect("tailnet changed degradation");
        assert_eq!(
            tailnet_deg.code,
            "discovery_cache_invalidated_tailnet_changed"
        );
        assert_eq!(tailnet_deg.severity, DegradationSeverity::Info);
        assert!(tailnet_deg.message.contains("tailnet"));
        assert!(tailnet_deg.message.contains("changed"));
        assert!(tailnet_deg.message.contains("discovery cache"));
        assert!(tailnet_deg.repair.contains("ee mesh sync --once"));
    }

    #[cfg(unix)]
    #[test]
    fn workspace_discovery_cache_refuses_symlinks_on_load_and_save() {
        let dir = tempfile::tempdir().expect("tempdir");
        let workspace = dir.path();
        fs::create_dir_all(workspace.join(".ee")).expect("create .ee");
        let outside = workspace.join("outside.json");
        let entry = cache(30);
        fs::write(&outside, serde_json::to_vec(&entry).expect("serialize")).expect("write outside");
        std::os::unix::fs::symlink(&outside, discovery_cache_path(workspace)).expect("symlink");

        assert_eq!(load_discovery_cache(workspace), None);
        assert!(save_discovery_cache(workspace, &entry).is_err());
    }
}
