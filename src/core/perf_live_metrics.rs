//! Bounded, scope-aware, monotonic live span aggregation for `ee.perf.live.v1`.
//!
//! Tracks live in-flight, completion, failure, cancellation, QPS, latency
//! percentile, and closed-set QoS-lane counters across the five instrumented
//! memory-operation surfaces (`context`, `search`, `remember`, `why`, and
//! `pack_build`).
//!
//! Design invariants:
//! - Monotonic timing only (`std::time::Instant`) for span durations,
//!   observation window rollover, and staleness checks.
//! - RAII drop guards guarantee `inflight` decrements and cancelled accounting
//!   even on early return, async cancellation drop, or unwind.
//! - Strict memory ceiling: fixed cap on tracked workspace scopes, fixed cap
//!   on exact recent sample rings per surface, and fixed-size log-linear
//!   overflow buckets for high-throughput windows.
//! - Privacy by construction: zero query text, prompts, memory content, raw
//!   paths, or per-user labels are stored; scopes are keyed by opaque BLAKE3
//!   digests of normalized workspace paths and QoS buckets use a closed enum.
//! - Authorization filtering runs BEFORE aggregation and before reading
//!   aggregates, so unauthorized callers cannot pollute or observe scopes.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::mem::size_of;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::core::perf_live::{PerfLiveDegradation, PerfLiveSurfaceStats, PerfLiveSurfaces};
use crate::core::qos::QosLane;

/// Default sliding observation window used when `PerfLiveOptions::window_ms` is omitted.
pub const DEFAULT_PERF_LIVE_OBSERVATION_WINDOW_MS: u64 = 60_000;

/// Hard cap on simultaneously tracked workspace scopes in one collector.
pub const PERF_LIVE_MAX_TRACKED_SCOPES: usize = 64;

/// Hard cap on exact completed span samples retained per `(scope, surface)`.
pub const PERF_LIVE_MAX_RECENT_SAMPLES_PER_SURFACE: usize = 1_024;

/// Fixed number of 1-second overflow buckets retained per `(scope, surface)`.
pub const PERF_LIVE_OVERFLOW_BUCKETS: usize = 64;

/// Number of log-linear millisecond latency histogram bins per overflow bucket.
///
/// Layout:
/// - Bins `0..64`: exact 1ms bins covering `0..=63ms`.
/// - Bins `64..191`: 16 power-of-2 octaves (`2^6..2^22` ms, up to ~70 minutes)
///   divided into 8 linear sub-buckets each (`<= 12.5%` relative error).
/// - Bin `191`: overflow catch-all (`>= 4_194_304ms`).
pub const PERF_LIVE_HISTOGRAM_BINS: usize = 192;

const SURFACE_COUNT: usize = 5;
const QOS_CLASS_COUNT: usize = 5;
const EXACT_HIST_MS: u64 = 64;
const SUB_BUCKETS_PER_OCTAVE: usize = 8;
const HIST_OCTAVES: usize = 15; // 64 + 15*8 = 184; remaining bins cover octave 15 (2^21..2^22) + overflow

/// Hard upper bound on accounted heap+inline bytes for one collector at capacity.
pub const PERF_LIVE_MAX_MEMORY_BYTES: usize = PERF_LIVE_MAX_TRACKED_SCOPES
    * (size_of::<ScopeEntry>()
        + SURFACE_COUNT
            * (PERF_LIVE_MAX_RECENT_SAMPLES_PER_SURFACE * size_of::<CompletedSpanSample>()
                + PERF_LIVE_OVERFLOW_BUCKETS * size_of::<OverflowBucket>()))
    + 64 * 1024;

/// One of the five instrumented memory-operation surfaces.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PerfLiveSurface {
    Context = 0,
    Search = 1,
    Remember = 2,
    Why = 3,
    PackBuild = 4,
}

impl PerfLiveSurface {
    pub const ALL: [Self; SURFACE_COUNT] = [
        Self::Context,
        Self::Search,
        Self::Remember,
        Self::Why,
        Self::PackBuild,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Context => "context",
            Self::Search => "search",
            Self::Remember => "remember",
            Self::Why => "why",
            Self::PackBuild => "pack_build",
        }
    }
}

/// Terminal outcome recorded when a live span finishes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PerfLiveSpanOutcome {
    Succeeded,
    Failed,
    Cancelled,
}

/// Explicit observability state distinguishing measured zero from cold start,
/// stale feeds, and unavailable telemetry.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PerfLiveObservationStatus {
    Active,
    Idle,
    ColdStart,
    Stale,
    Unavailable,
}

impl PerfLiveObservationStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Idle => "idle",
            Self::ColdStart => "cold_start",
            Self::Stale => "stale",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Closed-set QoS lane classification (never user-supplied labels).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum PerfLiveQosClass {
    ForegroundRead = 0,
    ForegroundWrite = 1,
    BackgroundDerived = 2,
    VerificationRch = 3,
    MaintenanceSteward = 4,
}

impl PerfLiveQosClass {
    const ALL: [Self; QOS_CLASS_COUNT] = [
        Self::ForegroundRead,
        Self::ForegroundWrite,
        Self::BackgroundDerived,
        Self::VerificationRch,
        Self::MaintenanceSteward,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ForegroundRead => QosLane::ForegroundRead.as_str(),
            Self::ForegroundWrite => QosLane::ForegroundWrite.as_str(),
            Self::BackgroundDerived => QosLane::BackgroundDerived.as_str(),
            Self::VerificationRch => QosLane::VerificationRch.as_str(),
            Self::MaintenanceSteward => QosLane::MaintenanceSteward.as_str(),
        }
    }

    #[must_use]
    pub const fn from_qos_lane(lane: QosLane) -> Self {
        match lane {
            QosLane::ForegroundRead => Self::ForegroundRead,
            QosLane::ForegroundWrite => Self::ForegroundWrite,
            QosLane::BackgroundDerived => Self::BackgroundDerived,
            QosLane::VerificationRch => Self::VerificationRch,
            QosLane::MaintenanceSteward => Self::MaintenanceSteward,
        }
    }
}

/// Opaque BLAKE3 workspace scope identifier. Never stores raw paths or PII.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PerfLiveScopeKey([u8; 32]);

impl PerfLiveScopeKey {
    /// Derive a stable, opaque scope key from a workspace path without retaining the path.
    #[must_use]
    pub fn from_workspace_path(workspace: &Path) -> Self {
        let normalized = normalize_workspace_path_for_scope(workspace);
        let mut hasher = blake3::Hasher::new();
        hasher.update(b"ee.perf.live.scope.v1\0");
        hasher.update(normalized.as_os_str().as_encoded_bytes());
        Self(*hasher.finalize().as_bytes())
    }
}

fn normalize_workspace_path_for_scope(workspace: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(workspace) {
        return canonical;
    }
    let abs = if workspace.is_absolute() {
        workspace.to_path_buf()
    } else {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(workspace),
            Err(_) => workspace.to_path_buf(),
        }
    };
    let mut normalized = PathBuf::new();
    for component in abs.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Authorization policy enforced BEFORE aggregation and before reading snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PerfLiveAuthPolicy {
    /// Permit spans and snapshot reads whose caller authorization flag is true.
    AllowAuthorized,
    /// Permit only spans and snapshot reads targeting an explicit set of
    /// authorized workspace scope keys (with caller authorization true).
    AllowWorkspaces(BTreeSet<PerfLiveScopeKey>),
    /// Deny all span aggregation and snapshot reads.
    DenyAll,
}

