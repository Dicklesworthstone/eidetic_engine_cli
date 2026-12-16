//! Read-only live performance snapshots for swarm observability.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;

use crate::core::perf_live_metrics::DEFAULT_PERF_LIVE_OBSERVATION_WINDOW_MS;
use crate::core::status::{DerivedAssetStatus, StatusOptions, StatusReport};
use crate::core::swarm_brief::{SwarmBriefCommandError, SwarmBriefCommandRunner};
use crate::models::DomainError;

pub use crate::core::perf_live_metrics::{
    PERF_LIVE_MAX_MEMORY_BYTES, PERF_LIVE_MAX_RECENT_SAMPLES_PER_SURFACE,
    PERF_LIVE_MAX_TRACKED_SCOPES, PerfLiveAuthPolicy, PerfLiveCollector, PerfLiveObservationStatus,
    PerfLiveQosClass, PerfLiveScopeKey, PerfLiveSpanGuard, PerfLiveSpanObserver,
    PerfLiveSpanOutcome, PerfLiveSurface, global_perf_live_collector,
    is_perf_live_collection_enabled, set_perf_live_collection_enabled,
};

pub const PERF_LIVE_SCHEMA_V1: &str = "ee.perf.live.v1";
pub const PERF_LIVE_BEAD_ID: &str = "bd-1zwi4";

const DEFAULT_INTERVAL_MS: u64 = 1_000;
const DEFAULT_COMMAND_TIMEOUT_MS: u64 = 500;
const READ_ONLY_REDACTION_STATUS: &str = "counts_metrics_codes_only_no_content";
const HOST_PRESSURE_FSYNC_SAMPLE: &[u8] = b"ee perf-live fsync pressure probe\n";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PerfLiveOptions {
    pub workspace: PathBuf,
    pub interval_ms: u64,
    pub window_ms: Option<u64>,
    pub stale_after_ms: Option<u64>,
    pub reader_authorized: bool,
    pub command_timeout_ms: u64,
    pub timestamp_override: Option<String>,
}