impl PerfLiveAuthPolicy {
    #[must_use]
    pub fn allow_workspace_paths<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Self {
        let keys = paths
            .into_iter()
            .map(PerfLiveScopeKey::from_workspace_path)
            .collect();
        Self::AllowWorkspaces(keys)
    }

    #[must_use]
    pub fn permits(&self, scope: PerfLiveScopeKey, caller_authorized: bool) -> bool {
        if !caller_authorized {
            return false;
        }
        match self {
            Self::AllowAuthorized => true,
            Self::AllowWorkspaces(allowed) => allowed.contains(&scope),
            Self::DenyAll => false,
        }
    }
}

/// Optional lifecycle observer notified OUTSIDE all internal collector locks.
/// Enables deterministic in-flight synchronization without polling or sleeps.
pub trait PerfLiveSpanObserver: Send + Sync {
    fn on_span_enter(&self, _scope: PerfLiveScopeKey, _surface: PerfLiveSurface) {}
    fn on_span_exit(
        &self,
        _scope: PerfLiveScopeKey,
        _surface: PerfLiveSurface,
        _outcome: PerfLiveSpanOutcome,
    ) {
    }
}

#[derive(Clone, Copy, Debug)]
struct CompletedSpanSample {
    completed_offset_us: u64,
    duration_us: u64,
    outcome: PerfLiveSpanOutcome,
    qos_class: PerfLiveQosClass,
}

#[derive(Clone, Debug)]
struct OverflowBucket {
    second: u64,
    populated: bool,
    succeeded: u64,
    failed: u64,
    cancelled: u64,
    qos_counts: [u64; QOS_CLASS_COUNT],
    latency_bins: [u32; PERF_LIVE_HISTOGRAM_BINS],
}

impl OverflowBucket {
    const fn empty() -> Self {
        Self {
            second: 0,
            populated: false,
            succeeded: 0,
            failed: 0,
            cancelled: 0,
            qos_counts: [0; QOS_CLASS_COUNT],
            latency_bins: [0; PERF_LIVE_HISTOGRAM_BINS],
        }
    }

    fn reset(&mut self, second: u64) {
        self.second = second;
        self.populated = true;
        self.succeeded = 0;
        self.failed = 0;
        self.cancelled = 0;
        self.qos_counts = [0; QOS_CLASS_COUNT];
        self.latency_bins = [0; PERF_LIVE_HISTOGRAM_BINS];
    }

    fn record(&mut self, sample: CompletedSpanSample) {
        let second = sample.completed_offset_us / 1_000_000;
        if !self.populated || self.second != second {
            self.reset(second);
        }
        match sample.outcome {
            PerfLiveSpanOutcome::Succeeded => self.succeeded = self.succeeded.saturating_add(1),
            PerfLiveSpanOutcome::Failed => self.failed = self.failed.saturating_add(1),
            PerfLiveSpanOutcome::Cancelled => self.cancelled = self.cancelled.saturating_add(1),
        }
        let qos_idx = sample.qos_class.index();
        self.qos_counts[qos_idx] = self.qos_counts[qos_idx].saturating_add(1);
        let bin = latency_ms_to_hist_bin(duration_us_to_ceil_ms(sample.duration_us));
        self.latency_bins[bin] = self.latency_bins[bin].saturating_add(1);
    }

    fn total_count(&self) -> u64 {
        self.succeeded
            .saturating_add(self.failed)
            .saturating_add(self.cancelled)
    }
}

struct SurfaceWindow {
    recent_samples: VecDeque<CompletedSpanSample>,
    overflow_buckets: Option<Box<[OverflowBucket; PERF_LIVE_OVERFLOW_BUCKETS]>>,
    lifetime_completed: u64,
    lifetime_failed: u64,
    lifetime_cancelled: u64,
    last_completed_offset_us: Option<u64>,
}

impl SurfaceWindow {
    fn new() -> Self {
        Self {
            recent_samples: VecDeque::new(),
            overflow_buckets: None,
            lifetime_completed: 0,
            lifetime_failed: 0,
            lifetime_cancelled: 0,
            last_completed_offset_us: None,
        }
    }

    fn record(&mut self, sample: CompletedSpanSample) {
        self.lifetime_completed = self.lifetime_completed.saturating_add(1);
        match sample.outcome {
            PerfLiveSpanOutcome::Succeeded => {}
            PerfLiveSpanOutcome::Failed => {
                self.lifetime_failed = self.lifetime_failed.saturating_add(1);
            }
            PerfLiveSpanOutcome::Cancelled => {
                self.lifetime_cancelled = self.lifetime_cancelled.saturating_add(1);
            }
        }
        self.last_completed_offset_us = Some(match self.last_completed_offset_us {
            Some(previous) => previous.max(sample.completed_offset_us),
            None => sample.completed_offset_us,
        });

        if self.recent_samples.len() >= PERF_LIVE_MAX_RECENT_SAMPLES_PER_SURFACE
            && let Some(evicted) = self.recent_samples.pop_front()
        {
            let buckets = self
                .overflow_buckets
                .get_or_insert_with(|| Box::new(std::array::from_fn(|_| OverflowBucket::empty())));
            let idx =
                (evicted.completed_offset_us / 1_000_000) as usize % PERF_LIVE_OVERFLOW_BUCKETS;
            buckets[idx].record(evicted);
        }
        if self.recent_samples.len() == self.recent_samples.capacity()
            && self.recent_samples.capacity() < PERF_LIVE_MAX_RECENT_SAMPLES_PER_SURFACE
        {
            let remaining = PERF_LIVE_MAX_RECENT_SAMPLES_PER_SURFACE - self.recent_samples.len();
            let grow = self.recent_samples.len().max(64).min(remaining);
            self.recent_samples.reserve_exact(grow);
        }
        self.recent_samples.push_back(sample);
    }

    fn memory_bytes(&self) -> usize {
        let recent_bytes = self.recent_samples.capacity() * size_of::<CompletedSpanSample>();
        let overflow_bytes = match self.overflow_buckets {
            Some(_) => PERF_LIVE_OVERFLOW_BUCKETS * size_of::<OverflowBucket>(),
            None => 0,
        };
        recent_bytes.saturating_add(overflow_bytes)
    }
}

struct SurfaceSlot {
    inflight: AtomicU64,
    window: Mutex<SurfaceWindow>,
}

impl SurfaceSlot {
    fn new() -> Self {
        Self {
            inflight: AtomicU64::new(0),
            window: Mutex::new(SurfaceWindow::new()),
        }
    }
}

struct ScopeEntry {
    last_touched_us: AtomicU64,
    surfaces: [SurfaceSlot; SURFACE_COUNT],
}

impl ScopeEntry {
    fn new(touched_us: u64) -> Self {
        Self {
            last_touched_us: AtomicU64::new(touched_us),
            surfaces: std::array::from_fn(|_| SurfaceSlot::new()),
        }
    }

    fn total_inflight(&self) -> u64 {
        self.surfaces.iter().fold(0_u64, |acc, slot| {
            acc.saturating_add(slot.inflight.load(Ordering::Acquire))
        })
    }

    fn memory_bytes(&self) -> usize {
        let mut total = size_of::<Self>();
        for slot in &self.surfaces {
            let guard = lock_unpoisoned(&slot.window);
            total = total.saturating_add(guard.memory_bytes());
        }
        total
    }
}

struct ScopeTable {
    entries: BTreeMap<PerfLiveScopeKey, Arc<ScopeEntry>>,
}

impl ScopeTable {
    fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }
}

/// Bounded, monotonic, scope-aware live span collector.
pub struct PerfLiveCollector {
    epoch: Instant,
    enabled: AtomicBool,
    last_heartbeat_offset_us: AtomicU64,
    heartbeat_auto_refresh: AtomicBool,
    filtered_unauthorized_spans: AtomicU64,
    evicted_scopes: AtomicU64,
    auth_policy: RwLock<PerfLiveAuthPolicy>,
    has_observer: AtomicBool,
    observer: RwLock<Option<Arc<dyn PerfLiveSpanObserver>>>,
    scopes: RwLock<ScopeTable>,
}

impl PerfLiveCollector {
    /// Construct a fresh enabled collector anchored at `Instant::now()`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_epoch(Instant::now(), true)
    }

    /// Construct a collector anchored at an explicit monotonic epoch.
    #[must_use]
    pub fn with_epoch(epoch: Instant, enabled: bool) -> Self {
        Self {
            epoch,
            enabled: AtomicBool::new(enabled),
            last_heartbeat_offset_us: AtomicU64::new(0),
            heartbeat_auto_refresh: AtomicBool::new(true),
            filtered_unauthorized_spans: AtomicU64::new(0),
            evicted_scopes: AtomicU64::new(0),
            auth_policy: RwLock::new(PerfLiveAuthPolicy::AllowAuthorized),
            has_observer: AtomicBool::new(false),
            observer: RwLock::new(None),
            scopes: RwLock::new(ScopeTable::new()),
        }
    }

    /// Monotonic epoch when this collector initialized.
    #[must_use]
    pub const fn epoch(&self) -> Instant {
        self.epoch
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    /// Enable or disable automatic heartbeat refresh on live operations and reads.
    /// Disabling auto-refresh lets callers deterministically test stale-feed detection.
    pub fn set_heartbeat_auto_refresh(&self, auto_refresh: bool) {
        self.heartbeat_auto_refresh
            .store(auto_refresh, Ordering::Release);
    }

    /// Explicitly advance the collector's monotonic freshness heartbeat.
    pub fn record_heartbeat_at(&self, now: Instant) {
        let offset = self.offset_us(now);
        self.last_heartbeat_offset_us
            .fetch_max(offset, Ordering::Release);
    }

    pub fn set_auth_policy(&self, policy: PerfLiveAuthPolicy) {
        let mut guard = write_unpoisoned(&self.auth_policy);
        *guard = policy;
    }

    #[must_use]
    pub fn auth_policy(&self) -> PerfLiveAuthPolicy {
        read_unpoisoned(&self.auth_policy).clone()
    }

    pub fn set_observer(&self, observer: Option<Arc<dyn PerfLiveSpanObserver>>) {
        let present = observer.is_some();
        let mut guard = write_unpoisoned(&self.observer);
        *guard = observer;
        self.has_observer.store(present, Ordering::Release);
    }

    /// Number of unauthorized spans rejected BEFORE entering aggregation.
    #[must_use]
    pub fn filtered_unauthorized_spans(&self) -> u64 {
        self.filtered_unauthorized_spans.load(Ordering::Acquire)
    }

    /// Number of tracked scopes evicted to preserve the bounded memory ceiling.
    #[must_use]
    pub fn evicted_scopes(&self) -> u64 {
        self.evicted_scopes.load(Ordering::Acquire)
    }

    /// Current number of tracked workspace scopes (`<= PERF_LIVE_MAX_TRACKED_SCOPES`).
    #[must_use]
    pub fn tracked_scope_count(&self) -> usize {
        read_unpoisoned(&self.scopes).entries.len()
    }

    /// Accounted memory footprint across all tracked workspace scopes and buffers.
    #[must_use]
    pub fn memory_footprint_bytes(&self) -> usize {
        let table = read_unpoisoned(&self.scopes);
        let mut total = size_of::<Self>().saturating_add(
            table.entries.len() * (size_of::<PerfLiveScopeKey>() + size_of::<Arc<ScopeEntry>>()),
        );
        for entry in table.entries.values() {
            total = total.saturating_add(entry.memory_bytes());
        }
        total
    }

    /// Remove all tracked scopes and reset counters (useful for test isolation).
    pub fn reset_at(&self, now: Instant) {
        let mut table = write_unpoisoned(&self.scopes);
        table.entries.clear();
        self.filtered_unauthorized_spans.store(0, Ordering::Release);
        self.evicted_scopes.store(0, Ordering::Release);
        self.last_heartbeat_offset_us
            .store(self.offset_us(now), Ordering::Release);
    }

    /// Begin a live span on this collector with RAII completion/cancellation tracking.
    #[must_use]
    pub fn begin_span<'a>(
        &'a self,
        scope_key: PerfLiveScopeKey,
        surface: PerfLiveSurface,
        qos_class: PerfLiveQosClass,
        caller_authorized: bool,
    ) -> PerfLiveSpanGuard<'a> {
        self.begin_span_at(
            scope_key,
            surface,
            qos_class,
            caller_authorized,
            Instant::now(),
        )
    }

    /// Begin a live span using an explicit monotonic start instant.
    #[must_use]
    pub fn begin_span_at<'a>(
        &'a self,
        scope_key: PerfLiveScopeKey,
        surface: PerfLiveSurface,
        qos_class: PerfLiveQosClass,
        caller_authorized: bool,
        started_at: Instant,
    ) -> PerfLiveSpanGuard<'a> {
        // Fast path: 1 relaxed atomic load when collection is disabled.
        if !self.enabled.load(Ordering::Relaxed) {
            return PerfLiveSpanGuard::inactive();
        }
        // Authorization filtering runs strictly BEFORE aggregation or scope creation.
        if !self.permits(scope_key, caller_authorized) {
            self.filtered_unauthorized_spans
                .fetch_add(1, Ordering::Relaxed);
            return PerfLiveSpanGuard::inactive();
        }

        let offset_us = self.offset_us(started_at);
        let entry = self.get_or_insert_scope(scope_key, offset_us);
        entry.surfaces[surface.index()]
            .inflight
            .fetch_add(1, Ordering::AcqRel);
        if self.heartbeat_auto_refresh.load(Ordering::Relaxed) {
            self.last_heartbeat_offset_us
                .fetch_max(offset_us, Ordering::Release);
        }

        let guard = PerfLiveSpanGuard {
            inner: Some(ActiveSpanGuard {
                collector: self,
                entry,
                scope_key,
                surface,
                qos_class,
                started_at,
                finished: false,
                decrement_reentrancy: false,
            }),
        };

        self.notify_enter(scope_key, surface);
        guard
    }

    /// Record a completed span directly at explicit monotonic timestamps (after auth filter).
    /// Returns `true` if admitted into aggregation, `false` if disabled or filtered.
    pub fn record_completed_at(
        &self,
        scope_key: PerfLiveScopeKey,
        surface: PerfLiveSurface,
        qos_class: PerfLiveQosClass,
        caller_authorized: bool,
        outcome: PerfLiveSpanOutcome,
        duration: Duration,
        completed_at: Instant,
    ) -> bool {
        if !self.enabled.load(Ordering::Relaxed) {
            return false;
        }
        if !self.permits(scope_key, caller_authorized) {
            self.filtered_unauthorized_spans
                .fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let completed_offset_us = self.offset_us(completed_at);
        let entry = self.get_or_insert_scope(scope_key, completed_offset_us);
        let duration_us = u64::try_from(duration.as_micros()).unwrap_or(u64::MAX);
        {
            let mut window = lock_unpoisoned(&entry.surfaces[surface.index()].window);
            window.record(CompletedSpanSample {
                completed_offset_us,
                duration_us,
                outcome,
                qos_class,
            });
        }
        if self.heartbeat_auto_refresh.load(Ordering::Relaxed) {
            self.last_heartbeat_offset_us
                .fetch_max(completed_offset_us, Ordering::Release);
        }
        true
    }

    /// Compute read-only per-surface aggregates for `scope_key` at monotonic `now`.
    #[must_use]
    pub fn snapshot_for_scope_at(
        &self,
        scope_key: PerfLiveScopeKey,
        window_ms: u64,
        stale_after_ms: Option<u64>,
        reader_authorized: bool,
        now: Instant,
    ) -> (PerfLiveSurfaces, Option<PerfLiveDegradation>) {
        let effective_window_ms = window_ms.max(1);

        if !self.enabled.load(Ordering::Acquire) {
            return (
                unavailable_surfaces(effective_window_ms),
                Some(PerfLiveDegradation::warning(
                    "perf_live_surface_metrics_unavailable",
                    "surfaces",
                    "Live per-surface span collection is disabled; unmeasured latency, QPS, and inflight fields are null.",
                    Some("Enable live surface collection to observe real-time latency, QPS, and inflight counters.".to_owned()),
                )),
            );
        }

        if !self.permits(scope_key, reader_authorized) {
            return (
                unavailable_surfaces(effective_window_ms),
                Some(PerfLiveDegradation::warning(
                    "perf_live_surface_metrics_unavailable",
                    "surfaces",
                    "Live per-surface span metrics were withheld because the requested workspace scope failed authorization.",
                    Some("Query perf live from an authorized workspace scope.".to_owned()),
                )),
            );
        }

        let now_offset_us = self.offset_us(now);
        if self.heartbeat_auto_refresh.load(Ordering::Relaxed) {
            self.last_heartbeat_offset_us
                .fetch_max(now_offset_us, Ordering::Release);
        }

        if let Some(max_age_ms) = stale_after_ms {
            let last_hb_us = self.last_heartbeat_offset_us.load(Ordering::Acquire);
            let age_ms = now_offset_us.saturating_sub(last_hb_us) / 1_000;
            if age_ms > max_age_ms {
                return (
                    stale_surfaces(effective_window_ms, age_ms),
                    Some(PerfLiveDegradation::warning(
                        "perf_live_surface_metrics_stale",
                        "surfaces",
                        format!(
                            "Live per-surface span telemetry is stale ({age_ms}ms old, threshold {max_age_ms}ms); refusing to report expired counters as measured zero."
                        ),
                        Some("Refresh the live telemetry source or raise stale_after_ms if sampling less frequently.".to_owned()),
                    )),
                );
            }
        }

        let entry = {
            let table = read_unpoisoned(&self.scopes);
            table.entries.get(&scope_key).cloned()
        };

        let uptime_ms = now_offset_us / 1_000;
        let build_surface = |surface: PerfLiveSurface| -> PerfLiveSurfaceStats {
            match entry.as_ref() {
                Some(scope_entry) => summarize_surface_slot(
                    surface,
                    &scope_entry.surfaces[surface.index()],
                    effective_window_ms,
                    now_offset_us,
                    uptime_ms,
                ),
                None => empty_observed_surface(surface, effective_window_ms, uptime_ms),
            }
        };

        let surfaces = PerfLiveSurfaces {
            context: build_surface(PerfLiveSurface::Context),
            search: build_surface(PerfLiveSurface::Search),
            remember: build_surface(PerfLiveSurface::Remember),
            why: build_surface(PerfLiveSurface::Why),
            pack_build: build_surface(PerfLiveSurface::PackBuild),
        };
        (surfaces, None)
    }

    fn offset_us(&self, at: Instant) -> u64 {
        let elapsed = at.saturating_duration_since(self.epoch);
        u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
    }

    fn permits(&self, scope: PerfLiveScopeKey, caller_authorized: bool) -> bool {
        let policy = read_unpoisoned(&self.auth_policy);
        policy.permits(scope, caller_authorized)
    }

    fn get_or_insert_scope(&self, scope_key: PerfLiveScopeKey, now_us: u64) -> Arc<ScopeEntry> {
        {
            let table = read_unpoisoned(&self.scopes);
            if let Some(existing) = table.entries.get(&scope_key) {
                existing
                    .last_touched_us
                    .fetch_max(now_us, Ordering::Relaxed);
                return Arc::clone(existing);
            }
        }

        let mut table = write_unpoisoned(&self.scopes);
        if let Some(existing) = table.entries.get(&scope_key) {
            existing
                .last_touched_us
                .fetch_max(now_us, Ordering::Relaxed);
            return Arc::clone(existing);
        }

        while table.entries.len() >= PERF_LIVE_MAX_TRACKED_SCOPES {
            if let Some(victim) = select_eviction_victim(&table.entries) {
                table.entries.remove(&victim);
                self.evicted_scopes.fetch_add(1, Ordering::Relaxed);
            } else {
                break;
            }
        }

        let entry = Arc::new(ScopeEntry::new(now_us));
        table.entries.insert(scope_key, Arc::clone(&entry));
        entry
    }

    fn notify_enter(&self, scope: PerfLiveScopeKey, surface: PerfLiveSurface) {
        if !self.has_observer.load(Ordering::Acquire) {
            return;
        }
        let observer = read_unpoisoned(&self.observer).clone();
        if let Some(obs) = observer {
            obs.on_span_enter(scope, surface);
        }
    }

    fn notify_exit(
        &self,
        scope: PerfLiveScopeKey,
        surface: PerfLiveSurface,
        outcome: PerfLiveSpanOutcome,
    ) {
        if !self.has_observer.load(Ordering::Acquire) {
            return;
        }
        let observer = read_unpoisoned(&self.observer).clone();
        if let Some(obs) = observer {
            obs.on_span_exit(scope, surface, outcome);
        }
    }
}