impl PerfLiveOptions {
    #[must_use]
    pub fn for_workspace(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            interval_ms: DEFAULT_INTERVAL_MS,
            window_ms: None,
            stale_after_ms: None,
            reader_authorized: true,
            command_timeout_ms: DEFAULT_COMMAND_TIMEOUT_MS,
            timestamp_override: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveSnapshot {
    pub schema: &'static str,
    pub ts: String,
    pub interval_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_ms: Option<u64>,
    pub side_effect_free: bool,
    pub redaction_status: &'static str,
    pub bead_id: &'static str,
    pub surfaces: PerfLiveSurfaces,
    pub read_pool: PerfLiveReadPool,
    pub audit_lane: PerfLiveAuditLane,
    pub l2_cache: PerfLiveL2Cache,
    pub rch: PerfLiveRch,
    pub graph_snapshot: PerfLiveGraphSnapshot,
    pub host_pressure: PerfLiveHostPressure,
    pub bead_activity: PerfLiveBeadActivity,
    pub degraded: Vec<PerfLiveDegradation>,
}

impl PerfLiveSnapshot {
    #[must_use]
    pub fn to_json(&self) -> String {
        crate::core::serialize_or_error(self)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveSurfaces {
    pub context: PerfLiveSurfaceStats,
    pub search: PerfLiveSurfaceStats,
    pub remember: PerfLiveSurfaceStats,
    pub why: PerfLiveSurfaceStats,
    pub pack_build: PerfLiveSurfaceStats,
}

impl Default for PerfLiveSurfaces {
    fn default() -> Self {
        Self {
            context: PerfLiveSurfaceStats::for_surface("context"),
            search: PerfLiveSurfaceStats::for_surface("search"),
            remember: PerfLiveSurfaceStats::for_surface("remember"),
            why: PerfLiveSurfaceStats::for_surface("why"),
            pack_build: PerfLiveSurfaceStats::for_surface("pack_build"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveSurfaceStats {
    pub surface: &'static str,
    pub p50_ms: Option<u64>,
    pub p95_ms: Option<u64>,
    pub p99_ms: Option<u64>,
    pub p999_ms: Option<u64>,
    pub qps: Option<f64>,
    pub inflight: Option<u64>,
    pub qos_class_counts: BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation_status: Option<PerfLiveObservationStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observation_window_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub succeeded_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancelled_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime_completed_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime_failed_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lifetime_cancelled_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_sample_age_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_age_ms: Option<u64>,
}

impl PerfLiveSurfaceStats {
    #[must_use]
    pub fn for_surface(surface: &'static str) -> Self {
        Self {
            surface,
            p50_ms: None,
            p95_ms: None,
            p99_ms: None,
            p999_ms: None,
            qps: None,
            inflight: None,
            qos_class_counts: BTreeMap::new(),
            observation_status: None,
            observation_window_ms: None,
            completed_count: None,
            succeeded_count: None,
            failed_count: None,
            cancelled_count: None,
            lifetime_completed_count: None,
            lifetime_failed_count: None,
            lifetime_cancelled_count: None,
            last_sample_age_ms: None,
            stale_age_ms: None,
        }
    }

    #[must_use]
    pub fn unavailable(surface: &'static str, window_ms: u64) -> Self {
        let mut stats = Self::for_surface(surface);
        stats.observation_status = Some(PerfLiveObservationStatus::Unavailable);
        stats.observation_window_ms = Some(window_ms);
        stats
    }

    #[must_use]
    pub fn stale(surface: &'static str, window_ms: u64, stale_age_ms: u64) -> Self {
        let mut stats = Self::for_surface(surface);
        stats.observation_status = Some(PerfLiveObservationStatus::Stale);
        stats.observation_window_ms = Some(window_ms);
        stats.stale_age_ms = Some(stale_age_ms);
        stats
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveReadPool {
    pub active_pins: u64,
    pub expired_pins: u64,
    pub release_failures: u64,
    pub queue_depth: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveAuditLane {
    pub batch_count: Option<u64>,
    pub batch_size_p50: Option<u64>,
    pub batch_size_p99: Option<u64>,
    pub backpressure_events: Option<u64>,
    pub channel_depth: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveL2Cache {
    pub status: String,
    pub hits: Option<u64>,
    pub misses: Option<u64>,
    pub hit_rate_basis_points: Option<u16>,
    pub byte_size: Option<u64>,
    pub evictions: Option<u64>,
}

impl Default for PerfLiveL2Cache {
    fn default() -> Self {
        Self {
            status: "not_inspected".to_owned(),
            hits: None,
            misses: None,
            hit_rate_basis_points: None,
            byte_size: None,
            evictions: None,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveRch {
    pub workers_healthy: u64,
    pub slots_available: Option<u64>,
    pub queue_depth: u64,
    pub head_of_line_age_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveGraphSnapshot {
    pub age_ms: Option<u64>,
    pub refreshed_count: u64,
    pub refresh_lock_wait_ms_p99: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveHostPressure {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub cpu_user_pct: Option<f64>,
    pub cpu_iowait_pct: Option<f64>,
    pub memory_rss_mb: Option<u64>,
    pub page_cache_mb: Option<u64>,
    pub fsync_latency_p99_ms: Option<u64>,
}

/// Host-pressure telemetry probe abstraction so unsupported hosts preserve
/// machine-readable status without panicking or fabricating zero metrics.
pub trait PerfLiveHostProbe {
    fn probe(&self) -> PerfLiveHostPressure;
}

/// Default host-pressure probe reading real process RSS, page cache, and a
/// bounded single-sample fsync latency measurement when supported by the OS.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemPerfLiveHostProbe;

impl PerfLiveHostProbe for SystemPerfLiveHostProbe {
    fn probe(&self) -> PerfLiveHostPressure {
        PerfLiveHostPressure {
            status: None,
            cpu_user_pct: None,
            cpu_iowait_pct: None,
            memory_rss_mb: current_rss_mb(),
            page_cache_mb: page_cache_mb(),
            fsync_latency_p99_ms: measure_one_fsync_latency_ms(),
        }
    }
}

/// Deterministic probe representing an unsupported host where OS memory, CPU,
/// and fsync metrics cannot be collected.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnsupportedHostProbe;

impl PerfLiveHostProbe for UnsupportedHostProbe {
    fn probe(&self) -> PerfLiveHostPressure {
        PerfLiveHostPressure {
            status: Some("unsupported".to_owned()),
            cpu_user_pct: None,
            cpu_iowait_pct: None,
            memory_rss_mb: None,
            page_cache_mb: None,
            fsync_latency_p99_ms: None,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveBeadActivity {
    pub active_agents: u64,
    pub ready_beads: u64,
    pub in_progress_beads: u64,
    pub blocked_beads: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PerfLiveDegradation {
    pub code: &'static str,
    pub source: &'static str,
    pub severity: &'static str,
    pub message: String,
    pub repair: Option<String>,
}

impl PerfLiveDegradation {
    #[must_use]
    pub fn warning(
        code: &'static str,
        source: &'static str,
        message: impl Into<String>,
        repair: impl Into<Option<String>>,
    ) -> Self {
        Self {
            code,
            source,
            severity: "warning",
            message: message.into(),
            repair: repair.into(),
        }
    }
}

#[must_use]
pub fn default_perf_live_interval_ms() -> u64 {
    DEFAULT_INTERVAL_MS
}

#[must_use]
pub fn default_perf_live_command_timeout_ms() -> u64 {
    DEFAULT_COMMAND_TIMEOUT_MS
}

pub fn parse_perf_live_duration_ms(value: &str) -> Result<u64, DomainError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(perf_live_duration_error(value));
    }
    let normalized = trimmed.to_ascii_lowercase();
    let (number, multiplier) = if normalized.ends_with("ms") {
        (&trimmed[..trimmed.len() - 2], 1)
    } else if normalized.ends_with('s') {
        (&trimmed[..trimmed.len() - 1], 1_000)
    } else if normalized.ends_with('m') {
        (&trimmed[..trimmed.len() - 1], 60_000)
    } else {
        (trimmed, 1)
    };
    let parsed = number
        .trim()
        .parse::<u64>()
        .map_err(|_| perf_live_duration_error(value))?;
    parsed
        .checked_mul(multiplier)
        .filter(|duration| *duration > 0)
        .ok_or_else(|| perf_live_duration_error(value))
}

fn perf_live_duration_error(value: &str) -> DomainError {
    DomainError::Usage {
        message: format!("Invalid perf live duration `{value}`."),
        repair: Some("Use a positive duration such as 1000ms, 1s, or 30s.".to_owned()),
    }
}

pub fn collect_perf_live_snapshot<R: SwarmBriefCommandRunner>(
    options: &PerfLiveOptions,
    runner: &R,
) -> PerfLiveSnapshot {
    collect_perf_live_snapshot_with_sources(
        options,
        runner,
        global_perf_live_collector(),
        &SystemPerfLiveHostProbe,
        Instant::now(),
    )
}

pub fn collect_perf_live_snapshot_with_sources<R: SwarmBriefCommandRunner>(
    options: &PerfLiveOptions,
    runner: &R,
    collector: &PerfLiveCollector,
    host_probe: &dyn PerfLiveHostProbe,
    now: Instant,
) -> PerfLiveSnapshot {
    let status = StatusReport::gather_with_options(&StatusOptions {
        workspace_path: Some(options.workspace.clone()),
        probe_mode: crate::core::status::StatusProbeMode::Full,
    });
    let mut degraded = status_degradations(&status);
    let scope_key = PerfLiveScopeKey::from_workspace_path(&options.workspace);
    let effective_window_ms = options
        .window_ms
        .unwrap_or(DEFAULT_PERF_LIVE_OBSERVATION_WINDOW_MS);
    let (surfaces, surface_degradation) = collector.snapshot_for_scope_at(
        scope_key,
        effective_window_ms,
        options.stale_after_ms,
        options.reader_authorized,
        now,
    );
    if let Some(surface_degradation) = surface_degradation {
        degraded.push(surface_degradation);
    }

    let read_pool = PerfLiveReadPool {
        active_pins: usize_to_u64(status.read_pool.active_pins),
        expired_pins: usize_to_u64(status.read_pool.expired_pins),
        release_failures: status.read_pool.release_failures,
        queue_depth: usize_to_u64(status.read_pool.acquire_wait.samples),
    };
    let audit_lane = PerfLiveAuditLane::default();
    degraded.push(PerfLiveDegradation::warning(
        "perf_live_audit_lane_counters_unavailable",
        "auditLane",
        "Audit-lane global counters are not yet published by the source bead; unmeasured audit-lane fields are null.",
        Some("Finish bd-wp5ac counter publication and route it into perf live.".to_owned()),
    ));

    let l2_cache = l2_cache_snapshot(&status, &mut degraded);
    let rch = rch_snapshot(
        &options.workspace,
        options.command_timeout_ms,
        runner,
        &mut degraded,
    );
    let graph_snapshot = graph_snapshot(&status, &mut degraded);
    let host_pressure = host_pressure_with_probe(host_probe, &mut degraded);
    let bead_activity = bead_activity(
        &options.workspace,
        options.command_timeout_ms,
        runner,
        &mut degraded,
    );

    degraded.sort_by(|left, right| {
        left.code
            .cmp(right.code)
            .then_with(|| left.source.cmp(right.source))
            .then_with(|| left.message.cmp(&right.message))
    });
    degraded.dedup();

    PerfLiveSnapshot {
        schema: PERF_LIVE_SCHEMA_V1,
        ts: options
            .timestamp_override
            .clone()
            .unwrap_or_else(|| Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
        interval_ms: options.interval_ms,
        window_ms: options.window_ms,
        side_effect_free: true,
        redaction_status: READ_ONLY_REDACTION_STATUS,
        bead_id: PERF_LIVE_BEAD_ID,
        surfaces,
        read_pool,
        audit_lane,
        l2_cache,
        rch,
        graph_snapshot,
        host_pressure,
        bead_activity,
        degraded,
    }
}

fn status_degradations(status: &StatusReport) -> Vec<PerfLiveDegradation> {
    status
        .degradations
        .iter()
        .map(|degradation| {
            PerfLiveDegradation::warning(
                "perf_live_status_degraded",
                "status",
                format!("{}: {}", degradation.code, degradation.message),
                Some(degradation.repair.to_owned()),
            )
        })
        .collect()
}

fn l2_cache_snapshot(
    status: &StatusReport,
    degraded: &mut Vec<PerfLiveDegradation>,
) -> PerfLiveL2Cache {
    let Some(asset) = status
        .derived_assets
        .iter()
        .find(|asset| asset.name == "pack_l2_cache")
    else {
        degraded.push(PerfLiveDegradation::warning(
            "perf_live_l2_cache_source_degraded",
            "l2Cache",
            "L2 pack cache status was not present in the status report.",
            Some("Run ee status --json and inspect derivedAssets.".to_owned()),
        ));
        return PerfLiveL2Cache::default();
    };

    if asset.status != DerivedAssetStatus::Current {
        degraded.push(PerfLiveDegradation::warning(
            "perf_live_l2_cache_source_degraded",
            "l2Cache",
            format!("L2 pack cache status is {}.", asset.status.as_str()),
            asset.repair.map(str::to_owned),
        ));
    }
    degraded.push(PerfLiveDegradation::warning(
        "perf_live_l2_cache_source_degraded",
        "l2Cache",
        "L2 pack cache status is present but live hit/miss/size counters are not published.",
        Some("Wire pack L2 cache runtime counters into perf live.".to_owned()),
    ));

    PerfLiveL2Cache {
        status: asset.status.as_str().to_owned(),
        ..PerfLiveL2Cache::default()
    }
}

fn graph_snapshot(
    status: &StatusReport,
    degraded: &mut Vec<PerfLiveDegradation>,
) -> PerfLiveGraphSnapshot {
    let refreshed_count = if matches!(
        status.graph_snapshot_artifact.status,
        DerivedAssetStatus::Current
    ) {
        1
    } else {
        0
    };
    let age_ms = status
        .graph_snapshot_artifact
        .last_built_at
        .as_deref()
        .and_then(age_ms_since_rfc3339);
    degraded.push(PerfLiveDegradation::warning(
        "perf_live_graph_snapshot_lock_metrics_unavailable",
        "graphSnapshot",
        "Graph snapshot freshness is available but refresh lock-wait p99 is not published.",
        Some("Wire graph snapshot refresh lock-wait telemetry into perf live.".to_owned()),
    ));
    PerfLiveGraphSnapshot {
        age_ms,
        refreshed_count,
        refresh_lock_wait_ms_p99: None,
    }
}

fn age_ms_since_rfc3339(ts: &str) -> Option<u64> {
    let observed = DateTime::parse_from_rfc3339(ts).ok()?.with_timezone(&Utc);
    let elapsed = Utc::now().signed_duration_since(observed);
    elapsed.num_milliseconds().try_into().ok()
}

fn rch_snapshot<R: SwarmBriefCommandRunner>(
    workspace: &Path,
    timeout_ms: u64,
    runner: &R,
    degraded: &mut Vec<PerfLiveDegradation>,
) -> PerfLiveRch {
    match runner.run(
        "rch",
        &["status", "--workers", "--jobs", "--json"],
        workspace,
        timeout_ms,
    ) {
        Ok(output) => parse_rch_snapshot_json(&output.stdout).unwrap_or_else(|message| {
            degraded.push(PerfLiveDegradation::warning(
                "perf_live_rch_source_degraded",
                "rch",
                message,
                Some("Run rch status --workers --jobs --json.".to_owned()),
            ));
            PerfLiveRch::default()
        }),
        Err(error) => {
            degraded.push(command_degradation(
                "perf_live_rch_source_degraded",
                "rch",
                error,
                "Run rch status --workers --jobs --json.",
            ));
            PerfLiveRch::default()
        }
    }
}

fn parse_rch_snapshot_json(input: &str) -> Result<PerfLiveRch, String> {
    let value = serde_json::from_str::<Value>(input)
        .map_err(|error| format!("RCH JSON parse error: {error}"))?;
    let workers_healthy = numeric_field_any(
        &value,
        &[
            "workers_healthy",
            "workersHealthy",
            "healthy_workers",
            "healthyWorkers",
        ],
    )
    .or_else(|| infer_healthy_workers(&value))
    .unwrap_or_default();
    let slots_available = numeric_field_any(&value, &["slots_available", "slotsAvailable"]);
    let queue_depth = numeric_field_any(
        &value,
        &[
            "queue_depth",
            "queueDepth",
            "queued",
            "queued_count",
            "queuedCount",
        ],
    )
    .unwrap_or_default();
    let head_of_line_age_ms = numeric_field_any(
        &value,
        &[
            "head_of_line_age_ms",
            "headOfLineAgeMs",
            "queue_head_age_ms",
            "queueHeadAgeMs",
        ],
    );
    Ok(PerfLiveRch {
        workers_healthy,
        slots_available,
        queue_depth,
        head_of_line_age_ms,
    })
}

fn infer_healthy_workers(value: &Value) -> Option<u64> {
    let workers = value
        .get("workers")
        .or_else(|| value.pointer("/data/workers"))
        .and_then(Value::as_array)?;
    Some(
        workers
            .iter()
            .filter(|worker| {
                string_field_any(worker, &["status", "health", "state"])
                    .is_some_and(is_healthy_worker_status)
            })
            .count() as u64,
    )
}

fn is_healthy_worker_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "healthy" | "ready" | "ok" | "available"
    )
}

fn bead_activity<R: SwarmBriefCommandRunner>(
    workspace: &Path,
    timeout_ms: u64,
    runner: &R,
    degraded: &mut Vec<PerfLiveDegradation>,
) -> PerfLiveBeadActivity {
    let ready = br_count(
        workspace,
        timeout_ms,
        runner,
        &["ready", "--json"],
        degraded,
    );
    let in_progress = br_count(
        workspace,
        timeout_ms,
        runner,
        &["list", "--status", "in_progress", "--json"],
        degraded,
    );
    let blocked = br_count(
        workspace,
        timeout_ms,
        runner,
        &["blocked", "--json"],
        degraded,
    );
    PerfLiveBeadActivity {
        active_agents: in_progress,
        ready_beads: ready,
        in_progress_beads: in_progress,
        blocked_beads: blocked,
    }
}

fn br_count<R: SwarmBriefCommandRunner>(
    workspace: &Path,
    timeout_ms: u64,
    runner: &R,
    args: &[&str],
    degraded: &mut Vec<PerfLiveDegradation>,
) -> u64 {
    match runner.run("br", args, workspace, timeout_ms) {
        Ok(output) => parse_json_collection_len(&output.stdout).unwrap_or_else(|message| {
            degraded.push(PerfLiveDegradation::warning(
                "perf_live_beads_source_degraded",
                "beadActivity",
                message,
                Some(format!("Run br {}.", args.join(" "))),
            ));
            0
        }),
        Err(error) => {
            degraded.push(command_degradation(
                "perf_live_beads_source_degraded",
                "beadActivity",
                error,
                &format!("Run br {}.", args.join(" ")),
            ));
            0
        }
    }
}

fn parse_json_collection_len(input: &str) -> Result<u64, String> {
    let value = serde_json::from_str::<Value>(input)
        .map_err(|error| format!("br JSON parse error: {error}"))?;
    json_collection_len(&value)
        .map(|count| count as u64)
        .ok_or_else(|| "br JSON did not contain a top-level collection.".to_owned())
}

fn json_collection_len(value: &Value) -> Option<usize> {
    value.as_array().map(Vec::len).or_else(|| {
        ["issues", "items", "data", "result"]
            .iter()
            .find_map(|key| value.get(*key).and_then(Value::as_array).map(Vec::len))
    })
}

fn host_pressure_with_probe(
    probe: &dyn PerfLiveHostProbe,
    degraded: &mut Vec<PerfLiveDegradation>,
) -> PerfLiveHostPressure {
    let mut pressure = probe.probe();
    let measured_count = usize::from(pressure.cpu_user_pct.is_some())
        + usize::from(pressure.cpu_iowait_pct.is_some())
        + usize::from(pressure.memory_rss_mb.is_some())
        + usize::from(pressure.page_cache_mb.is_some())
        + usize::from(pressure.fsync_latency_p99_ms.is_some());

    if pressure.status.is_none() {
        pressure.status = Some(
            match measured_count {
                0 => "unsupported",
                5 => "supported",
                _ => "partial",
            }
            .to_owned(),
        );
    }

    if measured_count == 0 || pressure.status.as_deref() == Some("unsupported") {
        degraded.push(PerfLiveDegradation::warning(
            "perf_live_host_pressure_partial",
            "hostPressure",
            "Host-pressure probes are unsupported on this host; unmeasured host metrics are null.",
            Some("Run on a supported host OS or supply a platform host-pressure probe.".to_owned()),
        ));
    } else if measured_count < 5 {
        degraded.push(PerfLiveDegradation::warning(
            "perf_live_host_pressure_partial",
            "hostPressure",
            "Host-pressure probe is partially unavailable on this platform; unavailable fields are null.",
            Some("Wire platform-specific CPU, memory, and fsync-latency counters into perf live.".to_owned()),
        ));
    }
    pressure
}

#[cfg(test)]
fn host_pressure(degraded: &mut Vec<PerfLiveDegradation>) -> PerfLiveHostPressure {
    host_pressure_with_probe(&SystemPerfLiveHostProbe, degraded)
}

fn measure_one_fsync_latency_ms() -> Option<u64> {
    let mut file = tempfile::Builder::new()
        .prefix("ee-perf-live-fsync-")
        .tempfile()
        .ok()?;
    file.as_file_mut()
        .write_all(HOST_PRESSURE_FSYNC_SAMPLE)
        .ok()?;
    let start = Instant::now();
    file.as_file().sync_all().ok()?;
    Some(duration_to_ceil_ms(start.elapsed()))
}

fn duration_to_ceil_ms(duration: Duration) -> u64 {
    let nanos = duration.as_nanos();
    let millis = nanos.saturating_add(999_999) / 1_000_000;
    u64::try_from(millis).unwrap_or(u64::MAX)
}

#[cfg(target_os = "linux")]
fn current_rss_mb() -> Option<u64> {
    // Read VmRSS from /proc/self/status — reported in kB directly so the
    // result is correct regardless of kernel page size. The previous
    // implementation read RSS pages from /proc/self/statm and multiplied
    // by a hardcoded 4096 byte page size, which silently under-reports
    // RSS by 4× on ARM64 with CONFIG_ARM64_64K_PAGES (16 KiB pages) and
    // by 16× on PowerPC with 64 KiB pages — both supported Linux
    // configurations. status's VmRSS line ("VmRSS:    1234 kB") carries
    // the byte count in kilobytes irrespective of page size, so the
    // conversion no longer needs to ask sysconf or rustix::param (which
    // requires an extra Cargo feature that isn't enabled here).
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kb / 1024);
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn current_rss_mb() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
fn page_cache_mb() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    meminfo.lines().find_map(|line| {
        let value = line.strip_prefix("Cached:")?;
        let kib = value.split_whitespace().next()?.parse::<u64>().ok()?;
        Some(kib / 1024)
    })
}

#[cfg(not(target_os = "linux"))]
fn page_cache_mb() -> Option<u64> {
    None
}

fn command_degradation(
    code: &'static str,
    source: &'static str,
    error: SwarmBriefCommandError,
    repair: &str,
) -> PerfLiveDegradation {
    let message = match error {
        SwarmBriefCommandError::Unavailable(_) => "Read-only source command is unavailable.",
        SwarmBriefCommandError::Failed { .. } => "Read-only source command failed.",
        SwarmBriefCommandError::TimedOut { .. } => "Read-only source command timed out.",
        SwarmBriefCommandError::InvalidUtf8(_) => "Read-only source command emitted invalid UTF-8.",
    };
    PerfLiveDegradation::warning(code, source, message, Some(repair.to_owned()))
}

fn numeric_field_any(value: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(value_to_u64))
        .or_else(|| {
            value.as_object().and_then(|object| {
                object.values().find_map(|nested| {
                    if nested.is_object() {
                        numeric_field_any(nested, keys)
                    } else {
                        None
                    }
                })
            })
        })
}

fn string_field_any<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| value.get(*key)?.as_str())
}

fn value_to_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|number| number.try_into().ok()))
        .or_else(|| value.as_str()?.trim().parse::<u64>().ok())
}

fn usize_to_u64(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use super::*;
    use crate::core::swarm_brief::{SwarmBriefCommandOutput, SwarmBriefCommandRunner};

    const BOUNDED_TEST_FSYNC_SAMPLES: usize = 1;
    const BOUNDED_TEST_FSYNC_TIMEOUT: Duration = Duration::from_secs(5);

    #[derive(Debug, Eq, PartialEq)]
    struct BoundedFsyncFixture {
        samples: usize,
        p99_ms: u64,
    }

    fn one_sample_fsync_latency_fixture() -> Result<BoundedFsyncFixture, String> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let sample = (|| -> Result<Duration, String> {
                let mut file = tempfile::Builder::new()
                    .prefix("ee-perf-live-fsync-")
                    .tempfile()
                    .map_err(|error| format!("temp fsync fixture: {error}"))?;
                file.as_file_mut()
                    .write_all(b"ee perf-live fsync fixture\n")
                    .map_err(|error| format!("write temp fsync fixture: {error}"))?;
                let start = Instant::now();
                file.as_file()
                    .sync_all()
                    .map_err(|error| format!("sync_all temp fsync fixture: {error}"))?;
                Ok(start.elapsed())
            })();
            let _ = sender.send(sample);
        });

        let elapsed = receiver
            .recv_timeout(BOUNDED_TEST_FSYNC_TIMEOUT)
            .map_err(|_| {
                format!(
                    "bounded fsync fixture exceeded {}ms",
                    BOUNDED_TEST_FSYNC_TIMEOUT.as_millis()
                )
            })??;
        Ok(BoundedFsyncFixture {
            samples: BOUNDED_TEST_FSYNC_SAMPLES,
            p99_ms: duration_to_ceil_ms(elapsed),
        })
    }

    #[derive(Default)]
    struct FakeRunner {
        rch: Option<&'static str>,
        ready: Option<&'static str>,
        in_progress: Option<&'static str>,
        blocked: Option<&'static str>,
    }

    impl SwarmBriefCommandRunner for FakeRunner {
        fn run(
            &self,
            program: &str,
            args: &[&str],
            _cwd: &Path,
            _timeout_ms: u64,
        ) -> Result<SwarmBriefCommandOutput, SwarmBriefCommandError> {
            let stdout = match (program, args) {
                ("rch", ["status", "--workers", "--jobs", "--json"]) => self.rch,
                ("br", ["ready", "--json"]) => self.ready,
                ("br", ["list", "--status", "in_progress", "--json"]) => self.in_progress,
                ("br", ["blocked", "--json"]) => self.blocked,
                _ => None,
            }
            .ok_or_else(|| SwarmBriefCommandError::Unavailable("missing fixture".to_owned()))?;
            Ok(SwarmBriefCommandOutput {
                stdout: stdout.to_owned(),
                stderr: String::new(),
            })
        }
    }

    #[test]
    fn parses_perf_live_duration_suffixes() -> Result<(), String> {
        assert_eq!(
            parse_perf_live_duration_ms("250ms").map_err(|e| e.message())?,
            250
        );
        assert_eq!(
            parse_perf_live_duration_ms("2s").map_err(|e| e.message())?,
            2_000
        );
        assert_eq!(
            parse_perf_live_duration_ms("3m").map_err(|e| e.message())?,
            180_000
        );
        assert_eq!(
            parse_perf_live_duration_ms(" 250MS ").map_err(|e| e.message())?,
            250
        );
        assert_eq!(
            parse_perf_live_duration_ms("2S").map_err(|e| e.message())?,
            2_000
        );
        assert_eq!(
            parse_perf_live_duration_ms("3M").map_err(|e| e.message())?,
            180_000
        );
        assert!(parse_perf_live_duration_ms("0s").is_err());
        Ok(())
    }

    #[test]
    fn infers_healthy_workers_from_status_variants() -> Result<(), String> {
        let rch = parse_rch_snapshot_json(
            r#"{
                "workers": [
                    {"status": "READY"},
                    {"health": " Healthy "},
                    {"state": "available"},
                    {"status": "degraded"}
                ]
            }"#,
        )?;
        assert_eq!(rch.workers_healthy, 3);
        Ok(())
    }

    #[test]
    fn parses_rch_and_bead_activity_sources() -> Result<(), String> {
        let rch = parse_rch_snapshot_json(
            r#"{"workersHealthy":" 5 ","slotsAvailable":32,"queueDepth":"2","headOfLineAgeMs":17}"#,
        )?;
        assert_eq!(rch.workers_healthy, 5);
        assert_eq!(rch.slots_available, Some(32));
        assert_eq!(rch.queue_depth, 2);
        assert_eq!(rch.head_of_line_age_ms, Some(17));

        let mut degraded = Vec::new();
        let runner = FakeRunner {
            ready: Some(r#"[{"id":"a"},{"id":"b"}]"#),
            in_progress: Some(r#"{"issues":[{"id":"c"}]}"#),
            blocked: Some(r#"{"data":[{"id":"d"},{"id":"e"},{"id":"f"}]}"#),
            ..FakeRunner::default()
        };
        let activity = bead_activity(Path::new("."), 100, &runner, &mut degraded);
        assert_eq!(activity.ready_beads, 2);
        assert_eq!(activity.in_progress_beads, 1);
        assert_eq!(activity.blocked_beads, 3);
        assert!(degraded.is_empty());
        Ok(())
    }

    #[test]
    fn source_failures_degrade_instead_of_blocking_snapshot() {
        let mut degraded = Vec::new();
        let runner = FakeRunner::default();
        let rch = rch_snapshot(Path::new("."), 1, &runner, &mut degraded);
        let activity = bead_activity(Path::new("."), 1, &runner, &mut degraded);
        assert_eq!(rch.queue_depth, 0);
        assert_eq!(activity.ready_beads, 0);
        assert!(
            degraded
                .iter()
                .any(|entry| entry.code == "perf_live_rch_source_degraded")
        );
        assert!(
            degraded
                .iter()
                .any(|entry| entry.code == "perf_live_beads_source_degraded")
        );
    }

    #[test]
    fn host_pressure_measures_bounded_real_fsync_latency() -> Result<(), String> {
        // Exercise a real fsync measurement path with one bounded sample. The
        // production perf-live snapshot must use the same real temp-file
        // write+sync path rather than a hardcoded placeholder.
        let fsync_fixture = one_sample_fsync_latency_fixture()?;
        assert_eq!(fsync_fixture.samples, BOUNDED_TEST_FSYNC_SAMPLES);
        let timeout_ms = u64::try_from(BOUNDED_TEST_FSYNC_TIMEOUT.as_millis()).unwrap_or(u64::MAX);
        assert!(
            fsync_fixture.p99_ms < timeout_ms,
            "bounded fsync fixture should finish below the test timeout"
        );

        let mut degraded = Vec::new();
        let pressure = host_pressure(&mut degraded);
        let measured = pressure
            .fsync_latency_p99_ms
            .ok_or_else(|| "host_pressure must report a real fsync latency sample".to_string())?;
        assert!(
            measured < timeout_ms,
            "host_pressure fsync probe should finish below the test timeout"
        );
        assert!(
            degraded
                .iter()
                .any(|entry| entry.code == "perf_live_host_pressure_partial")
        );
        Ok(())
    }

    #[test]
    fn surface_fixture_serializes_unmeasured_metrics_as_null() -> Result<(), String> {
        let stats = PerfLiveSurfaceStats::for_surface("context");
        assert_eq!(stats.p50_ms, None);
        assert_eq!(stats.p95_ms, None);
        assert_eq!(stats.p99_ms, None);
        assert_eq!(stats.p999_ms, None);
        assert_eq!(stats.qps, None);
        assert_eq!(stats.inflight, None);

        let encoded = serde_json::to_value(&stats).map_err(|error| error.to_string())?;
        for field in ["p50Ms", "p95Ms", "p99Ms", "p999Ms", "qps", "inflight"] {
            assert!(
                encoded[field].is_null(),
                "expected {field} to serialize as null when no live counter source is wired"
            );
        }
        Ok(())
    }

    #[test]
    fn audit_lane_fixture_serializes_unmeasured_counters_as_null() -> Result<(), String> {
        let audit_lane = PerfLiveAuditLane::default();
        assert_eq!(audit_lane.batch_count, None);
        assert_eq!(audit_lane.batch_size_p50, None);
        assert_eq!(audit_lane.batch_size_p99, None);
        assert_eq!(audit_lane.backpressure_events, None);
        assert_eq!(audit_lane.channel_depth, None);

        let encoded = serde_json::to_value(&audit_lane).map_err(|error| error.to_string())?;
        for field in [
            "batchCount",
            "batchSizeP50",
            "batchSizeP99",
            "backpressureEvents",
            "channelDepth",
        ] {
            assert!(
                encoded[field].is_null(),
                "expected {field} to serialize as null when no audit-lane counter source is wired"
            );
        }
        Ok(())
    }

    #[test]
    fn l2_cache_fixture_serializes_unmeasured_metrics_as_null() -> Result<(), String> {
        let cache = PerfLiveL2Cache::default();
        assert_eq!(cache.hits, None);
        assert_eq!(cache.misses, None);
        assert_eq!(cache.hit_rate_basis_points, None);
        assert_eq!(cache.byte_size, None);
        assert_eq!(cache.evictions, None);

        let encoded = serde_json::to_value(&cache).map_err(|error| error.to_string())?;
        for field in [
            "hits",
            "misses",
            "hitRateBasisPoints",
            "byteSize",
            "evictions",
        ] {
            assert!(
                encoded[field].is_null(),
                "expected {field} to serialize as null when no L2 cache counter source is wired"
            );
        }
        Ok(())
    }

    #[test]
    fn graph_snapshot_fixture_serializes_unmeasured_lock_wait_as_null() -> Result<(), String> {
        let snapshot = PerfLiveGraphSnapshot::default();
        assert_eq!(snapshot.refresh_lock_wait_ms_p99, None);

        let encoded = serde_json::to_value(&snapshot).map_err(|error| error.to_string())?;
        assert!(encoded["refreshLockWaitMsP99"].is_null());
        Ok(())
    }

    #[test]
    fn unsupported_host_probe_preserves_machine_readable_status_and_live_surfaces()
    -> Result<(), String> {
        let epoch = Instant::now();
        let collector = PerfLiveCollector::with_epoch(epoch, true);
        let temp = tempfile::tempdir().map_err(|error| error.to_string())?;
        let scope = PerfLiveScopeKey::from_workspace_path(temp.path());
        assert!(collector.record_completed_at(
            scope,
            PerfLiveSurface::Search,
            PerfLiveQosClass::ForegroundRead,
            true,
            PerfLiveSpanOutcome::Succeeded,
            Duration::from_millis(12),
            epoch + Duration::from_millis(50),
        ));

        let mut options = PerfLiveOptions::for_workspace(temp.path());
        options.window_ms = Some(5_000);
        options.command_timeout_ms = 1;
        options.timestamp_override = Some("2026-06-13T00:00:00.000Z".to_owned());

        let snapshot = collect_perf_live_snapshot_with_sources(
            &options,
            &FakeRunner::default(),
            &collector,
            &UnsupportedHostProbe,
            epoch + Duration::from_millis(100),
        );
        assert_eq!(
            snapshot.host_pressure.status.as_deref(),
            Some("unsupported")
        );
        assert_eq!(snapshot.host_pressure.cpu_user_pct, None);
        assert_eq!(snapshot.host_pressure.cpu_iowait_pct, None);
        assert_eq!(snapshot.host_pressure.memory_rss_mb, None);
        assert_eq!(snapshot.host_pressure.page_cache_mb, None);
        assert_eq!(snapshot.host_pressure.fsync_latency_p99_ms, None);
        assert!(
            snapshot
                .degraded
                .iter()
                .any(|entry| entry.code == "perf_live_host_pressure_partial")
        );
        assert!(
            !snapshot
                .degraded
                .iter()
                .any(|entry| entry.code == "perf_live_surface_metrics_unavailable")
        );
        assert_eq!(snapshot.surfaces.search.completed_count, Some(1));
        assert_eq!(snapshot.surfaces.search.p50_ms, Some(12));
        assert_eq!(
            snapshot.surfaces.search.observation_status,
            Some(PerfLiveObservationStatus::Active)
        );
        let encoded: Value =
            serde_json::from_str(&snapshot.to_json()).map_err(|error| error.to_string())?;
        assert_eq!(encoded["schema"], PERF_LIVE_SCHEMA_V1);
        assert_eq!(encoded["hostPressure"]["status"], "unsupported");
        assert!(encoded["hostPressure"]["fsyncLatencyP99Ms"].is_null());
        Ok(())
    }
}