impl Default for PerfLiveCollector {
    fn default() -> Self {
        Self::new()
    }
}

fn select_eviction_victim(
    entries: &BTreeMap<PerfLiveScopeKey, Arc<ScopeEntry>>,
) -> Option<PerfLiveScopeKey> {
    // Prefer evicting the oldest idle scope (inflight == 0); fall back to oldest overall.
    entries
        .iter()
        .min_by_key(|(key, entry)| {
            (
                entry.total_inflight() > 0,
                entry.last_touched_us.load(Ordering::Relaxed),
                **key,
            )
        })
        .map(|(key, _)| *key)
}

struct ActiveSpanGuard<'a> {
    collector: &'a PerfLiveCollector,
    entry: Arc<ScopeEntry>,
    scope_key: PerfLiveScopeKey,
    surface: PerfLiveSurface,
    qos_class: PerfLiveQosClass,
    started_at: Instant,
    finished: bool,
    decrement_reentrancy: bool,
}

impl ActiveSpanGuard<'_> {
    fn complete(&mut self, outcome: PerfLiveSpanOutcome, finished_at: Instant) {
        if self.finished {
            return;
        }
        self.finished = true;

        let slot = &self.entry.surfaces[self.surface.index()];
        slot.inflight.fetch_sub(1, Ordering::AcqRel);

        let completed_offset_us = self.collector.offset_us(finished_at);
        let duration_us = u64::try_from(
            finished_at
                .saturating_duration_since(self.started_at)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);
        {
            let mut window = lock_unpoisoned(&slot.window);
            window.record(CompletedSpanSample {
                completed_offset_us,
                duration_us,
                outcome,
                qos_class: self.qos_class,
            });
        }
        self.entry
            .last_touched_us
            .fetch_max(completed_offset_us, Ordering::Relaxed);
        if self
            .collector
            .heartbeat_auto_refresh
            .load(Ordering::Relaxed)
        {
            self.collector
                .last_heartbeat_offset_us
                .fetch_max(completed_offset_us, Ordering::Release);
        }

        if self.decrement_reentrancy {
            pop_thread_surface_depth(self.surface);
            self.decrement_reentrancy = false;
        }

        self.collector
            .notify_exit(self.scope_key, self.surface, outcome);
    }
}

/// RAII span guard that decrements `inflight` and records completion reliably,
/// defaulting to [`PerfLiveSpanOutcome::Cancelled`] if dropped before finishing.
pub struct PerfLiveSpanGuard<'a> {
    inner: Option<ActiveSpanGuard<'a>>,
}

impl PerfLiveSpanGuard<'_> {
    #[must_use]
    pub const fn inactive() -> Self {
        Self { inner: None }
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.inner.is_some()
    }

    pub fn finish_ok(mut self) {
        if let Some(active) = self.inner.as_mut() {
            active.complete(PerfLiveSpanOutcome::Succeeded, Instant::now());
        }
    }

    pub fn finish_failed(mut self) {
        if let Some(active) = self.inner.as_mut() {
            active.complete(PerfLiveSpanOutcome::Failed, Instant::now());
        }
    }

    pub fn finish_cancelled(mut self) {
        if let Some(active) = self.inner.as_mut() {
            active.complete(PerfLiveSpanOutcome::Cancelled, Instant::now());
        }
    }

    pub fn finish_with_outcome(mut self, outcome: PerfLiveSpanOutcome) {
        if let Some(active) = self.inner.as_mut() {
            active.complete(outcome, Instant::now());
        }
    }

    pub fn finish_at(mut self, outcome: PerfLiveSpanOutcome, finished_at: Instant) {
        if let Some(active) = self.inner.as_mut() {
            active.complete(outcome, finished_at);
        }
    }
}

impl Drop for PerfLiveSpanGuard<'_> {
    fn drop(&mut self) {
        if let Some(active) = self.inner.as_mut()
            && !active.finished
        {
            active.complete(PerfLiveSpanOutcome::Cancelled, Instant::now());
        }
    }
}

// ============================================================================
// Global Collector + Thread-Local Reentrancy / Surface Override
// ============================================================================

static GLOBAL_PERF_LIVE_COLLECTOR: OnceLock<PerfLiveCollector> = OnceLock::new();

/// Process-wide bounded collector wired into `context`, `search`, `remember`,
/// `why`, and `pack_build`.
#[must_use]
pub fn global_perf_live_collector() -> &'static PerfLiveCollector {
    GLOBAL_PERF_LIVE_COLLECTOR.get_or_init(PerfLiveCollector::new)
}

/// Toggle process-wide live span collection on or off (fast-path single atomic).
pub fn set_perf_live_collection_enabled(enabled: bool) {
    global_perf_live_collector().set_enabled(enabled);
}

#[must_use]
pub fn is_perf_live_collection_enabled() -> bool {
    global_perf_live_collector().is_enabled()
}

std::thread_local! {
    static SURFACE_DEPTH: [Cell<u32>; SURFACE_COUNT] = const {
        [
            Cell::new(0),
            Cell::new(0),
            Cell::new(0),
            Cell::new(0),
            Cell::new(0),
        ]
    };
    static SURFACE_OVERRIDE: Cell<Option<PerfLiveSurface>> = const { Cell::new(None) };
}

fn push_thread_surface_depth(surface: PerfLiveSurface) -> bool {
    SURFACE_DEPTH.with(|depths| {
        let cell = &depths[surface.index()];
        let prev = cell.get();
        if prev > 0 {
            return false;
        }
        cell.set(prev.saturating_add(1));
        true
    })
}

fn pop_thread_surface_depth(surface: PerfLiveSurface) {
    SURFACE_DEPTH.with(|depths| {
        let cell = &depths[surface.index()];
        cell.set(cell.get().saturating_sub(1));
    });
}

/// Current thread-scoped surface override (used by `ee pack build` so its
/// response keeps `command: "pack"` while live telemetry records `pack_build`).
#[must_use]
pub fn current_surface_override() -> Option<PerfLiveSurface> {
    SURFACE_OVERRIDE.with(Cell::get)
}

struct SurfaceOverrideReset(Option<PerfLiveSurface>);

impl Drop for SurfaceOverrideReset {
    fn drop(&mut self) {
        SURFACE_OVERRIDE.with(|slot| slot.set(self.0));
    }
}

/// Execute `f` with a scoped thread-local surface override (restored on unwind).
pub fn with_surface_override<T>(surface: PerfLiveSurface, f: impl FnOnce() -> T) -> T {
    let previous = SURFACE_OVERRIDE.with(|slot| {
        let prev = slot.get();
        slot.set(Some(surface));
        prev
    });
    let _reset = SurfaceOverrideReset(previous);
    f()
}

/// Begin an async-safe span on the process-wide collector without touching
/// thread-local reentrancy depth. Safe to hold across `.await` points and
/// concurrent tasks polling on the same thread.
#[must_use]
pub fn begin_async_global_span(
    workspace_path: &Path,
    surface: PerfLiveSurface,
    qos_class: PerfLiveQosClass,
    caller_authorized: bool,
) -> PerfLiveSpanGuard<'static> {
    let collector = global_perf_live_collector();
    if !collector.is_enabled() {
        return PerfLiveSpanGuard::inactive();
    }
    let scope_key = PerfLiveScopeKey::from_workspace_path(workspace_path);
    collector.begin_span(scope_key, surface, qos_class, caller_authorized)
}

/// Begin a reentrancy-safe synchronous span on the process-wide collector.
///
/// Only for synchronous call stacks (never held across `.await`). If this
/// thread is already inside a synchronous span for the same surface (e.g.
/// `explain_memory` -> `explain_memory_in_scope_with_budget` or
/// `remember_memory_inner` -> `remember_memory_outcome_inner_with_store_and_batch_session`),
/// returns an inactive guard so the operation is counted exactly once.
#[must_use]
pub fn begin_sync_global_span(
    workspace_path: &Path,
    surface: PerfLiveSurface,
    qos_class: PerfLiveQosClass,
    caller_authorized: bool,
) -> PerfLiveSpanGuard<'static> {
    let collector = global_perf_live_collector();
    if !collector.is_enabled() {
        return PerfLiveSpanGuard::inactive();
    }
    if !push_thread_surface_depth(surface) {
        return PerfLiveSpanGuard::inactive();
    }
    let scope_key = PerfLiveScopeKey::from_workspace_path(workspace_path);
    struct ReentrancyCleanup(PerfLiveSurface, bool);
    impl Drop for ReentrancyCleanup {
        fn drop(&mut self) {
            if self.1 {
                pop_thread_surface_depth(self.0);
            }
        }
    }
    let mut cleanup = ReentrancyCleanup(surface, true);
    let mut guard = collector.begin_span(scope_key, surface, qos_class, caller_authorized);
    if let Some(active) = guard.inner.as_mut() {
        active.decrement_reentrancy = true;
        cleanup.1 = false;
    }
    guard
}

// ============================================================================
// Aggregation & Percentile Computation
// ============================================================================

fn unavailable_surfaces(window_ms: u64) -> PerfLiveSurfaces {
    PerfLiveSurfaces {
        context: PerfLiveSurfaceStats::unavailable("context", window_ms),
        search: PerfLiveSurfaceStats::unavailable("search", window_ms),
        remember: PerfLiveSurfaceStats::unavailable("remember", window_ms),
        why: PerfLiveSurfaceStats::unavailable("why", window_ms),
        pack_build: PerfLiveSurfaceStats::unavailable("pack_build", window_ms),
    }
}

fn stale_surfaces(window_ms: u64, stale_age_ms: u64) -> PerfLiveSurfaces {
    PerfLiveSurfaces {
        context: PerfLiveSurfaceStats::stale("context", window_ms, stale_age_ms),
        search: PerfLiveSurfaceStats::stale("search", window_ms, stale_age_ms),
        remember: PerfLiveSurfaceStats::stale("remember", window_ms, stale_age_ms),
        why: PerfLiveSurfaceStats::stale("why", window_ms, stale_age_ms),
        pack_build: PerfLiveSurfaceStats::stale("pack_build", window_ms, stale_age_ms),
    }
}

fn empty_observed_surface(
    surface: PerfLiveSurface,
    window_ms: u64,
    uptime_ms: u64,
) -> PerfLiveSurfaceStats {
    let status = if uptime_ms < window_ms {
        PerfLiveObservationStatus::ColdStart
    } else {
        PerfLiveObservationStatus::Idle
    };
    PerfLiveSurfaceStats {
        surface: surface.as_str(),
        p50_ms: None,
        p95_ms: None,
        p99_ms: None,
        p999_ms: None,
        qps: Some(0.0),
        inflight: Some(0),
        qos_class_counts: BTreeMap::new(),
        observation_status: Some(status),
        observation_window_ms: Some(window_ms),
        completed_count: Some(0),
        succeeded_count: Some(0),
        failed_count: Some(0),
        cancelled_count: Some(0),
        lifetime_completed_count: Some(0),
        lifetime_failed_count: Some(0),
        lifetime_cancelled_count: Some(0),
        last_sample_age_ms: None,
        stale_age_ms: None,
    }
}

fn summarize_surface_slot(
    surface: PerfLiveSurface,
    slot: &SurfaceSlot,
    window_ms: u64,
    now_offset_us: u64,
    uptime_ms: u64,
) -> PerfLiveSurfaceStats {
    let inflight = slot.inflight.load(Ordering::Acquire);
    let window_us = window_ms.saturating_mul(1_000);
    let cutoff_us = now_offset_us.saturating_sub(window_us);
    let cutoff_sec = cutoff_us / 1_000_000;
    let now_sec = now_offset_us / 1_000_000;

    let guard = lock_unpoisoned(&slot.window);
    let mut exact_durations_ms = Vec::new();
    let mut window_succeeded = 0_u64;
    let mut window_failed = 0_u64;
    let mut window_cancelled = 0_u64;
    let mut qos_counts = [0_u64; QOS_CLASS_COUNT];

    for sample in &guard.recent_samples {
        if sample.completed_offset_us >= cutoff_us && sample.completed_offset_us <= now_offset_us {
            exact_durations_ms.push(duration_us_to_ceil_ms(sample.duration_us));
            match sample.outcome {
                PerfLiveSpanOutcome::Succeeded => {
                    window_succeeded = window_succeeded.saturating_add(1);
                }
                PerfLiveSpanOutcome::Failed => {
                    window_failed = window_failed.saturating_add(1);
                }
                PerfLiveSpanOutcome::Cancelled => {
                    window_cancelled = window_cancelled.saturating_add(1);
                }
            }
            let idx = sample.qos_class.index();
            qos_counts[idx] = qos_counts[idx].saturating_add(1);
        }
    }

    let mut overflow_hist: Option<[u64; PERF_LIVE_HISTOGRAM_BINS]> = None;
    let mut overflow_total = 0_u64;
    if let Some(buckets) = guard.overflow_buckets.as_ref() {
        for bucket in buckets.iter() {
            if !bucket.populated || bucket.second < cutoff_sec || bucket.second > now_sec {
                continue;
            }
            let count = bucket.total_count();
            if count == 0 {
                continue;
            }
            overflow_total = overflow_total.saturating_add(count);
            window_succeeded = window_succeeded.saturating_add(bucket.succeeded);
            window_failed = window_failed.saturating_add(bucket.failed);
            window_cancelled = window_cancelled.saturating_add(bucket.cancelled);
            for (dst, src) in qos_counts.iter_mut().zip(bucket.qos_counts.iter()) {
                *dst = dst.saturating_add(*src);
            }
            let merged = overflow_hist.get_or_insert([0_u64; PERF_LIVE_HISTOGRAM_BINS]);
            for (dst, src) in merged.iter_mut().zip(bucket.latency_bins.iter()) {
                *dst = dst.saturating_add(u64::from(*src));
            }
        }
    }

    let lifetime_completed = guard.lifetime_completed;
    let lifetime_failed = guard.lifetime_failed;
    let lifetime_cancelled = guard.lifetime_cancelled;
    let last_sample_age_ms = guard
        .last_completed_offset_us
        .map(|ts| now_offset_us.saturating_sub(ts) / 1_000);
    drop(guard);

    let window_total = window_succeeded
        .saturating_add(window_failed)
        .saturating_add(window_cancelled);

    let (p50_ms, p95_ms, p99_ms, p999_ms) = if window_total == 0 {
        (None, None, None, None)
    } else if overflow_total == 0 {
        exact_durations_ms.sort_unstable();
        (
            Some(nearest_rank_exact(&exact_durations_ms, 500)),
            Some(nearest_rank_exact(&exact_durations_ms, 950)),
            Some(nearest_rank_exact(&exact_durations_ms, 990)),
            Some(nearest_rank_exact(&exact_durations_ms, 999)),
        )
    } else {
        let mut hist = overflow_hist.unwrap_or([0_u64; PERF_LIVE_HISTOGRAM_BINS]);
        for ms in &exact_durations_ms {
            let bin = latency_ms_to_hist_bin(*ms);
            hist[bin] = hist[bin].saturating_add(1);
        }
        (
            Some(nearest_rank_hist(&hist, window_total, 500)),
            Some(nearest_rank_hist(&hist, window_total, 950)),
            Some(nearest_rank_hist(&hist, window_total, 990)),
            Some(nearest_rank_hist(&hist, window_total, 999)),
        )
    };

    let mut qos_class_counts = BTreeMap::new();
    for qos in PerfLiveQosClass::ALL {
        let count = qos_counts[qos.index()];
        if count > 0 {
            qos_class_counts.insert(qos.as_str().to_owned(), count);
        }
    }

    let qps = round_qps(window_total as f64 / (window_ms as f64 / 1_000.0));
    let observation_status = if window_total > 0 || inflight > 0 {
        PerfLiveObservationStatus::Active
    } else if lifetime_completed == 0 && uptime_ms < window_ms {
        PerfLiveObservationStatus::ColdStart
    } else {
        PerfLiveObservationStatus::Idle
    };

    PerfLiveSurfaceStats {
        surface: surface.as_str(),
        p50_ms,
        p95_ms,
        p99_ms,
        p999_ms,
        qps: Some(qps),
        inflight: Some(inflight),
        qos_class_counts,
        observation_status: Some(observation_status),
        observation_window_ms: Some(window_ms),
        completed_count: Some(window_total),
        succeeded_count: Some(window_succeeded),
        failed_count: Some(window_failed),
        cancelled_count: Some(window_cancelled),
        lifetime_completed_count: Some(lifetime_completed),
        lifetime_failed_count: Some(lifetime_failed),
        lifetime_cancelled_count: Some(lifetime_cancelled),
        last_sample_age_ms,
        stale_age_ms: None,
    }
}

fn duration_us_to_ceil_ms(duration_us: u64) -> u64 {
    if duration_us == 0 {
        0
    } else {
        duration_us.saturating_add(999) / 1_000
    }
}

fn round_qps(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        0.0
    } else {
        (raw * 1_000_000.0).round() / 1_000_000.0
    }
}

fn nearest_rank_exact(sorted: &[u64], permille: u64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let n = sorted.len() as u64;
    let rank = n.saturating_mul(permille).saturating_add(999) / 1_000;
    let idx = rank.saturating_sub(1).min(n.saturating_sub(1)) as usize;
    sorted[idx]
}

fn latency_ms_to_hist_bin(ms: u64) -> usize {
    if ms < EXACT_HIST_MS {
        return ms as usize;
    }
    let highest_bit = 63 - ms.leading_zeros() as usize; // >= 6
    let octave = highest_bit - 6;
    if octave > HIST_OCTAVES {
        return PERF_LIVE_HISTOGRAM_BINS - 1;
    }
    let shift = highest_bit - 3; // 8 sub-buckets => 3 bits below MSB
    let sub = ((ms >> shift) & 0x7) as usize;
    let bin = (EXACT_HIST_MS as usize) + octave * SUB_BUCKETS_PER_OCTAVE + sub;
    bin.min(PERF_LIVE_HISTOGRAM_BINS - 1)
}

fn hist_bin_upper_ms(bin: usize) -> u64 {
    if bin < EXACT_HIST_MS as usize {
        return bin as u64;
    }
    if bin >= PERF_LIVE_HISTOGRAM_BINS - 1 {
        return 1_u64 << 22;
    }
    let rel = bin - EXACT_HIST_MS as usize;
    let octave = rel / SUB_BUCKETS_PER_OCTAVE;
    let sub = (rel % SUB_BUCKETS_PER_OCTAVE) as u64;
    let highest_bit = octave + 6;
    let step = 1_u64 << (highest_bit - 3);
    let base = 1_u64 << highest_bit;
    base.saturating_add(sub.saturating_add(1).saturating_mul(step).saturating_sub(1))
}

fn nearest_rank_hist(hist: &[u64; PERF_LIVE_HISTOGRAM_BINS], total: u64, permille: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    let target = total.saturating_mul(permille).saturating_add(999) / 1_000;
    let target = target.max(1);
    let mut cumulative = 0_u64;
    for (bin, &count) in hist.iter().enumerate() {
        cumulative = cumulative.saturating_add(count);
        if cumulative >= target {
            return hist_bin_upper_ms(bin);
        }
    }
    hist_bin_upper_ms(PERF_LIVE_HISTOGRAM_BINS - 1)
}

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn read_unpoisoned<T>(lock: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn write_unpoisoned<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_cold_start_measured_zero_active_rollover_stale_and_unavailable() {
        let epoch = Instant::now();
        let collector = PerfLiveCollector::with_epoch(epoch, true);
        let scope = PerfLiveScopeKey::from_workspace_path(Path::new("/tmp/ee-perf-live-unit-a"));

        // 1. Cold start (t = 100ms < 5_000ms window, zero samples ever).
        let (cold, degraded) = collector.snapshot_for_scope_at(
            scope,
            5_000,
            None,
            true,
            epoch + Duration::from_millis(100),
        );
        assert!(degraded.is_none());
        assert_eq!(
            cold.search.observation_status,
            Some(PerfLiveObservationStatus::ColdStart)
        );
        assert_eq!(cold.search.qps, Some(0.0));
        assert_eq!(cold.search.inflight, Some(0));
        assert_eq!(cold.search.p50_ms, None);
        assert_eq!(cold.search.last_sample_age_ms, None);

        // 2. Idle / measured zero after warm-up with no traffic (t = 6_000ms >= 5_000ms).
        let (idle_no_traffic, degraded) = collector.snapshot_for_scope_at(
            scope,
            5_000,
            None,
            true,
            epoch + Duration::from_millis(6_000),
        );
        assert!(degraded.is_none());
        assert_eq!(
            idle_no_traffic.search.observation_status,
            Some(PerfLiveObservationStatus::Idle)
        );
        assert_eq!(idle_no_traffic.search.qps, Some(0.0));
        assert_eq!(idle_no_traffic.search.inflight, Some(0));
        assert_eq!(idle_no_traffic.search.p50_ms, None);

        // 3. Active window with distinct latencies and outcomes.
        for (offset_ms, dur_ms, outcome) in [
            (6_100, 10, PerfLiveSpanOutcome::Succeeded),
            (6_200, 20, PerfLiveSpanOutcome::Succeeded),
            (6_300, 40, PerfLiveSpanOutcome::Failed),
            (6_400, 80, PerfLiveSpanOutcome::Cancelled),
        ] {
            assert!(collector.record_completed_at(
                scope,
                PerfLiveSurface::Search,
                PerfLiveQosClass::ForegroundRead,
                true,
                outcome,
                Duration::from_millis(dur_ms),
                epoch + Duration::from_millis(offset_ms),
            ));
        }

        let (active, degraded) = collector.snapshot_for_scope_at(
            scope,
            5_000,
            None,
            true,
            epoch + Duration::from_millis(7_000),
        );
        assert!(degraded.is_none());
        assert_eq!(
            active.search.observation_status,
            Some(PerfLiveObservationStatus::Active)
        );
        assert_eq!(active.search.completed_count, Some(4));
        assert_eq!(active.search.succeeded_count, Some(2));
        assert_eq!(active.search.failed_count, Some(1));
        assert_eq!(active.search.cancelled_count, Some(1));
        assert_eq!(active.search.p50_ms, Some(20));
        assert_eq!(active.search.p99_ms, Some(80));
        assert_eq!(active.search.qps, Some(0.8));
        assert_eq!(active.search.inflight, Some(0));
        assert_eq!(
            active.search.qos_class_counts.get("foreground_read"),
            Some(&4)
        );

        // 4. Elapsed-window rollover (t = 12_000ms => [7_000, 12_000] has 0 samples).
        let (rolled, degraded) = collector.snapshot_for_scope_at(
            scope,
            5_000,
            None,
            true,
            epoch + Duration::from_millis(12_000),
        );
        assert!(degraded.is_none());
        assert_eq!(
            rolled.search.observation_status,
            Some(PerfLiveObservationStatus::Idle)
        );
        assert_eq!(rolled.search.completed_count, Some(0));
        assert_eq!(rolled.search.lifetime_completed_count, Some(4));
        assert_eq!(rolled.search.qps, Some(0.0));
        assert_eq!(rolled.search.inflight, Some(0));
        assert_eq!(rolled.search.p50_ms, None);
        assert_eq!(rolled.search.last_sample_age_ms, Some(5_600));

        // 5. Stale telemetry when heartbeat freezes past stale_after_ms.
        collector.set_heartbeat_auto_refresh(false);
        let (stale, stale_deg) = collector.snapshot_for_scope_at(
            scope,
            5_000,
            Some(2_000),
            true,
            epoch + Duration::from_millis(20_000),
        );
        assert_eq!(
            stale.search.observation_status,
            Some(PerfLiveObservationStatus::Stale)
        );
        assert_eq!(stale.search.qps, None);
        assert_eq!(stale.search.inflight, None);
        assert_eq!(stale.search.p50_ms, None);
        assert_eq!(stale.search.stale_age_ms, Some(8_000));
        assert_eq!(
            stale_deg.map(|d| d.code),
            Some("perf_live_surface_metrics_stale")
        );

        // 6. Unavailable when collection disabled.
        collector.set_enabled(false);
        let (unavail, unavail_deg) = collector.snapshot_for_scope_at(
            scope,
            5_000,
            None,
            true,
            epoch + Duration::from_millis(20_000),
        );
        assert_eq!(
            unavail.search.observation_status,
            Some(PerfLiveObservationStatus::Unavailable)
        );
        assert_eq!(unavail.search.qps, None);
        assert_eq!(unavail.search.inflight, None);
        assert_eq!(unavail.search.p50_ms, None);
        assert_eq!(
            unavail_deg.map(|d| d.code),
            Some("perf_live_surface_metrics_unavailable")
        );
    }

    #[test]
    fn authorization_filters_before_aggregation_and_bounds_memory() {
        let epoch = Instant::now();
        let collector = PerfLiveCollector::with_epoch(epoch, true);
        let allowed_path = Path::new("/tmp/ee-perf-live-allowed");
        let denied_path = Path::new("/tmp/ee-perf-live-denied");
        let allowed_scope = PerfLiveScopeKey::from_workspace_path(allowed_path);
        let denied_scope = PerfLiveScopeKey::from_workspace_path(denied_path);

        collector.set_auth_policy(PerfLiveAuthPolicy::allow_workspace_paths([allowed_path]));

        // Unauthorized workspace span is rejected BEFORE scope creation or inflight increment.
        let denied_guard = collector.begin_span_at(
            denied_scope,
            PerfLiveSurface::Remember,
            PerfLiveQosClass::ForegroundWrite,
            true,
            epoch + Duration::from_millis(10),
        );
        assert!(!denied_guard.is_active());
        assert_eq!(collector.tracked_scope_count(), 0);
        assert_eq!(collector.filtered_unauthorized_spans(), 1);

        // Unauthorized caller flag on allowed workspace is also rejected BEFORE aggregation.
        let unauth_caller = collector.begin_span_at(
            allowed_scope,
            PerfLiveSurface::Remember,
            PerfLiveQosClass::ForegroundWrite,
            false,
            epoch + Duration::from_millis(15),
        );
        assert!(!unauth_caller.is_active());
        assert_eq!(collector.tracked_scope_count(), 0);
        assert_eq!(collector.filtered_unauthorized_spans(), 2);

        // Denied reader gets unavailable surfaces, never leaking aggregates.
        let (denied_snap, denied_deg) = collector.snapshot_for_scope_at(
            denied_scope,
            5_000,
            None,
            true,
            epoch + Duration::from_millis(20),
        );
        assert_eq!(
            denied_snap.remember.observation_status,
            Some(PerfLiveObservationStatus::Unavailable)
        );
        assert_eq!(
            denied_deg.map(|d| d.code),
            Some("perf_live_surface_metrics_unavailable")
        );

        // Now verify strict memory bound under 200 distinct workspaces + 20,000 overflow spans.
        collector.set_auth_policy(PerfLiveAuthPolicy::AllowAuthorized);
        for scope_idx in 0..200_u32 {
            let scope = PerfLiveScopeKey::from_workspace_path(Path::new(&format!(
                "/tmp/ee-perf-live-mem-bound-{scope_idx}"
            )));
            let t = epoch + Duration::from_millis(u64::from(scope_idx) + 1);
            assert!(collector.record_completed_at(
                scope,
                PerfLiveSurface::Context,
                PerfLiveQosClass::ForegroundRead,
                true,
                PerfLiveSpanOutcome::Succeeded,
                Duration::from_millis(5),
                t,
            ));
        }
        assert!(collector.tracked_scope_count() <= PERF_LIVE_MAX_TRACKED_SCOPES);
        assert!(collector.evicted_scopes() >= 200 - PERF_LIVE_MAX_TRACKED_SCOPES as u64);

        let heavy_scope = PerfLiveScopeKey::from_workspace_path(Path::new("/tmp/ee-heavy-scope"));
        for i in 0..5_000_u64 {
            assert!(collector.record_completed_at(
                heavy_scope,
                PerfLiveSurface::PackBuild,
                PerfLiveQosClass::ForegroundRead,
                true,
                PerfLiveSpanOutcome::Succeeded,
                Duration::from_millis((i % 250) + 1),
                epoch + Duration::from_millis(1_000 + (i % 4_000)),
            ));
        }
        assert!(collector.memory_footprint_bytes() <= PERF_LIVE_MAX_MEMORY_BYTES);
        let (heavy_snap, _) = collector.snapshot_for_scope_at(
            heavy_scope,
            10_000,
            None,
            true,
            epoch + Duration::from_millis(6_000),
        );
        assert_eq!(heavy_snap.pack_build.completed_count, Some(5_000));
        assert!(heavy_snap.pack_build.p50_ms.is_some());
        assert!(heavy_snap.pack_build.p99_ms.is_some());
    }

    #[test]
    fn drop_guard_records_cancellation_and_clears_inflight() {
        let epoch = Instant::now();
        let collector = PerfLiveCollector::with_epoch(epoch, true);
        let scope = PerfLiveScopeKey::from_workspace_path(Path::new("/tmp/ee-drop-guard"));

        {
            let _guard = collector.begin_span_at(
                scope,
                PerfLiveSurface::Why,
                PerfLiveQosClass::ForegroundRead,
                true,
                epoch,
            );
            let (mid, _) = collector.snapshot_for_scope_at(
                scope,
                5_000,
                None,
                true,
                epoch + Duration::from_millis(10),
            );
            assert_eq!(mid.why.inflight, Some(1));
            assert_eq!(
                mid.why.observation_status,
                Some(PerfLiveObservationStatus::Active)
            );
            // Drop without calling finish_* -> must record Cancelled and decrement inflight.
        }

        let (after, _) = collector.snapshot_for_scope_at(
            scope,
            5_000,
            None,
            true,
            Instant::now() + Duration::from_millis(10),
        );
        assert_eq!(after.why.inflight, Some(0));
        assert_eq!(after.why.cancelled_count, Some(1));
        assert_eq!(after.why.failed_count, Some(0));
        assert_eq!(after.why.succeeded_count, Some(0));
    }
}
